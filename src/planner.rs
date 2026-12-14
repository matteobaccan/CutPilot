// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use regex::Regex;
use reqwest::blocking::Client;
use serde_json::{json, Value};

use crate::config::Settings;
use crate::media::resolve_inga_bin;
use crate::models::{BrollCue, CueKind, EditorialRole, SlideStyle, Transcript};

const SYSTEM_PROMPT: &str =
    "Rispondi esclusivamente con un oggetto JSON valido con chiave 'cues'.";

pub(crate) fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub(crate) fn parse_editorial_role(raw: Option<&str>) -> EditorialRole {
    match raw
        .map(str::trim)
        .map(|s| s.to_ascii_lowercase().replace('-', "_"))
        .as_deref()
    {
        Some("emotion") => EditorialRole::Emotion,
        Some("allusion") => EditorialRole::Allusion,
        Some("contrast") => EditorialRole::Contrast,
        Some("strong_answer") | Some("stronganswer") => EditorialRole::StrongAnswer,
        Some("impact_word") | Some("impactword") => EditorialRole::ImpactWord,
        _ => EditorialRole::Literal,
    }
}

pub fn broll_cues_json_schema_with_bounds(min_cues: usize, max_cues: usize) -> Value {
    let min_items = min_cues.min(max_cues);
    json!({
        "type": "object",
        "properties": {
            "topic_tags": {
                "type": "array",
                "minItems": 2,
                "maxItems": 8,
                "items": { "type": "string", "maxLength": 40 }
            },
            "cues": {
                "type": "array",
                "minItems": min_items,
                "maxItems": max_cues,
                "items": {
                    "type": "object",
                    "properties": {
                        "start": { "type": "number" },
                        "end": { "type": "number" },
                        "kind": { "type": "string", "enum": ["slide", "video"] },
                        "slide_text": { "type": "string", "maxLength": 56 },
                        "concept": { "type": "string", "maxLength": 140 },
                        "queries": {
                            "type": "array",
                            "minItems": 0,
                            "maxItems": 3,
                            "items": { "type": "string", "maxLength": 80 }
                        },
                        "keywords": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 5,
                            "items": { "type": "string", "maxLength": 80 }
                        },
                        "reason": { "type": "string", "maxLength": 160 }
                    },
                    "required": ["start", "end", "kind", "slide_text", "concept", "queries", "keywords", "reason"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["cues"],
        "additionalProperties": false
    })
}

pub fn broll_cues_json_schema_for(max_cues: usize) -> Value {
    broll_cues_json_schema_with_bounds(1, max_cues)
}

pub fn broll_cues_json_schema() -> Value {
    broll_cues_json_schema_for(12)
}

pub fn extract_json_payload(raw_text: &str) -> Result<Value> {
    let think_re = Regex::new(r"(?is)<think>.*?</think>").expect("valid regex");
    let without_think = think_re.replace_all(raw_text, "");
    let after_unclosed_think = match without_think.rfind("</think>") {
        Some(pos) => &without_think[pos + "</think>".len()..],
        None => without_think.as_ref(),
    };

    let fence_re = Regex::new(r"(?is)^\s*```(?:json)?\s*(.*?)\s*```\s*$").expect("valid regex");
    let mut cleaned = after_unclosed_think.trim().to_string();
    if let Some(caps) = fence_re.captures(&cleaned) {
        cleaned = caps[1].trim().to_string();
    }

    let parsed: Value = match serde_json::from_str(&cleaned) {
        Ok(val) => val,
        Err(_) => {
            let first = cleaned.find('{');
            let last = cleaned.rfind('}');
            match (first, last) {
                (Some(f), Some(l)) if l > f => serde_json::from_str(&cleaned[f..=l])
                    .context("Impossibile parsare il JSON restituito da Inga")?,
                _ => bail!("Risposta LLM non contiene un oggetto JSON valido."),
            }
        }
    };

    if !parsed.is_object() {
        bail!("Il payload JSON di Inga deve essere un oggetto con chiave 'cues'.");
    }
    Ok(parsed)
}

fn parse_string_list(val: Option<&Value>) -> Vec<String> {
    let Some(v) = val else {
        return Vec::new();
    };
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                let text = match item {
                    Value::String(s) => s.trim().to_string(),
                    other => other.to_string().trim().trim_matches('"').to_string(),
                };
                if text.is_empty() {
                    None
                } else {
                    Some(text)
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub fn validate_and_normalize_cues(
    raw_cues: &[Value],
    video_duration: f64,
    min_duration: f64,
    max_duration: f64,
    min_gap: f64,
    max_broll_ratio: f64,
) -> Vec<BrollCue> {
    if video_duration <= 0.0 || raw_cues.is_empty() {
        return Vec::new();
    }

    let min_acceptable = min_duration.min(1.0);
    let mut candidates: Vec<BrollCue> = Vec::new();

    for item in raw_cues {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(start_raw) = obj.get("start").and_then(|v| v.as_f64()) else {
            continue;
        };
        let Some(end_raw) = obj.get("end").and_then(|v| v.as_f64()) else {
            continue;
        };

        let kind = match obj
            .get("kind")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("slide") => CueKind::Slide,
            _ => CueKind::Video,
        };
        let role = parse_editorial_role(obj.get("role").and_then(|v| v.as_str()));
        let spoken_excerpt = obj
            .get("spoken_excerpt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let emotion = obj
            .get("emotion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let visual_brief = obj
            .get("visual_brief")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let raw_slide_text = obj
            .get("slide_text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let concept = obj
            .get("concept")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let queries = parse_string_list(obj.get("queries"));
        let keywords = parse_string_list(obj.get("keywords"));
        let reason = obj
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let slide_text = match kind {
            CueKind::Slide => {
                if raw_slide_text.is_none() && concept.is_empty() {
                    continue;
                }
                let fallback = || concept.split_whitespace().take(4).collect::<Vec<_>>().join(" ");
                Some(raw_slide_text.unwrap_or_else(fallback))
            }
            CueKind::Video => {
                if concept.is_empty() || queries.is_empty() {
                    continue;
                }
                None
            }
        };

        let mut start = start_raw.clamp(0.0, video_duration);
        let mut end = end_raw.clamp(0.0, video_duration);
        if end <= start {
            continue;
        }

        let (cue_min_dur, cue_max_dur) = if kind == CueKind::Slide && role == EditorialRole::ImpactWord {
            (1.0f64.min(min_duration), 1.8f64.min(max_duration.max(1.8)))
        } else {
            (min_duration, max_duration)
        };

        let dur = end - start;
        if dur > cue_max_dur {
            end = (start + cue_max_dur).min(video_duration);
        } else if dur < cue_min_dur {
            let missing = cue_min_dur - dur;
            let expand_left = start.min(missing / 2.0);
            start -= expand_left;
            let remaining = missing - expand_left;
            end = (end + remaining).min(video_duration);
            if (end - start) < cue_min_dur && start > 0.0 {
                let extra_left = start.min(cue_min_dur - (end - start));
                start -= extra_left;
            }
        }

        if (end - start) < min_acceptable {
            continue;
        }

        candidates.push(BrollCue {
            start: round3(start),
            end: round3(end),
            kind,
            role,
            spoken_excerpt,
            emotion,
            visual_brief,
            slide_text,
            concept,
            queries,
            keywords,
            reason,
        });
    }

    candidates.sort_by(|a, b| a.start.total_cmp(&b.start));

    let mut accepted: Vec<BrollCue> = Vec::new();
    let mut total_broll_duration = 0.0;
    let max_total_duration = video_duration * max_broll_ratio;

    for cue in candidates {
        if let Some(prev) = accepted.last() {
            if cue.start < prev.end + min_gap {
                continue;
            }
        }
        let cue_dur = cue.end - cue.start;
        if (total_broll_duration + cue_dur) > max_total_duration + 1e-6 {
            continue;
        }
        total_broll_duration += cue_dur;
        accepted.push(cue);
    }

    accepted
}

pub(crate) fn format_transcript_for_planner(transcript: &Transcript) -> String {
    let mut lines = Vec::new();
    let mut cur_start: Option<f64> = None;
    let mut cur_end = 0.0f64;
    let mut cur_text = String::new();

    for seg in &transcript.segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(start) = cur_start {
            let can_merge = (seg.start - cur_end) <= 1.0
                && (seg.end - start) <= 10.0
                && (cur_text.len() + 1 + text.len()) <= 180
                && !cur_text.ends_with('.')
                && !cur_text.ends_with('?')
                && !cur_text.ends_with('!');
            if can_merge {
                cur_end = seg.end.max(cur_end);
                cur_text.push(' ');
                cur_text.push_str(text);
                continue;
            }
            lines.push(format!("[{start:.2}s - {cur_end:.2}s] {cur_text}"));
        }
        cur_start = Some(seg.start);
        cur_end = seg.end;
        cur_text = text.to_string();
    }

    if let Some(start) = cur_start {
        lines.push(format!("[{start:.2}s - {cur_end:.2}s] {cur_text}"));
    }

    lines.join("\n")
}

fn build_planner_prompt(
    transcript: &Transcript,
    video_duration: f64,
    min_duration: f64,
    max_duration: f64,
    min_gap: f64,
    min_cues: usize,
    max_cues: usize,
    slide_style: SlideStyle,
) -> String {
    let formatted = format_transcript_for_planner(transcript);
    let target_slides = if min_cues >= 4 { (min_cues / 2).max(2) } else { 0 };
    let target_videos = min_cues.saturating_sub(target_slides).max(1);
    let t1 = (video_duration / 3.0).round() as usize;
    let t2 = (video_duration * 2.0 / 3.0).round() as usize;
    let dur_int = video_duration.round() as usize;
    let lang_label = {
        let trimmed = transcript.language.trim();
        if trimmed.is_empty() {
            "della trascrizione"
        } else {
            trimmed
        }
    };
    let mix_rule = if target_slides > 0 {
        format!(
            "- Includi almeno {target_slides} \"slide\" e {target_videos} \"video\" alternandoli su TUTTE e 3 le fasce temporali: inizio (0s-{t1}s), centro ({t1}s-{t2}s) e finale ({t2}s-{dur_int}s).\n"
        )
    } else {
        format!(
            "- Distribuisci i cue su tutte e 3 le fasce: inizio (0s-{t1}s), centro ({t1}s-{t2}s) e finale ({t2}s-{dur_int}s).\n"
        )
    };
    let slide_desc = match slide_style {
        SlideStyle::Rsvp => format!(
            "2) kind: \"slide\": seleziona 1-2 righe consecutive incisive della trascrizione (2.0s-4.0s) con start e end identici a quelle righe, copiando in slide_text le PAROLE ESATTE pronunciate li' in '{lang_label}', queries: []."
        ),
        SlideStyle::Quote => format!(
            "2) kind: \"slide\": citazione COMPLETA (3-6 parole in '{lang_label}', senza virgolette, no frammenti troncati) da una frase appena finita, con start subito DOPO la fine della frase citata, queries: []."
        ),
    };

    format!(
        "Sei un video editor. Analizza questa trascrizione ({video_duration:.0}s), definisci 4-6 parole chiave inglesi sul dominio visivo del video in \"topic_tags\" (es. computer, technology, coding, server, hardware, office) e scegli tra {min_cues} e {max_cues} inserti brevi ({min_duration:.1}s-{max_duration:.1}s) distribuiti su tutto il video:\n\
1) kind: \"video\": scene fisiche filmabili IN INGLESE (2-3 parole visive concrete per Pixabay, es. developer coding laptop, server rack lights, circuit board microchip, office tech presentation; VIETATI nomi di linguaggi/marchi/citta'/parole astratte nelle queries), slide_text: \"\".\n\
{slide_desc}\n\n\
Regole:\n\
{mix_rule}\
- Usa timestamp start/end reali dalla trascrizione, durata {min_duration:.1}s-{max_duration:.1}s, stacco minimo {min_gap:.1}s.\n\
- Campi brevi e diversi per ogni cue: start, end, kind (\"slide\"|\"video\"), slide_text, concept, queries, keywords, reason.\n\n\
Rispondi SOLO con JSON valido su una riga:\n\
{{\"topic_tags\":[...],\"cues\":[...]}}\n\n\
Trascrizione:\n\
{formatted}"
    )
}

const TECH_TRANSCRIPT_HINTS: &[&str] = &[
    "java",
    "php",
    "raspberry",
    "server",
    "ram",
    "software",
    "codice",
    "programmatore",
    "web",
    "linux",
    "raspbian",
    "arm",
    "jdk",
    "tomcat",
    "jboss",
    "wordpress",
    "hardware",
    "compil",
];

const TECH_PIXABAY_DOMAIN_TAGS: &[&str] = &[
    "computer",
    "technology",
    "coding",
    "programming",
    "code",
    "server",
    "hardware",
    "circuit",
    "electronics",
    "laptop",
    "keyboard",
    "developer",
    "office",
    "data",
    "network",
    "screen",
    "tech",
    "microchip",
    "software",
    "motherboard",
    "processor",
    "monitor",
    "work",
    "workspace",
    "desk",
];

const TECH_AMBIGUOUS_OR_ABSTRACT_TOKENS: &[&str] = &[
    "java",
    "raspberry",
    "php",
    "raspbian",
    "tomcat",
    "jboss",
    "novara",
    "codemotion",
    "programmatore",
    "ottimizzazione",
    "approccio",
    "produzione",
    "applicazioni",
    "risultati",
    "conclusione",
    "consiglio",
    "limiti",
    "introduzione",
    "esperimento",
    "obiettivo",
    "efficienza",
    "wordpress",
    "linux",
    "arm",
    "ram",
    "jdk",
    "matteo",
    "baccan",
    "user",
    "group",
    "applications",
    "production",
];

const TECH_VISUAL_FALLBACK_QUERIES: &[&str] = &[
    "software coding laptop",
    "server room datacenter",
    "electronic circuit board",
    "developer typing computer",
    "computer microchip hardware",
    "office technology screen",
    "programming code monitor",
    "network server rack",
];

fn push_clean_topic_tag(tags: &mut Vec<String>, raw: &str) {
    for tok in raw.split(|c: char| !c.is_ascii_alphanumeric()) {
        let norm = tok.trim().to_ascii_lowercase();
        if norm.len() >= 3
            && !TECH_AMBIGUOUS_OR_ABSTRACT_TOKENS.contains(&norm.as_str())
            && !tags.contains(&norm)
        {
            tags.push(norm);
        }
    }
}

pub fn infer_topic_tags(transcript: &Transcript, llm_tags: &[String]) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for t in llm_tags {
        push_clean_topic_tag(&mut tags, t);
    }

    let full_lower = transcript.full_text().to_lowercase();
    let tech_hits = TECH_TRANSCRIPT_HINTS
        .iter()
        .filter(|kw| full_lower.contains(**kw))
        .count();

    if (tech_hits >= 2 || tags.len() < 3) && tech_hits >= 1 {
        for dt in TECH_PIXABAY_DOMAIN_TAGS {
            push_clean_topic_tag(&mut tags, dt);
        }
    }

    tags
}

pub fn sanitize_stock_queries(cues: &mut [BrollCue], topic_tags: &[String]) {
    let is_tech_domain = topic_tags.iter().any(|t| {
        matches!(
            t.as_str(),
            "computer" | "technology" | "coding" | "programming" | "server" | "hardware"
        )
    });
    if !is_tech_domain {
        return;
    }

    for (idx, cue) in cues.iter_mut().enumerate() {
        if cue.kind != CueKind::Video {
            continue;
        }
        let mut clean_queries: Vec<String> = Vec::new();
        for q in &cue.queries {
            let tokens: Vec<String> = q
                .split(|c: char| !c.is_ascii_alphanumeric())
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| t.len() >= 2)
                .collect();
            if tokens.is_empty() {
                continue;
            }
            let has_bad = tokens
                .iter()
                .any(|t| TECH_AMBIGUOUS_OR_ABSTRACT_TOKENS.contains(&t.as_str()));
            if !has_bad && tokens.len() >= 2 {
                let normalized = tokens.join(" ");
                if !clean_queries.iter().any(|e| e.eq_ignore_ascii_case(&normalized)) {
                    clean_queries.push(normalized);
                }
            }
        }

        let mut offset = 0usize;
        while clean_queries.len() < 3 && offset < TECH_VISUAL_FALLBACK_QUERIES.len() {
            let candidate =
                TECH_VISUAL_FALLBACK_QUERIES[(idx * 2 + offset) % TECH_VISUAL_FALLBACK_QUERIES.len()];
            if !clean_queries.iter().any(|e| e.eq_ignore_ascii_case(candidate)) {
                clean_queries.push(candidate.to_string());
            }
            offset += 1;
        }
        cue.queries = clean_queries;
    }
}

pub fn sync_rsvp_slides_to_transcript(
    cues: &mut [BrollCue],
    transcript: &Transcript,
    max_duration: f64,
) {
    if cues.is_empty() || transcript.segments.is_empty() {
        return;
    }

    let max_span = max_duration.max(2.0);
    for i in 0..cues.len() {
        if cues[i].kind != CueKind::Slide || cues[i].role == EditorialRole::ImpactWord {
            continue;
        }
        let target_start = cues[i].start;
        let target_end = cues[i].end;
        let next_limit = if i + 1 < cues.len() {
            Some((cues[i + 1].start - 0.1).max(target_start + 1.0))
        } else {
            None
        };

        let mut overlapping_words: Vec<&crate::models::WordTimestamp> = transcript
            .segments
            .iter()
            .flat_map(|seg| seg.words.iter())
            .filter(|w| {
                let mid = (w.start + w.end) * 0.5;
                mid >= target_start - 0.15 && mid <= target_end + 0.15
            })
            .filter(|w| !w.word.trim().is_empty())
            .collect();
        overlapping_words.sort_by(|a, b| a.start.total_cmp(&b.start));

        if !overlapping_words.is_empty() {
            // Se StrongAnswer è già stato allineato dal Regista su parole reali dentro questo span, mantieni testo/span.
            if cues[i].role == EditorialRole::StrongAnswer {
                if let Some(existing_slide) = cues[i].slide_text.as_deref() {
                    let slide_tokens: Vec<String> = existing_slide
                        .split_whitespace()
                        .map(|t| {
                            t.to_lowercase()
                                .chars()
                                .filter(|c| c.is_alphanumeric())
                                .collect::<String>()
                        })
                        .filter(|t| t.chars().count() >= 3)
                        .collect();
                    let matches = overlapping_words
                        .iter()
                        .filter(|w| {
                            let wn: String = w
                                .word
                                .to_lowercase()
                                .chars()
                                .filter(|c| c.is_alphanumeric())
                                .collect();
                            slide_tokens.iter().any(|t| *t == wn)
                        })
                        .count();
                    if matches >= 2 {
                        continue;
                    }
                }
            }
            let new_start = round3(overlapping_words[0].start.max(0.0));
            let mut chosen_words: Vec<&crate::models::WordTimestamp> = Vec::new();
            for w in overlapping_words {
                if w.end - new_start > max_span && !chosen_words.is_empty() {
                    break;
                }
                if let Some(limit) = next_limit {
                    if w.end > limit && !chosen_words.is_empty() {
                        break;
                    }
                }
                chosen_words.push(w);
            }
            if let Some(last_w) = chosen_words.last() {
                let mut new_end = last_w.end;
                if let Some(limit) = next_limit {
                    if new_end > limit && limit > new_start + 0.5 {
                        new_end = limit;
                    }
                }
                new_end = round3(new_end.min(new_start + max_span).max(new_start + 0.5));
                let spoken_text = chosen_words
                    .iter()
                    .map(|w| w.word.trim())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !spoken_text.is_empty() {
                    cues[i].start = new_start;
                    cues[i].end = new_end;
                    cues[i].slide_text = Some(spoken_text);
                    continue;
                }
            }
        }

        let first_idx = transcript
            .segments
            .iter()
            .position(|seg| seg.end > target_start && seg.start < target_end)
            .or_else(|| {
                transcript
                    .segments
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        (a.start - target_start)
                            .abs()
                            .total_cmp(&(b.start - target_start).abs())
                    })
                    .map(|(idx, _)| idx)
            });

        let Some(start_idx) = first_idx else {
            continue;
        };

        let first_seg = &transcript.segments[start_idx];
        let new_start = round3(first_seg.start.max(0.0));
        let mut last_idx = start_idx;
        let mut new_end = first_seg.end;

        for idx in (start_idx + 1)..transcript.segments.len() {
            if idx - start_idx >= 3 {
                break;
            }
            let seg = &transcript.segments[idx];
            if seg.start - new_end > 0.8 {
                break;
            }
            if seg.end - new_start > max_span {
                break;
            }
            if let Some(limit) = next_limit {
                if seg.end > limit {
                    break;
                }
            }
            last_idx = idx;
            new_end = seg.end;
        }

        if let Some(limit) = next_limit {
            if new_end > limit && limit > new_start + 0.8 {
                new_end = limit;
            }
        }
        new_end = round3(new_end.min(new_start + max_span).max(new_start + 0.5));

        let spoken_text = transcript.segments[start_idx..=last_idx]
            .iter()
            .map(|s| s.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        if !spoken_text.is_empty() {
            cues[i].start = new_start;
            cues[i].end = new_end;
            cues[i].slide_text = Some(spoken_text);
        }
    }
}

const QUOTE_DANGLING_WORDS: &[&str] = &[
    "e", "o", "ma", "di", "a", "da", "in", "con", "su", "per", "tra", "fra", "al", "del", "dal",
    "nel", "sul", "che", "il", "lo", "la", "i", "gli", "le", "un", "uno", "una", "suo", "and",
    "or", "to", "of", "for", "with", "the",
];

fn merge_transcript_sentences(transcript: &Transcript) -> Vec<(f64, f64, String)> {
    let mut sentences = Vec::new();
    let mut cur_start: Option<f64> = None;
    let mut cur_end = 0.0f64;
    let mut cur_text = String::new();

    for seg in &transcript.segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(start) = cur_start {
            let gap = seg.start - cur_end;
            let span = seg.end - start;
            let ended_punct = cur_text.ends_with('.')
                || cur_text.ends_with('?')
                || cur_text.ends_with('!');
            if !ended_punct && gap <= 1.0 && span <= 12.0 {
                cur_end = seg.end.max(cur_end);
                cur_text.push(' ');
                cur_text.push_str(text);
                continue;
            }
            sentences.push((start, cur_end, cur_text.clone()));
        }
        cur_start = Some(seg.start);
        cur_end = seg.end;
        cur_text = text.to_string();
    }

    if let Some(start) = cur_start {
        sentences.push((start, cur_end, cur_text));
    }

    sentences
}

fn is_dangling_quote_word(word: &str) -> bool {
    let norm = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    norm.is_empty() || QUOTE_DANGLING_WORDS.contains(&norm.as_str())
}

fn extract_clean_quote_tail(sentence: &str, max_words: usize) -> String {
    let clauses: Vec<&str> = sentence
        .split([',', ';', ':'])
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect();
    let chosen = clauses
        .iter()
        .rev()
        .find(|c| c.split_whitespace().count() >= 3)
        .copied()
        .unwrap_or_else(|| sentence.trim());

    let all_words: Vec<&str> = chosen.split_whitespace().collect();
    let skip = all_words.len().saturating_sub(max_words.max(1));
    let mut selected: Vec<String> = all_words[skip..]
        .iter()
        .map(|w| {
            w.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '.' | '"' | '\'' | '“' | '”' | '«' | '»'))
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect();

    while selected.len() > 2 && is_dangling_quote_word(&selected[0]) {
        selected.remove(0);
    }
    while selected.len() > 1 && is_dangling_quote_word(selected.last().expect("non-empty")) {
        selected.pop();
    }

    selected.join(" ")
}

pub fn ensure_balanced_slide_mix(cues: &mut [BrollCue], transcript: &Transcript) {
    if cues.len() < 4 || cues.iter().any(|c| c.kind == CueKind::Slide) {
        return;
    }

    let sentences = merge_transcript_sentences(transcript);
    let target_slides = (cues.len() * 2 / 5).max(2);
    let mut promoted = 0usize;

    for idx in (1..cues.len()).step_by(2) {
        if promoted >= target_slides {
            break;
        }
        let cue = &mut cues[idx];
        let matched_sentence = sentences
            .iter()
            .filter(|(s, e, _)| *e > cue.start && *s < cue.end)
            .max_by(|(s1, e1, _), (s2, e2, _)| {
                let o1 = (e1.min(cue.end) - s1.max(cue.start)).max(0.0);
                let o2 = (e2.min(cue.end) - s2.max(cue.start)).max(0.0);
                o1.total_cmp(&o2)
            })
            .or_else(|| {
                sentences.iter().min_by(|(s1, _, _), (s2, _, _)| {
                    (s1 - cue.start).abs().total_cmp(&(s2 - cue.start).abs())
                })
            });

        let mut headline = matched_sentence
            .map(|(_, _, text)| extract_clean_quote_tail(text, 5))
            .unwrap_or_default();

        if headline.is_empty() {
            headline = cue
                .concept
                .split_whitespace()
                .take(4)
                .collect::<Vec<_>>()
                .join(" ");
        }
        if headline.is_empty() {
            headline = cue
                .keywords
                .first()
                .map(|k| k.split_whitespace().take(4).collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
        }
        if headline.is_empty() {
            continue;
        }
        cue.kind = CueKind::Slide;
        cue.slide_text = Some(headline);
        cue.queries.clear();
        promoted += 1;
    }
}

pub fn align_slide_cues_after_speech(
    cues: &mut [BrollCue],
    transcript: &Transcript,
    video_duration: f64,
    min_duration: f64,
    max_duration: f64,
    min_gap: f64,
) {
    if cues.is_empty() || transcript.segments.is_empty() || video_duration <= 0.0 {
        return;
    }

    let sentences = merge_transcript_sentences(transcript);

    for i in 0..cues.len() {
        if cues[i].kind != CueKind::Slide {
            continue;
        }
        let cue_start = cues[i].start;
        let cue_end = cues[i].end;
        let quote_words: Vec<String> = cues[i]
            .resolved_slide_text()
            .split(|c: char| !c.is_alphanumeric())
            .map(|w| w.to_lowercase())
            .filter(|w| w.chars().count() >= 3)
            .collect();

        let matched_end = sentences
            .iter()
            .filter(|(s, e, _)| *e >= cue_start - 3.0 && *s <= cue_end + 4.0)
            .filter(|(_, _, text)| {
                if quote_words.is_empty() {
                    return false;
                }
                let lower = text.to_lowercase();
                quote_words.iter().any(|w| lower.contains(w))
            })
            .map(|(_, e, _)| *e)
            .reduce(f64::max);

        let fallback_end = sentences
            .iter()
            .filter(|(s, e, _)| *e > cue_start && *s < cue_end)
            .map(|(_, e, _)| *e)
            .reduce(f64::max);

        let Some(speech_end) = matched_end.or(fallback_end) else {
            continue;
        };

        if speech_end > cue_start + 0.05 {
            let dur = (cue_end - cue_start).clamp(min_duration, max_duration);
            let new_start =
                round3((speech_end + 0.05).min((video_duration - min_duration).max(0.0)));
            let next_limit = if i + 1 < cues.len() {
                (cues[i + 1].start - min_gap).max(0.0)
            } else {
                video_duration
            };
            let max_end = video_duration.min(next_limit);
            let new_end = round3((new_start + dur).min(max_end));
            if new_end - new_start >= min_duration.min(1.2) {
                cues[i].start = new_start;
                cues[i].end = new_end;
            }
        }
    }
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]")
}

fn request_cues_via_http(
    prompt: &str,
    schema: &Value,
    inga_url: &str,
    llm_model: &str,
) -> Result<String> {
    let endpoint = format!("{}/api/chat", inga_url.trim_end_matches('/'));
    let payload = json!({
        "model": llm_model,
        "stream": false,
        "think": false,
        "format": schema,
        "options": { "temperature": 0.4, "repeat_penalty": 1.15 },
        "messages": [
            {
                "role": "system",
                "content": SYSTEM_PROMPT
            },
            {
                "role": "user",
                "content": prompt
            }
        ]
    });

    let mut builder = Client::builder().timeout(Duration::from_secs(180));
    if is_loopback_url(&endpoint) {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .context("Errore creazione client HTTP per Inga")?;

    let resp = client.post(&endpoint).json(&payload).send().map_err(|err| {
        if err.is_connect() {
            anyhow::anyhow!(
                "Impossibile connettersi a Inga su {}. Assicurati che `inga serve` sia avviato oppure ometti INGA_URL per usare la CLI diretta.",
                inga_url
            )
        } else {
            anyhow::anyhow!("Errore HTTP durante la chiamata a Inga: {err}")
        }
    })?;

    let status = resp.status();
    if status.as_u16() == 404 {
        bail!(
            "Modello Inga '{}' non trovato sul server {}. Verifica i modelli caricati o scaricalo con: inga pull {}",
            llm_model,
            inga_url,
            llm_model
        );
    }
    if !status.is_success() {
        let text = resp.text().unwrap_or_default();
        bail!("Inga server ha restituito errore HTTP {}: {}", status, text);
    }

    let body: Value = resp
        .json()
        .context("Risposta Inga non è un JSON valido")?;
    let content = body
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .context("Risposta Inga inattesa: campo message.content mancante")?;

    Ok(content.to_string())
}

fn request_cues_via_cli(
    prompt: &str,
    schema: &Value,
    inga_bin: Option<&str>,
    llm_model: &str,
) -> Result<String> {
    let bin_path = resolve_inga_bin(inga_bin)?;
    let schema_str = serde_json::to_string(schema)
        .context("Errore serializzazione JSON Schema per Inga")?;
    let ctx_str = if prompt.len() < 8000 {
        "4096"
    } else {
        "8192"
    };

    let output = Command::new(&bin_path)
        .arg("run")
        .arg(llm_model)
        .args([
            "--system",
            SYSTEM_PROMPT,
            "-p",
            prompt,
            "--think",
            "off",
            "--json-schema",
            &schema_str,
            "--temp",
            "0.4",
            "--repeat-penalty",
            "1.15",
            "-n",
            "2560",
            "--ctx",
            ctx_str,
        ])
        .output()
        .with_context(|| format!("Impossibile avviare {}", bin_path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("inga run ha fallito: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("inga run ha restituito output vuoto: {}", stderr.trim());
    }

    Ok(stdout)
}

pub fn plan_broll_cues(
    transcript: &Transcript,
    video_duration: f64,
    inga_url: Option<&str>,
    inga_bin: Option<&str>,
    llm_model: &str,
    min_duration: f64,
    max_duration: f64,
    min_gap: f64,
    max_broll_ratio: f64,
) -> Result<Vec<BrollCue>> {
    plan_broll_cues_with_style(
        transcript,
        video_duration,
        inga_url,
        inga_bin,
        llm_model,
        min_duration,
        max_duration,
        min_gap,
        max_broll_ratio,
        SlideStyle::Quote,
    )
}

pub struct PlanResult {
    pub cues: Vec<BrollCue>,
    pub topic_tags: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn plan_broll_cues_with_style(
    transcript: &Transcript,
    video_duration: f64,
    inga_url: Option<&str>,
    inga_bin: Option<&str>,
    llm_model: &str,
    min_duration: f64,
    max_duration: f64,
    min_gap: f64,
    max_broll_ratio: f64,
    slide_style: SlideStyle,
) -> Result<Vec<BrollCue>> {
    Ok(plan_broll_with_context(
        transcript,
        video_duration,
        inga_url,
        inga_bin,
        llm_model,
        min_duration,
        max_duration,
        min_gap,
        max_broll_ratio,
        slide_style,
    )?
    .cues)
}

#[allow(clippy::too_many_arguments)]
pub fn plan_broll_with_context(
    transcript: &Transcript,
    video_duration: f64,
    inga_url: Option<&str>,
    inga_bin: Option<&str>,
    llm_model: &str,
    min_duration: f64,
    max_duration: f64,
    min_gap: f64,
    max_broll_ratio: f64,
    slide_style: SlideStyle,
) -> Result<PlanResult> {
    if transcript.segments.is_empty() || transcript.full_text().is_empty() {
        return Ok(PlanResult {
            cues: Vec::new(),
            topic_tags: Vec::new(),
        });
    }

    let max_cues = ((video_duration / 18.0).round() as usize).clamp(4, 15);
    let min_cues = ((video_duration / 35.0).round() as usize).clamp(1, max_cues.min(6));
    let schema = broll_cues_json_schema_with_bounds(min_cues, max_cues);
    let prompt = build_planner_prompt(
        transcript,
        video_duration,
        min_duration,
        max_duration,
        min_gap,
        min_cues,
        max_cues,
        slide_style,
    );

    let content = match inga_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => request_cues_via_http(&prompt, &schema, url, llm_model)?,
        None => request_cues_via_cli(&prompt, &schema, inga_bin, llm_model)?,
    };

    let parsed = extract_json_payload(&content)?;
    let llm_tags = parse_string_list(parsed.get("topic_tags"));
    let topic_tags = infer_topic_tags(transcript, &llm_tags);

    let raw_cues = parsed
        .get("cues")
        .and_then(|c| c.as_array())
        .context("Il JSON di Inga non contiene una lista 'cues'.")?;

    let mut cues = validate_and_normalize_cues(
        raw_cues,
        video_duration,
        min_duration,
        max_duration,
        min_gap,
        max_broll_ratio,
    );
    ensure_balanced_slide_mix(&mut cues, transcript);
    match slide_style {
        SlideStyle::Rsvp => {
            sync_rsvp_slides_to_transcript(&mut cues, transcript, max_duration);
        }
        SlideStyle::Quote => {
            align_slide_cues_after_speech(
                &mut cues,
                transcript,
                video_duration,
                min_duration,
                max_duration,
                min_gap,
            );
        }
    }
    sanitize_stock_queries(&mut cues, &topic_tags);
    Ok(PlanResult { cues, topic_tags })
}

pub fn check_inga_server_status(inga_url: &str) -> (bool, Vec<String>, Option<String>) {
    let endpoint = format!("{}/api/tags", inga_url.trim_end_matches('/'));
    let mut builder = Client::builder().timeout(Duration::from_secs(3));
    if is_loopback_url(&endpoint) {
        builder = builder.no_proxy();
    }
    let Ok(client) = builder.build() else {
        return (false, Vec::new(), Some("Errore client HTTP".to_string()));
    };

    match client.get(&endpoint).send() {
        Ok(resp) => {
            if !resp.status().is_success() {
                let code = resp.status();
                let text = resp.text().unwrap_or_default();
                return (false, Vec::new(), Some(format!("HTTP {code}: {text}")));
            }
            match resp.json::<Value>() {
                Ok(data) => {
                    let models = data
                        .get("models")
                        .and_then(|m| m.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|m| m.get("name").and_then(|n| n.as_str()))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    (true, models, None)
                }
                Err(err) => (false, Vec::new(), Some(format!("JSON non valido: {err}"))),
            }
        }
        Err(err) => (false, Vec::new(), Some(err.to_string())),
    }
}

pub fn check_llm_status(settings: &Settings) -> (bool, String) {
    if let Some(url) = settings.inga_url.as_deref() {
        let (ok, models, err) = check_inga_server_status(url);
        if ok {
            let model_list = if models.is_empty() {
                "(nessun modello attivo)".to_string()
            } else {
                models.join(", ")
            };
            return (
                true,
                format!(
                    "Server HTTP: {url}\nModelli: {model_list}\nModello configurato: {}",
                    settings.inga_llm_model
                ),
            );
        }
        return (
            false,
            format!(
                "Server HTTP {url} non raggiungibile ({})\nAvvia `inga serve` oppure rimuovi INGA_URL per usare la CLI diretta.",
                err.unwrap_or_default()
            ),
        );
    }

    match resolve_inga_bin(settings.inga_bin.as_deref()) {
        Ok(bin_path) => (
            true,
            format!(
                "{}\nModello LLM: {}",
                bin_path.display(),
                settings.inga_llm_model
            ),
        ),
        Err(err) => (false, err.to_string()),
    }
}
