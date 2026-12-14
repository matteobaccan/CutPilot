<p align="center">
  <img src="assets/branding/logo.png" alt="CutPilot — Editor Video AI Locale" width="520">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-1.100%2B-orange?logo=rust" alt="Rust 1.100+">
  <img src="https://img.shields.io/badge/Licenza-MIT-38BDF8" alt="Licenza MIT">
  <img src="https://img.shields.io/badge/FFmpeg-9.1%2B-green?logo=ffmpeg" alt="FFmpeg 9.1+">
  <img src="https://img.shields.io/badge/AI%20Locale-Inga%20STT%20%2B%20LLM%20%2B%20Vision-1E293B" alt="Inga AI Locale">
</p>

<p align="center">
  <strong>Editor video AI 100% locale in Rust per video parlati — Regista a 2 passaggi, B-roll con Vision, slide duali e packaging YouTube.</strong>
</p>

# CutPilot

Strumento CLI nativo in **Rust** per montare automaticamente video parlati (*talking-head*) mantenendo intatto il tuo audio originale, basato su **2 soli tool esterni standalone** (`ffmpeg`/`ffprobe` e `inga`) senza servizi cloud di AI.

---

## Funzionalità principali

1. **Taglio silenzi opzionale (`--cut-silences`)**: rileva ed elimina automaticamente le pause morte tramite FFmpeg `silencedetect`, mantenendo margini naturali attorno al parlato.
2. **Trascrizione locale con Inga STT (`inga transcribe`)**: estrae i timestamp parola-per-parola (`WordTimestamp`) con modelli Whisper (default `hf://openai/whisper-large-v3-turbo`) e Silero VAD opzionale; puoi salvare la trascrizione JSON con `--save-transcript` e riusarla istantaneamente con `--from-transcript` (oppure caricare un `.srt` con `--from-srt`).
3. **Regista AI locale a 2 passaggi per Atti (`src/director.rs`)**:
   - **Pass 1 (Analisi drammaturgica)**: suddivide la trascrizione in atti con righe numerate (`[L0]..[Ln]`) e individua scene video metaforiche/allusive/contrastive, **risposte forti** (`StrongAnswer`, allineate ai `WordTimestamp` reali con recupero della frase completa) e **concetti chiave** (`ImpactWord` da 2–5 parole).
   - **Modalità `--density <balanced|rich>`**: `rich` (attiva di default con `--preset youtube-punchy`) raddoppia circa i momenti di arricchimento lungo tutto il video (`min_gap` `1.2s`, copertura fino al `65%`).
   - **Pass 2 (Shot list a batch)**: genera `visual_brief` e query fotografiche in inglese filtrando automaticamente termini ambigui/fuori tema e variando i soggetti tra le scene (`hf://Qwen/Qwen3-4B-GGUF` di default per GPU da 4 GB; su GPU 8+ GB è consigliato `--llm-model hf://Qwen/Qwen3-8B-GGUF`).
4. **Giudice Visivo locale Vision (`src/vision.rs`) & Sequenze B-roll**: raccoglie candidati da `assets/broll/` → Pixabay/Pexels filtrati per `topic_tags`, compone una griglia numerata via FFmpeg e la fa valutare al modello Vision locale `hf://unsloth/gemma-4-E2B-it-GGUF` tramite `inga --image`, scartando green screen, clipart, testi o scene non pertinenti (`--no-vision` per disabilitarlo).
5. **Composizione Dual-Slide, Punch-in, BGM e Packaging YouTube (`render`)**:
   - Sequenze B-roll adattive (`1–2` clip per ruolo e durata) con concatenazione continua anti-flash (`concat` + `eof_action=repeat`).
   - **Slide bianche RSVP** parola-per-parola per le risposte forti, **card scure `#181a1f`** con barra d'accento ciano (`ImpactAccent`) per i concetti chiave, e **Quote Card** post-parlato (`--slide-style quote`).
   - Zoom **punch-in** alternato `1.10x` sullo speaker (`--punch-in`), sottofondo musicale in loop con ducking automatico + respiro sotto le slide (`--bgm`).
   - **Packaging YouTube automatico**: **Cold Open (Hook) → Intro → Video principale → Outro** (`--hook`, `--hook-range`, `--intro`, `--outro`, rilevazione automatica di `intro.mp4`/`outro.mp4` nella cartella del video e bilanciamento automatico del volume audio tramite `volumedetect` + `alimiter`), più esportazione `.ass`/`.srt` sincronizzata.

---

## Prerequisiti e Setup

1. **Toolchain Rust 1.100+** (necessaria solo per compilare dai sorgenti):
   ```powershell
   rustup update stable
   rustc --version
   ```
2. **Tool esterni standalone (in `tool/` oppure nel `PATH`)**:
   - **FFmpeg + FFprobe (`9.1+`)**: posizionati in `tool/ffmpeg.exe` e `tool/ffprobe.exe` (su Windows) o nel `PATH`.
   - **Inga**: posizionato in `tool/inga.exe` (o nel `PATH`). I modelli Hugging Face vengono risolti tramite la cache locale (es. `HF_HUB_CACHE`).
   - Verifica il rilevamento completo dell'ambiente:
     ```powershell
     .\target\release\cutpilot.exe check
     ```
3. **Compila l'eseguibile nativo**:
   ```powershell
   cargo build --release
   ```
   L'eseguibile viene generato in `target\release\cutpilot.exe` (Windows) o `target/release/cutpilot` (macOS/Linux).
4. **Configurazione locale (`.env`, escluso da Git)**:
   ```powershell
   Copy-Item .env.example .env
   ```

   | Variabile | Descrizione | Default |
   | --- | --- | --- |
   | `INGA_BIN` | Percorso opzionale dell'eseguibile `inga` | `tool/inga.exe` o `PATH` |
   | `INGA_URL` | URL opzionale di un server `inga serve` avviato | Vuoto (usa CLI diretta) |
   | `INGA_LLM_MODEL` | Modello LLM locale per il Regista a 2 passaggi | `hf://Qwen/Qwen3-4B-GGUF` |
   | `INGA_VISION_MODEL` | Modello multimodale Vision per la selezione B-roll | `hf://unsloth/gemma-4-E2B-it-GGUF` |
   | `DIRECTOR_THINK_BUDGET` | Budget token `--think on` in Pass 1 (`0` = disattivo) | `0` |
   | `INGA_STT_MODEL` | Modello Whisper STT per la trascrizione locale | `hf://openai/whisper-large-v3-turbo` |
   | `INGA_VAD_MODEL` | Modello Silero VAD opzionale | Vuoto |
   | `BROLL_LOCAL_DIR` | Cartella delle clip B-roll locali | `assets/broll` |
   | `CACHE_DIR` | Cartella cache per le clip stock scaricate | `.cutpilot_cache` |
   | `PIXABAY_API_KEY` | Chiave API gratuita Pixabay (sorgente stock consigliata) | — |
   | `PEXELS_API_KEY` | Chiave API Pexels (opzionale) | — |
   | `INTRO_VIDEO` / `OUTRO_VIDEO` | Percorsi predefiniti per sigla iniziale e finale | — |

5. **Clip B-roll locali (opzionale)**:
   Inserisci i tuoi video in `assets\broll\` con nomi descrittivi (es. `raspberry_pi_server.mp4`). Puoi aggiungere un file opzionale `assets\broll\catalog.json`:
   ```json
   {
     "raspberry_pi_server.mp4": ["raspberry", "server", "linux"],
     "demo/codice_java.mp4": {
       "tags": ["java", "code", "programming"],
       "description": "Editor con codice Java"
     }
   }
   ```

---

## Comandi e Riferimento CLI

### Verifica ambiente (`check`)
```powershell
.\target\release\cutpilot.exe check
```

### Pipeline completa in un comando (`run`)
Montaggio standard (`--preset standard`: densità `balanced`, `2.0s–3.2s`, Quote Card post-parlato e sottotitoli impressi):
```powershell
.\target\release\cutpilot.exe run mio_video.mp4 --cut-silences --subtitles -o risultato.mp4
```

Stile YouTube ad alta ritenzione (`--preset youtube-punchy`: attiva automaticamente `--density rich`, ritmo adattivo `1–2` clip da `2.0s–3.5s`, slide RSVP + card scure `ImpactWord`, `--punch-in`, auto-rilevamento di `intro.mp4`/`outro.mp4` nella cartella del video con Hook iniziale):
```powershell
.\target\release\cutpilot.exe run mio_video.mp4 --cut-silences --preset youtube-punchy --bgm musica.mp3 --bgm-volume -22 -o risultato.mp4
```

Opzioni principali personalizzabili (su `run`, `resolve` o `render`):

| Opzione | Descrizione |
| --- | --- |
| `--preset <standard\|youtube-punchy>` | Profilo completo preconfigurato (`standard` o `youtube-punchy`) |
| `--density <balanced\|rich>` | Densità momenti Regista Pass 1 (`balanced` in `standard`, `rich` ~2x in `youtube-punchy`) |
| `--slide-style <quote\|rsvp>` | `quote`: citazione post-parlato sfocata; `rsvp`: parola-per-parola bianco + card scure `ImpactWord` |
| `--broll-clips <N>` | Numero fisso di clip per inserto video (se omesso usa ritmo adattivo `1–2` clip) |
| `--min-broll` / `--max-broll` / `--min-gap` | Durata min/max (`2.0s–3.2s` standard, `2.0s–3.5s` `youtube-punchy`) e pausa minima (`2.0s` / `1.2s`) |
| `--punch-in` / `--no-punch-in` | Zoom alternato `1.10x` sullo speaker nei tratti senza B-roll |
| `--bgm <file>` / `--bgm-volume <dB>` | Musica in loop con ducking (`sidechaincompress`) e respiro (`0.12x`) sotto le slide |
| `--hook` / `--hook-range <a-b>` / `--no-hook` | Cold Open iniziale (2–4.5s) prima dell'intro (attivo in `youtube-punchy` se presente un'intro) |
| `--intro <file>` / `--outro <file>` | Sigla iniziale e finale (rileva anche `intro.mp4`/`outro.mp4` adiacenti; disattivabili con `--no-intro`/`--no-outro`) |
| `--save-transcript` / `--from-transcript` | Salva/riusa trascrizione JSON con `WordTimestamp` senza rieseguire STT |
| `--vision-model` / `--no-vision` / `--think-budget` | Personalizza o disattiva il giudice Vision e il budget di reasoning LLM |

Altri esempi rapidi:
```powershell
# Solo taglio silenzi e sottotitoli (.ass impressi + .srt esterno)
.\target\release\cutpilot.exe run mio_video.mp4 --cut-silences --no-broll --subtitles --export-srt -o risultato.mp4

# Solo clip locali (senza API stock)
.\target\release\cutpilot.exe run mio_video.mp4 --local-only --broll-dir D:\MieClip -o risultato.mp4
```

### Risoluzione clip su un piano esistente (`resolve`)
Cerca e scarica le clip B-roll aggiornando `resolved_broll` in un piano JSON già generato, senza rieseguire STT o LLM:
```powershell
.\target\release\cutpilot.exe resolve piano.json --preset youtube-punchy
# Altre opzioni: --broll-clips 2, --vision-model <modello>, --no-vision, --local-only, --broll-dir D:\MieClip, -o out.json
```

### Rendering da piano (`render`)
Esporta il video finale a partire da un `piano.json` risolto (eventualmente modificato a mano):
```powershell
.\target\release\cutpilot.exe render piano.json --hook --intro intro.mp4 --outro outro.mp4 -o risultato.mp4
```

### Esempio di workflow modulare passo-passo
```powershell
# 1. Taglio silenzi
.\target\release\cutpilot.exe run "video\input.mp4" --cut-silences --no-broll -o "output\01_cut.mp4"
# 2. Trascrizione Inga salvata con WordTimestamp (riusabile senza rieseguire STT)
.\target\release\cutpilot.exe run "output\01_cut.mp4" --no-broll --save-transcript "output\02_transcript.json" --subtitles --export-srt -o "output\02_sub.mp4"
# 3. Regia 2-pass ricca + selezione Vision + packaging automatico (Hook -> Intro -> Main -> Outro)
.\target\release\cutpilot.exe run "output\01_cut.mp4" --from-transcript "output\02_transcript.json" --preset youtube-punchy --density rich --hook --intro "video\intro.mp4" --outro "video\outro.mp4" --plan-only "output\03_plan.json"
# 4. Eventuale ri-risoluzione B-roll su piano esistente
.\target\release\cutpilot.exe resolve "output\03_plan.json" --preset youtube-punchy
# 5. Composizione finale
.\target\release\cutpilot.exe render "output\03_plan.json" --hook -o "output\03_final.mp4"
```

---

## Architettura del progetto

| Modulo | Ruolo |
| --- | --- |
| [src/cli.rs](src/cli.rs) | Interfaccia CLI (`check`, `run`, `resolve`, `render`), preset e auto-rilevamento `intro.mp4`/`outro.mp4` |
| [src/silence.rs](src/silence.rs) | Rilevamento e taglio silenzi tramite FFmpeg `silencedetect` |
| [src/transcribe.rs](src/transcribe.rs) | Trascrizione locale via `inga transcribe` con `WordTimestamp` |
| [src/director.rs](src/director.rs) | Regista AI locale a 2 passaggi per Atti, allineamento frasi complete e selezione Hook |
| [src/planner.rs](src/planner.rs) | Normalizzazione JSON, inferenza `topic_tags` e sincronia slide |
| [src/vision.rs](src/vision.rs) | Contact-sheet FFmpeg e valutazione visiva locale con `inga --image` |
| [src/broll/](src/broll/mod.rs) | Risolutore ibrido (`local.rs`, `stock.rs` Pixabay/Pexels, `resolver.rs` con ritmo adattivo) |
| [src/subtitles.rs](src/subtitles.rs) | Generazione sottotitoli `.ass`/`.srt`, slide RSVP bianche e card scure `ImpactAccent` |
| [src/composer.rs](src/composer.rs) | Filtergraph FFmpeg single-pass: `concat` anti-flash, punch-in, ducking BGM e packaging loudness |
| [src/media.rs](src/media.rs) | Risoluzione binari (`tool/` / `PATH`), `probe_video`, estrazione WAV e `volumedetect` |

---

## Build per Windows, macOS e Linux

Il progetto include gli script pronti per testare, compilare in release con **Rust 1.100+** (incorporando [icon.ico](assets/branding/icon.ico) in `cutpilot.exe` su Windows tramite [build.rs](build.rs)) e generare archivi distribuibili in `dist/`:

- **Windows (PowerShell)** — rileva automaticamente Visual Studio MSVC `link.exe` e Windows SDK `rc.exe`:
  ```powershell
  .\scripts\build.ps1            # esegue cargo test + cargo build --release
  .\scripts\build.ps1 -Dist      # crea anche dist\cutpilot-windows-x86_64.zip
  ```
- **macOS & Linux (Bash)**:
  ```bash
  chmod +x scripts/build.sh
  ./scripts/build.sh --dist              # compila per l'architettura corrente e genera .tar.gz (+ .icns su macOS)
  ./scripts/build.sh --universal --dist  # macOS: binary universale arm64 + x86_64 via lipo
  ```
- **GitHub Actions CI**: [.github/workflows/build.yml](.github/workflows/build.yml) esegue test, build su **Rust 1.100** e pacchettizzazione su `windows-latest`, `macos-latest` e `ubuntu-latest`.
- **Asset GitHub**: l'immagine [social-preview.png](assets/branding/social-preview.png) (`1280x640`) è pronta per essere caricata in *Settings → Social preview* del repository GitHub.

---

## Licenza

Distribuito con licenza **MIT** — vedi [LICENSE](LICENSE).
