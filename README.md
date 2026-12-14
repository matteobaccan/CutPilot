# autovideo (Rust)

Strumento CLI nativo in **Rust** per montare automaticamente video parlati mantenendo il tuo audio originale, basato su **2 soli tool esterni standalone** (`ffmpeg`/`ffprobe` e `inga`):

1. **Taglio silenzi opzionale (`--cut-silences`)**: elimina automaticamente le pause morte dal video parlato tramite FFmpeg `silencedetect`.
2. **Trascrizione locale con Inga STT (`inga transcribe`)**: trascrive il parlato con timestamp parola-per-parola (`WordTimestamp`) usando modelli Whisper (default `hf://openai/whisper-large-v3-turbo`) e Silero VAD opzionale; puoi salvare il JSON completo con `--save-transcript` e riutilizzarlo istantaneamente con `--from-transcript` (oppure `--from-srt` per soli segmenti SRT).
3. **Regista AI locale a 2 passaggi per Atti (`src/director.rs`)**: divide la trascrizione in atti con righe numerate (`[L0]..[Ln]`) per coprire in modo equilibrato tutto il video (`--think-budget` opzionale, default `0` per restare veloce su GPU da 4 GB), individua **emozioni/allusioni/contrasti**, **risposte forti** (allineate ai `WordTimestamp` reali con ricerca text-first) e **parole di svolta** (`ImpactWord`), quindi progetta `visual_brief` e query visive in inglese senza mai inviare omonimi/marchi ambigui. Default `hf://Qwen/Qwen3-4B-GGUF` (4 GB VRAM); per GPU da 8+ GB puoi usare `--llm-model hf://Qwen/Qwen3-8B-GGUF`.
4. **Giudice Visivo locale Vision (`src/vision.rs`) & Sequenze B-roll**: raccoglie candidati da `assets/broll/` -> Pixabay/Pexels, genera una griglia numerata dei fotogrammi e la fa ispezionare al modello Vision locale `hf://unsloth/gemma-4-E2B-it-GGUF` via `inga --image`, scartando green screen, testi o falsi omonimi e scaricando solo le clip migliori (`--no-vision` per disabilitarlo).
5. **Composizione Dual-Slide, Punch-in, BGM e Packaging YouTube (`render`)**: sovrappone sequenze B-roll adattive (`1–2` clip per ruolo/durata), **slide bianche RSVP parola-per-parola** per le risposte forti, **card scure `#181a1f`** con barra d'accento ciano per concetti chiave (`2–5` parole), **Quote Card** post-parlato (`--slide-style quote`), zoom **punch-in** `1.10x` sullo speaker (`--punch-in`), musica con ducking + calo di respiro (`--bgm`), confezionamento opzionale **Cold Open (Hook) → Intro → Video → Outro** (`--hook`, `--hook-range`, `--intro`, `--outro`, rilevazione automatica di `intro.mp4`/`outro.mp4` adiacenti e bilanciamento automatico del volume audio) e sottotitoli `.ass`/`.srt` sincronizzati.

---

## Prerequisiti e Setup

1. **Tool esterni standalone (in `tool/` oppure nel `PATH`)**:
   - **FFmpeg + FFprobe**: posizionati in `tool/ffmpeg.exe` e `tool/ffprobe.exe` (compatibile con FFmpeg 9.1+, usa `-/filter_complex`), oppure disponibili nel `PATH`.
   - **Inga**: posizionato in `tool/inga.exe` (o nel `PATH`). I modelli Hugging Face vengono risolti tramite la cache HF locale (es. `HF_HUB_CACHE`).
   - Verifica che tutti gli strumenti siano rilevati:
     ```powershell
     .\target\release\autovideo.exe check
     ```

2. **Compila l'eseguibile nativo in Rust**:
   ```powershell
   cargo build --release
   ```
   L'eseguibile viene generato in `target\release\autovideo.exe`.

3. **Configurazione locale (`.env`, escluso da Git)**:
   ```powershell
   Copy-Item .env.example .env
   ```
   `.env` e `.env.local` sono esclusi in `.gitignore` insieme a `.autovideo_cache/`, `/output/`, `/video/` e `/tool/`. Variabili principali:
   - `INGA_BIN`: percorso opzionale di `inga.exe` (default: `tool/inga.exe` o `PATH`)
   - `INGA_URL`: URL opzionale di un server `inga serve` già avviato (es. `http://127.0.0.1:8080`; se vuoto usa la CLI diretta)
   - `INGA_LLM_MODEL`: modello LLM per la regia a 2 passaggi (default: `hf://Qwen/Qwen3-4B-GGUF`, compatibile con GPU da 4 GB; su GPU 8+ GB: `hf://Qwen/Qwen3-8B-GGUF`)
   - `INGA_VISION_MODEL`: modello Vision multimodale locale per valutare i candidati B-roll (default: `hf://unsloth/gemma-4-E2B-it-GGUF`, con `mmproj-F16.gguf`)
   - `DIRECTOR_THINK_BUDGET`: budget di reasoning `--think on` per Pass 1 (default: `0` = disattivo per massima velocità su GPU da 4 GB; es. `512` per reasoning esteso)
   - `INGA_STT_MODEL`: modello STT per la trascrizione (default: `hf://openai/whisper-large-v3-turbo`)
   - `INGA_VAD_MODEL`: modello Silero VAD opzionale per filtrare i tratti parlati
   - `BROLL_LOCAL_DIR`: cartella dei B-roll locali (default: `assets/broll`)
   - `CACHE_DIR`: cartella di cache per le clip stock scaricate (default: `.autovideo_cache`)
   - `PIXABAY_API_KEY`: chiave gratuita Pixabay (consigliata come sorgente stock)
   - `PEXELS_API_KEY`: chiave Pexels (opzionale; Pexels non rilascia più facilmente nuove chiavi API)
   - `INTRO_VIDEO` / `OUTRO_VIDEO`: percorsi opzionali predefiniti per sigla iniziale e finale del canale

4. **Clip B-roll locali (opzionale)**:
   Inserisci i tuoi video in `assets\broll\` con nomi descrittivi (es. `raspberry_pi_server.mp4`). Puoi aggiungere un file `assets\broll\catalog.json` opzionale:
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

## Comandi ed Esempi d'Uso

### Verifica ambiente (`check`)
```powershell
.\target\release\autovideo.exe check
```

### Pipeline completa in un comando (`run`)
Montaggio standard con taglio silenzi, sequenze da 2 clip (`2.0s–3.0s`), slide citazione post-parlato e sottotitoli impressi:
```powershell
.\target\release\autovideo.exe run mio_video.mp4 --cut-silences --subtitles -o risultato.mp4
```

Stile rapido YouTube (`--preset youtube-punchy`: attiva automaticamente `--density rich` per circa il doppio dei momenti visivi, ritmo adattivo `1–2` clip, slide RSVP word-flash bianco/nero durante il parlato, zoom `--punch-in` alternato sullo speaker, auto-rilevamento di `intro.mp4`/`outro.mp4` nella cartella del video con Hook iniziale, senza sottotitoli fissi):
```powershell
.\target\release\autovideo.exe run mio_video.mp4 --cut-silences --preset youtube-punchy --bgm musica.mp3 --bgm-volume -22 -o risultato.mp4
```

Opzioni di stile personalizzabili singolarmente (su `run`, `resolve` o `render`):
- `--preset <standard|youtube-punchy>`: profilo completo preconfigurato
- `--density <balanced|rich>`: densità dei momenti di arricchimento del Regista Pass 1 (`balanced` in `standard`, `rich` ~2x di default in `youtube-punchy`)
- `--slide-style <quote|rsvp>`: `quote` = citazione post-parlato su sfondo sfocato/scurito; `rsvp` = flash parola-per-parola nero su sfondo bianco pieno
- `--broll-clips N`: numero di clip consecutive per ogni inserto video (se omesso usa ritmo adattivo `1–2` clip per ruolo/durata, con guardia minima `>= 0.9s`/clip)
- `--punch-in` / `--no-punch-in`: zoom `1.10x` alternato sugli intervalli visibili dello speaker
- `--bgm <file.mp3|wav>` e `--bgm-volume <dB>`: sottofondo musicale in loop con ducking automatico (`sidechaincompress`) e respiro audio (`0.12x`) sotto le slide RSVP/Impact
- `--hook` / `--hook-range <inizio-fine>` / `--no-hook`: inserisce in testa un **Cold Open** pulito di 2–4.5s estratto dal corpo del video (automatico dalla migliore frase o manuale, es. `71.8-75.3`), prima dell'intro (attivo di default in `youtube-punchy` se è presente un'intro)
- `--intro <file.mp4>` / `--no-intro` e `--outro <file.mp4>` / `--no-outro`: confeziona il montato nella sequenza **Hook → Intro → Video → Outro** (se non specificati, cerca anche `intro.mp4`/`outro.mp4` nella stessa cartella del video o in `INTRO_VIDEO`/`OUTRO_VIDEO`), normalizzando risoluzione (`lanczos`), fps e bilanciamento loudness audio (`volumedetect` + limiter) oltre a shiftare eventuale `.srt`
- `--save-transcript <file.json>` / `--from-transcript <file.json>`: salva e ricarica la trascrizione completa con `WordTimestamp` per sincronia RSVP al millisecondo senza rieseguire STT
- `--vision-model <modello>` / `--no-vision` / `--think-budget <N>`: personalizza o disattiva il giudice visivo Vision e il budget di ragionamento del Regista Pass 1

Solo taglio silenzi e sottotitoli (senza B-roll):
```powershell
.\target\release\autovideo.exe run mio_video.mp4 --cut-silences --no-broll --subtitles --export-srt -o risultato.mp4
```

Solo B-roll locali (senza chiamare Pixabay/Pexels):
```powershell
.\target\release\autovideo.exe run mio_video.mp4 --local-only --broll-dir D:\MieClip -o risultato.mp4
```

Riutilizzare una trascrizione JSON completa con `WordTimestamp` (consigliato per iterazioni rapide senza rieseguire Whisper) oppure un `.srt`:
```powershell
# Prima esecuzione: trascrive e salva anche i WordTimestamp
.\target\release\autovideo.exe run mio_video.mp4 --save-transcript trascrizione.json --preset youtube-punchy --plan-only piano.json
# Iterazioni successive istantanee sui soli Pass Regista + Vision:
.\target\release\autovideo.exe run mio_video.mp4 --from-transcript trascrizione.json --preset youtube-punchy --plan-only piano.json
# Oppure caricando un vecchio .srt:
.\target\release\autovideo.exe run mio_video.mp4 --from-srt sottotitoli.srt --language it --plan-only piano.json
```

### Risoluzione clip su un piano esistente (`resolve`)
Cerca e scarica le clip B-roll (locali → Pixabay/Pexels) aggiornando `resolved_broll` dentro un piano JSON già generato, senza rieseguire STT o LLM:
```powershell
.\target\release\autovideo.exe resolve piano.json
# opzioni utili: --preset youtube-punchy, --broll-clips 3, --local-only, --broll-dir D:\MieClip, -o piano_risolto.json
```

### Rendering da piano (`render`)
Esporta il video finale a partire da un `piano.json` risolto (eventualmente modificato a mano; supporto `kind: "video" | "slide"`, override stile, punch-in e BGM):
```powershell
.\target\release\autovideo.exe render piano.json --subtitles -o risultato.mp4
# oppure applicando override di stile / musica / packaging al volo:
.\target\release\autovideo.exe render piano.json --preset youtube-punchy --hook --intro intro.mp4 --outro outro.mp4 --bgm musica.mp3 -o risultato.mp4
```

### Esempio di workflow modulare passo-passo
```powershell
# 1. Taglio silenzi
.\target\release\autovideo.exe run "video\input.mp4" --cut-silences --no-broll -o "output\01_cut.mp4"
# 2. Trascrizione Inga + sottotitoli
.\target\release\autovideo.exe run "output\01_cut.mp4" --no-broll --subtitles --export-srt -o "output\02_sub.mp4"
# 3. Pianificazione B-roll con Inga LLM riusando lo SRT
.\target\release\autovideo.exe run "output\01_cut.mp4" --from-srt "output\02_sub.srt" --language it --plan-only "output\03_plan.json"
# 4. Risoluzione B-roll (locali + Pixabay)
.\target\release\autovideo.exe resolve "output\03_plan.json"
# 5. Composizione finale
.\target\release\autovideo.exe render "output\03_plan.json" --subtitles -o "output\03_final.mp4"
```
