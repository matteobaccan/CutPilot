// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tempfile::{Builder, TempDir};

use crate::composer::escape_ffmpeg_filter_path;
use crate::media::{ensure_ffmpeg, resolve_inga_bin};
use crate::models::BrollCue;
use crate::planner::extract_json_payload;

#[derive(Debug, Clone)]
pub struct VisionConfig {
    pub inga_bin: Option<String>,
    pub vision_model: String,
    pub min_score: u8,
    pub preferred_score: u8,
    pub topic_tags: Vec<String>,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            inga_bin: None,
            vision_model: "hf://unsloth/gemma-4-E2B-it-GGUF".to_string(),
            min_score: 6,
            preferred_score: 8,
            topic_tags: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileJudgment {
    pub tile: usize,
    pub visual_description: String,
    pub score: u8,
    pub reject: bool,
}

pub fn build_candidate_grid_image(
    thumb_paths: &[PathBuf],
    output_png: &Path,
) -> Result<(usize, usize)> {
    if thumb_paths.is_empty() {
        bail!("Nessuna thumbnail fornita per generare la contact sheet Vision.");
    }
    let (ffmpeg_bin, _) = ensure_ffmpeg()?;
    if let Some(parent) = output_png.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let count = thumb_paths.len().min(6);
    let cols = if count <= 1 {
        1
    } else if count <= 4 {
        2
    } else {
        3
    };
    let rows = count.div_ceil(cols);
    let tile_w = 320usize;
    let tile_h = 180usize;
    let canvas_w = cols * tile_w;
    let canvas_h = rows * tile_h;

    let mut ass_content = format!(
        "[Script Info]\n\
         ScriptType: v4.00+\n\
         PlayResX: {canvas_w}\n\
         PlayResY: {canvas_h}\n\
         ScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, \
         Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, \
         Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Badge,Arial,28,&H00FFFFFF,&H00FFFFFF,&H00000000,&HC0000000,\
         -1,0,0,0,100,100,0,0,1,3,1,7,0,0,0,1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );

    for idx in 0..count {
        let col = idx % cols;
        let row = idx / cols;
        let x = col * tile_w + 10;
        let y = row * tile_h + 6;
        ass_content.push_str(&format!(
            "Dialogue: 0,0:00:00.00,0:00:05.00,Badge,,0,0,0,,{{\\an7\\pos({x},{y})}}{}\n",
            idx + 1
        ));
    }

    let temp_ass = Builder::new().suffix(".ass").tempfile()?;
    fs::write(temp_ass.path(), ass_content)?;
    let escaped_ass = escape_ffmpeg_filter_path(temp_ass.path())?;

    let mut filter_parts = Vec::new();
    for i in 0..count {
        filter_parts.push(format!(
            "[{i}:v]scale={tile_w}:{tile_h}:force_original_aspect_ratio=increase,\
             crop={tile_w}:{tile_h},setsar=1,format=yuv420p[t{i}]"
        ));
    }

    if count == 1 {
        filter_parts.push(format!("[t0]ass='{escaped_ass}'[vout]"));
    } else {
        let stack_inputs: String = (0..count).map(|i| format!("[t{i}]")).collect();
        let layout_parts: Vec<String> = (0..count)
            .map(|i| format!("{}_{}", (i % cols) * tile_w, (i / cols) * tile_h))
            .collect();
        filter_parts.push(format!(
            "{stack_inputs}xstack=inputs={count}:layout={}:fill=black[grid]",
            layout_parts.join("|")
        ));
        filter_parts.push(format!("[grid]ass='{escaped_ass}'[vout]"));
    }

    let filtergraph = filter_parts.join(";");
    let mut cmd = Command::new(&ffmpeg_bin);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    for path in thumb_paths.iter().take(count) {
        cmd.arg("-i").arg(path);
    }
    cmd.args(["-filter_complex", &filtergraph, "-map", "[vout]", "-frames:v", "1"])
        .arg(output_png);

    let out = cmd.output().context("Errore avvio FFmpeg per grid Vision")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("FFmpeg grid Vision fallito: {}", stderr.trim());
    }
    Ok((cols, rows))
}

pub fn vision_judgment_schema(num_tiles: usize) -> Value {
    let n = num_tiles.max(1);
    json!({
        "type": "object",
        "properties": {
            "tiles": {
                "type": "array",
                "minItems": n,
                "maxItems": n,
                "items": {
                    "type": "object",
                    "properties": {
                        "tile": { "type": "integer", "minimum": 1, "maximum": n },
                        "visual_description": { "type": "string", "maxLength": 100 },
                        "score": { "type": "integer", "minimum": 1, "maximum": 10 },
                        "reject": { "type": "boolean" }
                    },
                    "required": ["tile", "visual_description", "score", "reject"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["tiles"],
        "additionalProperties": false
    })
}

pub fn parse_vision_judgments(raw: &str, num_tiles: usize) -> Result<Vec<TileJudgment>> {
    let payload = extract_json_payload(raw)?;
    let arr = payload
        .get("tiles")
        .and_then(|v| v.as_array())
        .context("Risposta Vision priva di array 'tiles'.")?;

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(tile_u64) = obj.get("tile").and_then(|v| v.as_u64()) else {
            continue;
        };
        let tile = tile_u64 as usize;
        if tile < 1 || tile > num_tiles || !seen.insert(tile) {
            continue;
        }
        let visual_description = obj
            .get("visual_description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let score = obj
            .get("score")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .clamp(1, 10) as u8;
        let reject = obj.get("reject").and_then(|v| v.as_bool()).unwrap_or(false);

        out.push(TileJudgment {
            tile,
            visual_description,
            score,
            reject,
        });
    }

    Ok(out)
}

pub fn judge_candidates_with_vision(
    cue: &BrollCue,
    thumb_paths: &[PathBuf],
    cfg: &VisionConfig,
) -> Result<Vec<TileJudgment>> {
    judge_candidates_with_vision_and_tags(cue, thumb_paths, &[], cfg)
}

/// Valuta le miniature B-roll candidate tramite il modello Vision locale, sfruttando opzionalmente i tag stock.
pub fn judge_candidates_with_vision_and_tags(
    cue: &BrollCue,
    thumb_paths: &[PathBuf],
    tile_tags: &[&str],
    cfg: &VisionConfig,
) -> Result<Vec<TileJudgment>> {
    let count = thumb_paths.len().min(6);
    if count == 0 {
        return Ok(Vec::new());
    }

    let temp_dir = TempDir::new()?;
    let grid_png = temp_dir.path().join("vision_grid.png");
    let (cols, rows) = build_candidate_grid_image(&thumb_paths[..count], &grid_png)?;

    let desired_scene = if !cue.visual_brief.trim().is_empty() {
        cue.visual_brief.as_str()
    } else {
        cue.concept.as_str()
    };
    let spoken = if !cue.spoken_excerpt.trim().is_empty() {
        cue.spoken_excerpt.as_str()
    } else {
        cue.concept.as_str()
    };
    let emotion = if !cue.emotion.trim().is_empty() {
        cue.emotion.as_str()
    } else {
        "focused"
    };

    let layout_desc = if rows == 1 {
        format!("Row 1 left-to-right: tiles 1..={count}.")
    } else {
        let row2_start = cols + 1;
        format!("Row 1 left-to-right: tiles 1..={cols}. Row 2 left-to-right: tiles {row2_start}..={count}.")
    };

    let tags_lines: Vec<String> = (0..count)
        .filter_map(|idx| {
            let tag_str = tile_tags.get(idx).map(|s| s.trim()).unwrap_or("");
            if tag_str.is_empty() {
                None
            } else {
                Some(format!("- Tile {}: {tag_str}", idx + 1))
            }
        })
        .collect();
    let tags_section = if tags_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\nStock metadata tags per tile (use to detect homonyms/disguised objects like coffee/espresso machines vs tech hardware):\n{}\n",
            tags_lines.join("\n")
        )
    };

    let topic_line = if cfg.topic_tags.is_empty() {
        String::new()
    } else {
        format!("\n- Documentary topic context: {}", cfg.topic_tags.join(", "))
    };

    let prompt = format!(
        "You are a strict documentary film editor inspecting {count} numbered stock-video candidate frames arranged in a contact sheet ({layout_desc}).\n\
         Evaluate how well each tile fits this voice-over moment:\n\
         - Spoken line: \"{spoken}\"\n\
         - Editorial role & mood: {:?} ({emotion})\n\
         - Desired visual scene / metaphor: \"{desired_scene}\"{topic_line}{tags_section}\n\n\
         Instructions for EVERY tile 1..={count}:\n\
         1. Write `visual_description` literally describing what you actually see in 4-8 words.\n\
         2. Prefer REAL live-action camera footage (real people, hands, hardware, desks, servers, electronics) fitting the documentary topic.\n\
         3. Set `reject`: true for solid green/blue chroma screens, watermarks/subscribe buttons, heavy text/HUD templates, cartoon clipart, 3D icons (padlocks, Matrix binary rain, generic neon tunnels), digital timers/countdowns, medical ECG waveforms, unrelated bridges/landscapes/storm clouds disconnected from the topic, coffee/espresso machines, wine/food, abandoned ruins, or unrelated homonyms.\n\
         4. Never mistake kitchen appliances (coffee/espresso machines) or household furniture for server racks or hardware. When the documentary topic is servers, coding, or hardware, penalize or reject generic hand-held smartphone clips, household gadgets (e.g. portable fans), AND unrelated industrial/civil-engineering scenes (factory smokestacks, river dams, architectural blueprints, construction sites) unless the spoken line explicitly discusses them.\n\
         5. Anti-inflation scoring 1-10: most random tiles must score 3-7. Score 5-6 for average/generic clips; 8 ONLY for clean real-camera footage clearly matching BOTH the scene AND documentary topic; 9-10 ONLY for exceptional cinematic real-footage matches; 1-4 (or reject=true) for clipart/3D icons/timers/off-topic scenes.\n\
         Return ONLY valid JSON matching the schema.",
        cue.role
    );

    let bin_path = resolve_inga_bin(cfg.inga_bin.as_deref())?;
    let schema_str = serde_json::to_string(&vision_judgment_schema(count))?;

    let run_vision_once = |use_schema: bool| -> Result<Vec<TileJudgment>> {
        let active_prompt = if use_schema {
            prompt.clone()
        } else {
            format!("{prompt}\nOutput ONLY raw JSON object with key \"tiles\", no markdown.")
        };
        let mut cmd = Command::new(&bin_path);
        cmd.arg("run")
            .arg(&cfg.vision_model)
            .arg("--image")
            .arg(&grid_png)
            .args(["--think", "off", "--temp", "0.2", "-n", "420"]);
        if use_schema {
            cmd.args(["--json-schema", &schema_str]);
        }
        cmd.args(["-p", &active_prompt]);

        let out = cmd
            .output()
            .with_context(|| format!("Impossibile avviare {} (Vision)", bin_path.display()))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("inga run (Vision) ha fallito: {}", stderr.trim());
        }
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        parse_vision_judgments(&stdout, count)
    };

    match run_vision_once(true) {
        Ok(judgments) if !judgments.is_empty() => Ok(judgments),
        Ok(_) | Err(_) => run_vision_once(false),
    }
}

pub fn rank_indices_from_judgments(
    judgments: &[TileJudgment],
    total: usize,
    min_score: u8,
) -> Vec<(usize, u8, String)> {
    let mut valid: Vec<&TileJudgment> = judgments
        .iter()
        .filter(|j| !j.reject && j.score >= min_score && j.tile >= 1 && j.tile <= total)
        .collect();

    valid.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.tile.cmp(&b.tile)));

    valid
        .into_iter()
        .map(|j| (j.tile - 1, j.score, j.visual_description.clone()))
        .collect()
}

/// Seleziona i candidati ordinati preferendo punteggi di alta qualità (>= preferred_score) senza diluirli con clip mediocri.
pub fn select_ranked_candidates(
    judgments: &[TileJudgment],
    total: usize,
    needed: usize,
    min_score: u8,
    preferred_score: u8,
) -> Vec<(usize, u8, String)> {
    let ranked = rank_indices_from_judgments(judgments, total, min_score);
    if needed == 0 || ranked.is_empty() {
        return Vec::new();
    }

    let high_tier: Vec<(usize, u8, String)> = ranked
        .iter()
        .filter(|(_, score, _)| *score >= preferred_score)
        .cloned()
        .collect();

    if !high_tier.is_empty() {
        high_tier.into_iter().take(needed).collect()
    } else {
        ranked.into_iter().take(1).collect()
    }
}
