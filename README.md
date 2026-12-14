<!--
SPDX-License-Identifier: MIT
Copyright (c) 2026 Matteo Baccan
https://github.com/matteobaccan/CutPilot
-->

<p align="center">
  <img src="assets/branding/logo.png" alt="CutPilot — Local AI Video Editor" width="520">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-1.100%2B-orange?logo=rust" alt="Rust 1.100+">
  <img src="https://img.shields.io/badge/License-MIT-38BDF8" alt="MIT License">
  <img src="https://img.shields.io/badge/FFmpeg-9.1%2B-green?logo=ffmpeg" alt="FFmpeg 9.1+">
  <img src="https://img.shields.io/badge/Local%20AI-Inga%20STT%20%2B%20LLM%20%2B%20Vision-1E293B" alt="Inga Local AI">
</p>

<p align="center">
  <strong>100% local AI talking-head video editor in Rust — 2-pass director, Vision B-roll, dual slides &amp; YouTube packaging.</strong>
</p>

# CutPilot

Native **Rust** CLI tool that automatically edits talking-head videos while keeping your original voice intact, powered by **just 2 standalone external tools** (`ffmpeg`/`ffprobe` and `inga`) with zero cloud AI dependencies.

---

## Key Features

1. **Optional Silence Cutting (`--cut-silences`)**: detects and removes dead pauses automatically via FFmpeg `silencedetect` while preserving natural speech padding.
2. **Local STT with Inga (`inga transcribe`)**: generates word-level `WordTimestamp` transcripts using Whisper models (default `hf://openai/whisper-large-v3-turbo`) and optional Silero VAD; save transcripts to JSON with `--save-transcript` and reuse them instantaneously with `--from-transcript` (or load `.srt` files via `--from-srt`).
3. **Local 2-Pass AI Director by Acts (`src/director.rs`)**:
   - **Pass 1 (Dramaturgy analysis)**: partitions the transcript into acts with numbered lines (`[L0]..[Ln]`) and selects metaphorical/contrastive/allusive video scenes, **strong statements** (`StrongAnswer`, snapped to complete clauses using `WordTimestamp`), and **key concept cards** (`ImpactWord`, 2–5 words).
   - **`--density <balanced|rich>`**: `rich` (enabled by default in `--preset youtube-punchy`) roughly doubles enrichment moments across the timeline (`1.2s` min gap, up to `65%` coverage).
   - **Pass 2 (Batched shot list)**: generates concrete English `visual_brief` descriptions and photographic search queries while filtering out ambiguous/off-topic terms and avoiding visual repetition (`hf://Qwen/Qwen3-4B-GGUF` default for 4 GB VRAM; `--llm-model hf://Qwen/Qwen3-8B-GGUF` recommended on 8+ GB GPUs).
4. **Local Vision B-Roll Judge (`src/vision.rs`)**: gathers candidates from `assets/broll/` → Pixabay/Pexels filtered by `topic_tags`, builds a numbered contact sheet with FFmpeg, and evaluates frames locally with `hf://unsloth/gemma-4-E2B-it-GGUF` via `inga --image`, rejecting green screens, clipart, text overlays, and off-topic footage (`--no-vision` to disable).
5. **Dual Slides, Punch-In, BGM Ducking & YouTube Packaging (`render`)**:
   - Adaptive multi-clip B-roll sequences (`1–2` clips per editorial role/duration) with flash-free `concat` + `eof_action=repeat`.
   - **White RSVP word-flash slides** for strong statements, **dark `#181a1f` concept cards** with a cyan accent bar (`ImpactAccent`), and post-speech **Quote Cards** (`--slide-style quote`).
   - Alternating `1.10x` speaker **punch-in** zoom (`--punch-in`), looping background music with sidechain ducking + slide breath (`--bgm`).
   - **YouTube Packaging**: **Cold Open (Hook) → Intro → Main Video → Outro** (`--hook`, `--hook-range`, `--intro`, `--outro`, automatic sibling `intro.mp4`/`outro.mp4` discovery, and automatic loudness matching via `volumedetect` + `alimiter`), plus synchronized `.ass`/`.srt` export.

---

## Prerequisites & Setup

1. **Rust 1.100+ toolchain** (only required when building from source):
   ```powershell
   rustup update stable
   rustc --version
   ```
2. **Standalone external tools (`tool/` folder or `PATH`)**:
   - **FFmpeg + FFprobe (`9.1+` with `libass`)**:
     - **Windows**: place `ffmpeg.exe` and `ffprobe.exe` in `tool/` or `PATH`.
     - **macOS**: install the full build with `libass` via `brew install ffmpeg-full` and add `$(brew --prefix ffmpeg-full)/bin` to `PATH` (standard `brew install ffmpeg` omits `libass`).
     - **Linux**: `sudo apt install ffmpeg` (or your distro package including `libass`).
   - **Inga**: place `inga.exe` / `inga` in `tool/` or `PATH`. Hugging Face models are resolved via local cache (e.g. `HF_HUB_CACHE`).
   - Verify environment detection:
     ```powershell
     cutpilot check
     ```
3. **Build native release binary**:
   ```powershell
   cargo build --release
   ```
   The compiled binary is written to `target\release\cutpilot.exe` (Windows) or `target/release/cutpilot` (macOS/Linux); examples below assume `cutpilot` is in your `PATH` (or extracted from a release archive).
4. **Local configuration (`.env`, git-ignored)**:
   ```powershell
   Copy-Item .env.example .env
   ```

   | Variable | Description | Default |
   | --- | --- | --- |
   | `INGA_BIN` | Optional path to the `inga` executable | `tool/inga.exe` or `PATH` |
   | `INGA_URL` | Optional URL of a running `inga serve` instance | Empty (uses direct CLI) |
   | `INGA_LLM_MODEL` | Local LLM model for the 2-pass AI director | `hf://Qwen/Qwen3-4B-GGUF` |
   | `INGA_VISION_MODEL` | Local multimodal Vision model for B-roll curation | `hf://unsloth/gemma-4-E2B-it-GGUF` |
   | `DIRECTOR_THINK_BUDGET` | Reasoning token budget for Pass 1 (`0` = disabled) | `0` |
   | `INGA_STT_MODEL` | Whisper STT model for local transcription | `hf://openai/whisper-large-v3-turbo` |
   | `INGA_VAD_MODEL` | Optional Silero VAD model | Empty |
   | `BROLL_LOCAL_DIR` | Local B-roll clip directory | `assets/broll` |
   | `CACHE_DIR` | Stock clip download cache directory | `.cutpilot_cache` |
   | `PIXABAY_API_KEY` | Free Pixabay API key (recommended stock source) | — |
   | `PEXELS_API_KEY` | Optional Pexels API key | — |
   | `INTRO_VIDEO` / `OUTRO_VIDEO` | Default intro and outro video paths | — |

5. **Local B-roll clips (optional)**:
   Place clips in `assets/broll/` with descriptive filenames (e.g. `raspberry_pi_server.mp4`). You can optionally add `assets/broll/catalog.json`:
   ```json
   {
     "raspberry_pi_server.mp4": ["raspberry", "server", "linux"],
     "demo/java_code.mp4": {
       "tags": ["java", "code", "programming"],
       "description": "Code editor displaying Java source"
     }
   }
   ```

---

## CLI Commands & Reference

### Environment Diagnostics (`check`)
```powershell
cutpilot check
```

### Full Single-Command Pipeline (`run`)
Standard edit (`--preset standard`: `balanced` density, `2.0s–3.2s` inserts, post-speech Quote Cards, and burned-in subtitles):
```powershell
cutpilot run my_video.mp4 --cut-silences --subtitles -o output.mp4
```

High-retention YouTube preset (`--preset youtube-punchy`: enables `--density rich`, adaptive `1–2` clips at `2.0s–3.5s`, RSVP word-flash + dark `ImpactWord` cards, `--punch-in`, and auto-discovers sibling `intro.mp4`/`outro.mp4` with a Cold Open Hook):
```powershell
cutpilot run my_video.mp4 --cut-silences --preset youtube-punchy --bgm music.mp3 --bgm-volume -22 -o output.mp4
```

Main customizable options (across `run`, `resolve`, and `render`):

| Option | Description |
| --- | --- |
| `--preset <standard\|youtube-punchy>` | Preconfigured editing profile (`standard` or `youtube-punchy`) |
| `--density <balanced\|rich>` | Pass 1 beat density (`balanced` in `standard`, `rich` ~2x in `youtube-punchy`) |
| `--slide-style <quote\|rsvp>` | `quote`: blurred post-speech quote card; `rsvp`: word-by-word white flash + dark `ImpactWord` cards |
| `--broll-clips <N>` | Fixed number of clips per video insert (omit for adaptive `1–2` clips) |
| `--min-broll` / `--max-broll` / `--min-gap` | Min/max insert duration (`2.0s–3.2s` standard, `2.0s–3.5s` `youtube-punchy`) and min gap (`2.0s` / `1.2s`) |
| `--punch-in` / `--no-punch-in` | Alternating `1.10x` speaker zoom on non-B-roll segments |
| `--bgm <file>` / `--bgm-volume <dB>` | Looping background music with sidechain ducking and `0.12x` slide breath |
| `--hook` / `--hook-range <a-b>` / `--no-hook` | Cold Open clip (2–4.5s) before intro (auto-enabled in `youtube-punchy` when an intro is present) |
| `--intro <file>` / `--outro <file>` | Intro and outro clips (auto-detects sibling `intro.mp4`/`outro.mp4`; disable via `--no-intro`/`--no-outro`) |
| `--save-transcript` / `--from-transcript` | Save or reuse JSON transcript with `WordTimestamp` without re-running STT |
| `--vision-model` / `--no-vision` / `--think-budget` | Customize or disable Vision curation and Pass 1 LLM reasoning budget |

More quick examples:
```powershell
# Jump-cut silences and subtitles only (.ass burned-in + .srt sidecar)
cutpilot run my_video.mp4 --cut-silences --no-broll --subtitles --export-srt -o output.mp4

# Local B-roll clips only (no stock API calls)
cutpilot run my_video.mp4 --local-only --broll-dir D:\MyClips -o output.mp4
```

### Resolve Stock Clips for an Existing Plan (`resolve`)
Downloads and selects B-roll clips (`local → Pixabay/Pexels`) updating `resolved_broll` in an existing JSON edit plan without re-running STT or LLM:
```powershell
cutpilot resolve plan.json --preset youtube-punchy
# Additional flags: --broll-clips 2, --vision-model <model>, --no-vision, --local-only, --broll-dir D:\MyClips, -o resolved.json
```

### Render from a Saved Plan (`render`)
Renders the final video from a resolved `plan.json` (which can be manually edited beforehand):
```powershell
cutpilot render plan.json --hook --intro intro.mp4 --outro outro.mp4 -o output.mp4
```

### Step-by-Step Modular Workflow Example
```powershell
# 1. Cut dead silences
cutpilot run "video\input.mp4" --cut-silences --no-broll -o "output\01_cut.mp4"

# 2. Transcribe with Inga and save WordTimestamp JSON for instant reuse
cutpilot run "output\01_cut.mp4" --no-broll --save-transcript "output\02_transcript.json" --subtitles --export-srt -o "output\02_sub.mp4"

# 3. Run 2-pass rich director + Vision curation + YouTube packaging plan (Hook -> Intro -> Main -> Outro)
cutpilot run "output\01_cut.mp4" --from-transcript "output\02_transcript.json" --preset youtube-punchy --density rich --hook --intro "video\intro.mp4" --outro "video\outro.mp4" --plan-only "output\03_plan.json"

# 4. Optionally re-resolve B-roll clips on the saved plan
cutpilot resolve "output\03_plan.json" --preset youtube-punchy

# 5. Render final video
cutpilot render "output\03_plan.json" --hook -o "output\03_final.mp4"
```

---

## Project Architecture

| Module | Purpose |
| --- | --- |
| [src/cli.rs](src/cli.rs) | CLI commands (`check`, `run`, `resolve`, `render`), presets, and sibling `intro.mp4`/`outro.mp4` auto-discovery |
| [src/silence.rs](src/silence.rs) | Silence detection and jump-cut interval generation via FFmpeg `silencedetect` |
| [src/transcribe.rs](src/transcribe.rs) | Local transcription via `inga transcribe` with `WordTimestamp` alignment |
| [src/director.rs](src/director.rs) | 2-pass local AI director by acts, complete-clause alignment, and Cold Open Hook selection |
| [src/planner.rs](src/planner.rs) | JSON normalization, `topic_tags` inference, and slide timing sync |
| [src/vision.rs](src/vision.rs) | FFmpeg contact-sheet generation and local Vision judging via `inga --image` |
| [src/broll/](src/broll/mod.rs) | Hybrid B-roll resolver (`local.rs`, `stock.rs` Pixabay/Pexels, `resolver.rs` with adaptive pacing) |
| [src/subtitles.rs](src/subtitles.rs) | `.ass`/`.srt` subtitle generation, white RSVP slides, and dark `ImpactAccent` cards |
| [src/composer.rs](src/composer.rs) | Single-pass FFmpeg filtergraph: flash-free `concat`, punch-in zoom, BGM ducking, and packaging loudness matching |
| [src/media.rs](src/media.rs) | Binary resolution (`tool/` / `PATH`), `probe_video`, WAV extraction, and `volumedetect` |

---

## Cross-Platform Builds (Windows, macOS & Linux)

CutPilot includes ready-to-use scripts to test, build release binaries targeting **Rust 1.100+** (embedding [icon.ico](assets/branding/icon.ico) into `cutpilot.exe` on Windows via [build.rs](build.rs)), and package release archives in `dist/`:

- **Windows (PowerShell)** — auto-detects Visual Studio MSVC `link.exe`, headers/libs, and Windows SDK `rc.exe`:
  ```powershell
  .\scripts\build.ps1            # runs cargo test + cargo build --release
  .\scripts\build.ps1 -Dist      # also creates dist\cutpilot-windows-x86_64.zip
  ```
- **macOS & Linux (Bash)**:
  ```bash
  chmod +x scripts/build.sh
  ./scripts/build.sh --dist              # builds for current arch and creates .tar.gz (+ .icns on macOS)
  ./scripts/build.sh --universal --dist  # macOS: universal arm64 + x86_64 binary via lipo
  ```
- **GitHub Actions CI**: [.github/workflows/build.yml](.github/workflows/build.yml) runs tests, builds on **Rust 1.100**, and publishes release archives on `windows-latest`, `macos-latest` (with `ffmpeg-full` for `libass`), and `ubuntu-latest` for every `v*` tag.
- **GitHub Assets**: [social-preview.png](assets/branding/social-preview.png) (`1280x640`) is ready to upload under *Settings → Social preview*.

---

## License

Licensed under the **MIT** License — see [LICENSE](LICENSE).
