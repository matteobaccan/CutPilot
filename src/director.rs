// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::media::resolve_inga_bin;
use crate::models::{
    BrollCue, CueKind, EditorialRole, HookClip, SlideStyle, Transcript, WordTimestamp,
};
use crate::planner::{
    align_slide_cues_after_speech, extract_json_payload, parse_editorial_role, round3,
    sync_rsvp_slides_to_transcript, PlanResult,
};

const DIRECTOR_SYSTEM_PROMPT: &str =
    "Sei un regista video professionista. Rispondi esclusivamente con JSON valido conforme allo schema.";

pub const BAN_RAW_QUERY_TOKENS: &[&str] = &[
    "java",
    "raspberry",
    "python",
    "apple",
    "amazon",
    "oracle",
    "tomcat",
    "jboss",
    "raspbian",
    "codemotion",
    "novara",
    "php",
    "wordpress",
    "linux",
    "jdk",
    "arm",
    "ram",
    "pi",
];

const QUERY_FALLBACK_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "into", "that", "this", "over", "under", "very", "more",
    "mood", "scene", "shot", "video", "clip", "image", "close", "view", "person", "people", "in",
    "on", "at", "to", "of", "by", "as", "is", "or", "an", "a",
];

const QUERY_FILLER_TOKENS: &[&str] = &[
    "a", "an", "the", "with", "their", "that", "while", "showing", "looking", "pointing",
    "front", "near", "down", "into", "on", "in", "at", "of", "to", "by", "is", "are", "its",
    "very", "through", "from", "over", "under", "and", "for", "nearby", "placement", "contrast",
    "consumption", "observer", "various", "concept", "symbolizing", "animation", "effect",
    "infrastructure", "building", "structure", "environment",
];

const BANNED_IMPACT_WORDS: &[&str] = &[
    "grazie", "ciao", "benvenuti", "buongiorno", "buonasera", "andata", "esattamente", "allora",
    "quindi", "ok", "si", "sì", "no", "una", "parola",
];

const VAGUE_SINGLE_IMPACT_WORDS: &[&str] = &[
    "macchina", "mancante", "cosa", "modo", "punto", "parte", "sistema", "struttura", "tipo",
    "fatto", "qualcosa", "esempio", "livello",
];

const DANGLING_STATEMENT_ENDINGS: &[&str] = &[
    "il", "lo", "la", "i", "gli", "le", "un", "uno", "una", "di", "a", "da", "in", "con", "su",
    "per", "tra", "fra", "del", "della", "dei", "degli", "delle", "al", "alla", "nel", "nella",
    "sul", "sulla", "che", "cui", "quale", "e", "ed", "o", "ma", "però", "se", "molto", "meno",
    "più", "appunto", "proprio", "solo", "anche", "quando", "dove", "come", "questo", "quello",
];

const BROKEN_STATEMENT_STARTS: &[&str] = &["modo", "quanto", "cui", "quale"];

const BROKEN_STATEMENT_PREFIXES: &[&str] = &[
    "in quanto ",
    "in modo ",
    "per cui ",
    "che è ",
    "che sono ",
    "e quindi ",
    "in un ",
    "in una ",
    "per poter ",
    "dal punto ",
];

const CLOSING_GREETING_TOKENS: &[&str] = &[
    "grazie",
    "arrivederci",
    "ciao",
    "benvenuti",
    "buongiorno",
    "buonasera",
    "presto",
    "saluti",
    "thanks",
    "thank",
    "bye",
    "goodbye",
    "welcome",
];

/// Verifica che un estratto StrongAnswer sia un'affermazione completa e sostanziale (non un frammento, una domanda o un saluto).
pub fn is_valid_strong_answer(spoken_excerpt: &str, start: f64, video_duration: f64) -> bool {
    let trimmed = spoken_excerpt.trim();
    if trimmed.is_empty() || trimmed.ends_with('?') || trimmed.ends_with(',') {
        return false;
    }
    let lower = trimmed.to_lowercase();
    if BROKEN_STATEMENT_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }
    if video_duration > 40.0 && start < 15.0 {
        return false;
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(normalize_match_token)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() < 3 {
        return false;
    }
    if CLOSING_GREETING_TOKENS.contains(&tokens[0].as_str()) {
        return false;
    }
    if BROKEN_STATEMENT_STARTS.contains(&tokens[0].as_str()) {
        return false;
    }
    if tokens
        .last()
        .map(|last| DANGLING_STATEMENT_ENDINGS.contains(&last.as_str()))
        .unwrap_or(true)
    {
        return false;
    }
    if video_duration > 20.0
        && start >= (video_duration - 10.0)
        && tokens
            .iter()
            .any(|t| CLOSING_GREETING_TOKENS.contains(&t.as_str()))
    {
        return false;
    }
    true
}

#[derive(Debug, Clone, PartialEq)]
pub struct NumberedLine {
    pub id: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NarrativeBeat {
    pub start: f64,
    pub end: f64,
    pub spoken_excerpt: String,
    pub role: EditorialRole,
    pub emotion: String,
    pub visual_idea: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DramaturgyAnalysis {
    pub theme: String,
    pub tone: String,
    pub beats: Vec<NarrativeBeat>,
}

#[derive(Debug, Clone)]
pub struct VideoShotSpec {
    pub beat_index: usize,
    pub visual_brief: String,
    pub queries: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectorDensity {
    #[default]
    Balanced,
    Rich,
}

pub struct DirectorOptions<'a> {
    pub inga_url: Option<&'a str>,
    pub inga_bin: Option<&'a str>,
    pub llm_model: &'a str,
    pub think_budget: usize,
    pub min_duration: f64,
    pub max_duration: f64,
    pub min_gap: f64,
    pub max_broll_ratio: f64,
    pub slide_style: SlideStyle,
    pub density: DirectorDensity,
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]")
}

fn invoke_director_http(
    prompt: &str,
    schema: &Value,
    inga_url: &str,
    llm_model: &str,
    think_budget: usize,
    temp: f64,
) -> Result<String> {
    let endpoint = format!("{}/api/chat", inga_url.trim_end_matches('/'));
    let mut payload = json!({
        "model": llm_model,
        "stream": false,
        "think": think_budget > 0,
        "format": schema,
        "options": { "temperature": temp, "repeat_penalty": 1.15 },
        "messages": [
            { "role": "system", "content": DIRECTOR_SYSTEM_PROMPT },
            { "role": "user", "content": prompt }
        ]
    });
    if think_budget > 0 {
        payload["options"]["thinking_budget"] = json!(think_budget);
    }

    let mut builder = Client::builder().timeout(Duration::from_secs(240));
    if is_loopback_url(&endpoint) {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .context("Errore creazione client HTTP per Regista Inga")?;

    let resp = client.post(&endpoint).json(&payload).send().map_err(|err| {
        if err.is_connect() {
            anyhow::anyhow!(
                "Impossibile connettersi a Inga su {}. Assicurati che `inga serve` sia avviato oppure ometti INGA_URL.",
                inga_url
            )
        } else {
            anyhow::anyhow!("Errore HTTP durante la chiamata al Regista Inga: {err}")
        }
    })?;

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().unwrap_or_default();
        bail!("Inga server ha restituito HTTP {}: {}", status, text);
    }

    let body: Value = resp
        .json()
        .context("Risposta Inga non è un JSON valido")?;
    let content = body
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .context("Risposta Regista Inga inattesa: campo message.content mancante")?;
    Ok(content.to_string())
}

fn invoke_director_cli(
    prompt: &str,
    schema: &Value,
    inga_bin: Option<&str>,
    llm_model: &str,
    think_budget: usize,
    temp: f64,
    max_tokens: usize,
) -> Result<String> {
    let bin_path = resolve_inga_bin(inga_bin)?;
    let schema_str =
        serde_json::to_string(schema).context("Errore serializzazione JSON Schema Regista")?;
    let temp_str = format!("{temp:.2}");
    let max_tok_str = max_tokens.to_string();
    let budget_str = think_budget.to_string();
    let ctx_str = if prompt.len() < 8000 { "4096" } else { "8192" };

    let mut cmd = Command::new(&bin_path);
    cmd.arg("run").arg(llm_model).args([
        "--system",
        DIRECTOR_SYSTEM_PROMPT,
        "-p",
        prompt,
        "--json-schema",
        &schema_str,
        "--temp",
        &temp_str,
        "--repeat-penalty",
        "1.15",
        "-n",
        &max_tok_str,
        "--ctx",
        ctx_str,
    ]);

    if think_budget > 0 {
        cmd.args(["--think", "on", "--reasoning-budget", &budget_str]);
    } else {
        cmd.args(["--think", "off"]);
    }

    let output = cmd
        .output()
        .with_context(|| format!("Impossibile avviare {}", bin_path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("inga run (Regista) ha fallito: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "inga run (Regista) ha restituito output vuoto: {}",
            stderr.trim()
        );
    }
    Ok(stdout)
}

fn call_director_llm(
    prompt: &str,
    schema: &Value,
    options: &DirectorOptions<'_>,
    think_budget: usize,
    temp: f64,
    max_tokens: usize,
) -> Result<Value> {
    let raw = match options.inga_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => {
            invoke_director_http(prompt, schema, url, options.llm_model, think_budget, temp)?
        }
        None => invoke_director_cli(
            prompt,
            schema,
            options.inga_bin,
            options.llm_model,
            think_budget,
            temp,
            max_tokens,
        )?,
    };
    extract_json_payload(&raw)
}

pub fn build_numbered_lines(transcript: &Transcript) -> Vec<NumberedLine> {
    let mut lines = Vec::new();
    let mut cur_start: Option<f64> = None;
    let mut cur_end = 0.0f64;
    let mut cur_text = String::new();

    for seg in &transcript.segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(start) = cur_start {
            let can_merge = (seg.start - cur_end) <= 1.0
                && (seg.end - start) <= 10.0
                && (cur_text.len() + 1 + text.len()) <= 180
                && !cur_text.ends_with('.')
                && !cur_text.ends_with('?')
                && !cur_text.ends_with('!');
            if can_merge {
                cur_end = seg.end.max(cur_end);
                cur_text.push(' ');
                cur_text.push_str(text);
                continue;
            }
            lines.push(NumberedLine {
                id: lines.len(),
                start: round3(start),
                end: round3(cur_end),
                text: cur_text.clone(),
            });
        }
        cur_start = Some(seg.start);
        cur_end = seg.end;
        cur_text = text.to_string();
    }

    if let Some(start) = cur_start {
        lines.push(NumberedLine {
            id: lines.len(),
            start: round3(start),
            end: round3(cur_end),
            text: cur_text,
        });
    }

    lines
}

pub fn partition_into_acts(lines: &[NumberedLine], video_duration: f64) -> Vec<(usize, usize)> {
    if lines.is_empty() {
        return Vec::new();
    }
    let num_acts = if video_duration <= 90.0 {
        1usize
    } else {
        ((video_duration / 70.0).round() as usize).clamp(2, 4)
    };
    let effective_acts = num_acts.min(lines.len());
    if effective_acts <= 1 {
        return vec![(0, lines.len() - 1)];
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start_idx = 0usize;
    for act in 0..effective_acts {
        let remaining_acts = effective_acts - act;
        let remaining_lines = lines.len() - start_idx;
        if act + 1 == effective_acts {
            ranges.push((start_idx, lines.len() - 1));
            break;
        }

        let cutoff_time = ((act + 1) as f64) * (video_duration / effective_acts as f64);
        let max_end = lines.len() - remaining_acts;
        let mut end_idx = start_idx;
        for idx in start_idx..=max_end {
            end_idx = idx;
            if idx + 1 < lines.len() && lines[idx + 1].start >= cutoff_time {
                break;
            }
        }
        if end_idx >= start_idx && remaining_lines >= remaining_acts {
            ranges.push((start_idx, end_idx));
            start_idx = end_idx + 1;
        }
    }

    if ranges.len() != effective_acts || ranges.iter().any(|(s, e)| s > e) {
        let mut even = Vec::new();
        let base = lines.len() / effective_acts;
        let rem = lines.len() % effective_acts;
        let mut cur = 0usize;
        for act in 0..effective_acts {
            let len = base + usize::from(act < rem);
            if len > 0 {
                even.push((cur, cur + len - 1));
                cur += len;
            }
        }
        return even;
    }

    ranges
}

pub fn pass1_act_schema(min_id: usize, max_id: usize) -> Value {
    pass1_act_schema_with_density(min_id, max_id, DirectorDensity::Balanced)
}

pub fn pass1_act_schema_with_density(
    min_id: usize,
    max_id: usize,
    density: DirectorDensity,
) -> Value {
    let hi = max_id.max(min_id);
    let (v_min, v_max, s_min, s_max, i_min, i_max) = match density {
        DirectorDensity::Balanced => (2usize, 3usize, 0usize, 2usize, 0usize, 2usize),
        DirectorDensity::Rich => (4usize, 5usize, 1usize, 3usize, 1usize, 3usize),
    };
    json!({
        "type": "object",
        "properties": {
            "theme": { "type": "string", "maxLength": 120 },
            "tone": { "type": "string", "maxLength": 80 },
            "video_scenes": {
                "type": "array",
                "minItems": v_min,
                "maxItems": v_max,
                "items": {
                    "type": "object",
                    "properties": {
                        "line_id": { "type": "integer", "minimum": min_id, "maximum": hi },
                        "role": { "type": "string", "enum": ["allusion", "emotion", "contrast"] },
                        "emotion": { "type": "string", "maxLength": 36 },
                        "visual_idea": { "type": "string", "maxLength": 150 }
                    },
                    "required": ["line_id", "role", "emotion", "visual_idea"],
                    "additionalProperties": false
                }
            },
            "strong_answer": {
                "type": "array",
                "minItems": s_min,
                "maxItems": s_max,
                "items": {
                    "type": "object",
                    "properties": {
                        "line_id": { "type": "integer", "minimum": min_id, "maximum": hi },
                        "spoken_excerpt": { "type": "string", "maxLength": 160 },
                        "emotion": { "type": "string", "maxLength": 36 }
                    },
                    "required": ["line_id", "spoken_excerpt", "emotion"],
                    "additionalProperties": false
                }
            },
            "impact_word": {
                "type": "array",
                "minItems": i_min,
                "maxItems": i_max,
                "items": {
                    "type": "object",
                    "properties": {
                        "line_id": { "type": "integer", "minimum": min_id, "maximum": hi },
                        "word": { "type": "string", "maxLength": 54 },
                        "emotion": { "type": "string", "maxLength": 36 }
                    },
                    "required": ["line_id", "word", "emotion"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["theme", "tone", "video_scenes", "strong_answer", "impact_word"],
        "additionalProperties": false
    })
}

pub fn pass2_video_shots_schema(num_video_beats: usize) -> Value {
    let n = num_video_beats.max(1);
    json!({
        "type": "object",
        "properties": {
            "shots": {
                "type": "array",
                "minItems": n,
                "maxItems": n,
                "items": {
                    "type": "object",
                    "properties": {
                        "beat_index": { "type": "integer", "minimum": 0, "maximum": n.saturating_sub(1) },
                        "visual_brief": { "type": "string", "maxLength": 180 },
                        "queries": {
                            "type": "array",
                            "minItems": 2,
                            "maxItems": 3,
                            "items": { "type": "string", "maxLength": 60 }
                        }
                    },
                    "required": ["beat_index", "visual_brief", "queries"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["shots"],
        "additionalProperties": false
    })
}

fn build_act_pass1_prompt(
    act_num: usize,
    total_acts: usize,
    act_lines: &[NumberedLine],
    lang: &str,
    density: DirectorDensity,
) -> String {
    let min_id = act_lines.first().map(|l| l.id).unwrap_or(0);
    let max_id = act_lines.last().map(|l| l.id).unwrap_or(min_id);
    let lines_text: String = act_lines
        .iter()
        .map(|l| format!("[L{}] {}", l.id, l.text))
        .collect::<Vec<_>>()
        .join("\n");

    let opening_hint = if act_num == 1 && act_lines.len() > 2 {
        format!("(evita i saluti iniziali come L{min_id} se possibile)")
    } else {
        String::new()
    };
    let closing_hint = if act_num == total_acts && act_lines.len() > 2 {
        format!("(ignora saluti/ringraziamenti finali come L{max_id})")
    } else {
        String::new()
    };
    let scene_hints = [opening_hint.as_str(), closing_hint.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    let (v_range, s_range, i_range, spacing_hint, retention_hint) = match density {
        DirectorDensity::Balanced => (
            "2-3",
            "0-2",
            "0-2",
            "distanzia le `video_scenes` di almeno 2 righe l'una dall'altra così tutto l'Atto ha B-roll senza vuoti",
            "",
        ),
        DirectorDensity::Rich => (
            "4-5",
            "1-3",
            "1-3",
            "distribuisci i momenti su TUTTE le righe dello speaker nell'Atto così da avere circa 1 momento visivo ogni 8-10 secondi senza vuoti lunghi (> 12s)",
            "\n         - RITMO HIGH-RETENTION: punta ad arricchire l'Atto con continuità alternando scene video, card scure di concetto e slide bianche lungo l'intero arco temporale.",
        ),
    };

    format!(
        "Sei un regista YouTube di altissima qualità. Analizza questo segmento (Atto {act_num} di {total_acts}, lingua '{lang}').\n\
         Il tuo compito NON è illustrare letteralmente i sostantivi tecnici, ma tradurre il SOTTOTESTO in emozioni, allusioni visive, contrasti e risposte forti.\n\n\
         Compila il JSON scegliendo gli ID riga ESATTI tra {min_id} e {max_id}:\n\
         - IMPORTANTE: usa `line_id` DIVERSI tra `video_scenes`, `strong_answer` e `impact_word` (non riutilizzare mai lo stesso `line_id` tra categorie diverse, e {spacing_hint}).{retention_hint}\n\
         1) `video_scenes` ({v_range} scene ben distribuite nell'Atto {scene_hints}):\n\
            - Scegli {v_range} righe distanziate tra loro nell'Atto in cui lo speaker spiega un concetto concreto (evita brevi domande dell'intervistatore, saluti e vuoti lunghi senza B-roll).\n\
            - `visual_idea`: metafora visiva sobria, realistica e filmabile in stock video, coerente con il tono e il tema del parlato \
              (es. lavoro al banco, ingranaggi di precisione, flussi di dati o traffico, grafici/indicatori, contrasto di scala tra strumento compatto e grande infrastruttura). \
              VIETATO usare nomi di marchi, software, linguaggi o città. \
              VIETATO inventare giochi di parole letterali o scene bizzarre/surreali sconnesse dal contesto (es. MAI trasformare 'macchina' in automobili, camion dei pompieri o auto in fiamme, né cibo o rovine abbandonate se il parlato è tecnico e pacato). \
              Varietà visiva: evita di ripetere lo stesso cliché (es. 'persona in una stanza deserta/vuota') in più scene.
            - `role`: varia il ruolo in base al testo: usa 'emotion' per momenti esplicativi o di atmosfera, 'allusion' per metafore visive, e 'contrast' SOLO quando lo speaker contrappone esplicitamente due opposti (es. piccolo vs grande, lento vs veloce, prototipo vs produzione), evitando di mettere sempre 'contrast'.
            - `emotion`: atmosfera emotiva reale (es. 'tensione', 'curiosità', 'precisione', 'fatica', 'chiarezza', 'slancio'), MAI ripetere 'allusion'/'emotion'/'contrast'.\n\
         2) `strong_answer` ({s_range} elementi — SLIDE BIANCA parola-per-parola {closing_hint}):\n\
            - Scegli singole affermazioni COMPLETE e autonome dello speaker che calcano una tesi, un confronto o un verdetto netto (es. 'Sicuramente è più efficiente PHP', 'In produzione serve una macchina più carrozzata').\n\
            - Copia la frase o proposizione COMPLETA da `[L{{line_id}}]` (mai frammenti troncati a metà o su una virgola, mai subordinate spezzate che iniziano con 'in quanto...', 'in modo che...', 'per cui...', mai domande con '?', mai saluti/ringraziamenti).\n\
         3) `impact_word` ({i_range} elementi — CARD SCURA di concetto chiave):\n\
            - Nel campo `word` scrivi una **frase breve di 2-5 parole di senso compiuto** che calca il concetto chiave pronunciato in `[L{{line_id}}]` (es. 'Macchina con risorse limitate', 'Nessuna distro server', 'PHP più efficiente').\n\
            - MAI mettere una singola parola generica o isolata senza senso (come 'macchina', 'mancante', 'cosa', 'modo') e MAI saluti.\n\n\
         Righe dell'Atto {act_num}:\n{lines_text}"
    )
}

fn build_pass2_prompt(
    analysis: &DramaturgyAnalysis,
    video_beats: &[(usize, &NarrativeBeat)],
    previous_briefs: &[String],
) -> String {
    let items: Vec<Value> = video_beats
        .iter()
        .map(|(beat_idx, b)| {
            json!({
                "beat_index": beat_idx,
                "start": b.start,
                "end": b.end,
                "role": b.role,
                "emotion": b.emotion,
                "spoken_excerpt": b.spoken_excerpt,
                "visual_idea": b.visual_idea
            })
        })
        .collect();
    let payload = serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into());
    let prev_section = if previous_briefs.is_empty() {
        String::new()
    } else {
        format!(
            "\n         Scene già progettate in precedenza (usa soggetti fotografici e ambientazioni DIVERSE): {}\n",
            previous_briefs.join(" | ")
        )
    };

    format!(
        "Sei un direttore della fotografia. Tema: {} | Tono: {}.{prev_section}\n\
         Per CIASCUNO dei {} beat video qui sotto (`beat_index` da 0 a {}), genera:\n\
         - `visual_brief`: 1 frase visiva CONCRETA in INGLESE (soggetto fisico + atmosfera) per la giuria Vision.\n\
         - `queries`: 3 query IN INGLESE per Pixabay video. Ogni query DEVE essere composta da **2 a 3 parole fotografiche concrete** che descrivono riprese reali da telecamera da documentario \
           (es. 'server room', 'developer typing laptop', 'circuit board closeup', 'data center rack', 'electronics workbench', 'computer code monitor', 'network cables lights'). \
           NON frasi complete, senza articoli né congiunzioni.
         Regole obbligatorie:
         - Traduci termini tecnici ambigui italiani come 'macchina' in 'computer', 'server', 'hardware' o 'workstation' (MAI 'car', 'fire engine', 'coffee machine', 'vehicle').
         - Per temi informatici/server preferisci soggetti hardware o di lavoro reali ('circuit board microchip', 'server rack cables', 'developer typing laptop', 'electronics workbench', 'computer hardware cooling', 'code screen monitor'), evitando formule vaghe come 'small device' o 'compact device' che portano a smartphone generici o mini-ventilatori.
         - VIETATO usare parole astratte/editoriali nelle query ('contrast', 'nearby', 'placement', 'consumption', 'observer', 'transformation', 'growth', 'animation', 'real time') e VIETATO usare termini generici non informatici come 'infrastructure', 'building', 'structure', 'environment' (che portano a dighe, ciminiere o cantieri): se il tema è IT/server/codice resta su soggetti concreti come 'server rack cables', 'data center lights', 'computer code monitor', 'developer typing laptop', 'circuit board microchip', 'electronics workbench', 'network switch cables', e VIETATO chiedere grafiche 3D, icone, lucchetti, codici Matrix o timer.
         - Tutte le scene devono essere coerenti con lo stesso documentario cinematografico sul tema del video (evita ponti, nuvole temporali, formule vaghe come 'small machine' o 'empty room', o soggetti casuali).
         - VIETATO usare nomi di linguaggi di programmazione, software, marchi o città.\n\
         Non saltare nessun `beat_index`. Rispondi SOLO con JSON schema `shots`.\n\n\
         Beat video:\n{payload}",
        analysis.theme,
        analysis.tone,
        video_beats.len(),
        video_beats.len().saturating_sub(1)
    )
}

fn normalize_match_token(raw: &str) -> String {
    raw.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub fn align_text_to_words(
    transcript: &Transcript,
    target_text: &str,
    hint_start: f64,
    max_duration: f64,
) -> Option<(f64, f64, String)> {
    let all_words: Vec<&WordTimestamp> = transcript
        .segments
        .iter()
        .flat_map(|s| s.words.iter())
        .filter(|w| !w.word.trim().is_empty())
        .collect();
    if all_words.is_empty() {
        return None;
    }

    let mut target_tokens: Vec<String> = target_text
        .split_whitespace()
        .map(normalize_match_token)
        .filter(|t| t.chars().count() >= 3)
        .take(6)
        .collect();
    if target_tokens.is_empty() {
        target_tokens = target_text
            .split_whitespace()
            .map(normalize_match_token)
            .filter(|t| !t.is_empty())
            .take(4)
            .collect();
    }
    if target_tokens.is_empty() {
        return None;
    }

    let word_norms: Vec<String> = all_words
        .iter()
        .map(|w| normalize_match_token(&w.word))
        .collect();

    if target_tokens.len() == 1 {
        let needle = &target_tokens[0];
        let mut best: Option<(i64, usize)> = None;
        for (i, wn) in word_norms.iter().enumerate() {
            let exact = wn == needle;
            let prefix = !exact
                && wn.chars().count() >= 4
                && needle.chars().count() >= 4
                && (wn.starts_with(needle.as_str()) || needle.starts_with(wn.as_str()));
            if !exact && !prefix {
                continue;
            }
            let dist_ms = ((all_words[i].start - hint_start).abs() * 1000.0).round() as i64;
            let score = (if exact { 200_000 } else { 100_000 }) - dist_ms;
            if best.map(|(bs, _)| score > bs).unwrap_or(true) {
                best = Some((score, i));
            }
        }
        let (_, idx) = best?;
        let s = round3(all_words[idx].start.max(0.0));
        let e = round3((s + max_duration.min(1.5)).max(all_words[idx].end));
        return Some((s, e, all_words[idx].word.trim().to_string()));
    }

    let mut best_span: Option<(i64, usize, usize)> = None;
    for i in 0..all_words.len() {
        let first_match = target_tokens[..target_tokens.len().min(3)]
            .iter()
            .any(|t| !word_norms[i].is_empty() && word_norms[i] == *t);
        if !first_match {
            continue;
        }

        let start_t = all_words[i].start;
        let mut matched_targets: HashSet<usize> = HashSet::new();
        let mut last_match_j = i;

        for j in i..all_words.len().min(i + 18) {
            if all_words[j].end - start_t > max_duration + 0.4 {
                break;
            }
            let wn = &word_norms[j];
            if let Some(t_idx) = target_tokens.iter().position(|t| *t == *wn) {
                if matched_targets.insert(t_idx) {
                    last_match_j = j;
                }
            }
        }

        if matched_targets.len() < 2 {
            continue;
        }

        let mut end_j = last_match_j;
        let mut punct_end: Option<usize> = None;
        for j in (last_match_j + 1)..all_words.len().min(i + 18) {
            if all_words[j].end - start_t > max_duration {
                break;
            }
            let raw = all_words[j].word.trim();
            if let Some(prev_gap) = all_words.get(j).map(|w| w.start - all_words[j - 1].end) {
                if prev_gap > 0.65 {
                    break;
                }
            }
            end_j = j;
            if raw.ends_with('.') || raw.ends_with('!') || raw.ends_with(',') {
                punct_end = Some(j);
                if raw.ends_with('.') || raw.ends_with('!') {
                    break;
                }
            }
        }
        if let Some(pe) = punct_end {
            end_j = pe;
        } else if all_words[end_j].end - start_t > max_duration {
            end_j = last_match_j;
        }

        let dist_ms = ((start_t - hint_start).abs() * 1000.0).round() as i64;
        let score = (matched_targets.len() as i64) * 100_000 - dist_ms;
        if best_span.map(|(bs, _, _)| score > bs).unwrap_or(true) {
            best_span = Some((score, i, end_j));
        }
    }

    let (_, s_idx, e_idx) = best_span?;
    let mut s_word_idx = s_idx;
    // Include short leading spoken filler (e.g. "Allora," or "È") if target_text began with it.
    if s_word_idx > 0 && target_text.trim().to_lowercase().starts_with(&word_norms[s_word_idx - 1])
    {
        if all_words[e_idx].end - all_words[s_word_idx - 1].start <= max_duration {
            s_word_idx -= 1;
        }
    }

    let start = round3(all_words[s_word_idx].start.max(0.0));
    let mut end = round3(all_words[e_idx].end.min(start + max_duration));
    if end <= start + 0.4 {
        end = round3(start + 1.0);
    }
    let phrase = all_words[s_word_idx..=e_idx]
        .iter()
        .map(|w| w.word.trim())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    Some((start, end, phrase))
}

/// Allinea una frase target a una proposizione parlata completa evitando troncamenti a metà frase o su virgole.
pub fn align_complete_statement(
    transcript: &Transcript,
    target_text: &str,
    hint_start: f64,
    max_duration: f64,
) -> Option<(f64, f64, String)> {
    let all_words: Vec<&WordTimestamp> = transcript
        .segments
        .iter()
        .flat_map(|s| s.words.iter())
        .filter(|w| !w.word.trim().is_empty())
        .collect();
    if all_words.is_empty() {
        return None;
    }

    let mut target_tokens: Vec<String> = target_text
        .split_whitespace()
        .map(normalize_match_token)
        .filter(|t| t.chars().count() >= 3)
        .take(8)
        .collect();
    if target_tokens.len() < 2 {
        target_tokens = target_text
            .split_whitespace()
            .map(normalize_match_token)
            .filter(|t| !t.is_empty())
            .take(8)
            .collect();
    }
    if target_tokens.len() < 2 {
        return None;
    }

    let word_norms: Vec<String> = all_words
        .iter()
        .map(|w| normalize_match_token(&w.word))
        .collect();

    let mut best_anchor: Option<(i64, usize, usize)> = None;
    for i in 0..all_words.len() {
        let first_match = target_tokens[..target_tokens.len().min(3)]
            .iter()
            .any(|t| !word_norms[i].is_empty() && word_norms[i] == *t);
        if !first_match {
            continue;
        }

        let start_t = all_words[i].start;
        let mut matched_targets: HashSet<usize> = HashSet::new();
        let mut last_match_j = i;

        for j in i..all_words.len().min(i + 22) {
            if all_words[j].end - start_t > max_duration + 0.4 {
                break;
            }
            let wn = &word_norms[j];
            if let Some(t_idx) = target_tokens.iter().position(|t| *t == *wn) {
                if matched_targets.insert(t_idx) {
                    last_match_j = j;
                }
            }
        }

        if matched_targets.len() < 2 {
            continue;
        }

        let dist_ms = ((start_t - hint_start).abs() * 1000.0).round() as i64;
        let score = (matched_targets.len() as i64) * 100_000 - dist_ms;
        if best_anchor.map(|(bs, _, _)| score > bs).unwrap_or(true) {
            best_anchor = Some((score, i, last_match_j));
        }
    }

    let (_, mut s_idx, last_match_j) = best_anchor?;

    // Expand left up to 10 words to recover clause/sentence start without crossing sentence breaks or long pauses.
    for _ in 0..10 {
        if s_idx == 0 {
            break;
        }
        let prev_raw = all_words[s_idx - 1].word.trim();
        if prev_raw.ends_with('.') || prev_raw.ends_with('!') || prev_raw.ends_with('?') {
            break;
        }
        let gap = all_words[s_idx].start - all_words[s_idx - 1].end;
        if gap > 0.40 {
            break;
        }
        if all_words[last_match_j].end - all_words[s_idx - 1].start > max_duration {
            break;
        }
        s_idx -= 1;
    }

    // If we still start on a broken fragment token (e.g. "modo"), step left one more time if within duration.
    if BROKEN_STATEMENT_STARTS.contains(&word_norms[s_idx].as_str()) && s_idx > 0 {
        let prev_raw = all_words[s_idx - 1].word.trim();
        let gap = all_words[s_idx].start - all_words[s_idx - 1].end;
        if !prev_raw.ends_with('.')
            && !prev_raw.ends_with('!')
            && !prev_raw.ends_with('?')
            && gap <= 0.45
            && (all_words[last_match_j].end - all_words[s_idx - 1].start) <= max_duration
        {
            s_idx -= 1;
        }
    }

    let starts_with_broken_prefix = |idx: usize| -> bool {
        let end_probe = (idx + 3).min(all_words.len());
        let sample = all_words[idx..end_probe]
            .iter()
            .map(|w| w.word.trim().to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        BROKEN_STATEMENT_PREFIXES
            .iter()
            .any(|prefix| sample.starts_with(prefix))
    };

    if starts_with_broken_prefix(s_idx) {
        for _ in 0..6 {
            if s_idx == 0 {
                break;
            }
            let prev_raw = all_words[s_idx - 1].word.trim();
            if prev_raw.ends_with('.') || prev_raw.ends_with('!') || prev_raw.ends_with('?') {
                break;
            }
            let gap = all_words[s_idx].start - all_words[s_idx - 1].end;
            if gap > 0.55 {
                break;
            }
            if all_words[last_match_j].end - all_words[s_idx - 1].start > max_duration {
                break;
            }
            s_idx -= 1;
            if !starts_with_broken_prefix(s_idx) {
                break;
            }
        }
    }

    let start_t = all_words[s_idx].start;
    let mut sentence_end: Option<usize> = None;
    let mut pause_end: Option<usize> = None;
    let mut comma_end: Option<usize> = None;

    for j in last_match_j..all_words.len().min(s_idx + 24) {
        if all_words[j].end - start_t > max_duration {
            break;
        }
        let raw = all_words[j].word.trim();
        let norm = &word_norms[j];
        let word_count = j - s_idx + 1;

        if (raw.ends_with('.') || raw.ends_with('!')) && word_count >= 3 {
            sentence_end = Some(j);
            break;
        }
        if pause_end.is_none()
            && word_count >= 3
            && !DANGLING_STATEMENT_ENDINGS.contains(&norm.as_str())
        {
            let next_gap = all_words
                .get(j + 1)
                .map(|nw| nw.start - all_words[j].end)
                .unwrap_or(1.0);
            if next_gap > 0.55 {
                pause_end = Some(j);
            }
        }
        if raw.ends_with(',')
            && word_count >= 4
            && !DANGLING_STATEMENT_ENDINGS.contains(&norm.as_str())
        {
            comma_end = Some(j);
        }
    }

    let end_j = sentence_end.or(pause_end).or(comma_end).or_else(|| {
        let wc = last_match_j.saturating_sub(s_idx) + 1;
        let next_gap = all_words
            .get(last_match_j + 1)
            .map(|nw| nw.start - all_words[last_match_j].end)
            .unwrap_or(1.0);
        if wc >= 4
            && next_gap >= 0.25
            && !DANGLING_STATEMENT_ENDINGS.contains(&word_norms[last_match_j].as_str())
        {
            Some(last_match_j)
        } else {
            None
        }
    })?;

    if BROKEN_STATEMENT_STARTS.contains(&word_norms[s_idx].as_str())
        || starts_with_broken_prefix(s_idx)
        || DANGLING_STATEMENT_ENDINGS.contains(&word_norms[end_j].as_str())
    {
        return None;
    }

    let mut words_out: Vec<String> = all_words[s_idx..=end_j]
        .iter()
        .map(|w| w.word.trim().to_string())
        .filter(|w| !w.is_empty())
        .collect();
    if words_out.len() < 3 {
        return None;
    }
    if let Some(last) = words_out.last_mut() {
        if last.ends_with(',') {
            last.pop();
        }
    }
    let phrase = words_out.join(" ");
    let start = round3(all_words[s_idx].start.max(0.0));
    let mut end = round3(all_words[end_j].end.min(start + max_duration));
    if end <= start + 0.4 {
        end = round3(start + 1.0);
    }
    Some((start, end, phrase))
}

pub fn clean_impact_word(raw_word: &str, spoken_excerpt: &str) -> Option<String> {
    if spoken_excerpt.trim().ends_with('?') {
        return None;
    }

    let trimmed = raw_word.trim();
    if trimmed.is_empty() {
        return None;
    }

    let quote_re =
        Regex::new(r#"(?:^|\s)['"“«]([A-Za-zÀ-ÖØ-öø-ÿ0-9.,!?\- ]{1,54})['"”»](?:\s|$|[.,!?])"#)
            .expect("valid regex");
    let candidate_owned = if let Some(caps) = quote_re.captures(trimmed) {
        caps[1].trim().to_string()
    } else {
        let mut s = trimmed.to_string();
        for prefix in [
            "una parola nera",
            "parola nera",
            "una parola",
            "parola",
            "slide scura",
            "slide",
        ] {
            let lower = s.to_ascii_lowercase();
            if lower.starts_with(prefix) {
                s = s[prefix.len()..].trim().to_string();
                break;
            }
        }
        s
    };

    let mut words: Vec<String> = candidate_owned
        .split_whitespace()
        .take(5)
        .map(|w| {
            w.trim_matches(|c: char| matches!(c, '\'' | '"' | '“' | '”' | '«' | '»' | ':' | ';'))
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if let Some(last) = words.last_mut() {
        *last = last
            .trim_end_matches(|c: char| matches!(c, ',' | ';' | ':'))
            .to_string();
        if last.is_empty() {
            words.pop();
        }
    }
    if words.is_empty() {
        return None;
    }

    let all_banned = words.iter().all(|w| {
        let norm = w
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        norm.is_empty() || BANNED_IMPACT_WORDS.contains(&norm.as_str())
    });
    if all_banned {
        return None;
    }

    let first_norm = words[0]
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    if BANNED_IMPACT_WORDS.contains(&first_norm.as_str()) {
        return None;
    }

    if words.len() == 1 && VAGUE_SINGLE_IMPACT_WORDS.contains(&first_norm.as_str()) {
        return None;
    }

    let mut joined = words.join(" ");
    if words.len() >= 2 {
        let mut chars = joined.chars();
        if let Some(first_ch) = chars.next() {
            if first_ch.is_lowercase() {
                joined = format!("{}{}", first_ch.to_uppercase(), chars.as_str());
            }
        }
    }

    Some(joined)
}

pub fn curate_dramaturgy_beats(
    beats: Vec<NarrativeBeat>,
    video_duration: f64,
    min_gap: f64,
) -> Vec<NarrativeBeat> {
    curate_dramaturgy_beats_with_density(beats, video_duration, min_gap, DirectorDensity::Balanced)
}

pub fn curate_dramaturgy_beats_with_density(
    mut beats: Vec<NarrativeBeat>,
    video_duration: f64,
    min_gap: f64,
    density: DirectorDensity,
) -> Vec<NarrativeBeat> {
    if beats.is_empty() || video_duration <= 0.0 {
        return Vec::new();
    }

    beats.sort_by(|a, b| a.start.total_cmp(&b.start));

    let role_priority = |r: EditorialRole| -> u8 {
        match r {
            EditorialRole::StrongAnswer => 3,
            EditorialRole::ImpactWord => 2,
            _ => 1,
        }
    };

    let mut prelim: Vec<NarrativeBeat> = Vec::new();

    for mut b in beats {
        b.start = round3(b.start.clamp(0.0, video_duration));
        b.end = round3(b.end.clamp(0.0, video_duration));
        if b.end <= b.start {
            continue;
        }
        if b.role == EditorialRole::StrongAnswer
            && !is_valid_strong_answer(&b.spoken_excerpt, b.start, video_duration)
        {
            continue;
        }
        if b.role == EditorialRole::ImpactWord {
            let Some(clean_w) = clean_impact_word(&b.visual_idea, &b.spoken_excerpt) else {
                continue;
            };
            b.visual_idea = clean_w;
        }

        if let Some(prev) = prelim.last() {
            if b.start < prev.end + min_gap {
                if role_priority(b.role) > role_priority(prev.role) {
                    prelim.pop();
                    prelim.push(b);
                }
                continue;
            }
        }
        prelim.push(b);
    }

    let act1_cutoff = video_duration * 0.30;

    let (max_strong, max_impact) = match density {
        DirectorDensity::Balanced => (
            ((video_duration / 55.0).round() as usize).clamp(2, 5),
            ((video_duration / 65.0).round() as usize).clamp(2, 4),
        ),
        DirectorDensity::Rich => (
            ((video_duration / 30.0).round() as usize).clamp(4, 8),
            ((video_duration / 32.0).round() as usize).clamp(4, 8),
        ),
    };

    let strong_indices: Vec<usize> = prelim
        .iter()
        .enumerate()
        .filter(|(_, b)| b.role == EditorialRole::StrongAnswer)
        .map(|(i, _)| i)
        .collect();
    let mut keep_strong: HashSet<usize> = HashSet::new();
    for &idx in strong_indices
        .iter()
        .rev()
        .filter(|&&i| prelim[i].start >= act1_cutoff)
        .chain(
            strong_indices
                .iter()
                .rev()
                .filter(|&&i| prelim[i].start < act1_cutoff),
        )
        .take(max_strong)
    {
        keep_strong.insert(idx);
    }

    let impact_indices: Vec<usize> = prelim
        .iter()
        .enumerate()
        .filter(|(_, b)| b.role == EditorialRole::ImpactWord)
        .map(|(i, _)| i)
        .collect();
    let mut keep_impact: HashSet<usize> = HashSet::new();
    for &idx in impact_indices
        .iter()
        .rev()
        .filter(|&&i| prelim[i].start >= act1_cutoff)
        .chain(
            impact_indices
                .iter()
                .rev()
                .filter(|&&i| prelim[i].start < act1_cutoff),
        )
        .take(max_impact)
    {
        keep_impact.insert(idx);
    }

    prelim
        .into_iter()
        .enumerate()
        .filter(|(idx, b)| match b.role {
            EditorialRole::StrongAnswer => keep_strong.contains(idx),
            EditorialRole::ImpactWord => keep_impact.contains(idx),
            _ => true,
        })
        .map(|(_, b)| b)
        .collect()
}

fn sanitize_director_queries(cues: &mut [BrollCue]) {
    for cue in cues.iter_mut() {
        if cue.kind != CueKind::Video {
            continue;
        }
        let mut clean: Vec<String> = Vec::new();
        for q in &cue.queries {
            let kept_tokens: Vec<String> = q
                .split(|c: char| !c.is_ascii_alphanumeric())
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| t.len() >= 2)
                .filter(|t| !BAN_RAW_QUERY_TOKENS.contains(&t.as_str()))
                .filter(|t| !QUERY_FILLER_TOKENS.contains(&t.as_str()))
                .take(4)
                .collect();
            if kept_tokens.len() >= 2 {
                let norm = kept_tokens.join(" ");
                if !clean.iter().any(|existing| existing.eq_ignore_ascii_case(&norm)) {
                    clean.push(norm);
                }
            }
        }

        if clean.is_empty() {
            let source_text = if !cue.visual_brief.trim().is_empty() {
                cue.visual_brief.as_str()
            } else {
                cue.concept.as_str()
            };
            let words: Vec<String> = source_text
                .split(|c: char| !c.is_ascii_alphanumeric())
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| t.len() >= 3)
                .filter(|t| !BAN_RAW_QUERY_TOKENS.contains(&t.as_str()))
                .filter(|t| !QUERY_FALLBACK_STOPWORDS.contains(&t.as_str()))
                .filter(|t| !QUERY_FILLER_TOKENS.contains(&t.as_str()))
                .collect();
            for chunk in words.chunks(3) {
                if chunk.len() >= 2 && clean.len() < 3 {
                    clean.push(chunk.join(" "));
                }
            }
            if clean.is_empty() && !words.is_empty() {
                clean.push(words.into_iter().take(3).collect::<Vec<_>>().join(" "));
            }
        }
        cue.queries = clean;
    }
}

#[allow(clippy::too_many_arguments)]
fn find_video_window_in_line(
    cand: &NumberedLine,
    slide_spans: &[(f64, f64)],
    v_spans: &[(f64, f64)],
    min_dur: f64,
    max_dur: f64,
    min_gap: f64,
    min_v_spacing: f64,
    video_duration: f64,
) -> Option<(f64, f64)> {
    let fits = |ws: f64, we: f64| -> bool {
        let dur = we - ws;
        if dur < min_dur - 1e-3 || we > video_duration + 1e-3 {
            return false;
        }
        let collides_slide = slide_spans
            .iter()
            .any(|&(ss, se)| ws < se + min_gap && we + min_gap > ss);
        if collides_slide {
            return false;
        }
        v_spans.iter().all(|&(vs, ve)| {
            (ws - vs).abs() >= min_v_spacing && (ws >= ve + min_gap || we + min_gap <= vs)
        })
    };

    let default_end = round3(
        (cand.start + max_dur)
            .min(cand.end.max(cand.start + min_dur))
            .min(video_duration),
    );
    if fits(cand.start, default_end) {
        return Some((round3(cand.start), default_end));
    }

    if (cand.end - cand.start) < 5.5 {
        return None;
    }

    let mut sub_starts: Vec<f64> = vec![cand.start];
    for &(ss, se) in slide_spans {
        if ss < cand.end && se > cand.start {
            sub_starts.push(se + min_gap);
        }
    }
    for &(vs, ve) in v_spans {
        if vs < cand.end && ve > cand.start {
            sub_starts.push(ve + min_v_spacing.max(min_gap));
        }
    }
    sub_starts.push(cand.start + 4.2);

    for ws in sub_starts {
        let ws = round3(ws.max(cand.start));
        if ws >= cand.end {
            continue;
        }
        let mut we = round3((ws + max_dur).min(cand.end).min(video_duration));
        for &(ss, se) in slide_spans {
            if ss > ws && ss < we + min_gap && se > ws {
                we = we.min(round3(ss - min_gap));
            }
        }
        if fits(ws, we) {
            return Some((ws, we));
        }
    }

    None
}

pub fn analyze_dramaturgy(
    transcript: &Transcript,
    video_duration: f64,
    options: &DirectorOptions<'_>,
) -> Result<DramaturgyAnalysis> {
    let all_lines = build_numbered_lines(transcript);
    let act_ranges = partition_into_acts(&all_lines, video_duration);
    if act_ranges.is_empty() {
        bail!("Trascrizione priva di righe analizzabili.");
    }

    let lang = {
        let l = transcript.language.trim();
        if l.is_empty() {
            "della trascrizione"
        } else {
            l
        }
    };
    let total_acts = act_ranges.len();

    let mut themes = Vec::new();
    let mut tones = Vec::new();
    let mut raw_beats = Vec::new();
    let pass1_max_tokens = if options.density == DirectorDensity::Rich {
        2048
    } else {
        1536
    };
    let impact_dur = if options.density == DirectorDensity::Rich {
        1.9
    } else {
        2.1
    };
    let (primary_v_spacing, fallback_v_spacing) = match options.density {
        DirectorDensity::Rich => (5.0, 3.8),
        DirectorDensity::Balanced => (8.0, 6.0),
    };

    for (act_idx, &(lo, hi)) in act_ranges.iter().enumerate() {
        let act_lines = &all_lines[lo..=hi];
        let min_id = act_lines.first().map(|l| l.id).unwrap_or(0);
        let max_id = act_lines.last().map(|l| l.id).unwrap_or(min_id);
        let schema = pass1_act_schema_with_density(min_id, max_id, options.density);
        let prompt = build_act_pass1_prompt(act_idx + 1, total_acts, act_lines, lang, options.density);
        println!(
            "    [Atto {}/{}] Analisi righe L{}..L{} ({:.1}s-{:.1}s)...",
            act_idx + 1,
            total_acts,
            min_id,
            max_id,
            act_lines.first().map(|l| l.start).unwrap_or(0.0),
            act_lines.last().map(|l| l.end).unwrap_or(video_duration)
        );
        let _ = std::io::stdout().flush();

        let val = call_director_llm(&prompt, &schema, options, options.think_budget, 0.45, pass1_max_tokens)?;
        if let Some(t) = val.get("theme").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            if !themes.iter().any(|x: &String| x.eq_ignore_ascii_case(t)) {
                themes.push(t.to_string());
            }
        }
        if let Some(tn) = val.get("tone").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            if !tones.iter().any(|x: &String| x.eq_ignore_ascii_case(tn)) {
                tones.push(tn.to_string());
            }
        }

        let resolve_line = |line_id: usize| -> &NumberedLine {
            let clamped = line_id.clamp(min_id, max_id);
            all_lines.get(clamped).unwrap_or(&act_lines[0])
        };

        let mut occupied_line_ids: HashSet<usize> = HashSet::new();
        let mut act_slide_spans: Vec<(f64, f64)> = Vec::new();

        if let Some(arr) = val.get("strong_answer").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(obj) = item.as_object() else { continue; };
                let Some(lid) = obj.get("line_id").and_then(|v| v.as_u64()) else { continue; };
                let line = resolve_line(lid as usize);
                let llm_excerpt = obj
                    .get("spoken_excerpt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let target_phrase = if llm_excerpt.is_empty() {
                    line.text.clone()
                } else {
                    llm_excerpt
                };
                let aligned = align_complete_statement(
                    transcript,
                    &target_phrase,
                    line.start,
                    options.max_duration.max(6.0),
                )
                .or_else(|| {
                    if is_valid_strong_answer(&line.text, line.start, video_duration)
                        && (line.end - line.start) <= 6.0
                    {
                        Some((line.start, line.end, line.text.clone()))
                    } else {
                        None
                    }
                });
                let Some((s, e, aligned_text)) = aligned else {
                    continue;
                };

                occupied_line_ids.insert(line.id);
                act_slide_spans.push((s, e));
                raw_beats.push(NarrativeBeat {
                    start: s,
                    end: e,
                    spoken_excerpt: aligned_text.clone(),
                    role: EditorialRole::StrongAnswer,
                    emotion: obj
                        .get("emotion")
                        .and_then(|v| v.as_str())
                        .unwrap_or("chiarezza")
                        .trim()
                        .to_string(),
                    visual_idea: aligned_text,
                });
            }
        }

        if let Some(arr) = val.get("impact_word").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(obj) = item.as_object() else { continue; };
                let Some(lid) = obj.get("line_id").and_then(|v| v.as_u64()) else { continue; };
                let line = resolve_line(lid as usize);
                let raw_word = obj
                    .get("word")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let Some(clean_word) = clean_impact_word(raw_word, &line.text) else {
                    continue;
                };
                if clean_word.split_whitespace().count() < 2 {
                    continue;
                }
                let (s, e, matched_excerpt) =
                    align_text_to_words(transcript, &clean_word, line.start, 2.4)
                        .map(|(ws, _, mw)| {
                            let ws_end = round3((ws + impact_dur).min(video_duration));
                            (ws, ws_end, mw)
                        })
                        .unwrap_or((
                            line.start,
                            round3((line.start + impact_dur).min(video_duration)),
                            line.text.clone(),
                        ));

                let inside_question = transcript.segments.iter().any(|seg| {
                    seg.text.trim().ends_with('?') && s >= seg.start - 0.1 && s <= seg.end + 0.1
                });
                if inside_question {
                    continue;
                }

                occupied_line_ids.insert(line.id);
                act_slide_spans.push((s, e));
                raw_beats.push(NarrativeBeat {
                    start: s,
                    end: e,
                    spoken_excerpt: matched_excerpt,
                    role: EditorialRole::ImpactWord,
                    emotion: obj
                        .get("emotion")
                        .and_then(|v| v.as_str())
                        .unwrap_or("svolta")
                        .trim()
                        .to_string(),
                    visual_idea: clean_word,
                });
            }
        }

        let mut used_video_spans: Vec<(f64, f64)> = Vec::new();
        let try_line_window = |cand: &NumberedLine,
                               occupied: &HashSet<usize>,
                               slide_spans: &[(f64, f64)],
                               v_spans: &[(f64, f64)],
                               min_v_spacing: f64|
         -> Option<(f64, f64)> {
            if cand.text.trim().ends_with('?') {
                return None;
            }
            if (act_idx == 0 && cand.id == min_id)
                || (act_idx + 1 == total_acts && cand.id == max_id)
            {
                return None;
            }
            let allow_subwindow_on_occupied =
                options.density == DirectorDensity::Rich && (cand.end - cand.start) >= 5.5;
            if occupied.contains(&cand.id) && !allow_subwindow_on_occupied {
                return None;
            }
            find_video_window_in_line(
                cand,
                slide_spans,
                v_spans,
                options.min_duration,
                options.max_duration,
                options.min_gap,
                min_v_spacing,
                video_duration,
            )
        };

        if let Some(arr) = val.get("video_scenes").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(obj) = item.as_object() else { continue; };
                let Some(lid) = obj.get("line_id").and_then(|v| v.as_u64()) else { continue; };
                let line = resolve_line(lid as usize);
                let parsed_role = parse_editorial_role(obj.get("role").and_then(|v| v.as_str()));
                let role = match parsed_role {
                    EditorialRole::Allusion | EditorialRole::Emotion | EditorialRole::Contrast => parsed_role,
                    _ => EditorialRole::Allusion,
                };
                let visual_idea = obj
                    .get("visual_idea")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if visual_idea.is_empty() {
                    continue;
                }

                let chosen = if let Some((vs, ve)) = try_line_window(
                    line,
                    &occupied_line_ids,
                    &act_slide_spans,
                    &used_video_spans,
                    primary_v_spacing,
                ) {
                    Some((line, vs, ve))
                } else {
                    let mut candidates: Vec<&NumberedLine> = act_lines.iter().collect();
                    candidates.sort_by_key(|cand| (cand.id as isize - line.id as isize).abs());
                    candidates.into_iter().find_map(|cand| {
                        try_line_window(
                            cand,
                            &occupied_line_ids,
                            &act_slide_spans,
                            &used_video_spans,
                            fallback_v_spacing,
                        )
                        .map(|(vs, ve)| (cand, vs, ve))
                    })
                };

                let Some((chosen_line, v_start, v_end)) = chosen else {
                    continue;
                };
                occupied_line_ids.insert(chosen_line.id);
                used_video_spans.push((v_start, v_end));

                raw_beats.push(NarrativeBeat {
                    start: v_start,
                    end: v_end,
                    spoken_excerpt: chosen_line.text.clone(),
                    role,
                    emotion: obj
                        .get("emotion")
                        .and_then(|v| v.as_str())
                        .unwrap_or("focus")
                        .trim()
                        .to_string(),
                    visual_idea,
                });
            }
        }
    }

    let raw_count = raw_beats.len();
    let beats = curate_dramaturgy_beats_with_density(
        raw_beats,
        video_duration,
        options.min_gap,
        options.density,
    );
    println!("    Beat grezzi: {raw_count} -> beat curati: {}", beats.len());
    if beats.is_empty() {
        bail!("Il Regista (Pass 1) non ha prodotto beat narrativi validi.");
    }

    Ok(DramaturgyAnalysis {
        theme: themes.join(" | "),
        tone: tones.into_iter().next().unwrap_or_else(|| "Professionale".to_string()),
        beats,
    })
}

pub fn design_video_shots(
    analysis: &DramaturgyAnalysis,
    video_beats: &[(usize, &NarrativeBeat)],
    options: &DirectorOptions<'_>,
) -> Result<Vec<VideoShotSpec>> {
    if video_beats.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let mut previous_briefs: Vec<String> = Vec::new();

    for chunk in video_beats.chunks(6) {
        let local_beats: Vec<(usize, &NarrativeBeat)> = chunk
            .iter()
            .enumerate()
            .map(|(local_idx, (_, beat))| (local_idx, *beat))
            .collect();
        let schema = pass2_video_shots_schema(local_beats.len());
        let prompt = build_pass2_prompt(analysis, &local_beats, &previous_briefs);
        let val = call_director_llm(prompt.as_str(), &schema, options, 0, 0.35, 1536)?;
        let arr = val
            .get("shots")
            .and_then(|s| s.as_array())
            .context("Il Regista (Pass 2) non contiene una lista 'shots'.")?;

        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(idx_u64) = obj.get("beat_index").and_then(|v| v.as_u64()) else {
                continue;
            };
            let local_idx = idx_u64 as usize;
            let Some(&(global_beat_index, _)) = chunk.get(local_idx) else {
                continue;
            };
            let visual_brief = obj
                .get("visual_brief")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let queries = obj
                .get("queries")
                .and_then(|v| v.as_array())
                .map(|q_arr| {
                    q_arr
                        .iter()
                        .filter_map(|q| q.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !visual_brief.is_empty() {
                previous_briefs.push(visual_brief.clone());
            }
            out.push(VideoShotSpec {
                beat_index: global_beat_index,
                visual_brief,
                queries,
            });
        }
    }

    Ok(out)
}

fn clamp_cue_span(start: f64, end: f64, min_dur: f64, max_dur: f64, video_duration: f64) -> (f64, f64) {
    let mut s = start.clamp(0.0, video_duration);
    let mut e = end.clamp(0.0, video_duration);
    if e <= s {
        e = (s + min_dur).min(video_duration);
    }
    let dur = e - s;
    if dur > max_dur {
        e = (s + max_dur).min(video_duration);
    } else if dur < min_dur {
        let missing = min_dur - dur;
        let expand_left = s.min(missing * 0.5);
        s -= expand_left;
        let rem = missing - expand_left;
        e = (e + rem).min(video_duration);
        if (e - s) < min_dur && s > 0.0 {
            s = (s - (min_dur - (e - s))).max(0.0);
        }
    }
    (round3(s), round3(e))
}

pub fn direct_edit_plan(
    transcript: &Transcript,
    video_duration: f64,
    options: &DirectorOptions<'_>,
) -> Result<PlanResult> {
    if transcript.segments.is_empty() || transcript.full_text().is_empty() {
        return Ok(PlanResult {
            cues: Vec::new(),
            topic_tags: Vec::new(),
        });
    }

    println!("  [Regista Pass 1] Analisi drammaturgica per atti (emozioni, allusioni, risposte forti)...");
    let _ = std::io::stdout().flush();
    let analysis = analyze_dramaturgy(transcript, video_duration, options)?;
    println!(
        "    Tema: {} | Tono: {} ({} beat curati)",
        analysis.theme,
        analysis.tone,
        analysis.beats.len()
    );
    for b in &analysis.beats {
        println!(
            "    [{:.1}s-{:.1}s] {:?} ({}): {}",
            b.start, b.end, b.role, b.emotion, b.visual_idea
        );
    }
    let _ = std::io::stdout().flush();

    let mut indexed_video_beats: Vec<(usize, &NarrativeBeat)> = Vec::new();
    for beat in &analysis.beats {
        if !matches!(beat.role, EditorialRole::StrongAnswer | EditorialRole::ImpactWord) {
            let v_idx = indexed_video_beats.len();
            indexed_video_beats.push((v_idx, beat));
        }
    }

    println!(
        "  [Regista Pass 2] Progettazione shot list video ({} scene)...",
        indexed_video_beats.len()
    );
    let _ = std::io::stdout().flush();
    let shots = design_video_shots(&analysis, &indexed_video_beats, options)?;
    let shot_map: HashMap<usize, VideoShotSpec> = shots
        .into_iter()
        .map(|s| (s.beat_index, s))
        .collect();

    let mut cues: Vec<BrollCue> = Vec::new();
    let mut next_video_idx = 0usize;

    for beat in &analysis.beats {
        if matches!(beat.role, EditorialRole::StrongAnswer | EditorialRole::ImpactWord) {
            let is_multi_impact = beat.role == EditorialRole::ImpactWord
                && beat.visual_idea.split_whitespace().count() >= 2;
            let (min_d, max_d) = if beat.role == EditorialRole::ImpactWord {
                if is_multi_impact {
                    (1.5, 2.5)
                } else {
                    (1.1, 1.6)
                }
            } else {
                (options.min_duration.min(2.0), options.max_duration.max(6.0))
            };
            let (s, e) = clamp_cue_span(beat.start, beat.end, min_d, max_d, video_duration);
            let slide_text = if beat.role == EditorialRole::ImpactWord {
                let raw = if !beat.visual_idea.trim().is_empty() {
                    beat.visual_idea.as_str()
                } else {
                    beat.spoken_excerpt.as_str()
                };
                raw.split_whitespace().take(6).collect::<Vec<_>>().join(" ")
            } else if !beat.spoken_excerpt.trim().is_empty() {
                beat.spoken_excerpt.clone()
            } else {
                beat.visual_idea.clone()
            };
            cues.push(BrollCue {
                start: s,
                end: e,
                kind: CueKind::Slide,
                role: beat.role,
                spoken_excerpt: beat.spoken_excerpt.clone(),
                emotion: beat.emotion.clone(),
                visual_brief: String::new(),
                slide_text: Some(slide_text),
                concept: beat.visual_idea.clone(),
                queries: Vec::new(),
                keywords: vec![beat.emotion.clone()],
                reason: format!("{:?}: {}", beat.role, beat.emotion),
            });
        } else {
            let spec = shot_map.get(&next_video_idx);
            next_video_idx += 1;
            let (s, e) = clamp_cue_span(
                beat.start,
                beat.end,
                options.min_duration,
                options.max_duration,
                video_duration,
            );
            let visual_brief = spec
                .map(|sp| sp.visual_brief.clone())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| beat.visual_idea.clone());
            let mut queries = spec.map(|sp| sp.queries.clone()).unwrap_or_default();
            if queries.is_empty() && !visual_brief.is_empty() {
                queries.push(visual_brief.clone());
            }
            let concept = beat
                .visual_idea
                .split_whitespace()
                .take(6)
                .collect::<Vec<_>>()
                .join(" ");
            cues.push(BrollCue {
                start: s,
                end: e,
                kind: CueKind::Video,
                role: beat.role,
                spoken_excerpt: beat.spoken_excerpt.clone(),
                emotion: beat.emotion.clone(),
                visual_brief,
                slide_text: None,
                concept,
                queries,
                keywords: vec![beat.emotion.clone()],
                reason: format!("{:?}: {}", beat.role, beat.spoken_excerpt),
            });
        }
    }

    cues.sort_by(|a, b| a.start.total_cmp(&b.start));

    let max_total = video_duration * options.max_broll_ratio;
    let mut total_dur = 0.0;
    let mut filtered = Vec::new();
    for cue in cues {
        if let Some(prev) = filtered.last() {
            let prev_c: &BrollCue = prev;
            if cue.start < prev_c.end + (options.min_gap * 0.5).min(1.0) {
                continue;
            }
        }
        let d = cue.end - cue.start;
        if total_dur + d > max_total + 1e-6 {
            continue;
        }
        total_dur += d;
        filtered.push(cue);
    }

    match options.slide_style {
        SlideStyle::Rsvp => {
            sync_rsvp_slides_to_transcript(&mut filtered, transcript, options.max_duration.max(6.0));
            filtered.retain(|c| {
                c.role != EditorialRole::StrongAnswer
                    || is_valid_strong_answer(
                        c.slide_text.as_deref().unwrap_or(&c.spoken_excerpt),
                        c.start,
                        video_duration,
                    )
            });
        }
        SlideStyle::Quote => {
            align_slide_cues_after_speech(
                &mut filtered,
                transcript,
                video_duration,
                options.min_duration,
                options.max_duration,
                options.min_gap,
            );
        }
    }

    sanitize_director_queries(&mut filtered);

    for cue in filtered.iter().filter(|c| c.kind == CueKind::Video) {
        println!(
            "    [Video {:.1}s-{:.1}s] {} -> queries: {:?}",
            cue.start, cue.end, cue.visual_brief, cue.queries
        );
    }
    let _ = std::io::stdout().flush();

    Ok(PlanResult {
        cues: filtered,
        topic_tags: crate::planner::infer_topic_tags(transcript, &[]),
    })
}

const SUBORDINATE_HOOK_STARTS: &[&str] = &[
    "in quanto",
    "in modo",
    "perché",
    "quindi",
    "in un ",
    "in una ",
    "per poter ",
    "dal punto ",
    "che ",
    "e ",
    "o ",
    "ma ",
];

const HOOK_ASSERTION_HINTS: &[&str] = &[
    "sicuramente",
    "problema",
    "meglio",
    "efficiente",
    "produzione",
    "limiti",
    "funziona",
    "importante",
    "segreto",
    "verità",
    "mai",
    "sempre",
    "definitely",
    "best",
    "problem",
    "important",
    "never",
    "always",
];

fn parse_time_token(raw: &str) -> Result<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Timestamp vuoto in --hook-range");
    }
    if !trimmed.contains(':') {
        let secs: f64 = trimmed
            .parse()
            .with_context(|| format!("Timestamp non valido in --hook-range: '{trimmed}'"))?;
        if !secs.is_finite() {
            bail!("Timestamp non finito in --hook-range: '{trimmed}'");
        }
        return Ok(secs);
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        2 => {
            let mins: f64 = parts[0].trim().parse()?;
            let secs: f64 = parts[1].trim().parse()?;
            Ok(mins * 60.0 + secs)
        }
        3 => {
            let hours: f64 = parts[0].trim().parse()?;
            let mins: f64 = parts[1].trim().parse()?;
            let secs: f64 = parts[2].trim().parse()?;
            Ok(hours * 3600.0 + mins * 60.0 + secs)
        }
        _ => bail!("Formato timestamp non valido in --hook-range: '{trimmed}'"),
    }
}

fn collect_transcript_excerpt(transcript: &Transcript, start: f64, end: f64) -> String {
    let mut words: Vec<(f64, &str)> = transcript
        .segments
        .iter()
        .flat_map(|seg| seg.words.iter())
        .filter(|w| {
            let mid = (w.start + w.end) * 0.5;
            mid >= start - 0.1 && mid <= end + 0.1
        })
        .map(|w| (w.start, w.word.trim()))
        .filter(|(_, t)| !t.is_empty())
        .collect();
    words.sort_by(|a, b| a.0.total_cmp(&b.0));
    if !words.is_empty() {
        return words
            .into_iter()
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join(" ");
    }

    transcript
        .segments
        .iter()
        .filter(|seg| seg.end > start + 0.05 && seg.start < end - 0.05)
        .map(|seg| seg.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Analizza un intervallo manuale per il Cold Open come "71.8-75.3", "71.8..75.3" o "1:11.8-1:15.3".
pub fn parse_hook_range(
    raw: &str,
    video_duration: f64,
    transcript: Option<&Transcript>,
) -> Result<HookClip> {
    let trimmed = raw.trim();
    let (s_raw, e_raw) = trimmed
        .split_once("..")
        .or_else(|| trimmed.split_once('-'))
        .context("Formato --hook-range non valido: usa 'inizio-fine' (es. '71.8-75.3' o '1:11.8-1:15.3').")?;

    let start = round3(parse_time_token(s_raw)?);
    let end_raw = parse_time_token(e_raw)?;
    if start < 0.0 || end_raw <= start {
        bail!(
            "Intervallo --hook-range non valido ({:.2}s - {:.2}s).",
            start,
            end_raw
        );
    }
    if end_raw > video_duration + 0.05 {
        bail!(
            "Fine --hook-range ({:.2}s) supera la durata del video ({:.2}s).",
            end_raw,
            video_duration
        );
    }
    let end = round3(end_raw.min(video_duration));
    if (end - start) < 0.5 {
        bail!("L'intervallo --hook-range deve durare almeno 0.5s.");
    }

    let text = transcript
        .map(|tr| collect_transcript_excerpt(tr, start, end))
        .unwrap_or_default();

    Ok(HookClip { start, end, text })
}

fn score_hook_candidate(text: &str, start: f64, end: f64, min_dur: f64, max_dur: f64) -> i64 {
    let dur = (end - start).max(0.1);
    let ideal_dur = 3.2f64;
    let mut score: i64 = 1000;

    if dur >= min_dur && dur <= max_dur {
        score += 400;
    } else if dur > max_dur {
        score -= ((dur - max_dur) * 220.0).round() as i64;
    } else {
        score -= ((min_dur - dur) * 250.0).round() as i64;
    }
    score -= ((dur - ideal_dur).abs() * 60.0).round() as i64;

    let lower = text.trim().to_ascii_lowercase();
    if SUBORDINATE_HOOK_STARTS
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        score -= 320;
    }
    let hints = HOOK_ASSERTION_HINTS
        .iter()
        .filter(|h| lower.contains(**h))
        .count() as i64;
    score += hints * 140;

    let trimmed = text.trim();
    if trimmed.ends_with('.') || trimmed.ends_with('!') {
        score += 120;
    }
    score
}

fn apply_hook_audio_breath(
    start: f64,
    end: f64,
    text: String,
    video_duration: f64,
) -> HookClip {
    let padded_start = round3((start - 0.08).max(0.0));
    let padded_end = round3((end + 0.10).min(video_duration));
    HookClip {
        start: padded_start,
        end: padded_end,
        text,
    }
}

/// Seleziona automaticamente dal corpo del video una clip pulita e d'impatto (2-4.5s) per il Cold Open iniziale.
pub fn select_best_hook_clip(
    transcript: &Transcript,
    cues: &[BrollCue],
    video_duration: f64,
    min_dur: f64,
    max_dur: f64,
) -> Option<HookClip> {
    if video_duration < min_dur.max(1.0) {
        return None;
    }
    let body_start = if video_duration > 60.0 {
        20.0
    } else {
        video_duration * 0.15
    };
    let body_end = (video_duration - 5.0).max(body_start + min_dur);

    // Priority 1: StrongAnswer cues from the director plan.
    let mut best_strong: Option<(i64, f64, f64, String)> = None;
    for cue in cues {
        if cue.role != EditorialRole::StrongAnswer {
            continue;
        }
        let raw_text = cue.resolved_slide_text();
        if cue.start < body_start
            || cue.end > body_end + 4.0
            || !is_valid_strong_answer(&raw_text, cue.start, video_duration)
        {
            continue;
        }

        let (cand_s, cand_e, cand_txt) = if (cue.end - cue.start) > max_dur {
            if let Some((as_s, as_e, as_txt)) =
                align_complete_statement(transcript, &raw_text, cue.start, max_dur)
            {
                if (as_e - as_s) >= min_dur {
                    (as_s, as_e, as_txt)
                } else {
                    (cue.start, cue.end, raw_text)
                }
            } else {
                (cue.start, cue.end, raw_text)
            }
        } else {
            (cue.start, cue.end, raw_text)
        };

        let dur = cand_e - cand_s;
        if dur < min_dur || dur > max_dur + 1.0 {
            continue;
        }
        let sc = score_hook_candidate(&cand_txt, cand_s, cand_e, min_dur, max_dur);
        if best_strong.as_ref().map(|b| sc > b.0).unwrap_or(true) {
            best_strong = Some((sc, cand_s, cand_e, cand_txt));
        }
    }

    if let Some((_, s, e, txt)) = best_strong {
        return Some(apply_hook_audio_breath(s, e, txt, video_duration));
    }

    // Priority 2: Fallback on clean spoken segments in transcript body.
    let mut best_seg: Option<(i64, f64, f64, String)> = None;
    for seg in &transcript.segments {
        let text = seg.text.trim();
        if seg.start < body_start || seg.end > body_end {
            continue;
        }
        if text.split_whitespace().count() < 4 || !is_valid_strong_answer(text, seg.start, video_duration) {
            continue;
        }

        let seg_dur = seg.end - seg.start;
        let candidate = if seg_dur >= min_dur && seg_dur <= max_dur {
            Some((seg.start, seg.end, text.to_string()))
        } else if seg_dur > max_dur {
            align_complete_statement(transcript, text, seg.start, max_dur)
                .filter(|(s, e, _)| (*e - *s) >= min_dur)
        } else {
            None
        };

        if let Some((cs, ce, ctxt)) = candidate {
            let sc = score_hook_candidate(&ctxt, cs, ce, min_dur, max_dur);
            if best_seg.as_ref().map(|b| sc > b.0).unwrap_or(true) {
                best_seg = Some((sc, cs, ce, ctxt));
            }
        }
    }

    best_seg.map(|(_, s, e, txt)| apply_hook_audio_breath(s, e, txt, video_duration))
}
