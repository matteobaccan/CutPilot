// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::io::Write;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::broll::local::LocalBrollProvider;
use crate::broll::stock::{PexelsProvider, PixabayProvider};
use crate::models::{BrollCue, BrollSource, CueKind, EditorialRole, Orientation, ResolvedBroll};
use crate::vision::{
    judge_candidates_with_vision_and_tags, select_ranked_candidates, VisionConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipPacing {
    Adaptive { max_clips: usize },
    Fixed(usize),
}

/// Calcola il numero adattivo di clip per una cue B-roll video in base al ruolo editoriale e alla durata.
pub fn adaptive_target_clips_for_cue(cue: &BrollCue, max_clips: usize) -> usize {
    let dur = (cue.end - cue.start).max(0.1);
    let max_by_dur = ((dur / 1.2).floor() as usize).max(1);
    let role_target = match cue.role {
        EditorialRole::Contrast => {
            if dur >= 2.6 {
                2
            } else {
                1
            }
        }
        EditorialRole::Allusion => {
            if dur >= 3.4 {
                2
            } else {
                1
            }
        }
        _ => 1,
    };
    role_target.min(max_clips.max(1)).min(max_by_dur).max(1)
}

pub struct BrollResolver {
    pub local_provider: Option<LocalBrollProvider>,
    pub pexels_provider: Option<PexelsProvider>,
    pub pixabay_provider: Option<PixabayProvider>,
    pub vision_config: Option<VisionConfig>,
    pub local_only: bool,
}

impl BrollResolver {
    pub fn from_config(
        local_dir: Option<&Path>,
        cache_dir: &Path,
        pexels_api_key: Option<&str>,
        pixabay_api_key: Option<&str>,
        local_only: bool,
    ) -> Self {
        let local_provider = local_dir
            .filter(|d| d.exists())
            .map(|d| LocalBrollProvider::new(d.to_path_buf(), 1.0));

        let pexels_provider = if !local_only {
            pexels_api_key.map(|k| PexelsProvider::new(k.to_string(), cache_dir.to_path_buf()))
        } else {
            None
        };

        let pixabay_provider = if !local_only {
            pixabay_api_key.map(|k| PixabayProvider::new(k.to_string(), cache_dir.to_path_buf()))
        } else {
            None
        };

        Self {
            local_provider,
            pexels_provider,
            pixabay_provider,
            vision_config: None,
            local_only,
        }
    }

    pub fn set_topic_tags(&mut self, tags: Vec<String>) {
        if let Some(pixabay) = self.pixabay_provider.as_mut() {
            pixabay.set_topic_tags(tags);
        }
    }

    pub fn set_vision_config(&mut self, cfg: Option<VisionConfig>) {
        self.vision_config = cfg;
    }

    fn find_one_video(&mut self, cue: &BrollCue, orientation: Orientation) -> Option<ResolvedBroll> {
        let mut found = None;

        if let Some(local) = self.local_provider.as_mut() {
            found = local.find_match(cue);
        }

        if found.is_none() && !self.local_only {
            if let Some(pexels) = self.pexels_provider.as_mut() {
                found = pexels.find_match(cue, orientation);
            }
        }

        if found.is_none() && !self.local_only {
            if let Some(pixabay) = self.pixabay_provider.as_mut() {
                found = pixabay.find_match(cue, orientation);
            }
        }

        found
    }

    fn resolve_with_vision(
        &mut self,
        cue: &BrollCue,
        orientation: Orientation,
        needed: usize,
        cfg: &VisionConfig,
    ) -> Option<Vec<ResolvedBroll>> {
        let pixabay = self.pixabay_provider.as_mut()?;
        let candidates = pixabay.collect_candidates(cue, orientation, 6);
        if candidates.is_empty() {
            return Some(Vec::new());
        }

        let thumb_dir = TempDir::new().ok()?;
        let mut thumb_pairs: Vec<(usize, PathBuf)> = Vec::new();
        for (idx, cand) in candidates.iter().enumerate() {
            let Some(t_url) = cand.thumbnail_url.as_deref() else {
                continue;
            };
            let dest = thumb_dir.path().join(format!("thumb_{idx}.jpg"));
            if pixabay.download_thumbnail_to(t_url, &dest).is_ok() {
                thumb_pairs.push((idx, dest));
            }
        }

        if thumb_pairs.len() < 2 {
            return None;
        }

        let thumb_paths: Vec<PathBuf> = thumb_pairs.iter().map(|(_, p)| p.clone()).collect();
        let tile_tags: Vec<&str> = thumb_pairs
            .iter()
            .map(|(cand_idx, _)| candidates[*cand_idx].tags.as_str())
            .collect();
        match judge_candidates_with_vision_and_tags(cue, &thumb_paths, &tile_tags, cfg) {
            Ok(judgments) => {
                let summary: Vec<String> = judgments
                    .iter()
                    .map(|j| {
                        let status = if j.reject || j.score < cfg.min_score {
                            "X"
                        } else if j.score >= cfg.preferred_score {
                            "HI"
                        } else {
                            "OK"
                        };
                        format!("#{}[{}:{}/10 {}]", j.tile, status, j.score, j.visual_description)
                    })
                    .collect();
                println!(
                    "  [Vision {:.1}s-{:.1}s '{}'] {}",
                    cue.start,
                    cue.end,
                    cue.concept,
                    summary.join(" | ")
                );
                let _ = std::io::stdout().flush();

                let ranked = select_ranked_candidates(
                    &judgments,
                    thumb_pairs.len(),
                    needed,
                    cfg.min_score,
                    cfg.preferred_score,
                );
                let mut picked = Vec::new();
                for (thumb_idx, score, desc) in ranked {
                    if picked.len() >= needed {
                        break;
                    }
                    let cand_idx = thumb_pairs[thumb_idx].0;
                    let note = Some(format!("Vision {score}/10: {desc}"));
                    if let Some(item) = pixabay.download_candidate(&candidates[cand_idx], cue, note) {
                        picked.push(item);
                    }
                }
                Some(picked)
            }
            Err(err) => {
                eprintln!(
                    "  [Vision] Avviso su '{}': {err} — fallback ordine metadati.",
                    cue.concept
                );
                let mut fallback = Vec::new();
                for cand in &candidates {
                    if fallback.len() >= needed {
                        break;
                    }
                    if let Some(item) = pixabay.download_candidate(cand, cue, None) {
                        fallback.push(item);
                    }
                }
                Some(fallback)
            }
        }
    }

    /// Risolve tutte le cue usando il ritmo adattivo basato sul ruolo oppure un numero fisso di clip per cue.
    pub fn resolve_all_with_pacing(
        &mut self,
        cues: &[BrollCue],
        orientation: Orientation,
        pacing: ClipPacing,
    ) -> (Vec<ResolvedBroll>, Vec<BrollCue>) {
        let mut resolved = Vec::new();
        let mut missed = Vec::new();

        for cue in cues {
            if cue.kind == CueKind::Slide {
                let label = match cue.role {
                    EditorialRole::ImpactWord => "Impact",
                    EditorialRole::StrongAnswer => "RSVP",
                    _ => "Slide",
                };
                resolved.push(ResolvedBroll {
                    cue: cue.clone(),
                    source: BrollSource::Slide,
                    file_path: PathBuf::new(),
                    clip_start: 0.0,
                    credit: Some(format!("{label}: \"{}\"", cue.resolved_slide_text())),
                    visual_note: None,
                });
                continue;
            }

            let total_dur = (cue.end - cue.start).max(0.1);
            let effective_target = match pacing {
                ClipPacing::Adaptive { max_clips } => adaptive_target_clips_for_cue(cue, max_clips),
                ClipPacing::Fixed(n) => {
                    let max_by_dur = ((total_dur / 0.9).floor() as usize).max(1);
                    n.max(1).min(max_by_dur)
                }
            };

            let mut clips = Vec::new();
            if let Some(local) = self.local_provider.as_mut() {
                for _ in 0..effective_target {
                    match local.find_match(cue) {
                        Some(item) => clips.push(item),
                        None => break,
                    }
                }
            }

            let remaining = effective_target.saturating_sub(clips.len());
            if remaining > 0 && !self.local_only {
                let vision_cfg = self.vision_config.clone();
                let mut used_vision = false;
                if let Some(cfg) = vision_cfg.as_ref() {
                    if self.pixabay_provider.is_some() {
                        if let Some(v_clips) =
                            self.resolve_with_vision(cue, orientation, remaining, cfg)
                        {
                            clips.extend(v_clips);
                            used_vision = true;
                        }
                    }
                }
                if !used_vision {
                    for _ in 0..remaining {
                        match self.find_one_video(cue, orientation) {
                            Some(item) => clips.push(item),
                            None => break,
                        }
                    }
                }
            }

            if clips.is_empty() {
                missed.push(cue.clone());
                continue;
            }

            let k = clips.len();
            if k == 1 {
                resolved.push(clips.into_iter().next().expect("1 clip"));
                continue;
            }

            let step = total_dur / (k as f64);
            for (idx, mut item) in clips.into_iter().enumerate() {
                let seg_start = ((cue.start + step * (idx as f64)) * 1000.0).round() / 1000.0;
                let seg_end = if idx + 1 == k {
                    cue.end
                } else {
                    ((cue.start + step * ((idx + 1) as f64)) * 1000.0).round() / 1000.0
                };
                item.cue.start = seg_start;
                item.cue.end = seg_end.max(seg_start + 0.05);
                resolved.push(item);
            }
        }

        (resolved, missed)
    }

    pub fn resolve_all_with_sequence(
        &mut self,
        cues: &[BrollCue],
        orientation: Orientation,
        clips_per_video: usize,
    ) -> (Vec<ResolvedBroll>, Vec<BrollCue>) {
        self.resolve_all_with_pacing(cues, orientation, ClipPacing::Fixed(clips_per_video))
    }

    pub fn resolve_all(
        &mut self,
        cues: &[BrollCue],
        orientation: Orientation,
    ) -> (Vec<ResolvedBroll>, Vec<BrollCue>) {
        self.resolve_all_with_sequence(cues, orientation, 1)
    }
}
