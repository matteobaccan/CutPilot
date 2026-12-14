// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::blocking::{multipart, Client};
use serde_json::Value;
use tempfile::TempDir;

use crate::config::Settings;
use crate::media::resolve_inga_bin;
use crate::models::{Transcript, TranscriptSegment, WordTimestamp};

fn parse_word_entries(arr: &[Value]) -> Vec<WordTimestamp> {
    arr.iter()
        .filter_map(|w| {
            let word = w.get("word").and_then(|v| v.as_str())?.trim().to_string();
            if word.is_empty() {
                return None;
            }
            let start = w.get("start").and_then(|v| v.as_f64())?;
            let end = w.get("end").and_then(|v| v.as_f64()).unwrap_or(start).max(start);
            let probability = w
                .get("probability")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0);
            Some(WordTimestamp {
                word,
                start: start.max(0.0),
                end: end.max(0.0),
                probability,
            })
        })
        .collect()
}

fn assign_words_to_segments(segments: &mut [TranscriptSegment], top_words: &[WordTimestamp]) {
    if segments.is_empty() || top_words.is_empty() {
        return;
    }

    let has_own: Vec<bool> = segments.iter().map(|s| !s.words.is_empty()).collect();
    for word in top_words {
        let mid = (word.start + word.end) * 0.5;
        let mut best_idx: Option<usize> = None;
        let mut best_dist = f64::INFINITY;

        for (idx, seg) in segments.iter().enumerate() {
            if has_own[idx] {
                continue;
            }
            let dist = if mid < seg.start {
                seg.start - mid
            } else if mid > seg.end {
                mid - seg.end
            } else {
                0.0
            };

            if dist < best_dist {
                best_dist = dist;
                best_idx = Some(idx);
                if dist == 0.0 {
                    break;
                }
            }
        }

        if let Some(idx) = best_idx {
            segments[idx].words.push(word.clone());
        }
    }
}

pub fn parse_inga_transcript_json(json_str: &str, fallback_lang: Option<&str>) -> Result<Transcript> {
    let data: Value = serde_json::from_str(json_str)
        .context("Impossibile parsare la risposta JSON della trascrizione Inga")?;

    let language = data
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(fallback_lang)
        .unwrap_or("unknown")
        .to_string();

    let top_words = data
        .get("words")
        .and_then(|w| w.as_array())
        .map(|arr| parse_word_entries(arr))
        .unwrap_or_default();

    let mut segments = Vec::new();

    if let Some(raw_segs) = data.get("segments").and_then(|s| s.as_array()) {
        for (idx, seg) in raw_segs.iter().enumerate() {
            let text = seg
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                continue;
            }
            let start = seg.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
            let end = seg
                .get("end")
                .and_then(|v| v.as_f64())
                .unwrap_or(start)
                .max(start);

            let seg_words = seg
                .get("words")
                .and_then(|w| w.as_array())
                .map(|arr| parse_word_entries(arr))
                .unwrap_or_default();

            segments.push(TranscriptSegment {
                id: idx,
                start,
                end,
                text,
                words: seg_words,
            });
        }

        assign_words_to_segments(&mut segments, &top_words);
    } else if let Some(text) = data.get("text").and_then(|v| v.as_str()) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let end = top_words.last().map(|w| w.end).unwrap_or(0.0);
            segments.push(TranscriptSegment {
                id: 0,
                start: 0.0,
                end,
                text: trimmed.to_string(),
                words: top_words,
            });
        }
    }

    Ok(Transcript { language, segments })
}

fn transcribe_via_http(
    audio_path: &Path,
    whisper_url: &str,
    model_name: &str,
    language: Option<&str>,
) -> Result<Transcript> {
    let endpoint = if whisper_url.trim_end_matches('/').ends_with("/transcriptions") {
        whisper_url.to_string()
    } else {
        format!(
            "{}/v1/audio/transcriptions",
            whisper_url.trim_end_matches('/')
        )
    };

    let mut form = multipart::Form::new()
        .file("file", audio_path)
        .with_context(|| format!("Impossibile leggere file audio {}", audio_path.display()))?
        .text("model", model_name.to_string())
        .text("response_format", "verbose_json")
        .text("timestamp_granularities[]", "word");

    if let Some(lang) = language.map(str::trim).filter(|l| !l.is_empty() && *l != "auto") {
        form = form.text("language", lang.to_string());
    }

    let lower = endpoint.to_ascii_lowercase();
    let mut builder = Client::builder().timeout(Duration::from_secs(300));
    if lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]")
    {
        builder = builder.no_proxy();
    }
    let client = builder.build()?;
    let resp = client
        .post(&endpoint)
        .multipart(form)
        .send()
        .with_context(|| format!("Impossibile contattare il server Inga/Whisper su {endpoint}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        bail!("Server trascrizione HTTP {} su {}: {}", status, endpoint, body);
    }

    let body = resp.text()?;
    parse_inga_transcript_json(&body, language)
}

pub fn transcribe_audio(
    audio_path: &Path,
    settings: &Settings,
    model_override: Option<&str>,
    bin_override: Option<&str>,
    url_override: Option<&str>,
    vad_model_override: Option<&str>,
    language: Option<&str>,
) -> Result<Transcript> {
    if !audio_path.exists() {
        bail!("File audio non trovato: {}", audio_path.display());
    }

    let model_name = model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.inga_stt_model);

    if let Some(url) = url_override.or(settings.whisper_url.as_deref()) {
        return transcribe_via_http(audio_path, url, model_name, language);
    }

    let inga_bin = resolve_inga_bin(bin_override.or(settings.inga_bin.as_deref()))?;
    let temp_dir = TempDir::new()?;
    let json_path = temp_dir.path().join("transcript.json");

    let mut cmd = Command::new(&inga_bin);
    cmd.arg("transcribe")
        .arg(audio_path)
        .args([
            "--model",
            model_name,
            "--output",
            "json",
            "--word-timestamps",
            "--output-file",
        ])
        .arg(&json_path);

    if let Some(lang) = language.map(str::trim).filter(|l| !l.is_empty() && *l != "auto") {
        cmd.args(["--language", lang]);
    }

    if let Some(vad_model) = vad_model_override
        .or(settings.inga_vad_model.as_deref())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        cmd.args(["--vad", "--vad-model", vad_model]);
    }

    let output = cmd
        .output()
        .with_context(|| format!("Impossibile avviare {}", inga_bin.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("inga transcribe ha fallito: {}", stderr.trim());
    }

    let json_str = fs::read_to_string(&json_path).with_context(|| {
        format!(
            "File trascrizione atteso non trovato: {}",
            json_path.display()
        )
    })?;

    parse_inga_transcript_json(&json_str, language)
}

pub fn check_stt_status(settings: &Settings) -> (bool, String) {
    if let Some(url) = &settings.whisper_url {
        return (
            true,
            format!(
                "Server HTTP configurato: {url}\nModello STT: {}",
                settings.inga_stt_model
            ),
        );
    }

    match resolve_inga_bin(settings.inga_bin.as_deref()) {
        Ok(bin_path) => {
            let mut detail = format!(
                "{}\nModello STT: {}",
                bin_path.display(),
                settings.inga_stt_model
            );
            if let Some(vad) = &settings.inga_vad_model {
                detail.push_str(&format!("\nModello VAD: {vad}"));
            }
            (true, detail)
        }
        Err(err) => (false, err.to_string()),
    }
}
