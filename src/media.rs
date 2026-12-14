// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::Value;

use crate::models::VideoInfo;

fn find_bundled_tool(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };

    let local_tool = PathBuf::from("tool").join(&exe_name);
    if local_tool.is_file() {
        return Some(local_tool);
    }

    if let Some(exe_tool) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tool").join(&exe_name)))
    {
        if exe_tool.is_file() {
            return Some(exe_tool);
        }
    }

    None
}

fn resolve_tool_bin(name: &str, err_msg: &str) -> Result<PathBuf> {
    if let Some(bundled) = find_bundled_tool(name) {
        return Ok(bundled);
    }

    which::which(name).with_context(|| err_msg.to_string())
}

pub fn resolve_inga_bin(configured: Option<&str>) -> Result<PathBuf> {
    let custom = configured.map(str::trim).filter(|s| !s.is_empty());
    if let Some(val) = custom {
        let candidate = Path::new(val);
        if candidate.is_file() {
            return Ok(candidate.to_path_buf());
        }
    }

    if let Some(bundled) = find_bundled_tool("inga") {
        return Ok(bundled);
    }

    let lookup = custom.unwrap_or("inga");
    which::which(lookup).with_context(|| {
        format!(
            "Eseguibile '{lookup}' (Inga) non trovato in tool/ né nel PATH. \
            Copia inga.exe in tool/ oppure imposta INGA_BIN."
        )
    })
}

pub fn ensure_ffmpeg() -> Result<(PathBuf, PathBuf)> {
    let ffmpeg_bin = resolve_tool_bin(
        "ffmpeg",
        "FFmpeg non trovato in tool/ né nel PATH. Installa FFmpeg (es. `winget install Gyan.FFmpeg`) e riprova.",
    )?;
    let ffprobe_bin = resolve_tool_bin(
        "ffprobe",
        "FFprobe non trovato in tool/ né nel PATH. Installa FFmpeg (es. `winget install Gyan.FFmpeg`) e riprova.",
    )?;
    Ok((ffmpeg_bin, ffprobe_bin))
}

fn parse_fps(rate_str: Option<&str>) -> f64 {
    let Some(s) = rate_str else {
        return 30.0;
    };
    let s = s.trim();
    if s.is_empty() || s == "0/0" {
        return 30.0;
    }
    if let Some((num_str, den_str)) = s.split_once('/') {
        if let (Ok(num), Ok(den)) = (num_str.parse::<f64>(), den_str.parse::<f64>()) {
            if den > 0.0 && num > 0.0 {
                return num / den;
            }
        }
        return 30.0;
    }
    match s.parse::<f64>() {
        Ok(val) if val > 0.0 => val,
        _ => 30.0,
    }
}

fn extract_rotation(video_stream: &Value) -> i64 {
    if let Some(rotate_val) = video_stream
        .get("tags")
        .and_then(|t| t.get("rotate"))
    {
        if let Some(s) = rotate_val.as_str() {
            if let Ok(deg) = s.parse::<f64>() {
                return deg as i64;
            }
        } else if let Some(deg) = rotate_val.as_f64() {
            return deg as i64;
        }
    }

    if let Some(side_data_list) = video_stream
        .get("side_data_list")
        .and_then(|s| s.as_array())
    {
        for item in side_data_list {
            if let Some(rot) = item.get("rotation") {
                if let Some(deg) = rot.as_f64() {
                    return deg as i64;
                }
                if let Some(s) = rot.as_str() {
                    if let Ok(deg) = s.parse::<f64>() {
                        return deg as i64;
                    }
                }
            }
        }
    }

    0
}

fn parse_duration_value(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        return s.parse::<f64>().ok();
    }
    None
}

pub fn probe_video(video_path: &Path) -> Result<VideoInfo> {
    let (_, ffprobe_bin) = ensure_ffmpeg()?;
    if !video_path.exists() {
        bail!("File video non trovato: {}", video_path.display());
    }

    let output = Command::new(&ffprobe_bin)
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(video_path)
        .output()
        .with_context(|| format!("Impossibile avviare ffprobe su {}", video_path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("ffprobe ha fallito su {}: {}", video_path.display(), stderr.trim());
    }

    let data: Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("Output ffprobe non valido per {}", video_path.display()))?;

    let streams = data
        .get("streams")
        .and_then(|s| s.as_array())
        .context("Nessuno stream trovato nel file video")?;

    let video_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("video"))
        .with_context(|| format!("Nessuna traccia video trovata in {}", video_path.display()))?;

    let has_audio = streams
        .iter()
        .any(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"));

    let mut width = video_stream
        .get("width")
        .and_then(|w| w.as_u64())
        .unwrap_or(0) as u32;
    let mut height = video_stream
        .get("height")
        .and_then(|h| h.as_u64())
        .unwrap_or(0) as u32;

    if width == 0 || height == 0 {
        bail!(
            "Risoluzione video non valida ({}x{}) per {}",
            width,
            height,
            video_path.display()
        );
    }

    let rotation = extract_rotation(video_stream).abs() % 360;
    if rotation == 90 || rotation == 270 {
        std::mem::swap(&mut width, &mut height);
    }

    let fps_str = video_stream
        .get("avg_frame_rate")
        .and_then(|v| v.as_str())
        .or_else(|| video_stream.get("r_frame_rate").and_then(|v| v.as_str()));
    let fps = (parse_fps(fps_str) * 10000.0).round() / 10000.0;

    let duration = parse_duration_value(data.get("format").and_then(|f| f.get("duration")))
        .or_else(|| parse_duration_value(video_stream.get("duration")))
        .unwrap_or(0.0)
        .max(0.0);

    Ok(VideoInfo {
        path: video_path.to_path_buf(),
        width,
        height,
        fps,
        duration,
        has_audio,
    })
}

pub fn extract_audio_wav(video_path: &Path, output_wav: &Path) -> Result<PathBuf> {
    let (ffmpeg_bin, _) = ensure_ffmpeg()?;
    if let Some(parent) = output_wav.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let output = Command::new(&ffmpeg_bin)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(video_path)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(output_wav)
        .output()
        .with_context(|| format!("Impossibile avviare ffmpeg su {}", video_path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Estrazione audio fallita per {}: {}",
            video_path.display(),
            stderr.trim()
        );
    }

    Ok(output_wav.to_path_buf())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioVolumeStats {
    pub mean_db: f64,
    pub max_db: f64,
}

/// Calcola un guadagno in dB limitato per portare il volume medio vicino a `target_mean_db` evitando clipping sui picchi.
pub fn compute_packaging_gain_db(stats: AudioVolumeStats, target_mean_db: f64) -> f64 {
    let raw_gain = target_mean_db - stats.mean_db;
    let headroom_cap = (-1.5 - stats.max_db).max(0.0) + 4.0;
    (raw_gain.min(headroom_cap).clamp(-12.0, 12.0) * 100.0).round() / 100.0
}

pub fn parse_volumedetect_output(stderr: &str) -> Option<AudioVolumeStats> {
    let mean_re = Regex::new(r"mean_volume:\s*(-?\d+(?:\.\d+)?)\s*dB").ok()?;
    let max_re = Regex::new(r"max_volume:\s*(-?\d+(?:\.\d+)?)\s*dB").ok()?;
    let mean_db = mean_re
        .captures(stderr)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())?;
    let max_db = max_re
        .captures(stderr)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())?;
    Some(AudioVolumeStats { mean_db, max_db })
}

pub fn probe_audio_volume(video_path: &Path) -> Result<Option<AudioVolumeStats>> {
    let (ffmpeg_bin, _) = ensure_ffmpeg()?;
    if !video_path.exists() {
        bail!("File video non trovato: {}", video_path.display());
    }

    let output = Command::new(&ffmpeg_bin)
        .args(["-hide_banner", "-i"])
        .arg(video_path)
        .args(["-af", "volumedetect", "-f", "null", "-"])
        .output()
        .with_context(|| format!("Impossibile avviare volumedetect su {}", video_path.display()))?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(parse_volumedetect_output(&stderr))
}
