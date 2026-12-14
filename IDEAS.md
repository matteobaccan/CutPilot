<!--
SPDX-License-Identifier: MIT
Copyright (c) 2026 Matteo Baccan
https://github.com/matteobaccan/CutPilot
-->

# Idee di Sviluppo e Miglioramenti (`autovideo`)

Data: **2026-12-13**
Riferimento stilistico analizzato: `youtube.com/watch?v=cEP1SPaDFf0` ("The worst client you could possibly have").

---

## 1. Stato raggiunto finora (100% locale)

- **Regista AI a 2 passaggi per Atti** (`src/director.rs`, default `hf://Qwen/Qwen3-4B-GGUF` per GPU 4 GB):
  - **Pass 1** diviso per Atti con righe numerate (`[L0]..[Ln]`) e 3 sezioni esplicite (`video_scenes` metaforiche/allusive, `strong_answer`, `impact_word`).
  - **Allineamento text-first ai `WordTimestamp`** (`align_text_to_words`) e trascrizione JSON salvabile/riutilizzabile (`--save-transcript` / `--from-transcript`).
  - **Pass 2** dedicato alle sole scene video con `visual_brief` e query da 2–4 parole senza nomi ambigui/marchi (`java`, `raspberry`, `php`).
- **Giudice Visivo locale Vision** (`src/vision.rs`, `hf://unsloth/gemma-4-E2B-it-GGUF`):
  - Griglia numerata dei candidati Pixabay via FFmpeg, punteggio 1–10 e scarto automatico di green screen/testi/fuori tema.
- **Slide duali & respiro audio** (`src/subtitles.rs`, `src/composer.rs`):
  - **Slide bianca RSVP** (`RsvpWord`, testo nero su bianco pieno) per le risposte forti, **Card scura** (`#181a1f`, `ImpactWord`) per parole di svolta, calo di respiro sulla BGM (`0.12x`) sotto le slide forti.
- **Ultima prova verificata**: `output/07_director_plan.json` + `output/07_director.mp4` (`202.29s`, `640x360`, 4 sequenze × 3 clip Pixabay promosse da Vision `7–10/10`, 2 dark `ImpactWord`, 2 `StrongAnswer`, `cargo test` **11/11**).

---

## 2. Rifiniture rapide emerse dall'audit visivo (`07_director.mp4`) — **Completate (`Step 8b`)**

1. **Escludere i saluti finali dagli `StrongAnswer` — [FATTO]**:
   - Aggiunta `is_valid_strong_answer` in `src/director.rs` (minimo 3 parole, filtro `CLOSING_GREETING_TOKENS` su parola iniziale o negli ultimi 10s, applicato in `curate_dramaturgy_beats` e post-`sync_rsvp_slides_to_transcript`) + `closing_hint` in Pass 1. Verificato in `08_director_refined_plan.json`: `"Raspberry. Grazie."` escluso, mantenuta la frase sostanziale a `188.08s–192.16s`.
2. **Alzare qualità minima e precisione del Giudice Visivo — [FATTO]**:
   - Aggiunto `preferred_score: 8` e `select_ranked_candidates` in `src/vision.rs` (preferenza `>= 8/10` senza forzare clip mediocri a `3` elementi) + `judge_candidates_with_vision_and_tags` che passa i tag Pixabay per evitare falsi positivi (es. macchine del caffè). Verificato in `08_director_refined_plan.json`: tutte e 12 le clip selezionate hanno score `8–10/10`.
   - *Residuo opzionale per step futuri*: eventuale test con `--vision-model` più grande o 2 frame per clip.
3. **Evitare allucinazioni visive troppo letterali in Pass 1 — [FATTO]**:
   - Rafforzati i prompt di Pass 1 e Pass 2 in `src/director.rs` vietando giochi di parole letterali (`"macchina"` -> auto/camion pompieri) e traducendo `"macchina"` in `"computer"` / `"server"` / `"hardware"` / `"workstation"`. Verificato in `08_director_refined_plan.json`: 4 scene tecniche coerenti e zero allucinazioni.

---

## 3. Idee per la "Qualità Massima" (Prossimi step)

### A. Libreria personale di allusioni/reazioni auto-indicizzata con Vision
- I cataloghi stock (Pixabay) vanno benissimo per scene cinematografiche e metafore visive (ingranaggi, tunnel dati, clessidre, traffico, grafici), ma **non hanno meme, reaction o citazioni pop** (come Kenshiro nel video di riferimento).
- **Idea**:
  - Aggiungere un comando es. `autovideo index-broll` che scansiona `assets/broll/` (o `assets/reactions/`), estrae 1–2 frame con FFmpeg, li descrive con `gemma-4-E2B` Vision (azione, emozione, tag inglesi/italiani, quando usarla) e genera automaticamente `assets/broll/catalog.json`.
  - Passare poi un riassunto dei tag locali al Regista Pass 1 così può scegliere esplicitamente una clip personale nel momento giusto.

### B. Card grafiche procedurali (oltre le sole slide di testo)
- Nel video di riferimento funzionano benissimo le **grafiche esplicative minimaliste** (es. calendario `luglio 2 -> +60 giorni -> settembre 30`).
- **Idea**: aggiungere 2–3 template grafici puliti generati con `.ass` / FFmpeg:
  - **Comparison Card (`A vs B`)**: es. `PHP vs Java` su due colonne con pro/contro sintetici;
  - **Stat / Number Card**: numero o soglia in grande (`256 MB RAM`, `60 giorni`) con sotto-etichetta;
  - **Checklist / Bullets Card**: 2–3 punti chiave che compaiono in sincronia con il parlato.

### C. Ritmo editoriale, SFX e musica generata in locale
- **Tagli su cadenza naturale del parlato**: invece di dividere un blocco B-roll da `4.2s` in `3` clip tutte uguali da `1.40s`, tagliare sui confini reali di parola/pausa da `WordTimestamp` (`± 0.15s`).
- **Micro-SFX sulle slide**: aggiungere `whoosh` / `pop` sottili (`-18 dB`) all'ingresso delle slide `ImpactWord` e all'attacco delle `StrongAnswer` RSVP (aumenta moltissimo la percezione di ritmo vista in `cEP1SPaDFf0`).
- **Generazione BGM 100% locale**: integrare opzionalmente un preset per generare una traccia strumentale leggera tramite modello musicale già presente in cache (`ACE-Step` in `F:\AI_Cache\hub`) da passare direttamente a `--bgm`.

### D. Velocità & Ergonomia (`inga serve` + GPU)
- **Server locale caldo (`inga serve`)**: oggi ogni chiamata Pass 1 (per ogni Atto), Pass 2 e ogni griglia Vision ricarica il modello da capo via `inga run`; con `inga serve` tenuto caldo (o avvio automatico temporaneo dentro `autovideo`) si azzerano i tempi di ricaricamento tra i passaggi.
- **Test modello Regista alternativo**: provare `hf://unsloth/gemma-4-E4B-it-GGUF` (presente in cache a `3.38 GB`, più leggero di `Qwen3-8B` ma da testare in velocità su Quadro P1000 4 GB + CPU).

### E. Manutenzione Repository
- Committati `d56a749` e `46952db` su `master`. Modifiche di **Step 9** (packaging `Cold Open Hook → Intro → Main → Outro`) pronte per revisione e prossimo commit.
