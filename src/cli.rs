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
    about = "Montaggio automatico per video parlato: tagli silenzi, B-roll ibridi e sottotitoli in locale.",
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Elabora un video parlato: taglio silenzi opzionale, B-roll ibridi e sottotitoli opzionali.
    Run(RunArgs),
    /// Risolve e scarica le clip B-roll (locali / Pexels / Pixabay) per un EditPlan JSON esistente.
    Resolve(ResolveArgs),
    /// Renderizza un video a partire da un EditPlan JSON salvato (eventualmente modificato).
    Render(RenderArgs),
    /// Verifica dipendenze locali (FFmpeg, Inga, B-roll locali e chiavi API).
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
    /// Percorso del video parlato di partenza (ometti se usi --from-plan).
    pub input_video: Option<PathBuf>,

    /// Percorso del video montato finale (default: <nome>_edited.mp4).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Taglia automaticamente silenzi e pause morte.
    #[arg(long, conflicts_with = "no_cut_silences")]
    pub cut_silences: bool,

    /// Disabilita il taglio dei silenzi (default).
    #[arg(long)]
    pub no_cut_silences: bool,

    /// Inserisci automaticamente clip B-roll mantenendo il tuo audio (default: attivo).
    #[arg(long, conflicts_with = "no_broll")]
    pub broll: bool,

    /// Disabilita l'inserimento dei B-roll.
    #[arg(long)]
    pub no_broll: bool,

    /// Imprimi sottotitoli sincronizzati nel video.
    #[arg(long, conflicts_with = "no_subtitles")]
    pub subtitles: bool,

    /// Disabilita i sottotitoli impressi nel video.
    #[arg(long)]
    pub no_subtitles: bool,

    /// Esporta anche il file .srt accanto al video finale.
    #[arg(long)]
    pub export_srt: bool,

    /// Soglia dB per rilevare i silenzi.
    #[arg(long, default_value_t = -35.0, allow_negative_numbers = true)]
    pub silence_db: f64,

    /// Durata minima del silenzio (secondi).
    #[arg(long, default_value_t = 0.5)]
    pub min_silence: f64,

    /// Margine mantenuto ai lati del parlato (secondi).
    #[arg(long, default_value_t = 0.12)]
    pub silence_pad: f64,

    /// Cartella locale per le clip B-roll.
    #[arg(long)]
    pub broll_dir: Option<PathBuf>,

    /// Usa solo clip dalla cartella locale (ignora Pexels/Pixabay).
    #[arg(long)]
    pub local_only: bool,

    /// Codice lingua Whisper (es. 'it', 'en').
    #[arg(long)]
    pub language: Option<String>,

    /// Modello STT per Inga (es. 'hf://openai/whisper-large-v3-turbo' o percorso locale).
    #[arg(long, alias = "whisper-model")]
    pub stt_model: Option<String>,

    /// Eseguibile Inga (default: tool/inga.exe o 'inga' nel PATH).
    #[arg(long, alias = "whisper-bin")]
    pub inga_bin: Option<String>,

    /// Modello Silero VAD opzionale per trascrivere solo il parlato.
    #[arg(long)]
    pub vad_model: Option<String>,

    /// URL di un server Whisper/Inga HTTP locale compatibile OpenAI.
    #[arg(long)]
    pub whisper_url: Option<String>,

    /// Modello LLM locale per Inga (es. 'hf://Qwen/Qwen3-4B-GGUF' o percorso .gguf).
    #[arg(long, alias = "ollama-model")]
    pub llm_model: Option<String>,

    /// URL base opzionale di `inga serve` (se omesso usa la CLI diretta).
    #[arg(long, alias = "ollama-url")]
    pub inga_url: Option<String>,

    /// Carica una trascrizione .srt esistente evitando di rieseguire l'STT.
    #[arg(long, conflicts_with = "from_transcript")]
    pub from_srt: Option<PathBuf>,

    /// Carica una trascrizione JSON completa (con WordTimestamp) salvata in precedenza.
    #[arg(long)]
    pub from_transcript: Option<PathBuf>,

    /// Salva la trascrizione JSON completa (inclusi i WordTimestamp) per riusi futuri.
    #[arg(long)]
    pub save_transcript: Option<PathBuf>,

    /// Modello Vision locale per valutare le clip candidate (default: settings.inga_vision_model).
    #[arg(long)]
    pub vision_model: Option<String>,

    /// Disabilita la verifica visiva locale delle clip B-roll.
    #[arg(long)]
    pub no_vision: bool,

    /// Budget token di ragionamento per il Regista Pass 1 (0 disattiva --think on).
    #[arg(long)]
    pub think_budget: Option<usize>,

    /// Preset di montaggio ('standard' o 'youtube-punchy').
    #[arg(long, value_enum, default_value_t = StylePreset::Standard)]
    pub preset: StylePreset,

    /// Densità dei momenti di arricchimento ('balanced' o 'rich' ~2x).
    #[arg(long, value_enum)]
    pub density: Option<CliDensity>,

    /// Stile delle slide testuali ('quote' post-parlato o 'rsvp' parola-per-parola).
    #[arg(long, value_enum)]
    pub slide_style: Option<CliSlideStyle>,

    /// Attiva zoom punch-in alternato sullo speaker.
    #[arg(long, conflicts_with = "no_punch_in")]
    pub punch_in: bool,

    /// Disattiva zoom punch-in sullo speaker.
    #[arg(long)]
    pub no_punch_in: bool,

    /// File audio di sottofondo musicale (con ducking automatico sotto la voce).
    #[arg(long)]
    pub bgm: Option<PathBuf>,

    /// Volume base della musica di sottofondo in dB (default: -22.0).
    #[arg(long, default_value_t = -22.0, allow_negative_numbers = true)]
    pub bgm_volume: f64,

    /// Video sigla iniziale (inserito dopo eventuale hook e prima del video principale).
    #[arg(long, conflicts_with = "no_intro")]
    pub intro: Option<PathBuf>,

    /// Disabilita la sigla intro (anche se configurata in .env o nel piano).
    #[arg(long)]
    pub no_intro: bool,

    /// Video sigla finale (aggiunto in coda al video principale).
    #[arg(long, conflicts_with = "no_outro")]
    pub outro: Option<PathBuf>,

    /// Disabilita la sigla outro (anche se configurata in .env o nel piano).
    #[arg(long)]
    pub no_outro: bool,

    /// Estrae automaticamente un frammento significativo (2-4.5s) come Cold Open iniziale prima dell'intro.
    #[arg(long, conflicts_with = "no_hook")]
    pub hook: bool,

    /// Disabilita il Cold Open (anche se presente nel piano).
    #[arg(long)]
    pub no_hook: bool,

    /// Intervallo manuale per il Cold Open iniziale (es. '71.8-75.3' o '1:11.8-1:15.3').
    #[arg(long, conflicts_with = "no_hook")]
    pub hook_range: Option<String>,

    /// Durata minima di ogni B-roll (secondi; default: 2.0 standard, 2.0 youtube-punchy).
    #[arg(long)]
    pub min_broll: Option<f64>,

    /// Durata massima di ogni B-roll (secondi; default: 3.2 standard, 3.5 youtube-punchy).
    #[arg(long)]
    pub max_broll: Option<f64>,

    /// Intervallo minimo tra due B-roll (secondi; default: 2.0 standard, 1.2 youtube-punchy).
    #[arg(long)]
    pub min_gap: Option<f64>,

    /// Numero fisso di clip per inserto video (se omesso usa ritmo adattivo 1-2 clip per ruolo).
    #[arg(long)]
    pub broll_clips: Option<usize>,

    /// Salva il piano di montaggio in JSON ed esci senza renderizzare.
    #[arg(long)]
    pub plan_only: Option<PathBuf>,

    /// Renderizza direttamente a partire da un piano JSON salvato.
    #[arg(long)]
    pub from_plan: Option<PathBuf>,

    /// Mantieni la cartella temporanea di lavoro per ispezione.
    #[arg(long)]
    pub keep_temp: bool,
}

#[derive(Args, Debug)]
pub struct RenderArgs {
    /// Percorso del piano JSON generato con --plan-only.
    pub plan_json: PathBuf,

    /// Percorso del video finale (default: <input_stem>_edited.mp4).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Forza l'attivazione dei sottotitoli sincronizzati.
    #[arg(long, conflicts_with = "no_subtitles")]
    pub subtitles: bool,

    /// Forza la disattivazione dei sottotitoli.
    #[arg(long)]
    pub no_subtitles: bool,

    /// Esporta anche il file .srt accanto al video finale.
    #[arg(long)]
    pub export_srt: bool,

    /// Escludi i B-roll dal piano durante il rendering.
    #[arg(long)]
    pub no_broll: bool,

    /// Limita la durata massima di ogni B-roll/slide durante il rendering (secondi).
    #[arg(long)]
    pub max_broll: Option<f64>,

    /// Override preset stile ('standard' o 'youtube-punchy').
    #[arg(long, value_enum)]
    pub preset: Option<StylePreset>,

    /// Override stile delle slide ('quote' o 'rsvp').
    #[arg(long, value_enum)]
    pub slide_style: Option<CliSlideStyle>,

    /// Forza zoom punch-in alternato sullo speaker.
    #[arg(long, conflicts_with = "no_punch_in")]
    pub punch_in: bool,

    /// Disattiva zoom punch-in sullo speaker.
    #[arg(long)]
    pub no_punch_in: bool,

    /// File audio di sottofondo musicale (con ducking automatico sotto la voce).
    #[arg(long)]
    pub bgm: Option<PathBuf>,

    /// Volume base della musica di sottofondo in dB.
    #[arg(long, allow_negative_numbers = true)]
    pub bgm_volume: Option<f64>,

    /// Video sigla iniziale (inserito dopo eventuale hook e prima del video principale).
    #[arg(long, conflicts_with = "no_intro")]
    pub intro: Option<PathBuf>,

    /// Disabilita la sigla intro dal piano.
    #[arg(long)]
    pub no_intro: bool,

    /// Video sigla finale (aggiunto in coda al video principale).
    #[arg(long, conflicts_with = "no_outro")]
    pub outro: Option<PathBuf>,

    /// Disabilita la sigla outro dal piano.
    #[arg(long)]
    pub no_outro: bool,

    /// Estrae automaticamente un frammento significativo (2-4.5s) come Cold Open iniziale prima dell'intro.
    #[arg(long, conflicts_with = "no_hook")]
    pub hook: bool,

    /// Disabilita il Cold Open dal piano.
    #[arg(long)]
    pub no_hook: bool,

    /// Intervallo manuale per il Cold Open iniziale (es. '71.8-75.3' o '1:11.8-1:15.3').
    #[arg(long, conflicts_with = "no_hook")]
    pub hook_range: Option<String>,
}

#[derive(Args, Debug)]
pub struct ResolveArgs {
    /// Percorso del piano JSON generato con --plan-only.
    pub plan_json: PathBuf,

    /// Percorso del piano JSON aggiornato (default: sovrascrive plan_json).
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Cartella locale per le clip B-roll.
    #[arg(long)]
    pub broll_dir: Option<PathBuf>,

    /// Usa solo clip dalla cartella locale (ignora Pexels/Pixabay).
    #[arg(long)]
    pub local_only: bool,

    /// Preset stile per il limite massimo di clip nel ritmo adattivo.
    #[arg(long, value_enum, default_value_t = StylePreset::Standard)]
    pub preset: StylePreset,

    /// Numero fisso di clip per inserto video (se omesso usa ritmo adattivo 1-2 clip per ruolo).
    #[arg(long)]
    pub broll_clips: Option<usize>,

    /// Modello Vision locale per valutare le clip candidate.
    #[arg(long)]
    pub vision_model: Option<String>,

    /// Disabilita la verifica visiva locale delle clip B-roll.
    #[arg(long)]
    pub no_vision: bool,

    /// Eseguibile Inga per il giudice Vision (default: tool/inga.exe o 'inga' nel PATH).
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
        table.load_preset(UTF8_FULL);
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
    table.load_preset(UTF8_FULL);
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
        "Editor Video AI Locale".dimmed(),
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
