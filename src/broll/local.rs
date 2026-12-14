// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use walkdir::WalkDir;

use crate::models::{BrollCue, BrollSource, ResolvedBroll};

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "mkv", "webm", "m4v"];

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "di", "da", "in", "con", "su",
    "per", "tra", "fra", "il", "lo", "la", "le", "gli", "un", "una", "uno", "del", "della",
    "delle", "dei", "degli", "nel", "nella", "sul", "sulla", "che", "come",
];

pub fn tokenize_text(text: &str) -> Vec<String> {
    let ascii: String = text
        .nfkd()
        .filter(|c| c.is_ascii())
        .collect::<String>()
        .to_lowercase();

    let mut tokens = Vec::new();
    let mut current = String::new();

    for ch in ascii.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            if current.len() >= 2 && !STOPWORDS.contains(&current.as_str()) {
                tokens.push(current.clone());
            }
            current.clear();
        }
    }
    if !current.is_empty() && current.len() >= 2 && !STOPWORDS.contains(&current.as_str()) {
        tokens.push(current);
    }

    tokens
}

#[derive(Debug, Clone)]
struct IndexedLocalClip {
    path: PathBuf,
    tokens: HashSet<String>,
}

pub struct LocalBrollProvider {
    pub local_dir: PathBuf,
    pub min_score: f64,
    pub used_paths: HashSet<PathBuf>,
    index: Vec<IndexedLocalClip>,
}

impl LocalBrollProvider {
    pub fn new(local_dir: PathBuf, min_score: f64) -> Self {
        let index = Self::build_index(&local_dir);
        Self {
            local_dir,
            min_score,
            used_paths: HashSet::new(),
            index,
        }
    }

    pub fn clip_count(&self) -> usize {
        self.index.len()
    }

    fn load_catalog(local_dir: &Path) -> HashMap<String, Vec<String>> {
        let catalog_path = local_dir.join("catalog.json");
        let Ok(content) = fs::read_to_string(&catalog_path) else {
            return HashMap::new();
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&content) else {
            return HashMap::new();
        };

        let mut catalog = HashMap::new();
        for (rel_key, entry) in map {
            let norm_key = rel_key.replace('\\', "/").to_lowercase();
            let mut tokens = Vec::new();
            match entry {
                Value::Array(arr) => {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            tokens.extend(tokenize_text(s));
                        } else {
                            tokens.extend(tokenize_text(&item.to_string()));
                        }
                    }
                }
                Value::Object(obj) => {
                    if let Some(Value::Array(tags)) = obj.get("tags") {
                        for tag in tags {
                            if let Some(s) = tag.as_str() {
                                tokens.extend(tokenize_text(s));
                            }
                        }
                    }
                    if let Some(desc) = obj.get("description").and_then(|d| d.as_str()) {
                        tokens.extend(tokenize_text(desc));
                    }
                }
                Value::String(s) => {
                    tokens.extend(tokenize_text(&s));
                }
                _ => {}
            }
            catalog.insert(norm_key, tokens);
        }
        catalog
    }

    fn build_index(local_dir: &Path) -> Vec<IndexedLocalClip> {
        if !local_dir.exists() || !local_dir.is_dir() {
            return Vec::new();
        }

        let catalog = Self::load_catalog(local_dir);
        let mut paths: Vec<PathBuf> = WalkDir::new(local_dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .filter(|p| {
                p.extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
                    .unwrap_or(false)
            })
            .collect();
        paths.sort();

        let mut clips = Vec::new();
        for path in paths {
            let Ok(rel) = path.strip_prefix(local_dir) else {
                continue;
            };
            let rel_posix_lower = rel.to_string_lossy().replace('\\', "/").to_lowercase();

            let mut tokens: HashSet<String> = HashSet::new();
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                tokens.extend(tokenize_text(stem));
            }
            if let Some(parent) = rel.parent() {
                for comp in parent.components() {
                    tokens.extend(tokenize_text(&comp.as_os_str().to_string_lossy()));
                }
            }
            if let Some(cat_tokens) = catalog.get(&rel_posix_lower) {
                tokens.extend(cat_tokens.iter().cloned());
            }

            clips.push(IndexedLocalClip { path, tokens });
        }

        clips
    }

    fn score_clip(clip_tokens: &HashSet<String>, query_tokens: &HashSet<String>) -> f64 {
        if clip_tokens.is_empty() || query_tokens.is_empty() {
            return 0.0;
        }

        let mut score = 0.0;
        for q_tok in query_tokens {
            if clip_tokens.contains(q_tok) {
                score += 2.0;
                continue;
            }
            if q_tok.len() >= 4 {
                let prefix = &q_tok[..4];
                if clip_tokens
                    .iter()
                    .any(|c_tok| c_tok.len() >= 4 && &c_tok[..4] == prefix)
                {
                    score += 1.0;
                }
            }
        }
        score
    }

    pub fn find_match(&mut self, cue: &BrollCue) -> Option<ResolvedBroll> {
        if self.index.is_empty() {
            return None;
        }

        let mut query_tokens: HashSet<String> = HashSet::new();
        for kw in &cue.keywords {
            query_tokens.extend(tokenize_text(kw));
        }
        for q in &cue.queries {
            query_tokens.extend(tokenize_text(q));
        }
        query_tokens.extend(tokenize_text(&cue.concept));

        let mut best_idx: Option<usize> = None;
        let mut best_score = 0.0;

        for (idx, clip) in self.index.iter().enumerate() {
            let key = fs::canonicalize(&clip.path).unwrap_or_else(|_| clip.path.clone());
            if self.used_paths.contains(&key) {
                continue;
            }
            let score = Self::score_clip(&clip.tokens, &query_tokens);
            if score > best_score {
                best_score = score;
                best_idx = Some(idx);
            }
        }

        let idx = best_idx?;
        if best_score < self.min_score {
            return None;
        }

        let chosen = &self.index[idx];
        let key = fs::canonicalize(&chosen.path).unwrap_or_else(|_| chosen.path.clone());
        self.used_paths.insert(key);

        let filename = chosen
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("clip");

        Some(ResolvedBroll {
            cue: cue.clone(),
            source: BrollSource::Local,
            file_path: chosen.path.clone(),
            clip_start: 0.0,
            credit: Some(format!("Local: {filename}")),
            visual_note: None,
        })
    }
}
