<!--
SPDX-License-Identifier: MIT
Copyright (c) 2026 Matteo Baccan
https://github.com/matteobaccan/CutPilot
-->

# Stato Avanzamento Progetto (CutPilot — ex `autovideo`)

Ultimo aggiornamento: **2026-12-14**

---

## Architettura raggiunta

Il progetto è stato migrato a **soli 2 tool esterni standalone** posizionati in `tool/` (nessuna dipendenza da Ollama o `whisper-cli`):

- `tool/ffmpeg.exe` + `tool/ffprobe.exe` (FFmpeg `9.1-full_build`)
- `tool/inga.exe` (Inga `0.52.2`)

### Configurazione Git / `.gitignore`

In `.gitignore` sono esclusi:
- `/target/`, `/tool/`, `/video/`, `/output/`, `.autovideo_cache/`
- `.env`, `.env.local`
- File media e sottotitoli (`*.mp4`, `*.mov`, `*.mkv`, `*.webm`, `*.m4v`, `*.wav`, `*.mp3`, `*.flac`, `*.ass`, `*.srt`, `*.vtt`)
- Modelli AI (`*.gguf`, `*.bin`, `*.safetensors`, `*.onnx`)
- `__pycache__/`, `*.py[cod]`, `*.log`, file di sistema (`Thumbs.db`, `Desktop.ini`, `.DS_Store`)
- Eccezione mantenuta: `!assets/broll/.gitkeep`

---

## Step completati e verificati

### Step 0 — Baseline, risoluzione tool locali e fix FFmpeg 9.1
- **Modifiche**:
  - `src/media.rs`: aggiunti `find_bundled_tool`, `resolve_tool_bin` e `resolve_inga_bin` per dare priorità ai binari in `tool/` (e fallback sul `PATH`).
  - `src/silence.rs` e `src/composer.rs`: sostituito `-filter_complex_script` (rimosso in FFmpeg 9.1) con `-/filter_complex`.
- **Verifiche**:
  - `cargo test`: **7/7** passati (`integration_ffmpeg` 1/1 + `unit_tests` 6/6).
  - `.\target\release\autovideo.exe check`: `FFmpeg / FFprobe`, `Inga (STT)` e `Inga (LLM)` tutti `OK`.

### Step 1 — Video 1: Taglio silenzi (`--cut-silences --no-broll`)
- **Output generato e approvato**: `output\01_cut_silences.mp4` (`14.242.020` byte)
- **Video originale**: `video\0001-Spremere Java e PHP su Raspberry Pi_ Guida all'Ottimizzazione Estrema.mp4` (`206.61s`, `640x360`, `25 fps`, H.264 + AAC)
- **Risultato**: `206.61s -> 202.29s` (**rimossi `4.32s` su 7 pause** con soglia `-35 dB`, min silence `0.5s`, padding `0.12s`).

### Step 2 + Step 3 — Video 2: Trascrizione Inga + Sottotitoli
- **Modifiche**:
  - `src/config.rs` e `.env.example`: introdotte `INGA_BIN`, `INGA_STT_MODEL` (default `hf://openai/whisper-large-v3-turbo`), `INGA_VAD_MODEL`.
  - `src/transcribe.rs`: sostituito `whisper-cli` con `inga transcribe --output json --word-timestamps` e aggiunto parser `parse_inga_transcript_json` con assegnazione univoca delle parole ai segmenti.
  - `src/cli.rs`: aggiunti `--stt-model`, `--inga-bin`, `--vad-model` e aggiornato `autovideo check`.
- **Output generato e approvato**:
  - `output\02_subtitles.mp4` (`13.663.447` byte, `202.29s`, `640x360`, H.264 + AAC)
  - `output\02_subtitles.srt` (**34 segmenti** Whisper in italiano, **119 blocchi** sottotitoli da max 5 parole / 36 caratteri, impressi anche via `.ass` con `libass`).

### Step 4 — Pianificazione B-roll con Inga LLM (`output\03_broll_plan.json`)
- **Modifiche al planner**:
  - `src/planner.rs`: aggiunto `broll_cues_json_schema_with_bounds` con `minItems`/`maxItems` sullo schema JSON e limiti ampliati (`concept` 140, `reason` 160, `queries`/`keywords` 80), rimosso ogni esempio finto dal prompt imponendo distribuzione su tutta la durata del video e unicità per cue, impostati `--temp 0.4` e `--repeat-penalty 1.15` (CLI e HTTP).
  - `tests/unit_tests.rs`: aggiunte asserzioni su `minItems`/`maxItems` di `broll_cues_json_schema_with_bounds`.
- **Verifiche**:
  - `cargo test`: **7/7** passati (`integration_ffmpeg` 1/1 + `unit_tests` 6/6).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
- **Output generato e verificato**: `output\03_broll_plan.json` (modello LLM: `hf://Qwen/Qwen3-4B-GGUF`, `119` segmenti caricati da `output\02_subtitles.srt`)
  - **8 cue B-roll** pianificate da `0.48s` a `190.46s` su `202.29s` totali (`resolved_broll: []` atteso finché `assets/broll/` è vuota e non ci sono chiavi API Pexels/Pixabay).

### Step 5b — Ricerca B-roll stock con Pixabay + sottocomando `resolve` + `README.md`
- **Modifiche**:
  - `src/cli.rs`: aggiunto sottocomando `autovideo resolve` (`ResolveArgs`, `handle_resolve`) per risolvere e scaricare le clip su un `EditPlan` JSON esistente senza rieseguire STT/LLM.
  - `src/broll/stock.rs` & `src/broll/mod.rs`: aggiunto `build_stock_search_queries` con fallback round-robin, `User-Agent: autovideo/0.1.0` per evitare il blocco Cloudflare HTTP 429 su Pixabay, cache in-memory delle ricerche, pacing 350 ms, gestione `Retry-After`/`X-RateLimit-Reset` e preferenza Full HD (`720..=1920`).
  - `tests/unit_tests.rs`: esteso `test_local_broll_stock_and_hybrid_resolver` per `build_stock_search_queries`.
  - `README.md`: aggiornato completamente all'architettura Inga STT/LLM + FFmpeg 9.1, configurazione `.env` (Pixabay consigliato), sottocomando `resolve` e workflow modulare.
- **Verifiche**:
  - `cargo test`: **7/7** passati (`integration_ffmpeg` 1/1 + `unit_tests` 6/6).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - `.\target\release\autovideo.exe resolve "output\03_broll_plan.json"` (con `PIXABAY_API_KEY` configurata in `.env`): **8/8 cue risolte** via Pixabay senza HTTP 429; 8 clip `.mp4` scaricate in `.autovideo_cache\` (`pixabay_11414.mp4`, `pixabay_4733.mp4`, `pixabay_4569.mp4`, `pixabay_37079.mp4`, `pixabay_238543.mp4`, `pixabay_148542.mp4`, `pixabay_14900.mp4`, `pixabay_3777.mp4`).

### Step 6 — Composizione finale (Video 3)
- **Output generato e verificato**: `output\03_broll.mp4` (`15.784.427` byte, `202.29s`, `640x360`, `h264` + `aac`, `24.99 fps`).
- **Contenuto**: **8/8** B-roll Pixabay sovrapposti nei rispettivi intervalli + sottotitoli `.ass` impressi (`libass`) + audio originale intatto.
- **Comando eseguito**: `.\target\release\autovideo.exe render "output\03_broll_plan.json" --subtitles -o "output\03_broll.mp4"`.

### Step 6b — Slide tipografiche (`video | slide`) + inserti brevi (<= 3.0s)
- **Modifiche**:
  - `src/models.rs`: aggiunto `CueKind` (`video` / `slide`), `slide_text` in `BrollCue` e `BrollSource::Slide`.
  - `src/planner.rs`: aggiornati schema JSON (`kind`, `slide_text`), prompt (inserti brevi `1.5s–3.0s`, alternanza `video` + `slide` in lingua del parlato) e rete di sicurezza `ensure_balanced_slide_mix`.
  - `src/broll/resolver.rs`: risoluzione immediata delle cue `CueKind::Slide` in `BrollSource::Slide`.
  - `src/subtitles.rs` & `src/composer.rs`: aggiunto `generate_slides_ass` (titolo centrato su 1–2 righe + barra d'accento ciano `\an7` proporzionale) e sfondo sfocato/scurito (`boxblur` + `drawbox`) in streaming FFmpeg.
  - `src/cli.rs`: aggiornati default `run` a `--min-broll 1.5 --max-broll 3.0` e aggiunto `--max-broll` su `render`.
  - `tests/unit_tests.rs` & `tests/integration_ffmpeg.rs`: aggiunti test unitari su `CueKind::Slide`, `ensure_balanced_slide_mix`, `generate_slides_ass` e test end-to-end `test_ffmpeg_keyword_slide_overlay`.
- **Verifiche**:
  - `cargo test`: **8/8** passati (`integration_ffmpeg` 2/2 + `unit_tests` 6/6).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Output generato e verificato**: `output\04_mixed_plan.json` + `output\04_mixed_slides.mp4` (`14.082.007` byte, `202.29s`, `640x360`, `h264` + `aac`, **6 video Pixabay + 2 slide italiane**, tutti da `3.0s`), con ispezione visiva del frame slide (`39.34s`) verificata.

### Step 6c — Sequenze multi-clip (`--broll-clips`) + Slide-citazione post-parlato
- **Modifiche**:
  - `src/broll/resolver.rs`: aggiunto `resolve_all_with_sequence` per suddividere ogni inserto `video` in `k` clip consecutive distinte.
  - `src/planner.rs`: aggiunto `merge_transcript_sentences`, `extract_clean_quote_tail` e `align_slide_cues_after_speech` per estrarre citazioni complete allineate subito dopo il parlato, più prompt a 3 fasce temporali.
  - `src/subtitles.rs`: stile Quote Card con virgolette tipografiche `“...”`, capitalizzazione naturale e corsivo grassetto.
  - **Output generato**: `output\05_sequences_quotes_plan.json` + `output\05_sequences_quotes.mp4` (`14.866.373` byte, `202.29s`, `6` sequenze da `2` clip + `4` slide-citazione).

### Step 7 — Stile YouTube Punchy (5 feature da analisi video di riferimento)
- **Modifiche**:
  - `src/models.rs`: aggiunto `SlideStyle` (`Quote` / `Rsvp`) e campi retrocompatibili in `EditPlan` (`slide_style`, `punch_in`, `bgm_path`, `bgm_volume_db`).
  - `src/broll/resolver.rs`: aggiunta guardia di durata minima (`>= 0.9s` per clip) nelle sequenze multi-clip.
  - `src/planner.rs`: aggiunto `plan_broll_cues_with_style` (in modalità `Rsvp` mantiene i timestamp durante il parlato).
  - `src/subtitles.rs`: aggiunto `generate_rsvp_slides_ass` (parola-per-parola centrata nero su bianco, sincronizzata via `WordTimestamp` o proporzionale alle parole).
  - `src/composer.rs`: aggiunto `ComposeOptions`, `compute_punch_in_intervals` (`1.10x` alternato sugli intervalli visibili dello speaker), `compose_video_with_options` (sfondo bianco pieno RSVP, sottotitoli sotto le slide RSVP, BGM in loop con ducking `sidechaincompress` + `amix`).
  - `src/cli.rs`: aggiunti `--preset <standard|youtube-punchy>`, `--slide-style <quote|rsvp>`, `--broll-clips`, `--punch-in`/`--no-punch-in`, `--bgm`, `--bgm-volume`.
  - `README.md`: aggiornato con tutte le nuove opzioni e gli esempi d'uso.
- **Verifiche**:
  - `cargo test`: **9/9** passati (`integration_ffmpeg` 3/3 incluso `test_ffmpeg_rsvp_punchin_and_bgm_ducking` + `unit_tests` 6/6).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Output generato e verificato**: `output\06_youtube_punchy_plan.json` + `output\06_youtube_punchy.mp4` (`14.563.464` byte, `202.29s`, `640x360`, `h264` + `aac`, **5 sequenze × 3 clip Pixabay + 1 slide RSVP**, `punch-in` attivo), con verifica visiva del frame `rsvp_preview.png` (`72.3s`, sfondo bianco pieno + parola `"php"` centrata).

### Step 8 — Regista AI locale a 2 passaggi per Atti + Giudice Visivo Vision + Slide Duali & WordTimestamp persistenti
- **Modifiche**:
  - `src/models.rs` & `src/config.rs`: aggiunto `EditorialRole` (`Literal`, `Emotion`, `Allusion`, `Contrast`, `StrongAnswer`, `ImpactWord`), campi editoriali su `BrollCue`, `visual_note` su `ResolvedBroll`, `Transcript::save`/`Transcript::load` con `WordTimestamp`, `INGA_VISION_MODEL` (default `hf://unsloth/gemma-4-E2B-it-GGUF`) e `DIRECTOR_THINK_BUDGET` (default `0`).
  - `src/planner.rs`: rimozione automatica dei blocchi `<think>...</think>` in `extract_json_payload`, supporto durata/testo dedicato per `ImpactWord`, preservazione dell'allineamento `StrongAnswer` sui `WordTimestamp`.
  - `src/director.rs`: nuovo Regista AI locale a 2 passaggi:
    - **Pass 1 per Atti con righe numerate `[L0]..[Ln]`**: divide il video in 3 Atti (~70s), sceglie `video_scenes` metaforiche/allusive/contrastive, `strong_answer` e `impact_word`, pulisce `clean_impact_word`, allinea text-first ai `WordTimestamp` reali (`align_text_to_words`) e cura distribuzione/collisioni (`curate_dramaturgy_beats`).
    - **Pass 2 solo shot video**: genera `visual_brief` inglese + 3 query pulite da 2–4 parole (filtrando marchi/linguaggi ambigui come `java`, `raspberry`, `php`).
  - `src/vision.rs`, `src/broll/stock.rs` & `src/broll/resolver.rs`: collezione fino a 6 candidati Pixabay, composizione contact-sheet numerata via FFmpeg (`xstack` + `.ass`), valutazione tramite `inga run --image` (`gemma-4-E2B` con fallback senza schema JSON e `min_score=6`), download mirato dei soli vincitori con `visual_note`.
  - `src/subtitles.rs` & `src/composer.rs`: aggiunto stile scuro `ImpactWord` (`#181a1f` + testo bianco bold) accanto a `RsvpWord` (bianco pieno `#ffffff` + testo nero) e calo di respiro BGM (`volume=0.12`) sulle slide forti.
  - `src/cli.rs`: aggiunti `--from-transcript`, `--save-transcript`, `--vision-model`, `--no-vision`, `--think-budget` e riga `Inga (Vision)` in `autovideo check`.
  - `README.md`: aggiornato con architettura Regista 2-pass + Vision e nuovi flag CLI.
- **Verifiche**:
  - `cargo test`: **11/11** passati (`integration_ffmpeg` 4/4 incluso `test_ffmpeg_dual_impact_dark_and_rsvp_white_and_vision_grid` + `unit_tests` 7/7).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Trascrizione JSON persistente**: `output\02_transcript.json` generato da `whisper-large-v3-turbo` (**34 segmenti, 515 `WordTimestamp`**).
  - **Piano e Render end-to-end 100% locali**: `output\07_director_plan.json` + `output\07_director.mp4` (`16.052.450` byte, `202.29s`, `640x360`, `h264` + `aac`): copertura su tutti e 3 gli Atti (`16.4s` – `201.3s`), **4 sequenze × 3 clip Pixabay selezionate da `gemma-4-E2B` Vision (`7–10/10`)**, **2 dark `ImpactWord`** (`"macchina"` a `64.26s`, `"mancante"` a `166.70s`) e **2 `StrongAnswer` RSVP**.
  - **Audit visivo diretto (`read_file`)**: verificati `audit_07_director_clips.png`, `audit_07_rsvp.png` (`"su"` nero su bianco a `131.5s`) e `audit_07_impact.png` (`"macchina"` bianco su `#181a1f` a `64.8s`); annotati due margini residui di miglioramento (un `StrongAnswer` sul saluto finale `"Raspberry. Grazie."` e una clip `#46989` con macchina da caffè scambiata da 2B Vision per componente metallico).

### Step 8b — Rifiniture qualità Regista & Giudice Visivo
- **Modifiche**:
  - `src/director.rs`: aggiunta `CLOSING_GREETING_TOKENS` e `is_valid_strong_answer` (usata in `curate_dramaturgy_beats` e `direct_edit_plan`) per scartare `StrongAnswer` sotto le 3 parole o con formule di chiusura/saluto negli ultimi 10s; rafforzati i prompt Pass 1 (`closing_hint`, divieto di giochi di parole letterali come `"macchina"` -> auto/camion pompieri e cliché ripetuti) e Pass 2 (traduzione tecnica inequivocabile di `"macchina"` in `"computer"`/`"server"`/`"hardware"`/`"workstation"`).
  - `src/vision.rs`, `src/broll/resolver.rs`, `src/cli.rs`: aggiunto `preferred_score: 8` a `VisionConfig`, introdotte `select_ranked_candidates` (preferisce clip `>= 8/10` senza forzare una 3ª clip mediocre `6–7/10` se esistono almeno 2 clip ottime) e `judge_candidates_with_vision_and_tags` (passa i `tags` Pixabay alla giuria Vision per smascherare omonimi ed elettrodomestici come macchine del caffè).
  - `tests/unit_tests.rs`: estesi i test unitari su `is_valid_strong_answer`, `curate_dramaturgy_beats` e `select_ranked_candidates`.
- **Verifiche**:
  - `cargo test`: **11/11** passati (`integration_ffmpeg` 4/4 + `unit_tests` 7/7).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Output generato e verificato**: `output\08_director_refined_plan.json` + `output\08_director_refined.mp4` (`15.045.128` byte, `202.29s`, `640x360`, `h264` + `aac`): **4 sequenze × 3 clip Pixabay tutte selezionate a `8–10/10`**, **2 dark `ImpactWord`** (`"macchina"`, `"mancante"`), **1 `StrongAnswer` RSVP** reale (`"modo per de-ottimizzare la macchina, usare una struttura molto meno"` a `188.08s–192.16s`), nessun saluto finale negli `StrongAnswer` e nessuna allucinazione letterale.

### Step 8c — Fix anti-flash `concat`, ritmo adattivo e selezione clip real-footage
- **Modifiche**:
  - `src/composer.rs`: aggiunta `group_contiguous_broll_runs` per concatenare le sequenze contigue tramite `concat=n=k:v=1:a=0`, spostato `fps=...` prima di `trim` e impostato `eof_action=repeat` con `tail_pad` (elimina i micro-flash dello speaker alle giunture tra clip).
  - `src/broll/stock.rs`: aggiunti parametri `video_type=film`, `safesearch=true`, `order=popular` (con fallback a `all` solo se `film` è vuoto), espansa `PIXABAY_JUNK_TAGS` (scarta `countdown`, `timer`, `ecg`, `padlock`, `matrix`, `hud`, `dental`), aggiunto bonus qualità in `score_pixabay_hit` (`type == "film"` +2, `"animation"` -3, `id >= 50_000` +1) e alzato `per_query_cap` a 3 sulle query primarie.
  - `src/director.rs`: aggiunto `"pi"` a `BAN_RAW_QUERY_TOKENS`, parole astratte a `QUERY_FILLER_TOKENS`, varietà esplicita di `role` in Pass 1 (`emotion`/`allusion`/`contrast`), query fotografiche da documentario 2–3 parole in Pass 2 e popolamento reale di `topic_tags` in `direct_edit_plan`.
  - `src/vision.rs`, `src/broll/resolver.rs`, `src/broll/mod.rs`, `src/cli.rs`: aggiunta `topic_tags` e rubric anti-inflazione real-footage in `VisionConfig` / `judge_candidates_with_vision_and_tags`; aggiornata `select_ranked_candidates` per non diluire clip `>= 8/10` con clip mediocri; introdotti `ClipPacing` (`Adaptive` / `Fixed`), `adaptive_target_clips_for_cue` (1–2 clip per blocco in base a ruolo e durata) e `resolve_all_with_pacing` con nuovi default (`youtube-punchy`: max 2 clip, `2.2s–3.8s`).
  - `tests/unit_tests.rs` & `tests/integration_ffmpeg.rs`: aggiunti test su `adaptive_target_clips_for_cue`, `group_contiguous_broll_runs`, junk/film `score_pixabay_hit` e test FFmpeg end-to-end `test_ffmpeg_contiguous_broll_sequence_has_no_flash`.
- **Verifiche**:
  - `cargo test`: **12/12** passati (`integration_ffmpeg` 5/5 + `unit_tests` 7/7).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Output generato e verificato**: `output\09_director_v2_plan.json` + `output\09_director_v2.mp4` (`14.189.201` byte, `202.29s`, `640x360`, `h264` + `aac`): **4 sequenze × 2 clip Pixabay live-action** (`8–9/10`, `1.9s` a clip), **2 dark `ImpactWord`** (`"macchina"`, `"mancante"`), **2 `StrongAnswer` RSVP**.
  - **Audit visivo diretto (`read_file`)**: verificati `audit_09_clips.png` (riprese reali live-action: PCB/microchip macro, mani su laptop in ufficio, tastiera meccanica, dispositivi mobili; zero clipart 3D, ECG, Matrix o timer) e `audit_09_seam_73s.png` (stacco netto senza flash tra `#13370` e `#47220` attorno a `73.12s`).

### Step 8d — Card concetto multi-parola, densità B-roll per Atto e affermazioni complete
- **Modifiche**:
  - `src/director.rs`: aggiunte `VAGUE_SINGLE_IMPACT_WORDS`, `DANGLING_STATEMENT_ENDINGS`, `BROKEN_STATEMENT_STARTS` e `align_complete_statement` (espansione a sinistra fino a 10 parole e chiusura su fine frase/pausa/clausola senza virgole o parole sospese, fino a `6.0s`); aggiornata `clean_impact_word` fino a 5 parole con capitalizzazione naturale e rifiuto di singole parole vaghe (`"macchina"`, `"mancante"`); in `pass1_act_schema` e `build_act_pass1_prompt` portate `video_scenes` a `2–3` per Atto, `strong_answer` a `0–2` e `impact_word` a `0–2` (`maxLength: 54`, frase di 2–5 parole); in `analyze_dramaturgy` elaborati prima `strong_answer`/`impact_word` (richiedendo >= 2 parole e nessuna domanda `?` su `ImpactWord`) e poi `video_scenes` con ricerca della riga libera più vicina e clamping alla durata effettiva B-roll prima di `curate_dramaturgy_beats` (limiti proporzionali `max_strong`/`max_impact`).
  - `src/subtitles.rs`: estratta `split_balanced_two_lines` e aggiornata `generate_rsvp_slides_ass` per gestire card scure `ImpactWord` multi-parola su 1–2 righe con font proporzionale (`\fs`), filtro `WordTimestamp` sul punto medio e rimozione di eventuale virgola finale su `RsvpWord`.
  - `src/vision.rs`: rafforzata la rubric contro clip generiche di smartphone-in-mano o gadget domestici quando il tema riguarda server/programmazione/hardware.
  - `tests/unit_tests.rs`: estesi i test su `clean_impact_word`, `is_valid_strong_answer`, `align_complete_statement`, `pass1_act_schema` e `generate_rsvp_slides_ass` multi-parola.
- **Verifiche**:
  - `cargo test`: **12/12** passati (`integration_ffmpeg` 5/5 + `unit_tests` 7/7).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Output generato e verificato**: `output\10_director_v3_plan.json` + `output\10_director_v3.mp4` (`14.584.887` byte, `202.29s`, `640x360`, `h264` + `aac`): **6 sequenze video × 2 clip Pixabay** (`8–10/10`, distribuite su tutti e 3 gli Atti: `16.4s`, `55.3s`, `82.5s`, `115.0s`, `149.9s`, `194.4s`), **2 card scure multi-parola** (`"Risorse limitate"`, `"De-ottimizzare macchina"`) e **3 `StrongAnswer` RSVP** complete (`"Allora, sicuramente è più efficiente PHP"`, `"in modo che sia compilato su processori ARM, che è appunto il processore con il quale è fatto Raspberry."`, `"in quanto mancante attualmente, in quanto attualmente non esiste proprio una distribuzione server"`).
  - **Audit visivo diretto (`read_file`)**: verificati `audit_10_clips.png` (12 clip live-action hardware/coding/rete/saldatura, zero smartphone/ventilatori), `audit_10_impact.png` (`"De-ottimizzare macchina"` bianco su `#181a1f` ben centrato) e `audit_10_rsvp.png` (`"è"` nero su `#ffffff`).

### Step 9 — Packaging YouTube: Cold Open (Hook pulito) → Intro → Video → Outro
- **Modifiche**:
  - `src/models.rs`, `src/config.rs`, `.env.example`: aggiunto `HookClip` e i campi opzionali retrocompatibili `intro_path`, `outro_path`, `hook` su `EditPlan`; aggiunte `INTRO_VIDEO` e `OUTRO_VIDEO` in `Settings` e `.env.example`.
  - `src/director.rs`: aggiunte `parse_hook_range` (supporta `71.8-75.3`, `71.8..75.3`, `1:11.8-1:15.3`) e `select_best_hook_clip` (sceglie la migliore affermazione significativa di 2–4.5s dal corpo del video evitando l'apertura e le subordinate, con micro-padding audio `-0.08s/+0.10s`).
  - `src/composer.rs`: aggiunta `build_compose_filtergraph_with_packaging` per concatenare in single-pass `Hook → Intro → Video principale → Outro` normalizzando risoluzione/aspect ratio (`decrease+pad`), `fps`, `setsar=1`, `yuv420p` e audio `48 kHz stereo` (sintesi silenzio `anullsrc` se intro/outro sono mute e micro-fade audio sull'hook).
  - `src/subtitles.rs`: aggiunta `generate_srt_subtitles_with_offset` per shiftare i timestamp `.srt` di `durata_hook + durata_intro`.
  - `src/cli.rs` & `README.md`: aggiunti `--hook`, `--no-hook`, `--hook-range`, `--intro`, `--no-intro`, `--outro`, `--no-outro` su `run` e `render`, e aggiornata la documentazione.
  - `tests/unit_tests.rs` & `tests/integration_ffmpeg.rs`: aggiunti test su `parse_hook_range`, `select_best_hook_clip`, `generate_srt_subtitles_with_offset`, retrocompatibilità `EditPlan` e test FFmpeg `test_ffmpeg_cold_open_hook_intro_outro_packaging`.
- **Verifiche**:
  - `cargo test`: **13/13** passati (`integration_ffmpeg` 6/6 + `unit_tests` 7/7).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Prova reale su piano**: `output\11_packaged_preview.mp4` (`14.917.797` byte, `211.04s`, `640x360`, `h264` + `aac`) generato da `output\10_director_v3_plan.json` con `--hook` (`71.72s–75.44s`, `"Allora, sicuramente è più efficiente PHP"`), `--intro output\sample_intro.mp4` (`1280x720` con audio) e `--outro output\sample_outro.mp4` (muta).
  - **Audit visivo diretto (`read_file`)**: verificato `audit_11_packaging.png` (`Hook` → `Intro` → `Main` → `Outro` tutti integri e proporzionati).

### Step 10 — Densità ricca (~2x momenti), Auto-rilevamento Intro/Outro, Loudness Matching & Fix `topic_tags`
- **Modifiche**:
  - `src/director.rs`: aggiunto `DirectorDensity` (`Balanced` / `Rich`), `pass1_act_schema_with_density` (`Rich`: `4–5` scene video, `1–3` `strong_answer`, `1–3` `impact_word` per Atto), `curate_dramaturgy_beats_with_density` (`max_strong` 4–8, `max_impact` 4–8), `find_video_window_in_line` per ricavare sotto-finestre video in righe lunghe occupate, batching Pass 2 a chunk da max 6 scene passando `previous_briefs` per evitare ripetizioni, filtro `BROKEN_STATEMENT_PREFIXES` (`"in quanto "`, `"in modo "`, `"per cui "`, `"in un "`, `"in una "`, `"per poter "`, `"dal punto "`) esteso anche a `SUBORDINATE_HOOK_STARTS`, e aggiunti `"infrastructure"`, `"building"`, `"structure"`, `"environment"` a `QUERY_FILLER_TOKENS`.
  - `src/broll/stock.rs`: aumentato `per_page` Pixabay da `15` a `25` per garantire un pool ampio di clip live-action distinte.
  - `src/subtitles.rs`: aggiunto stile `ImpactAccent` con barra orizzontale ciano proporzionale sotto le card scure `ImpactWord` e spaziatura calibrata per righe singole `> 14` caratteri.
  - `src/media.rs` & `src/composer.rs`: aggiunti `AudioVolumeStats`, `parse_volumedetect_output`, `probe_audio_volume` e `compute_packaging_gain_db` + `PackagingAudioGains` (`volume` + `alimiter` verso `-19.0 dB` + fade ai bordi di intro/outro) e `flags=lanczos` nello scaling del packaging.
  - `src/vision.rs`: estesa la rubric tech per respingere scene industriali/civili fuori tema (ciminiere, dighe, planimetrie, cantieri) su video informatici/server.
  - `src/cli.rs` & `README.md`: aggiunto `--density <balanced|rich>` (attivo di default come `rich` in `--preset youtube-punchy`, `min_gap=1.2s`, `max_broll_ratio=0.65`), corretto `handle_run` e `handle_resolve` per chiamare sempre `resolver.set_topic_tags` anche con Vision attiva, auto-rilevazione di `intro.mp4`/`outro.mp4` nella cartella del video (con Hook automatico in `youtube-punchy`) e riepilogo finale con durata reale del file renderizzato.
  - `tests/unit_tests.rs`: aggiunti test unitari su `pass1_act_schema_with_density`, `curate_dramaturgy_beats_with_density`, filtro frasi subordinate (`is_valid_strong_answer` / `select_best_hook_clip`), `parse_volumedetect_output`/`compute_packaging_gain_db` e `ImpactAccent`.
- **Verifiche**:
  - `cargo test`: **13/13** passati (`integration_ffmpeg` 6/6 + `unit_tests` 7/7).
  - `cargo build --release`: compilato con successo in `target\release\autovideo.exe`.
  - **Piano e Render end-to-end con intro/outro reali**: `output\12_director_rich_plan.json` + `output\12_director_rich.mp4` (`18.339.659` byte, `226.11s`, `640x360`, `24.99 fps`, `h264` + `aac` 48 kHz stereo):
    - **Cold Open (Hook)**: `61.80s–65.56s` (`"per riuscire a trarre il meglio da una macchina con le risorse limitate."`) → `video\intro.mp4` (`10.03s`) → Main arricchito → `video\outro.mp4` (`10.03s`).
    - **Densità ~2x**: **18 cue pianificate -> 28 elementi risolti** (`59.18s` di copertura su `202.29s` di parlato, rispetto a 11 cue / 17 elementi / `40.8s` del piano v3): **12 scene video** (tutte `8–10/10` Vision live-action tech/hardware/coding), **2 `StrongAnswer` RSVP** e **4 card scure `ImpactWord`** (`"PHP più efficiente"`, `"Compilato su ARM"`, `"Distribuzione server"`, `"Macchina carrozzata"`).
    - **Bilanciamento audio (`volumedetect`)**: Hook `-24.3 dB` (picco `-0.7 dB`), Intro `-18.8 dB` (picco `-2.1 dB`), Main `-22.4 dB` (picco `-0.7 dB`), Outro `-18.9 dB` (picco `-2.9 dB`), riducendo il divario originario di ~10 dB tra `intro.mp4` (`-17.5 dB`) e parlato (`-27.4 dB`).
    - **Audit visivo diretto (`read_file`)**: verificati `audit_12_packaging.png`, `audit_12_clips_fixed.png` (12/12 clip reali live-action di codice, switch di rete, motherboard e PCB senza ciminiere/dighe/planimetrie) e `audit_12_slides_fixed.png` (card scure con barra ciano ben spaziata e slide RSVP pulite).

---

## Step in corso / Prossimi step pianificati

- **Step 5a (opzionale)**: inserire clip personali in `assets/broll/` (con eventuale `catalog.json`) e verificare `--local-only`.
- **Git**: committati `d56a749` (Initial commit) e `46952db` (Step 8c + 8d); modifiche di **Step 9** e **Step 10** (`Cold Open Hook → Intro → Main → Outro`, `--density rich` ~2x, loudness matching e fix `topic_tags`) attualmente nel working tree in attesa di revisione/commit.
- **Step 8+ — Feature extra con Inga**:
  - Traduzione sottotitoli (`inga translate`), auto-catalogazione B-roll con Vision, generazione musica strumentale (`inga music`) da passare a `--bgm`, eventuale Web UI locale.

---

## Note tecniche utili per la ripresa

- **Cache modelli Hugging Face**: `HF_HUB_CACHE` punta a `F:\AI_Cache\hub`.
- **Linker MSVC su Windows** (se `C:\Program Files\coreutils\bin\link.exe` copre quello di Visual Studio durante `cargo test`/`cargo build`):
  ```powershell
  $msvcBin = 'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64'
  $env:PATH = "$msvcBin;$env:PATH"
  $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = "$msvcBin\link.exe"
  $env:LIB = 'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\lib\x64;C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0\um\x64;C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0\ucrt\x64'
  ```
