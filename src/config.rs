// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Settings {
    pub inga_bin: Option<String>,
    pub inga_url: Option<String>,
    pub inga_llm_model: String,
    pub inga_vision_model: String,
    pub director_think_budget: usize,
    pub inga_stt_model: String,
    pub inga_vad_model: Option<String>,
    pub whisper_url: Option<String>,
    pub broll_local_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub pexels_api_key: Option<String>,
    pub pixabay_api_key: Option<String>,
    pub intro_video: Option<PathBuf>,
    pub outro_video: Option<PathBuf>,
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|val| {
        let trimmed = val.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

impl Settings {
    pub fn from_env() -> Self {
        let _ = dotenvy::dotenv();

        Self {
            inga_bin: non_empty_env("INGA_BIN"),
            inga_url: non_empty_env("INGA_URL").or_else(|| non_empty_env("OLLAMA_BASE_URL")),
            inga_llm_model: non_empty_env("INGA_LLM_MODEL")
                .or_else(|| non_empty_env("OLLAMA_MODEL"))
                .unwrap_or_else(|| "hf://Qwen/Qwen3-4B-GGUF".to_string()),
            inga_vision_model: non_empty_env("INGA_VISION_MODEL")
                .unwrap_or_else(|| "hf://unsloth/gemma-4-E2B-it-GGUF".to_string()),
            director_think_budget: non_empty_env("DIRECTOR_THINK_BUDGET")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0),
            inga_stt_model: non_empty_env("INGA_STT_MODEL")
                .or_else(|| non_empty_env("WHISPER_MODEL"))
                .unwrap_or_else(|| "hf://openai/whisper-large-v3-turbo".to_string()),
            inga_vad_model: non_empty_env("INGA_VAD_MODEL"),
            whisper_url: non_empty_env("WHISPER_URL"),
            broll_local_dir: non_empty_env("BROLL_LOCAL_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("assets/broll")),
            cache_dir: non_empty_env("CACHE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".cutpilot_cache")),
            pexels_api_key: non_empty_env("PEXELS_API_KEY"),
            pixabay_api_key: non_empty_env("PIXABAY_API_KEY"),
            intro_video: non_empty_env("INTRO_VIDEO").map(PathBuf::from),
            outro_video: non_empty_env("OUTRO_VIDEO").map(PathBuf::from),
        }
    }
}
