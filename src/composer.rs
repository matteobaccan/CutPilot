// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use tempfile::{Builder, NamedTempFile};

use crate::media::{compute_packaging_gain_db, ensure_ffmpeg, probe_audio_volume, probe_video};
use crate::models::{
    BrollSource, EditorialRole, HookClip, ResolvedBroll, SlideStyle, Transcript, VideoInfo,
};
use crate::subtitles::{generate_rsvp_slides_ass, generate_slides_ass};

pub struct ComposeOptions<'a> {
    pub ass_subtitle_path: Option<&'a Path>,
    pub transcript: Option<&'a Transcript>,
    pub slide_style: SlideStyle,
    pub punch_in: bool,
    pub punch_in_scale: f64,
    pub bgm_path: Option<&'a Path>,
    pub bgm_volume_db: f64,
    pub intro_path: Option<&'a Path>,
    pub outro_path: Option<&'a Path>,
    pub hook: Option<&'a HookClip>,
    pub crf: u8,
    pub preset: &'a str,
}

impl<'a> Default for ComposeOptions<'a> {
    fn default() -> Self {
        Self {
            ass_subtitle_path: None,
            transcript: None,
            slide_style: SlideStyle::Quote,
            punch_in: false,
            punch_in_scale: 1.10,
            bgm_path: None,
            bgm_volume_db: -22.0,
            intro_path: None,
            outro_path: None,
            hook: None,
            crf: 20,
            preset: "medium",
        }
    }
}

pub fn escape_ffmpeg_filter_path(path: &Path) -> Result<String> {
    let abs = if path.exists() {
        fs::canonicalize(path)
            .with_context(|| format!("Impossibile risolvere il percorso {}", path.display()))?
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()?.join(path)
    };

    let mut raw = abs.to_string_lossy().to_string();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        raw = format!(r"\\{stripped}");
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        raw = stripped.to_string();
    }

    let posix = raw.replace('\\', "/");
    let escaped = posix
        .replace(':', r"\:")
        .replace('\'', r"\'");

    Ok(escaped)
}

fn format_fps_str(fps: f64) -> String {
    let raw = format!("{fps:.4}");
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "30".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Groups consecutive B-roll video indices whose cue intervals are contiguous (<= 0.06s gap).
pub fn group_contiguous_broll_runs(video_brolls: &[&ResolvedBroll]) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for i in 0..video_brolls.len() {
        let attach_to_prev = runs
            .last()
            .and_then(|r| r.last().copied())
            .map(|prev| (video_brolls[i].cue.start - video_brolls[prev].cue.end).abs() <= 0.06)
            .unwrap_or(false);
        if attach_to_prev {
            runs.last_mut().expect("last run").push(i);
        } else {
            runs.push(vec![i]);
        }
    }
    runs
}

pub fn compute_punch_in_intervals(
    video_duration: f64,
    resolved_broll: &[ResolvedBroll],
) -> Vec<(f64, f64)> {
    if video_duration <= 1.0 {
        return Vec::new();
    }

    let mut occupied: Vec<(f64, f64)> = resolved_broll
        .iter()
        .map(|item| (item.cue.start.clamp(0.0, video_duration), item.cue.end.clamp(0.0, video_duration)))
        .filter(|(s, e)| *e > *s)
        .collect();
    occupied.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in occupied {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + 0.05 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let mut visible: Vec<(f64, f64)> = Vec::new();
    let mut cursor = 0.0f64;
    for (s, e) in merged {
        if s - cursor >= 1.0 {
            visible.push((cursor, s));
        }
        cursor = cursor.max(e);
    }
    if video_duration - cursor >= 1.0 {
        visible.push((cursor, video_duration));
    }

    if visible.len() >= 2 {
        return visible
            .into_iter()
            .enumerate()
            .filter_map(|(idx, span)| if idx % 2 == 1 { Some(span) } else { None })
            .collect();
    }

    let mut fallback = Vec::new();
    let mut t = 10.0;
    while t + 1.0 <= video_duration {
        fallback.push((t, (t + 10.0).min(video_duration)));
        t += 20.0;
    }
    fallback
}

pub fn build_compose_filtergraph_with_options(
    video_info: &VideoInfo,
    resolved_broll: &[ResolvedBroll],
    slides_ass_path: Option<&Path>,
    options: &ComposeOptions<'_>,
) -> Result<(String, String, Option<String>)> {
    build_compose_filtergraph_with_packaging(
        video_info,
        resolved_broll,
        slides_ass_path,
        options,
        None,
        None,
    )
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PackagingAudioGains {
    pub main_gain_db: Option<f64>,
    pub intro_gain_db: Option<f64>,
    pub outro_gain_db: Option<f64>,
}

fn gain_and_limiter_prefix(gain_db: Option<f64>) -> String {
    match gain_db {
        Some(g) if g.abs() >= 0.3 => {
            format!("volume={g:.2}dB,alimiter=limit=0.92:level=false:attack=5:release=50,")
        }
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_normalized_packaging_clip(
    lines: &mut Vec<String>,
    input_idx: usize,
    info: &VideoInfo,
    w: u32,
    h: u32,
    fps_str: &str,
    any_audio: bool,
    gain_db: Option<f64>,
    tag: &str,
) -> (String, Option<String>) {
    let v_label = format!("pkg_v_{tag}");
    lines.push(format!(
        "[{input_idx}:v]fps={fps_str},scale={w}:{h}:force_original_aspect_ratio=decrease:flags=lanczos,\
         pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,format=yuv420p,setpts=PTS-STARTPTS[{v_label}]"
    ));

    let a_label = if any_audio {
        let al = format!("pkg_a_{tag}");
        if info.has_audio {
            let vol_prefix = gain_and_limiter_prefix(gain_db);
            let fade_suffix = if info.duration >= 0.5 {
                let fade_out = (info.duration - 0.06).max(0.0);
                format!(",afade=t=in:st=0:d=0.05,afade=t=out:st={fade_out:.3}:d=0.06")
            } else {
                String::new()
            };
            lines.push(format!(
                "[{input_idx}:a]{vol_prefix}aformat=sample_rates=48000:channel_layouts=stereo,asetpts=PTS-STARTPTS{fade_suffix}[{al}]"
            ));
        } else {
            let dur = info.duration.max(0.1);
            lines.push(format!(
                "anullsrc=channel_layout=stereo:sample_rate=48000,atrim=0:{dur:.3},asetpts=PTS-STARTPTS[{al}]"
            ));
        }
        Some(al)
    } else {
        None
    };

    (v_label, a_label)
}

pub fn build_compose_filtergraph_with_packaging(
    video_info: &VideoInfo,
    resolved_broll: &[ResolvedBroll],
    slides_ass_path: Option<&Path>,
    options: &ComposeOptions<'_>,
    intro_info: Option<&VideoInfo>,
    outro_info: Option<&VideoInfo>,
) -> Result<(String, String, Option<String>)> {
    build_compose_filtergraph_with_packaging_and_gains(
        video_info,
        resolved_broll,
        slides_ass_path,
        options,
        intro_info,
        outro_info,
        &PackagingAudioGains::default(),
    )
}

pub fn build_compose_filtergraph_with_packaging_and_gains(
    video_info: &VideoInfo,
    resolved_broll: &[ResolvedBroll],
    slides_ass_path: Option<&Path>,
    options: &ComposeOptions<'_>,
    intro_info: Option<&VideoInfo>,
    outro_info: Option<&VideoInfo>,
    gains: &PackagingAudioGains,
) -> Result<(String, String, Option<String>)> {
    let fps_str = format_fps_str(video_info.fps);
    let w = video_info.width;
    let h = video_info.height;

    let video_brolls: Vec<&ResolvedBroll> = resolved_broll
        .iter()
        .filter(|item| item.source != BrollSource::Slide)
        .collect();
    let slide_brolls: Vec<&ResolvedBroll> = resolved_broll
        .iter()
        .filter(|item| item.source == BrollSource::Slide)
        .collect();

    let punch_intervals = if options.punch_in {
        compute_punch_in_intervals(video_info.duration, resolved_broll)
    } else {
        Vec::new()
    };

    let mut lines = Vec::new();
    if !punch_intervals.is_empty() {
        let scale = options.punch_in_scale.clamp(1.02, 1.5);
        let sw = (((w as f64 * scale).round() as u32) / 2 * 2).max(w + 2);
        let sh = (((h as f64 * scale).round() as u32) / 2 * 2).max(h + 2);
        let punch_expr = punch_intervals
            .iter()
            .map(|(s, e)| format!("between(t,{s:.3},{e:.3})"))
            .collect::<Vec<_>>()
            .join("+");
        lines.push(format!(
            "[0:v]fps={fps_str},format=yuv420p,split=2[v0_base][v0_zsrc]"
        ));
        lines.push(format!(
            "[v0_zsrc]scale={sw}:{sh},crop={w}:{h}:({sw}-{w})/2:({sh}-{h})/2,setsar=1[v0_zoom]"
        ));
        lines.push(format!(
            "[v0_base][v0_zoom]overlay=0:0:enable='{punch_expr}'[v0]"
        ));
    } else {
        lines.push(format!("[0:v]fps={fps_str},format=yuv420p[v0]"));
    }

    let mut current_label = "v0".to_string();
    let fps = video_info.fps.max(1.0);
    let tail_pad = ((1.0 / fps) * 4.0).max(0.15);

    for (run_idx, run) in group_contiguous_broll_runs(&video_brolls)
        .into_iter()
        .enumerate()
    {
        if run.len() == 1 {
            let idx = run[0];
            let item = video_brolls[idx];
            let input_idx = idx + 1;
            let cue = &item.cue;
            let dur = (cue.end - cue.start).max(0.1);
            let trim_dur = dur + tail_pad;
            let b_label = format!("b{idx}");
            let next_label = format!("vrun{run_idx}");

            lines.push(format!(
                "[{input_idx}:v]fps={fps_str},scale={w}:{h}:force_original_aspect_ratio=increase,\
                 crop={w}:{h},setsar=1,format=yuv420p,trim=start={:.3}:duration={trim_dur:.3},\
                 setpts=PTS-STARTPTS+{:.3}/TB[{b_label}]",
                item.clip_start, cue.start
            ));
            lines.push(format!(
                "[{current_label}][{b_label}]overlay=0:0:\
                 enable='between(t,{:.3},{:.3})':eof_action=repeat[{next_label}]",
                cue.start, cue.end
            ));
            current_label = next_label;
        } else {
            let run_start = video_brolls[run[0]].cue.start;
            let run_end = video_brolls[*run.last().expect("non-empty run")].cue.end;
            let mut concat_inputs = String::new();

            for (pos, &idx) in run.iter().enumerate() {
                let item = video_brolls[idx];
                let input_idx = idx + 1;
                let cue = &item.cue;
                let dur = (cue.end - cue.start).max(0.1);
                let trim_dur = if pos + 1 == run.len() {
                    dur + tail_pad
                } else {
                    dur
                };
                let b_label = format!("b{idx}");
                lines.push(format!(
                    "[{input_idx}:v]fps={fps_str},scale={w}:{h}:force_original_aspect_ratio=increase,\
                     crop={w}:{h},setsar=1,format=yuv420p,trim=start={:.3}:duration={trim_dur:.3},\
                     setpts=PTS-STARTPTS[{b_label}]",
                    item.clip_start
                ));
                concat_inputs.push_str(&format!("[{b_label}]"));
            }

            let seq_label = format!("seq{run_idx}");
            let next_label = format!("vrun{run_idx}");
            let k = run.len();
            lines.push(format!(
                "{concat_inputs}concat=n={k}:v=1:a=0,setpts=PTS-STARTPTS+{run_start:.3}/TB[{seq_label}]"
            ));
            lines.push(format!(
                "[{current_label}][{seq_label}]overlay=0:0:\
                 enable='between(t,{run_start:.3},{run_end:.3})':eof_action=repeat[{next_label}]"
            ));
            current_label = next_label;
        }
    }

    match options.slide_style {
        SlideStyle::Rsvp => {
            if let Some(ass_path) = options.ass_subtitle_path {
                let escaped_ass = escape_ffmpeg_filter_path(ass_path)?;
                lines.push(format!("[{current_label}]ass='{escaped_ass}'[vsubs]"));
                current_label = "vsubs".to_string();
            }
            if !slide_brolls.is_empty() {
                let rsvp_white: Vec<&&ResolvedBroll> = slide_brolls
                    .iter()
                    .filter(|s| s.cue.role != EditorialRole::ImpactWord)
                    .collect();
                let impact_dark: Vec<&&ResolvedBroll> = slide_brolls
                    .iter()
                    .filter(|s| s.cue.role == EditorialRole::ImpactWord)
                    .collect();

                if !rsvp_white.is_empty() {
                    let enable_expr = rsvp_white
                        .iter()
                        .map(|s| format!("between(t,{:.3},{:.3})", s.cue.start, s.cue.end))
                        .collect::<Vec<_>>()
                        .join("+");
                    lines.push(format!(
                        "[{current_label}]drawbox=x=0:y=0:w=iw:h=ih:color=0xffffff@1.0:t=fill:enable='{enable_expr}'[vslidebgw]"
                    ));
                    current_label = "vslidebgw".to_string();
                }

                if !impact_dark.is_empty() {
                    let enable_expr = impact_dark
                        .iter()
                        .map(|s| format!("between(t,{:.3},{:.3})", s.cue.start, s.cue.end))
                        .collect::<Vec<_>>()
                        .join("+");
                    lines.push(format!(
                        "[{current_label}]drawbox=x=0:y=0:w=iw:h=ih:color=0x181a1f@1.0:t=fill:enable='{enable_expr}'[vslidebgd]"
                    ));
                    current_label = "vslidebgd".to_string();
                }

                if let Some(slides_path) = slides_ass_path {
                    let escaped_slides = escape_ffmpeg_filter_path(slides_path)?;
                    lines.push(format!("[{current_label}]ass='{escaped_slides}'[vslides]"));
                    current_label = "vslides".to_string();
                }
            }
        }
        SlideStyle::Quote => {
            if !slide_brolls.is_empty() {
                let enable_expr = slide_brolls
                    .iter()
                    .map(|s| format!("between(t,{:.3},{:.3})", s.cue.start, s.cue.end))
                    .collect::<Vec<_>>()
                    .join("+");
                lines.push(format!(
                    "[{current_label}]boxblur=lr=min(8\\,min(cw\\,ch)/2):lp=2:enable='{enable_expr}',\
                     drawbox=x=0:y=0:w=iw:h=ih:color=0x0b1220@0.72:t=fill:enable='{enable_expr}'[vslidebg]"
                ));
                current_label = "vslidebg".to_string();

                if let Some(slides_path) = slides_ass_path {
                    let escaped_slides = escape_ffmpeg_filter_path(slides_path)?;
                    lines.push(format!("[{current_label}]ass='{escaped_slides}'[vslides]"));
                    current_label = "vslides".to_string();
                }
            }
            if let Some(ass_path) = options.ass_subtitle_path {
                let escaped_ass = escape_ffmpeg_filter_path(ass_path)?;
                lines.push(format!("[{current_label}]ass='{escaped_ass}'[vout]"));
                current_label = "vout".to_string();
            }
        }
    }

    let mut audio_label = if options.bgm_path.is_some() {
        let bgm_idx = 1 + video_brolls.len();
        let dur = video_info.duration.max(0.1);
        let bgm_db = options.bgm_volume_db;
        if video_info.has_audio {
            lines.push("[0:a]aformat=sample_rates=48000:channel_layouts=stereo,asplit=2[voice_mix][voice_sc]".to_string());
            lines.push(format!(
                "[{bgm_idx}:a]aformat=sample_rates=48000:channel_layouts=stereo,atrim=0:{dur:.3},asetpts=PTS-STARTPTS,volume={bgm_db:.1}dB[bgm_raw]"
            ));
            lines.push(
                "[bgm_raw][voice_sc]sidechaincompress=threshold=0.03:ratio=5:attack=40:release=350[bgm_ducked]"
                    .to_string(),
            );
            let bgm_mix_label = if options.slide_style == SlideStyle::Rsvp && !slide_brolls.is_empty() {
                let breath_expr = slide_brolls
                    .iter()
                    .map(|s| {
                        let bs = (s.cue.start - 0.12).max(0.0);
                        let be = s.cue.end + 0.08;
                        format!("between(t,{bs:.3},{be:.3})")
                    })
                    .collect::<Vec<_>>()
                    .join("+");
                lines.push(format!(
                    "[bgm_ducked]volume=0.12:enable='{breath_expr}'[bgm_final]"
                ));
                "bgm_final"
            } else {
                "bgm_ducked"
            };
            lines.push(format!(
                "[voice_mix][{bgm_mix_label}]amix=inputs=2:duration=first:normalize=0[aout]"
            ));
        } else {
            lines.push(format!(
                "[{bgm_idx}:a]aformat=sample_rates=48000:channel_layouts=stereo,atrim=0:{dur:.3},asetpts=PTS-STARTPTS,volume={bgm_db:.1}dB[aout]"
            ));
        }
        Some("aout".to_string())
    } else {
        None
    };

    let has_packaging = options.hook.is_some() || intro_info.is_some() || outro_info.is_some();
    if has_packaging {
        let mut next_input_idx = 1 + video_brolls.len() + usize::from(options.bgm_path.is_some());
        let hook_idx = options.hook.map(|_| {
            let idx = next_input_idx;
            next_input_idx += 1;
            idx
        });
        let intro_idx = intro_info.map(|_| {
            let idx = next_input_idx;
            next_input_idx += 1;
            idx
        });
        let outro_idx = outro_info.map(|_| next_input_idx);

        let intro_has_audio = intro_info.map(|i| i.has_audio).unwrap_or(false);
        let outro_has_audio = outro_info.map(|i| i.has_audio).unwrap_or(false);
        let any_audio =
            video_info.has_audio || options.bgm_path.is_some() || intro_has_audio || outro_has_audio;

        let mut segs: Vec<(String, Option<String>)> = Vec::new();

        if let (Some(hook_clip), Some(h_idx)) = (options.hook, hook_idx) {
            let hook_dur = (hook_clip.end - hook_clip.start).max(0.1);
            lines.push(format!(
                "[{h_idx}:v]fps={fps_str},scale={w}:{h}:force_original_aspect_ratio=decrease:flags=lanczos,\
                 pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,format=yuv420p,\
                 trim=0:{hook_dur:.3},setpts=PTS-STARTPTS[pkg_v_hook]"
            ));
            let hook_a = if any_audio {
                if video_info.has_audio {
                    let fade_out = (hook_dur - 0.06).max(0.0);
                    let vol_prefix = gain_and_limiter_prefix(gains.main_gain_db);
                    lines.push(format!(
                        "[{h_idx}:a]{vol_prefix}aformat=sample_rates=48000:channel_layouts=stereo,\
                         atrim=0:{hook_dur:.3},asetpts=PTS-STARTPTS,\
                         afade=t=in:st=0:d=0.05,afade=t=out:st={fade_out:.3}:d=0.06[pkg_a_hook]"
                    ));
                } else {
                    lines.push(format!(
                        "anullsrc=channel_layout=stereo:sample_rate=48000,\
                         atrim=0:{hook_dur:.3},asetpts=PTS-STARTPTS[pkg_a_hook]"
                    ));
                }
                Some("pkg_a_hook".to_string())
            } else {
                None
            };
            segs.push(("pkg_v_hook".to_string(), hook_a));
        }

        if let (Some(i_info), Some(i_idx)) = (intro_info, intro_idx) {
            segs.push(push_normalized_packaging_clip(
                &mut lines,
                i_idx,
                i_info,
                w,
                h,
                &fps_str,
                any_audio,
                gains.intro_gain_db,
                "intro",
            ));
        }

        // Main assembled stream
        lines.push(format!(
            "[{current_label}]setsar=1,format=yuv420p,setpts=PTS-STARTPTS[pkg_v_main]"
        ));
        let main_a = if any_audio {
            let main_vol_prefix = if video_info.has_audio {
                gain_and_limiter_prefix(gains.main_gain_db)
            } else {
                String::new()
            };
            if let Some(ref existing_a) = audio_label {
                lines.push(format!(
                    "[{existing_a}]{main_vol_prefix}aformat=sample_rates=48000:channel_layouts=stereo,asetpts=PTS-STARTPTS[pkg_a_main]"
                ));
            } else if video_info.has_audio {
                let main_dur = video_info.duration.max(0.1);
                lines.push(format!(
                    "[0:a]{main_vol_prefix}aformat=sample_rates=48000:channel_layouts=stereo,atrim=0:{main_dur:.3},asetpts=PTS-STARTPTS[pkg_a_main]"
                ));
            } else {
                let main_dur = video_info.duration.max(0.1);
                lines.push(format!(
                    "anullsrc=channel_layout=stereo:sample_rate=48000,atrim=0:{main_dur:.3},asetpts=PTS-STARTPTS[pkg_a_main]"
                ));
            }
            Some("pkg_a_main".to_string())
        } else {
            None
        };
        segs.push(("pkg_v_main".to_string(), main_a));

        if let (Some(o_info), Some(o_idx)) = (outro_info, outro_idx) {
            segs.push(push_normalized_packaging_clip(
                &mut lines,
                o_idx,
                o_info,
                w,
                h,
                &fps_str,
                any_audio,
                gains.outro_gain_db,
                "outro",
            ));
        }

        let seg_count = segs.len();
        if any_audio {
            let inputs: String = segs
                .into_iter()
                .map(|(v, a)| format!("[{v}][{}]", a.expect("audio stream")))
                .collect();
            lines.push(format!(
                "{inputs}concat=n={seg_count}:v=1:a=1[vfinal][afinal]"
            ));
            current_label = "vfinal".to_string();
            audio_label = Some("afinal".to_string());
        } else {
            let inputs: String = segs.into_iter().map(|(v, _)| format!("[{v}]")).collect();
            lines.push(format!("{inputs}concat=n={seg_count}:v=1:a=0[vfinal]"));
            current_label = "vfinal".to_string();
            audio_label = None;
        }
    }

    Ok((lines.join(";\n"), current_label, audio_label))
}

pub fn build_compose_filtergraph(
    video_info: &VideoInfo,
    resolved_broll: &[ResolvedBroll],
    slides_ass_path: Option<&Path>,
    ass_subtitle_path: Option<&Path>,
) -> Result<(String, String)> {
    let opts = ComposeOptions {
        ass_subtitle_path,
        ..Default::default()
    };
    let (fg, vout, _) =
        build_compose_filtergraph_with_options(video_info, resolved_broll, slides_ass_path, &opts)?;
    Ok((fg, vout))
}

pub fn compose_video_with_options(
    base_video: &Path,
    video_info: &VideoInfo,
    resolved_broll: &[ResolvedBroll],
    output_path: &Path,
    options: &ComposeOptions<'_>,
) -> Result<PathBuf> {
    let (ffmpeg_bin, _) = ensure_ffmpeg()?;
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    if let Some(bgm) = options.bgm_path {
        if !bgm.exists() {
            bail!("File musica di sottofondo non trovato: {}", bgm.display());
        }
    }
    let intro_info = match options.intro_path {
        Some(p) => {
            if !p.exists() {
                bail!("File video intro non trovato: {}", p.display());
            }
            Some(probe_video(p)?)
        }
        None => None,
    };
    let outro_info = match options.outro_path {
        Some(p) => {
            if !p.exists() {
                bail!("File video outro non trovato: {}", p.display());
            }
            Some(probe_video(p)?)
        }
        None => None,
    };

    if resolved_broll.is_empty()
        && options.ass_subtitle_path.is_none()
        && !options.punch_in
        && options.bgm_path.is_none()
        && options.intro_path.is_none()
        && options.outro_path.is_none()
        && options.hook.is_none()
    {
        let same_path = match (fs::canonicalize(base_video), fs::canonicalize(output_path)) {
            (Ok(a), Ok(b)) => a == b,
            _ => base_video == output_path,
        };
        if !same_path {
            fs::copy(base_video, output_path)?;
        }
        return Ok(output_path.to_path_buf());
    }

    let video_brolls: Vec<&ResolvedBroll> = resolved_broll
        .iter()
        .filter(|item| item.source != BrollSource::Slide)
        .collect();
    let slide_brolls: Vec<&ResolvedBroll> = resolved_broll
        .iter()
        .filter(|item| item.source == BrollSource::Slide)
        .collect();

    let slides_ass_file = if !slide_brolls.is_empty() {
        let temp_ass = Builder::new().suffix(".ass").tempfile()?;
        match options.slide_style {
            SlideStyle::Rsvp => {
                generate_rsvp_slides_ass(&slide_brolls, options.transcript, video_info, temp_ass.path())?;
            }
            SlideStyle::Quote => {
                generate_slides_ass(&slide_brolls, video_info, temp_ass.path())?;
            }
        }
        Some(temp_ass)
    } else {
        None
    };

    let has_packaging = options.hook.is_some() || intro_info.is_some() || outro_info.is_some();
    let packaging_has_external_audio = intro_info.as_ref().map(|i| i.has_audio).unwrap_or(false)
        || outro_info.as_ref().map(|o| o.has_audio).unwrap_or(false);
    let gains = if has_packaging && video_info.has_audio && packaging_has_external_audio {
        let target_mean_db = -19.0;
        let main_gain_db = probe_audio_volume(base_video)
            .ok()
            .flatten()
            .map(|s| compute_packaging_gain_db(s, target_mean_db));
        let intro_gain_db = match (options.intro_path, intro_info.as_ref()) {
            (Some(p), Some(i)) if i.has_audio => probe_audio_volume(p)
                .ok()
                .flatten()
                .map(|s| compute_packaging_gain_db(s, target_mean_db)),
            _ => None,
        };
        let outro_gain_db = match (options.outro_path, outro_info.as_ref()) {
            (Some(p), Some(o)) if o.has_audio => probe_audio_volume(p)
                .ok()
                .flatten()
                .map(|s| compute_packaging_gain_db(s, target_mean_db)),
            _ => None,
        };
        PackagingAudioGains {
            main_gain_db,
            intro_gain_db,
            outro_gain_db,
        }
    } else {
        PackagingAudioGains::default()
    };

    let (filtergraph, out_label, audio_label) = build_compose_filtergraph_with_packaging_and_gains(
        video_info,
        resolved_broll,
        slides_ass_file.as_ref().map(|f| f.path()),
        options,
        intro_info.as_ref(),
        outro_info.as_ref(),
        &gains,
    )?;

    let mut script_file = NamedTempFile::new()?;
    script_file.write_all(filtergraph.as_bytes())?;
    script_file.flush()?;

    let mut cmd = Command::new(&ffmpeg_bin);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(base_video);

    for item in video_brolls {
        cmd.args(["-stream_loop", "-1", "-i"]).arg(&item.file_path);
    }

    if let Some(bgm) = options.bgm_path {
        cmd.args(["-stream_loop", "-1", "-i"]).arg(bgm);
    }

    if let Some(hook) = options.hook {
        let hook_dur = (hook.end - hook.start).max(0.1);
        cmd.args([
            "-ss",
            &format!("{:.3}", hook.start),
            "-t",
            &format!("{hook_dur:.3}"),
            "-i",
        ])
        .arg(base_video);
    }

    if let Some(intro) = options.intro_path {
        cmd.arg("-i").arg(intro);
    }

    if let Some(outro) = options.outro_path {
        cmd.arg("-i").arg(outro);
    }

    cmd.arg("-/filter_complex")
        .arg(script_file.path())
        .args(["-map", &format!("[{out_label}]")]);

    let encode_audio = audio_label.is_some() || video_info.has_audio;
    if let Some(aout) = audio_label.as_deref() {
        cmd.args(["-map", &format!("[{aout}]")]);
    } else if video_info.has_audio {
        cmd.args(["-map", "0:a:0?"]);
    }

    let crf_str = options.crf.to_string();
    cmd.args([
        "-c:v",
        "libx264",
        "-preset",
        options.preset,
        "-crf",
        &crf_str,
        "-pix_fmt",
        "yuv420p",
    ]);

    if encode_audio {
        cmd.args(["-c:a", "aac", "-b:a", "192k"]);
    }

    cmd.args(["-movflags", "+faststart"]).arg(output_path);

    let output = cmd
        .output()
        .context("Errore avvio ffmpeg per composizione video")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("Composizione video FFmpeg fallita: {}", stderr.trim());
    }

    Ok(output_path.to_path_buf())
}

pub fn compose_video(
    base_video: &Path,
    video_info: &VideoInfo,
    resolved_broll: &[ResolvedBroll],
    output_path: &Path,
    ass_subtitle_path: Option<&Path>,
    crf: u8,
    preset: &str,
) -> Result<PathBuf> {
    let opts = ComposeOptions {
        ass_subtitle_path,
        crf,
        preset,
        ..Default::default()
    };
    compose_video_with_options(base_video, video_info, resolved_broll, output_path, &opts)
}
