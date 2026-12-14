// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    Landscape,
    Portrait,
    Square,
}

impl Orientation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Orientation::Landscape => "landscape",
            Orientation::Portrait => "portrait",
            Orientation::Square => "square",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoInfo {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub has_audio: bool,
}

impl VideoInfo {
    pub fn orientation(&self) -> Orientation {
        if self.width > self.height {
            Orientation::Landscape
        } else if self.height > self.width {
            Orientation::Portrait
        } else {
            Orientation::Square
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordTimestamp {
    pub word: String,
    pub start: f64,
    pub end: f64,
    #[serde(default = "default_prob")]
    pub probability: f64,
}

fn default_prob() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptSegment {
    pub id: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default)]
    pub words: Vec<WordTimestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Transcript {
    pub language: String,
    #[serde(default)]
    pub segments: Vec<TranscriptSegment>,
}

impl Transcript {
    pub fn full_text(&self) -> String {
        self.segments
            .iter()
            .map(|s| s.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn format_for_llm(&self) -> String {
        self.segments
            .iter()
            .filter_map(|seg| {
                let text = seg.text.trim();
                if text.is_empty() {
                    None
                } else {
                    Some(format!("[{:.2}s - {:.2}s] {}", seg.start, seg.end, text))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Impossibile creare la cartella {}", parent.display()))?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .context("Errore serializzazione Transcript JSON")?;
        fs::write(path, json)
            .with_context(|| format!("Impossibile scrivere la trascrizione in {}", path.display()))?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Impossibile leggere la trascrizione {}", path.display()))?;
        let val: Value = serde_json::from_str(&content)
            .with_context(|| format!("JSON trascrizione non valido in {}", path.display()))?;
        if let Some(inner) = val.get("transcript") {
            let transcript: Self = serde_json::from_value(inner.clone())
                .with_context(|| format!("Campo 'transcript' non valido in {}", path.display()))?;
            return Ok(transcript);
        }
        let transcript: Self = serde_json::from_value(val)
            .with_context(|| format!("Struttura Transcript non valida in {}", path.display()))?;
        Ok(transcript)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KeepInterval {
    pub start: f64,
    pub end: f64,
}

impl KeepInterval {
    pub fn duration(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CueKind {
    #[default]
    Video,
    Slide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorialRole {
    #[default]
    Literal,
    Emotion,
    Allusion,
    Contrast,
    StrongAnswer,
    ImpactWord,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BrollCue {
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub kind: CueKind,
    #[serde(default)]
    pub role: EditorialRole,
    #[serde(default)]
    pub spoken_excerpt: String,
    #[serde(default)]
    pub emotion: String,
    #[serde(default)]
    pub visual_brief: String,
    #[serde(default)]
    pub slide_text: Option<String>,
    pub concept: String,
    pub queries: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

impl BrollCue {
    pub fn resolved_slide_text(&self) -> String {
        if let Some(text) = self.slide_text.as_deref() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let words: Vec<&str> = self.concept.split_whitespace().take(4).collect();
        words.join(" ")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrollSource {
    Local,
    Pexels,
    Pixabay,
    Slide,
}

impl fmt::Display for BrollSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BrollSource::Local => write!(f, "local"),
            BrollSource::Pexels => write!(f, "pexels"),
            BrollSource::Pixabay => write!(f, "pixabay"),
            BrollSource::Slide => write!(f, "slide"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResolvedBroll {
    pub cue: BrollCue,
    pub source: BrollSource,
    pub file_path: PathBuf,
    #[serde(default)]
    pub clip_start: f64,
    #[serde(default)]
    pub credit: Option<String>,
    #[serde(default)]
    pub visual_note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlideStyle {
    #[default]
    Quote,
    Rsvp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HookClip {
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditPlan {
    pub input_video: PathBuf,
    pub working_video: PathBuf,
    pub video_info: VideoInfo,
    pub cut_silences: bool,
    #[serde(default)]
    pub keep_intervals: Vec<KeepInterval>,
    pub transcript: Transcript,
    #[serde(default)]
    pub broll_cues: Vec<BrollCue>,
    #[serde(default)]
    pub resolved_broll: Vec<ResolvedBroll>,
    #[serde(default)]
    pub subtitles_enabled: bool,
    #[serde(default)]
    pub slide_style: SlideStyle,
    #[serde(default)]
    pub punch_in: bool,
    #[serde(default)]
    pub bgm_path: Option<PathBuf>,
    #[serde(default)]
    pub bgm_volume_db: Option<f64>,
    #[serde(default)]
    pub topic_tags: Vec<String>,
    #[serde(default)]
    pub intro_path: Option<PathBuf>,
    #[serde(default)]
    pub outro_path: Option<PathBuf>,
    #[serde(default)]
    pub hook: Option<HookClip>,
}

impl EditPlan {
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Impossibile creare la cartella {}", parent.display()))?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .context("Errore serializzazione EditPlan JSON")?;
        fs::write(path, json)
            .with_context(|| format!("Impossibile scrivere il piano in {}", path.display()))?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Impossibile leggere il piano {}", path.display()))?;
        let plan: Self = serde_json::from_str(&content)
            .with_context(|| format!("JSON EditPlan non valido in {}", path.display()))?;
        Ok(plan)
    }
}
