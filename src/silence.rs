// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use regex::Regex;
use tempfile::NamedTempFile;

use crate::media::ensure_ffmpeg;
use crate::models::KeepInterval;

pub fn parse_silencedetect_output(stderr: &str, total_duration: f64) -> Vec<(f64, f64)> {
    let start_re = Regex::new(r"silence_start:\s*([-+]?\d+(?:\.\d+)?)").expect("valid regex");
    let end_re = Regex::new(r"silence_end:\s*([-+]?\d+(?:\.\d+)?)").expect("valid regex");

    let mut silences = Vec::new();
    let mut current_start: Option<f64> = None;

    for line in stderr.lines() {
        if let Some(caps) = start_re.captures(line) {
            if let Ok(val) = caps[1].parse::<f64>() {
                current_start = Some(val.max(0.0));
                continue;
            }
        }
        if let Some(caps) = end_re.captures(line) {
            if let (Some(start), Ok(end_raw)) = (current_start, caps[1].parse::<f64>()) {
                let end_val = end_raw.min(total_duration);
                if end_val > start {
                    silences.push((start, end_val));
                }
                current_start = None;
            }
        }
    }

    if let Some(start) = current_start {
        if total_duration > start {
            silences.push((start, total_duration));
        }
    }

    silences
}

pub fn detect_silences(
    video_path: &Path,
    total_duration: f64,
    noise_db: f64,
    min_silence_duration: f64,
) -> Result<Vec<(f64, f64)>> {
    let (ffmpeg_bin, _) = ensure_ffmpeg()?;
    let af_arg = format!("silencedetect=noise={noise_db:.1}dB:d={min_silence_duration:.2}");

    let output = Command::new(&ffmpeg_bin)
        .args(["-hide_banner", "-i"])
        .arg(video_path)
        .args(["-af", &af_arg, "-f", "null", "-"])
        .output()
        .with_context(|| format!("Impossibile eseguire silencedetect su {}", video_path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "silencedetect ha fallito su {}: {}",
            video_path.display(),
            stderr.trim()
        );
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(parse_silencedetect_output(&stderr, total_duration))
}

fn round4(val: f64) -> f64 {
    (val * 10000.0).round() / 10000.0
}

pub fn compute_keep_intervals(
    duration: f64,
    silences: &[(f64, f64)],
    padding: f64,
    min_segment: f64,
) -> Vec<KeepInterval> {
    if duration <= 0.0 {
        return Vec::new();
    }
    if silences.is_empty() {
        return vec![KeepInterval {
            start: 0.0,
            end: round4(duration),
        }];
    }

    let mut sorted_silences: Vec<(f64, f64)> = silences
        .iter()
        .filter_map(|&(s, e)| {
            let cs = s.max(0.0);
            let ce = e.min(duration);
            if ce > cs {
                Some((cs, ce))
            } else {
                None
            }
        })
        .collect();
    sorted_silences.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut raw_speech: Vec<(f64, f64)> = Vec::new();
    let mut cursor = 0.0;
    for (s_start, s_end) in sorted_silences {
        if s_start > cursor {
            raw_speech.push((cursor, s_start));
        }
        if s_end > cursor {
            cursor = s_end;
        }
    }
    if cursor < duration {
        raw_speech.push((cursor, duration));
    }

    if raw_speech.is_empty() {
        return vec![KeepInterval {
            start: 0.0,
            end: round4(duration),
        }];
    }

    let padded: Vec<(f64, f64)> = raw_speech
        .into_iter()
        .map(|(s, e)| ((s - padding).max(0.0), (e + padding).min(duration)))
        .collect();

    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (start, end) in padded {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => merged.push((start, end)),
        }
    }

    let kept: Vec<KeepInterval> = merged
        .into_iter()
        .filter(|(s, e)| (*e - *s) >= min_segment)
        .map(|(s, e)| KeepInterval {
            start: round4(s),
            end: round4(e),
        })
        .collect();

    if kept.is_empty() {
        return vec![KeepInterval {
            start: 0.0,
            end: round4(duration),
        }];
    }
    kept
}

pub fn cut_video_to_intervals(
    input_video: &Path,
    intervals: &[KeepInterval],
    output_video: &Path,
    has_audio: bool,
    total_duration: Option<f64>,
) -> Result<PathBuf> {
    let (ffmpeg_bin, _) = ensure_ffmpeg()?;
    if let Some(parent) = output_video.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    if intervals.is_empty() {
        fs::copy(input_video, output_video)?;
        return Ok(output_video.to_path_buf());
    }

    if intervals.len() == 1 && intervals[0].start <= 0.01 {
        let covers_full = match total_duration {
            None => true,
            Some(dur) => (intervals[0].end - dur).abs() <= 0.05,
        };
        if covers_full {
            fs::copy(input_video, output_video)?;
            return Ok(output_video.to_path_buf());
        }
    }

    let mut filter_lines = Vec::new();
    let mut concat_inputs = Vec::new();

    for (idx, interval) in intervals.iter().enumerate() {
        filter_lines.push(format!(
            "[0:v]trim=start={:.4}:end={:.4},setpts=PTS-STARTPTS[v{}]",
            interval.start, interval.end, idx
        ));
        if has_audio {
            filter_lines.push(format!(
                "[0:a]atrim=start={:.4}:end={:.4},asetpts=PTS-STARTPTS[a{}]",
                interval.start, interval.end, idx
            ));
            concat_inputs.push(format!("[v{idx}][a{idx}]"));
        } else {
            concat_inputs.push(format!("[v{idx}]"));
        }
    }

    if has_audio {
        filter_lines.push(format!(
            "{}concat=n={}:v=1:a=1[vout][aout]",
            concat_inputs.concat(),
            intervals.len()
        ));
    } else {
        filter_lines.push(format!(
            "{}concat=n={}:v=1:a=0[vout]",
            concat_inputs.concat(),
            intervals.len()
        ));
    }

    let filter_script_text = filter_lines.join(";\n");
    let mut script_file = NamedTempFile::new()?;
    script_file.write_all(filter_script_text.as_bytes())?;
    script_file.flush()?;

    let mut cmd = Command::new(&ffmpeg_bin);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input_video)
        .arg("-/filter_complex")
        .arg(script_file.path())
        .args(["-map", "[vout]"]);

    if has_audio {
        cmd.args(["-map", "[aout]"]);
    }

    cmd.args([
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "18",
        "-pix_fmt",
        "yuv420p",
    ]);

    if has_audio {
        cmd.args(["-c:a", "aac", "-b:a", "192k"]);
    }
    cmd.arg(output_video);

    let output = cmd.output().context("Errore esecuzione ffmpeg per taglio silenzi")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("Taglio silenzi fallito: {}", stderr.trim());
    }

    Ok(output_video.to_path_buf())
}
