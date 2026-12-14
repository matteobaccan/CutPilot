// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use colored::Colorize;
use comfy_table::{presets::UTF8_FULL, Table};
use tempfile::TempDir;

use crate::broll::{BrollResolver, ClipPacing, LocalBrollProvider};
use crate::composer::{compose_video_with_options, ComposeOptions};
use crate::config::Settings;
use crate::director::{
    direct_edit_plan, parse_hook_range, select_best_hook_clip, DirectorDensity, DirectorOptions,
};
use crate::media::{ensure_ffmpeg, extract_audio_wav, probe_video, resolve_inga_bin};
use crate::models::{
    BrollCue, EditPlan, HookClip, KeepInterval, ResolvedBroll, SlideStyle, Transcript,
};
use crate::planner::check_llm_status;
use crate::silence::{compute_keep_intervals, cut_video_to_intervals, detect_silences};
use crate::subtitles::{
    generate_ass_subtitles, generate_srt_subtitles_with_offset, load_srt_transcript,
};
use crate::transcribe::{check_stt_status, transcribe_audio};
use crate::vision::VisionConfig;

#[derive(Parser, Debug)]
#[command(
    name = "cutpilot",
    version,
    about = "Local AI video editor for talking-head videos: silence cuts, hybrid B-roll, dual slides, and subtitles.",
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Process a talking-head video: optional silence cutting, hybrid B-roll, and optional subtitles.
    Run(RunArgs),
    /// Resolve and download B-roll clips (local / Pexels / Pixabay) for an existing EditPlan JSON.
    Resolve(ResolveArgs),
    /// Render a final video from a saved (optionally edited) EditPlan JSON.
    Render(RenderArgs),
    /// Check local dependencies (FFmpeg, Inga, local B-roll directory, and API keys).
    Check,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StylePreset {
    Standard,
    YoutubePunchy,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliSlideStyle {
    Quote,
    Rsvp,
}

impl From<CliSlideStyle> for SlideStyle {
    fn from(value: CliSlideStyle) -> Self {
        match value {
            CliSlideStyle::Quote => SlideStyle::Quote,
            CliSlideStyle::Rsvp => SlideStyle::Rsvp,
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliDensity {
    Balanced,
    Rich,
}

impl From<CliDensity> for DirectorDensity {
    fn from(value: CliDensity) -> Self {
        match value {
            CliDensity::Balanced => DirectorDensity::Balanced,
            CliDensity::Rich => DirectorDensity::Rich,
        }
    }
}

#[derive(Args, Debug)]
pub struct RunArgs {
    /// Path to the input talking-head video (omit when using --from-plan).
    pub input_video: Option<PathBuf>,

    /// Path to the final edited video (default: <name>_edited.mp4).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Automatically cut dead silences and pauses.
    #[arg(long, conflicts_with = "no_cut_silences")]
    pub cut_silences: bool,

    /// Disable silence cutting (default).
    #[arg(long)]
    pub no_cut_silences: bool,

    /// Automatically insert B-roll clips while keeping original audio (default: enabled).
    #[arg(long, conflicts_with = "no_broll")]
    pub broll: bool,

    /// Disable B-roll insertion.
    #[arg(long)]
    pub no_broll: bool,

    /// Burn synchronized subtitles into the video.
    #[arg(long, conflicts_with = "no_subtitles")]
    pub subtitles: bool,

    /// Disable burned-in subtitles.
    #[arg(long)]
    pub no_subtitles: bool,

    /// Also export an .srt subtitle file next to the output video.
    #[arg(long)]
    pub export_srt: bool,

    /// dB threshold for silence detection.
    #[arg(long, default_value_t = -35.0, allow_negative_numbers = true)]
    pub silence_db: f64,

    /// Minimum silence duration (seconds).
    #[arg(long, default_value_t = 0.5)]
    pub min_silence: f64,

    /// Padding preserved around speech segments (seconds).
    #[arg(long, default_value_t = 0.12)]
    pub silence_pad: f64,

    /// Local directory for personal B-roll clips.
    #[arg(long)]
    pub broll_dir: Option<PathBuf>,

    /// Use only clips from the local B-roll directory (skip Pexels/Pixabay).
    #[arg(long)]
    pub local_only: bool,

    /// Whisper language code (e.g. 'en', 'it').
    #[arg(long)]
    pub language: Option<String>,

    /// Inga STT model (e.g. 'hf://openai/whisper-large-v3-turbo' or local path).
    #[arg(long, alias = "whisper-model")]
    pub stt_model: Option<String>,

    /// Inga executable path (default: tool/inga.exe or 'inga' in PATH).
    #[arg(long, alias = "whisper-bin")]
    pub inga_bin: Option<String>,

    /// Optional Silero VAD model to transcribe speech-only regions.
    #[arg(long)]
    pub vad_model: Option<String>,

    /// URL of a local OpenAI-compatible Whisper/Inga HTTP server.
    #[arg(long)]
    pub whisper_url: Option<String>,

    /// Local LLM model for Inga (e.g. 'hf://Qwen/Qwen3-4B-GGUF' or .gguf path).
    #[arg(long, alias = "ollama-model")]
    pub llm_model: Option<String>,

    /// Optional base URL of `inga serve` (uses direct CLI if omitted).
    #[arg(long, alias = "ollama-url")]
    pub inga_url: Option<String>,

    /// Load an existing .srt transcript and skip STT.
    #[arg(long, conflicts_with = "from_transcript")]
    pub from_srt: Option<PathBuf>,

    /// Load a previously saved full JSON transcript (including WordTimestamp).
    #[arg(long)]
    pub from_transcript: Option<PathBuf>,

    /// Save the full JSON transcript (including WordTimestamp) for reuse.
    #[arg(long)]
    pub save_transcript: Option<PathBuf>,

    /// Local Vision model to score candidate B-roll clips (default: settings.inga_vision_model).
    #[arg(long)]
    pub vision_model: Option<String>,

    /// Disable local Vision verification of B-roll clips.
    #[arg(long)]
    pub no_vision: bool,

    /// Reasoning token budget for Director Pass 1 (0 disables --think on).
    #[arg(long)]
    pub think_budget: Option<usize>,

    /// Editing preset ('standard' or 'youtube-punchy').
    #[arg(long, value_enum, default_value_t = StylePreset::Standard)]
    pub preset: StylePreset,

    /// Enrichment beat density ('balanced' or 'rich' ~2x).
    #[arg(long, value_enum)]
    pub density: Option<CliDensity>,

    /// Text slide style ('quote' post-speech or 'rsvp' word-by-word).
    #[arg(long, value_enum)]
    pub slide_style: Option<CliSlideStyle>,

    /// Enable alternating punch-in zoom on the speaker.
    #[arg(long, conflicts_with = "no_punch_in")]
    pub punch_in: bool,

    /// Disable speaker punch-in zoom.
    #[arg(long)]
    pub no_punch_in: bool,

    /// Background music audio file (with automatic voice ducking).
    #[arg(long)]
    pub bgm: Option<PathBuf>,

    /// Base volume for background music in dB (default: -22.0).
    #[arg(long, default_value_t = -22.0, allow_negative_numbers = true)]
    pub bgm_volume: f64,

    /// Intro video clip (inserted after optional hook and before main video).
    #[arg(long, conflicts_with = "no_intro")]
    pub intro: Option<PathBuf>,

    /// Disable intro clip (even if configured in .env or edit plan).
    #[arg(long)]
    pub no_intro: bool,

    /// Outro video clip (appended after the main video).
    #[arg(long, conflicts_with = "no_outro")]
    pub outro: Option<PathBuf>,

    /// Disable outro clip (even if configured in .env or edit plan).
    #[arg(long)]
    pub no_outro: bool,

    /// Automatically extract an impactful 2-4.5s Cold Open clip before the intro.
    #[arg(long, conflicts_with = "no_hook")]
    pub hook: bool,

    /// Disable the Cold Open hook (even if present in the plan).
    #[arg(long)]
    pub no_hook: bool,

    /// Manual time range for the Cold Open hook (e.g. '71.8-75.3' or '1:11.8-1:15.3').
    #[arg(long, conflicts_with = "no_hook")]
    pub hook_range: Option<String>,

    /// Minimum B-roll duration (seconds; default: 2.0 standard, 2.0 youtube-punchy).
    #[arg(long)]
    pub min_broll: Option<f64>,

    /// Maximum B-roll duration (seconds; default: 3.2 standard, 3.5 youtube-punchy).
    #[arg(long)]
    pub max_broll: Option<f64>,

    /// Minimum gap between two B-roll cues (seconds; default: 2.0 standard, 1.2 youtube-punchy).
    #[arg(long)]
    pub min_gap: Option<f64>,

    /// Fixed number of clips per video cue (omit for adaptive 1-2 clips by role).
    #[arg(long)]
    pub broll_clips: Option<usize>,

    /// Save the edit plan as JSON and exit without rendering.
    #[arg(long)]
    pub plan_only: Option<PathBuf>,

    /// Render directly from a saved JSON edit plan.
    #[arg(long)]
    pub from_plan: Option<PathBuf>,

    /// Keep the temporary working directory for inspection.
    #[arg(long)]
    pub keep_temp: bool,
}

#[derive(Args, Debug)]
pub struct RenderArgs {
    /// Path to the JSON edit plan generated with --plan-only.
    pub plan_json: PathBuf,

    /// Path to the final video (default: <input_stem>_edited.mp4).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Force-enable burned-in subtitles.
    #[arg(long, conflicts_with = "no_subtitles")]
    pub subtitles: bool,

    /// Force-disable burned-in subtitles.
    #[arg(long)]
    pub no_subtitles: bool,

    /// Also export an .srt file next to the final video.
    #[arg(long)]
    pub export_srt: bool,

    /// Exclude B-roll cues from the plan during rendering.
    #[arg(long)]
    pub no_broll: bool,

    /// Cap maximum duration of each B-roll/slide during rendering (seconds).
    #[arg(long)]
    pub max_broll: Option<f64>,

    /// Override style preset ('standard' or 'youtube-punchy').
    #[arg(long, value_enum)]
    pub preset: Option<StylePreset>,

    /// Override slide style ('quote' or 'rsvp').
    #[arg(long, value_enum)]
    pub slide_style: Option<CliSlideStyle>,

    /// Force-enable alternating speaker punch-in zoom.
    #[arg(long, conflicts_with = "no_punch_in")]
    pub punch_in: bool,

    /// Disable speaker punch-in zoom.
    #[arg(long)]
    pub no_punch_in: bool,

    /// Background music audio file (with automatic voice ducking).
    #[arg(long)]
    pub bgm: Option<PathBuf>,

    /// Base volume for background music in dB.
    #[arg(long, allow_negative_numbers = true)]
    pub bgm_volume: Option<f64>,

    /// Intro video clip (inserted after optional hook and before main video).
    #[arg(long, conflicts_with = "no_intro")]
    pub intro: Option<PathBuf>,

    /// Disable intro clip from the plan.
    #[arg(long)]
    pub no_intro: bool,

    /// Outro video clip (appended after the main video).
    #[arg(long, conflicts_with = "no_outro")]
    pub outro: Option<PathBuf>,

    /// Disable outro clip from the plan.
    #[arg(long)]
    pub no_outro: bool,

    /// Automatically extract an impactful 2-4.5s Cold Open clip before the intro.
    #[arg(long, conflicts_with = "no_hook")]
    pub hook: bool,

    /// Disable the Cold Open hook from the plan.
    #[arg(long)]
    pub no_hook: bool,

    /// Manual time range for the Cold Open hook (e.g. '71.8-75.3' or '1:11.8-1:15.3').
    #[arg(long, conflicts_with = "no_hook")]
    pub hook_range: Option<String>,
}

#[derive(Args, Debug)]
pub struct ResolveArgs {
    /// Path to the JSON edit plan generated with --plan-only.
    pub plan_json: PathBuf,

    /// Path to write the updated JSON plan (default: overwrites plan_json).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Local directory for personal B-roll clips.
    #[arg(long)]
    pub broll_dir: Option<PathBuf>,

    /// Use only clips from the local directory (skip Pexels/Pixabay).
    #[arg(long)]
    pub local_only: bool,

    /// Style preset for the maximum clip cap in adaptive pacing.
    #[arg(long, value_enum, default_value_t = StylePreset::Standard)]
    pub preset: StylePreset,

    /// Fixed number of clips per video cue (omit for adaptive 1-2 clips by role).
    #[arg(long)]
    pub broll_clips: Option<usize>,

    /// Local Vision model to score candidate clips.
    #[arg(long)]
    pub vision_model: Option<String>,

    /// Disable local Vision verification of B-roll clips.
    #[arg(long)]
    pub no_vision: bool,

    /// Inga executable path for the Vision judge (default: tool/inga.exe or 'inga' in PATH).
    #[arg(long)]
    pub inga_bin: Option<String>,
}

fn default_output_path(input_video: &Path) -> PathBuf {
    let stem = input_video
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let filename = format!("{stem}_edited.mp4");
    match input_video.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(filename),
        _ => PathBuf::from(filename),
    }
}

fn default_persisted_working_path(plan_path: &Path) -> PathBuf {
    let stem = plan_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plan");
    let filename = format!("{stem}_working.mp4");
    match plan_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(filename),
        _ => PathBuf::from(filename),
    }
}

fn resolve_bool_override(enable: bool, disable: bool) -> Option<bool> {
    if enable {
        Some(true)
    } else if disable {
        Some(false)
    } else {
        None
    }
}

fn discover_sibling_packaging_video(input_video: &Path, filename: &str) -> Option<PathBuf> {
    let parent = input_video.parent()?;
    let candidate = if parent.as_os_str().is_empty() {
        PathBuf::from(filename)
    } else {
        parent.join(filename)
    };
    if !candidate.is_file() {
        return None;
    }
    let same = match (fs::canonicalize(input_video), fs::canonicalize(&candidate)) {
        (Ok(a), Ok(b)) => a == b,
        _ => input_video == candidate,
    };
    if same { None } else { Some(candidate) }
}

struct EffectiveRenderStyle {
    subtitles: bool,
    slide_style: SlideStyle,
    punch_in: bool,
    bgm_path: Option<PathBuf>,
    bgm_volume_db: f64,
    intro_path: Option<PathBuf>,
    outro_path: Option<PathBuf>,
    hook: Option<HookClip>,
}

#[allow(clippy::too_many_arguments)]
fn resolve_render_style(
    plan: &EditPlan,
    preset_override: Option<StylePreset>,
    slide_style_override: Option<CliSlideStyle>,
    subtitles: bool,
    no_subtitles: bool,
    punch_in: bool,
    no_punch_in: bool,
    bgm_override: Option<&PathBuf>,
    bgm_volume_override: Option<f64>,
    intro_override: Option<&PathBuf>,
    no_intro: bool,
    outro_override: Option<&PathBuf>,
    no_outro: bool,
    hook_flag: bool,
    no_hook: bool,
    hook_range: Option<&str>,
) -> Result<EffectiveRenderStyle> {
    let mut effective_subs = plan.subtitles_enabled;
    let mut effective_slide = plan.slide_style;
    let mut effective_punch = plan.punch_in;

    if let Some(preset) = preset_override {
        match preset {
            StylePreset::YoutubePunchy => {
                effective_subs = false;
                effective_slide = SlideStyle::Rsvp;
                effective_punch = true;
            }
            StylePreset::Standard => {
                effective_slide = SlideStyle::Quote;
                effective_punch = false;
            }
        }
    }

    if let Some(sub_ov) = resolve_bool_override(subtitles, no_subtitles) {
        effective_subs = sub_ov;
    }
    if let Some(style_ov) = slide_style_override {
        effective_slide = style_ov.into();
    }
    if let Some(punch_ov) = resolve_bool_override(punch_in, no_punch_in) {
        effective_punch = punch_ov;
    }

    let intro_path = if no_intro {
        None
    } else {
        intro_override.cloned().or_else(|| plan.intro_path.clone())
    };
    let outro_path = if no_outro {
        None
    } else {
        outro_override.cloned().or_else(|| plan.outro_path.clone())
    };
    let hook = if no_hook {
        None
    } else if let Some(range) = hook_range {
        Some(parse_hook_range(
            range,
            plan.video_info.duration,
            Some(&plan.transcript),
        )?)
    } else if hook_flag {
        plan.hook.clone().or_else(|| {
            select_best_hook_clip(
                &plan.transcript,
                &plan.broll_cues,
                plan.video_info.duration,
                2.0,
                4.5,
            )
        })
    } else {
        plan.hook.clone()
    };

    Ok(EffectiveRenderStyle {
        subtitles: effective_subs,
        slide_style: effective_slide,
        punch_in: effective_punch,
        bgm_path: bgm_override.cloned().or_else(|| plan.bgm_path.clone()),
        bgm_volume_db: bgm_volume_override
            .or(plan.bgm_volume_db)
            .unwrap_or(-22.0),
        intro_path,
        outro_path,
        hook,
    })
}

fn print_broll_table(resolved: &[ResolvedBroll], missed: &[BrollCue]) {
    if !resolved.is_empty() {
        let mut table = Table::new();
        table.load_style(UTF8_FULL);
        table.set_header(vec!["Intervallo", "Concetto", "Sorgente", "File / Credit"]);
        for item in resolved {
            let interval_str = format!("{:.2}s - {:.2}s", item.cue.start, item.cue.end);
            let base_detail = item.credit.clone().unwrap_or_else(|| {
                item.file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("clip")
                    .to_string()
            });
            let detail = match item.visual_note.as_deref() {
                Some(note) if !note.is_empty() => format!("{base_detail} | {note}"),
                _ => base_detail,
            };
            table.add_row(vec![
                interval_str,
                item.cue.concept.clone(),
                item.source.to_string(),
                detail,
            ]);
        }
        println!("{}", "B-roll selezionati:".bold());
        println!("{table}");
    }

    if !missed.is_empty() {
        println!(
            "{} {} cue B-roll saltate perché nessuna clip corrispondente è stata trovata.",
            "Avviso:".yellow().bold(),
            missed.len()
        );
    }
}

fn render_from_plan(
    plan: &EditPlan,
    output_path: &Path,
    style: &EffectiveRenderStyle,
    export_srt: bool,
    use_broll: bool,
    work_dir: &Path,
) -> Result<PathBuf> {
    ensure_ffmpeg()?;

    let mut ass_path: Option<PathBuf> = None;
    if style.subtitles {
        let stem = output_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("subs");
        let ass_file = work_dir.join(format!("{stem}.ass"));
        generate_ass_subtitles(&plan.transcript, &plan.video_info, &ass_file, 5)?;
        ass_path = Some(ass_file);

        if export_srt {
            let srt_path = output_path.with_extension("srt");
            let hook_dur = style
                .hook
                .as_ref()
                .map(|h| (h.end - h.start).max(0.0))
                .unwrap_or(0.0);
            let intro_dur = match style.intro_path.as_deref() {
                Some(p) if p.exists() => probe_video(p)?.duration.max(0.0),
                _ => 0.0,
            };
            generate_srt_subtitles_with_offset(
                &plan.transcript,
                &srt_path,
                5,
                hook_dur + intro_dur,
            )?;
            println!(
                "{} {}",
                "Sottotitoli SRT salvati:".green(),
                srt_path.display()
            );
        }
    }

    let active_broll: &[ResolvedBroll] = if use_broll {
        &plan.resolved_broll
    } else {
        &[]
    };

    if let Some(h) = style.hook.as_ref() {
        println!(
            "  {} {:.2}s-{:.2}s (\"{}\")",
            "Cold Open (Hook):".cyan(),
            h.start,
            h.end,
            h.text
        );
    }
    if let Some(intro) = style.intro_path.as_deref() {
        println!("  {} {}", "Intro:".cyan(), intro.display());
    }
    if let Some(outro) = style.outro_path.as_deref() {
        println!("  {} {}", "Outro:".cyan(), outro.display());
    }

    let options = ComposeOptions {
        ass_subtitle_path: ass_path.as_deref(),
        transcript: Some(&plan.transcript),
        slide_style: style.slide_style,
        punch_in: style.punch_in,
        punch_in_scale: 1.10,
        bgm_path: style.bgm_path.as_deref(),
        bgm_volume_db: style.bgm_volume_db,
        intro_path: style.intro_path.as_deref(),
        outro_path: style.outro_path.as_deref(),
        hook: style.hook.as_ref(),
        crf: 20,
        preset: "medium",
    };

    println!("{}", "Rendering video finale con FFmpeg...".cyan().bold());
    compose_video_with_options(
        &plan.working_video,
        &plan.video_info,
        active_broll,
        output_path,
        &options,
    )
}

fn handle_run(args: RunArgs, settings: &Settings) -> Result<()> {
    let use_broll = !args.no_broll;

    if let Some(plan_path) = args.from_plan.as_ref() {
        if !plan_path.exists() {
            bail!("File piano non trovato: {}", plan_path.display());
        }
        let plan = EditPlan::load(plan_path)?;
        let final_output = args
            .output
            .unwrap_or_else(|| default_output_path(&plan.input_video));
        let preset_ov = if args.preset != StylePreset::Standard {
            Some(args.preset)
        } else {
            None
        };
        let bgm_vol_ov = if (args.bgm_volume - (-22.0)).abs() > 1e-6 {
            Some(args.bgm_volume)
        } else {
            None
        };
        let style = resolve_render_style(
            &plan,
            preset_ov,
            args.slide_style,
            args.subtitles,
            args.no_subtitles,
            args.punch_in,
            args.no_punch_in,
            args.bgm.as_ref(),
            bgm_vol_ov,
            args.intro.as_ref(),
            args.no_intro,
            args.outro.as_ref(),
            args.no_outro,
            args.hook,
            args.no_hook,
            args.hook_range.as_deref(),
        )?;
        let temp_dir = TempDir::new()?;

        let rendered = render_from_plan(
            &plan,
            &final_output,
            &style,
            args.export_srt,
            use_broll,
            temp_dir.path(),
        )?;
        let shown = if use_broll {
            plan.resolved_broll.as_slice()
        } else {
            &[]
        };
        print_broll_table(shown, &[]);
        println!(
            "{} {}",
            "Video esportato:".green().bold(),
            rendered.display()
        );
        if args.keep_temp {
            let kept = temp_dir.keep();
            println!("Cartella temporanea mantenuta: {}", kept.display());
        }
        return Ok(());
    }

    let Some(input_video) = args.input_video else {
        bail!("Specifica un file video in ingresso oppure usa --from-plan.");
    };
    if !input_video.exists() {
        bail!("Video non trovato: {}", input_video.display());
    }

    let (
        default_slide,
        default_clips,
        default_min_broll,
        default_max_broll,
        default_min_gap,
        default_max_ratio,
        default_density,
        default_punch_in,
    ) = match args.preset {
        StylePreset::YoutubePunchy => (
            SlideStyle::Rsvp,
            2usize,
            2.0f64,
            3.5f64,
            1.2f64,
            0.65f64,
            DirectorDensity::Rich,
            true,
        ),
        StylePreset::Standard => (
            SlideStyle::Quote,
            2usize,
            2.0f64,
            3.2f64,
            2.0f64,
            0.60f64,
            DirectorDensity::Balanced,
            false,
        ),
    };

    let active_slide_style: SlideStyle = args
        .slide_style
        .map(Into::into)
        .unwrap_or(default_slide);
    let active_density: DirectorDensity = args
        .density
        .map(Into::into)
        .unwrap_or(default_density);
    let active_pacing = match args.broll_clips {
        Some(n) => ClipPacing::Fixed(n),
        None => ClipPacing::Adaptive {
            max_clips: default_clips,
        },
    };
    let active_min_broll = args.min_broll.unwrap_or(default_min_broll);
    let active_max_broll = args.max_broll.unwrap_or(default_max_broll);
    let active_min_gap = args.min_gap.unwrap_or(default_min_gap);
    let active_punch_in =
        resolve_bool_override(args.punch_in, args.no_punch_in).unwrap_or(default_punch_in);

    let cut_silences = args.cut_silences && !args.no_cut_silences;
    let enable_subs = resolve_bool_override(args.subtitles, args.no_subtitles).unwrap_or(false);
    let final_output = args
        .output
        .unwrap_or_else(|| default_output_path(&input_video));
    let active_broll_dir = args
        .broll_dir
        .unwrap_or_else(|| settings.broll_local_dir.clone());
    let active_llm_model = args
        .llm_model
        .clone()
        .unwrap_or_else(|| settings.inga_llm_model.clone());
    let active_inga_url = args
        .inga_url
        .clone()
        .or_else(|| settings.inga_url.clone());

    let temp_dir = TempDir::new()?;

    ensure_ffmpeg()?;
    println!(
        "{} {}",
        "1/5 Analisi video:".cyan().bold(),
        input_video.display()
    );
    let orig_info = probe_video(&input_video)?;

    let mut working_video = input_video.clone();
    let mut working_info = orig_info.clone();
    let mut keep_intervals = vec![KeepInterval {
        start: 0.0,
        end: orig_info.duration,
    }];

    if cut_silences {
        println!("{}", "2/5 Rilevamento e taglio silenzi...".cyan().bold());
        let silences = detect_silences(
            &input_video,
            orig_info.duration,
            args.silence_db,
            args.min_silence,
        )?;
        keep_intervals = compute_keep_intervals(
            orig_info.duration,
            &silences,
            args.silence_pad,
            0.25,
        );
        let stem = input_video
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("video");
        let cut_path = temp_dir.path().join(format!("{stem}_jumpcut.mp4"));
        working_video = cut_video_to_intervals(
            &input_video,
            &keep_intervals,
            &cut_path,
            orig_info.has_audio,
            Some(orig_info.duration),
        )?;
        working_info = probe_video(&working_video)?;
        let saved = (orig_info.duration - working_info.duration).max(0.0);
        println!(
            "  Durata: {:.2}s -> {:.2}s (rimossi {:.2}s su {} pause)",
            orig_info.duration,
            working_info.duration,
            saved,
            silences.len()
        );
    } else {
        println!(
            "{}",
            "2/5 Taglio silenzi disattivato (--no-cut-silences).".dimmed()
        );
    }

    let mut transcript = Transcript {
        language: args.language.clone().unwrap_or_else(|| "unknown".to_string()),
        segments: Vec::new(),
    };
    if let Some(tr_path) = args.from_transcript.as_ref() {
        println!(
            "{} {}",
            "3/5 Caricamento trascrizione JSON:".cyan().bold(),
            tr_path.display()
        );
        transcript = Transcript::load(tr_path)?;
        let word_count: usize = transcript.segments.iter().map(|s| s.words.len()).sum();
        println!(
            "  Lingua: {}, segmenti: {}, parole timestampate: {}",
            transcript.language.bold(),
            transcript.segments.len(),
            word_count
        );
    } else if let Some(srt_path) = args.from_srt.as_ref() {
        println!(
            "{} {}",
            "3/5 Caricamento trascrizione da SRT:".cyan().bold(),
            srt_path.display()
        );
        transcript = load_srt_transcript(srt_path, args.language.as_deref())?;
        println!(
            "  Lingua: {}, segmenti caricati: {}",
            transcript.language.bold(),
            transcript.segments.len()
        );
    } else if use_broll || enable_subs || args.export_srt || args.save_transcript.is_some() {
        if !working_info.has_audio {
            bail!("Il video non contiene una traccia audio da trascrivere.");
        }
        let model_label = args
            .stt_model
            .as_deref()
            .unwrap_or(&settings.inga_stt_model);
        println!(
            "{}",
            format!("3/5 Trascrizione locale (Inga '{model_label}')...")
                .cyan()
                .bold()
        );
        let wav_path = extract_audio_wav(&working_video, &temp_dir.path().join("audio.wav"))?;
        transcript = transcribe_audio(
            &wav_path,
            settings,
            args.stt_model.as_deref(),
            args.inga_bin.as_deref(),
            args.whisper_url.as_deref(),
            args.vad_model.as_deref(),
            args.language.as_deref(),
        )?;
        let word_count: usize = transcript.segments.iter().map(|s| s.words.len()).sum();
        println!(
            "  Lingua rilevata: {}, segmenti: {}, parole timestampate: {}",
            transcript.language.bold(),
            transcript.segments.len(),
            word_count
        );
        if let Some(save_tr_path) = args.save_transcript.as_ref() {
            transcript.save(save_tr_path)?;
            println!(
                "  {} {}",
                "Trascrizione JSON salvata:".green(),
                save_tr_path.display()
            );
        }
    } else {
        println!(
            "{}",
            "3/5 Trascrizione saltata (B-roll e sottotitoli disattivati).".dimmed()
        );
    }

    let active_think_budget = args.think_budget.unwrap_or(settings.director_think_budget);
    let active_vision_model = args
        .vision_model
        .clone()
        .unwrap_or_else(|| settings.inga_vision_model.clone());

    let mut cues: Vec<BrollCue> = Vec::new();
    let mut resolved: Vec<ResolvedBroll> = Vec::new();
    let mut topic_tags: Vec<String> = Vec::new();
    if use_broll {
        println!(
            "{}",
            format!("4/5 Regia AI locale 2-pass con Inga ({active_llm_model}, think={active_think_budget})...")
                .cyan()
                .bold()
        );
        let director_opts = DirectorOptions {
            inga_url: active_inga_url.as_deref(),
            inga_bin: args.inga_bin.as_deref().or(settings.inga_bin.as_deref()),
            llm_model: &active_llm_model,
            think_budget: active_think_budget,
            min_duration: active_min_broll,
            max_duration: active_max_broll,
            min_gap: active_min_gap,
            max_broll_ratio: default_max_ratio,
            slide_style: active_slide_style,
            density: active_density,
        };
        let plan_res = direct_edit_plan(&transcript, working_info.duration, &director_opts)?;
        cues = plan_res.cues;
        topic_tags = plan_res.topic_tags;
        let vision_label = if args.no_vision {
            "Vision disattivata (--no-vision)".to_string()
        } else {
            format!("Vision locale: {active_vision_model}")
        };
        println!(
            "  Cue pianificate: {}. Ricerca e selezione ({vision_label})...",
            cues.len()
        );
        let mut resolver = BrollResolver::from_config(
            Some(&active_broll_dir),
            &settings.cache_dir,
            settings.pexels_api_key.as_deref(),
            settings.pixabay_api_key.as_deref(),
            args.local_only,
        );
        if !topic_tags.is_empty() {
            resolver.set_topic_tags(topic_tags.clone());
        }
        if !args.no_vision {
            resolver.set_vision_config(Some(VisionConfig {
                inga_bin: args
                    .inga_bin
                    .clone()
                    .or_else(|| settings.inga_bin.clone()),
                vision_model: active_vision_model,
                topic_tags: topic_tags.clone(),
                ..VisionConfig::default()
            }));
        }
        let (res, missed) = resolver.resolve_all_with_pacing(
            &cues,
            working_info.orientation(),
            active_pacing,
        );
        resolved = res;
        print_broll_table(&resolved, &missed);
    } else {
        println!(
            "{}",
            "4/5 Inserimento B-roll disattivato (--no-broll).".dimmed()
        );
    }

    let active_intro = if args.no_intro {
        None
    } else if let Some(p) = args.intro.clone() {
        Some(p)
    } else if let Some(p) = settings.intro_video.clone() {
        Some(p)
    } else if let Some(p) = discover_sibling_packaging_video(&input_video, "intro.mp4") {
        println!("  {} {}", "Intro rilevata automaticamente:".cyan(), p.display());
        Some(p)
    } else {
        None
    };
    let active_outro = if args.no_outro {
        None
    } else if let Some(p) = args.outro.clone() {
        Some(p)
    } else if let Some(p) = settings.outro_video.clone() {
        Some(p)
    } else if let Some(p) = discover_sibling_packaging_video(&input_video, "outro.mp4") {
        println!("  {} {}", "Outro rilevata automaticamente:".cyan(), p.display());
        Some(p)
    } else {
        None
    };
    let active_hook = if args.no_hook {
        None
    } else if let Some(range) = args.hook_range.as_deref() {
        Some(parse_hook_range(
            range,
            working_info.duration,
            Some(&transcript),
        )?)
    } else if args.hook || (args.preset == StylePreset::YoutubePunchy && active_intro.is_some()) {
        select_best_hook_clip(&transcript, &cues, working_info.duration, 2.0, 4.5)
    } else {
        None
    };

    let mut plan = EditPlan {
        input_video: input_video.clone(),
        working_video: working_video.clone(),
        video_info: working_info.clone(),
        cut_silences,
        keep_intervals,
        transcript,
        broll_cues: cues.clone(),
        resolved_broll: resolved.clone(),
        subtitles_enabled: enable_subs,
        slide_style: active_slide_style,
        punch_in: active_punch_in,
        bgm_path: args.bgm.clone(),
        bgm_volume_db: args.bgm.as_ref().map(|_| args.bgm_volume),
        topic_tags,
        intro_path: active_intro.clone(),
        outro_path: active_outro.clone(),
        hook: active_hook.clone(),
    };

    if let Some(plan_only_path) = args.plan_only.as_ref() {
        if cut_silences && working_video != input_video {
            let persisted = default_persisted_working_path(plan_only_path);
            if let Some(parent) = persisted.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            fs::copy(&working_video, &persisted)?;
            plan.working_video = persisted.clone();
            plan.video_info.path = persisted;
        }
        plan.save(plan_only_path)?;
        println!(
            "{} {}",
            "Piano salvato in:".green().bold(),
            plan_only_path.display()
        );
        if args.keep_temp {
            let kept = temp_dir.keep();
            println!("Cartella temporanea mantenuta: {}", kept.display());
        }
        return Ok(());
    }

    let render_style = EffectiveRenderStyle {
        subtitles: enable_subs,
        slide_style: active_slide_style,
        punch_in: active_punch_in,
        bgm_path: args.bgm.clone(),
        bgm_volume_db: args.bgm_volume,
        intro_path: active_intro,
        outro_path: active_outro,
        hook: active_hook,
    };
    println!("{}", "5/5 Esportazione finale...".cyan().bold());
    let rendered = render_from_plan(
        &plan,
        &final_output,
        &render_style,
        args.export_srt,
        use_broll,
        temp_dir.path(),
    )?;

    let final_info = probe_video(&rendered).unwrap_or_else(|_| working_info.clone());
    println!("\n{}", "Fatto!".green().bold());
    println!("  Output: {}", rendered.display());
    println!(
        "  Durata finale: {:.2}s ({}x{})",
        final_info.duration, final_info.width, final_info.height
    );
    println!("  Taglio silenzi: {}", if cut_silences { "SI" } else { "NO" });
    println!("  B-roll inseriti: {}/{}", resolved.len(), cues.len());
    println!("  Sottotitoli: {}", if enable_subs { "SI" } else { "NO" });

    if args.keep_temp {
        let kept = temp_dir.keep();
        println!("Cartella temporanea mantenuta: {}", kept.display());
    }
    Ok(())
}

fn handle_render(args: RenderArgs) -> Result<()> {
    if !args.plan_json.exists() {
        bail!("File piano non trovato: {}", args.plan_json.display());
    }
    let mut plan = EditPlan::load(&args.plan_json)?;
    if let Some(max_dur) = args.max_broll.filter(|d| *d > 0.0) {
        for item in &mut plan.resolved_broll {
            item.cue.end = item.cue.end.min(item.cue.start + max_dur);
        }
    }
    let final_output = args
        .output
        .unwrap_or_else(|| default_output_path(&plan.input_video));
    let style = resolve_render_style(
        &plan,
        args.preset,
        args.slide_style,
        args.subtitles,
        args.no_subtitles,
        args.punch_in,
        args.no_punch_in,
        args.bgm.as_ref(),
        args.bgm_volume,
        args.intro.as_ref(),
        args.no_intro,
        args.outro.as_ref(),
        args.no_outro,
        args.hook,
        args.no_hook,
        args.hook_range.as_deref(),
    )?;
    let use_broll = !args.no_broll;
    let temp_dir = TempDir::new()?;

    let rendered = render_from_plan(
        &plan,
        &final_output,
        &style,
        args.export_srt,
        use_broll,
        temp_dir.path(),
    )?;
    let shown = if use_broll {
        plan.resolved_broll.as_slice()
    } else {
        &[]
    };
    print_broll_table(shown, &[]);
    println!(
        "{} {}",
        "Video esportato:".green().bold(),
        rendered.display()
    );
    Ok(())
}

fn handle_resolve(args: ResolveArgs, settings: &Settings) -> Result<()> {
    if !args.plan_json.exists() {
        bail!("File piano non trovato: {}", args.plan_json.display());
    }
    let mut plan = EditPlan::load(&args.plan_json)?;
    let active_broll_dir = args
        .broll_dir
        .unwrap_or_else(|| settings.broll_local_dir.clone());
    let default_clips = match args.preset {
        StylePreset::YoutubePunchy => 2usize,
        StylePreset::Standard => 2usize,
    };
    let active_pacing = match args.broll_clips {
        Some(n) => ClipPacing::Fixed(n),
        None => ClipPacing::Adaptive {
            max_clips: default_clips,
        },
    };
    let pacing_label = match active_pacing {
        ClipPacing::Adaptive { max_clips } => format!("ritmo adattivo max {max_clips}"),
        ClipPacing::Fixed(n) => format!("{n} clip/video"),
    };

    println!(
        "{} {} ({} cue, {})",
        "Risoluzione clip B-roll per:".cyan().bold(),
        args.plan_json.display(),
        plan.broll_cues.len(),
        pacing_label
    );

    let mut resolver = BrollResolver::from_config(
        Some(&active_broll_dir),
        &settings.cache_dir,
        settings.pexels_api_key.as_deref(),
        settings.pixabay_api_key.as_deref(),
        args.local_only,
    );
    if !plan.topic_tags.is_empty() {
        resolver.set_topic_tags(plan.topic_tags.clone());
    }
    if !args.no_vision {
        let vision_model = args
            .vision_model
            .clone()
            .unwrap_or_else(|| settings.inga_vision_model.clone());
        resolver.set_vision_config(Some(VisionConfig {
            inga_bin: args
                .inga_bin
                .clone()
                .or_else(|| settings.inga_bin.clone()),
            vision_model,
            topic_tags: plan.topic_tags.clone(),
            ..VisionConfig::default()
        }));
    }
    let (resolved, missed) = resolver.resolve_all_with_pacing(
        &plan.broll_cues,
        plan.video_info.orientation(),
        active_pacing,
    );
    plan.resolved_broll = resolved;

    let out_path = args.output.unwrap_or(args.plan_json);
    plan.save(&out_path)?;
    print_broll_table(&plan.resolved_broll, &missed);
    println!(
        "{} {} ({}/{} risolte)",
        "Piano aggiornato:".green().bold(),
        out_path.display(),
        plan.resolved_broll.len(),
        plan.broll_cues.len()
    );
    Ok(())
}

fn handle_check(settings: &Settings) {
    let mut table = Table::new();
    table.load_style(UTF8_FULL);
    table.set_header(vec!["Componente", "Stato", "Dettagli"]);

    match ensure_ffmpeg() {
        Ok((ffmpeg_bin, ffprobe_bin)) => {
            table.add_row(vec![
                "FFmpeg / FFprobe".to_string(),
                "OK".to_string(),
                format!("{}\n{}", ffmpeg_bin.display(), ffprobe_bin.display()),
            ]);
        }
        Err(err) => {
            table.add_row(vec![
                "FFmpeg / FFprobe".to_string(),
                "MANCANTE".to_string(),
                err.to_string(),
            ]);
        }
    }

    let (stt_ok, stt_detail) = check_stt_status(settings);
    table.add_row(vec![
        "Inga (STT)".to_string(),
        if stt_ok {
            "OK".to_string()
        } else {
            "MANCANTE".to_string()
        },
        stt_detail,
    ]);

    let (llm_ok, llm_detail) = check_llm_status(settings);
    table.add_row(vec![
        "Inga (LLM)".to_string(),
        if llm_ok {
            "OK".to_string()
        } else {
            "MANCANTE".to_string()
        },
        llm_detail,
    ]);

    let (vision_ok, vision_detail) = match resolve_inga_bin(settings.inga_bin.as_deref()) {
        Ok(bin_path) => (
            true,
            format!(
                "{}\nModello Vision: {}",
                bin_path.display(),
                settings.inga_vision_model
            ),
        ),
        Err(err) => (false, err.to_string()),
    };
    table.add_row(vec![
        "Inga (Vision)".to_string(),
        if vision_ok {
            "OK".to_string()
        } else {
            "MANCANTE".to_string()
        },
        vision_detail,
    ]);

    if settings.broll_local_dir.exists() {
        let local = LocalBrollProvider::new(settings.broll_local_dir.clone(), 1.0);
        let count = local.clip_count();
        table.add_row(vec![
            "B-roll Locali".to_string(),
            if count > 0 { "OK" } else { "VUOTO" }.to_string(),
            format!(
                "Cartella: {} ({count} clip video)",
                settings.broll_local_dir.display()
            ),
        ]);
    } else {
        table.add_row(vec![
            "B-roll Locali".to_string(),
            "CARTELLA ASSENTE".to_string(),
            format!("Cartella configurata: {}", settings.broll_local_dir.display()),
        ]);
    }

    table.add_row(vec![
        "Pexels API".to_string(),
        if settings.pexels_api_key.is_some() {
            "CONFIGURATA"
        } else {
            "NON IMPOSTATA"
        }
        .to_string(),
        "Variabile PEXELS_API_KEY in .env (opzionale)".to_string(),
    ]);
    table.add_row(vec![
        "Pixabay API".to_string(),
        if settings.pixabay_api_key.is_some() {
            "CONFIGURATA"
        } else {
            "NON IMPOSTATA"
        }
        .to_string(),
        "Variabile PIXABAY_API_KEY in .env (opzionale)".to_string(),
    ]);

    println!(
        "{}",
        format!("CutPilot v{} - Diagnostica Ambiente", env!("CARGO_PKG_VERSION")).bold()
    );
    println!("{table}");
}

pub fn print_startup_banner() {
    let cut_lines = [
        r"  ____         _   ",
        r" / ___| _   _ | |_ ",
        r"| |    | | | || __|",
        r"| |___ | |_| || |_ ",
        r" \____| \__,_| \__|",
    ];
    let pilot_lines = [
        r" ____   _  _         _   ",
        r"|  _ \ (_)| |  ___  | |_ ",
        r"| |_) || || | / _ \ | __|",
        r"|  __/ | || || (_) || |_ ",
        r"|_|    |_||_| \___/  \__|",
    ];
    for (c, p) in cut_lines.iter().zip(pilot_lines.iter()) {
        println!("{} {}", c.white().bold(), p.bright_cyan().bold());
    }
    println!(
        "  {} {} — {} ({}) | {}\n",
        "CutPilot".white().bold(),
        format!("v{}", env!("CARGO_PKG_VERSION")).bright_cyan().bold(),
        "Local AI Video Editor".dimmed(),
        "MIT".dimmed(),
        "https://github.com/matteobaccan/CutPilot".dimmed()
    );
}

pub fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    print_startup_banner();
    let settings = Settings::from_env();

    match cli.command {
        Commands::Run(args) => handle_run(args, &settings),
        Commands::Resolve(args) => handle_resolve(args, &settings),
        Commands::Render(args) => handle_render(args),
        Commands::Check => {
            handle_check(&settings);
            Ok(())
        }
    }
}
