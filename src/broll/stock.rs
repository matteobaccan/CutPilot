// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use reqwest::blocking::Client;
use serde_json::Value;

use crate::models::{BrollCue, BrollSource, Orientation, ResolvedBroll};

#[derive(Debug, Clone)]
pub struct StockCandidate {
    pub id: i64,
    pub source: BrollSource,
    pub video_url: String,
    pub thumbnail_url: Option<String>,
    pub tags: String,
    pub duration: f64,
    pub credit: String,
}

const STOCK_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "into", "that", "this", "your", "about", "con", "per",
    "del", "della", "delle", "degli", "nel", "nella", "sul", "sulla", "che", "una", "uno", "come",
    "sono", "uso", "utilizzo", "in", "on", "at", "to", "of", "by", "as", "is", "or", "an", "di",
    "da", "su", "il", "lo", "la", "le", "li", "un", "ed", "ad", "al", "ma", "se",
];

fn push_unique_stock_query(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    if out.len() >= 7 {
        return;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let capped: String = trimmed.chars().take(100).collect();
    let capped = capped.trim();
    if capped.is_empty() {
        return;
    }
    let key = capped.to_ascii_lowercase();
    if seen.insert(key) {
        out.push(capped.to_string());
    }
}

fn extract_significant_words(text: &str, min_len: usize) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= min_len)
        .filter(|tok| !STOCK_STOPWORDS.contains(&tok.to_ascii_lowercase().as_str()))
        .map(|tok| tok.to_string())
        .collect()
}

pub fn build_stock_search_queries(cue: &BrollCue) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for q in cue.queries.iter().take(2) {
        push_unique_stock_query(&mut out, &mut seen, q);
    }

    let all_clean_multi = cue.queries.len() >= 3
        && cue
            .queries
            .iter()
            .all(|q| extract_significant_words(q, 2).len() >= 2);

    if !all_clean_multi {
        if let Some(first_q) = cue.queries.first() {
            let words = extract_significant_words(first_q, 2);
            if words.len() > 2 {
                let last_pair = format!("{} {}", words[words.len() - 2], words[words.len() - 1]);
                push_unique_stock_query(&mut out, &mut seen, &last_pair);
            }
        }

        let mut word_lists: Vec<Vec<String>> = cue
            .queries
            .iter()
            .map(|q| extract_significant_words(q, 4).into_iter().rev().collect())
            .collect();
        for kw in &cue.keywords {
            word_lists.push(extract_significant_words(kw, 4).into_iter().rev().collect());
        }

        let max_words = word_lists.iter().map(Vec::len).max().unwrap_or(0);
        for idx in 0..max_words {
            for list in &word_lists {
                if let Some(word) = list.get(idx) {
                    push_unique_stock_query(&mut out, &mut seen, word);
                }
            }
        }
    }

    for kw in &cue.keywords {
        push_unique_stock_query(&mut out, &mut seen, kw);
    }

    out
}

const PIXABAY_JUNK_TAGS: &[&str] = &[
    "green screen",
    "greenscreen",
    "chroma",
    "chroma key",
    "alpha channel",
    "subscribe",
    "like button",
    "lower third",
    "countdown",
    "timer",
    "clock countdown",
    "ecg",
    "ekg",
    "electrocardiogram",
    "heartbeat",
    "dental",
    "padlock",
    "lock icon",
    "binary code",
    "matrix",
    "hud",
    "intro template",
    "outro",
    "transition",
    "watermark",
];

pub fn score_pixabay_hit(
    hit: &Value,
    cue: &BrollCue,
    topic_tags: &[String],
    needed_duration: f64,
) -> Option<i32> {
    let tags_raw = hit
        .get("tags")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if !tags_raw.is_empty() && PIXABAY_JUNK_TAGS.iter().any(|bad| tags_raw.contains(bad)) {
        return None;
    }

    let dur = hit.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let dur_bonus = if dur >= needed_duration { 1 } else { 0 };
    let type_bonus = match hit.get("type").and_then(|v| v.as_str()) {
        Some("film") => 2,
        Some("animation") => -3,
        _ => 0,
    };
    let id_bonus = match hit.get("id").and_then(|v| v.as_i64()) {
        Some(id) if id >= 50_000 => 1,
        _ => 0,
    };
    let quality_bonus = type_bonus + id_bonus;

    if tags_raw.is_empty() {
        return Some(dur_bonus + quality_bonus);
    }

    let hit_tokens: HashSet<String> = tags_raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|t| t.trim().to_string())
        .filter(|t| t.len() >= 3)
        .collect();

    let cue_tokens: HashSet<String> = cue
        .queries
        .iter()
        .chain(cue.keywords.iter())
        .flat_map(|s| s.split(|c: char| !c.is_ascii_alphanumeric()))
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| t.len() >= 3)
        .collect();
    let cue_matches = hit_tokens.intersection(&cue_tokens).count() as i32;

    if topic_tags.is_empty() {
        return Some(cue_matches * 2 + dur_bonus + quality_bonus);
    }

    let topic_set: HashSet<String> = topic_tags
        .iter()
        .flat_map(|t| t.split(|c: char| !c.is_ascii_alphanumeric()))
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| t.len() >= 3)
        .collect();

    let topic_matches = hit_tokens.intersection(&topic_set).count() as i32;
    if topic_matches == 0 {
        return None;
    }

    Some(topic_matches * 3 + cue_matches * 2 + dur_bonus + quality_bonus)
}

fn matches_orientation(width: u64, height: u64, orientation: Orientation) -> bool {
    if width == 0 || height == 0 {
        return true;
    }
    match orientation {
        Orientation::Landscape => width >= height,
        Orientation::Portrait => height >= width,
        Orientation::Square => true,
    }
}

fn download_to_cache(client: &Client, url: &str, dest: &Path) -> Result<PathBuf> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    if dest.exists() && fs::metadata(dest).map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(dest.to_path_buf());
    }

    let part_path = dest.with_extension("mp4.part");
    let mut resp = client.get(url).send()?.error_for_status()?;
    {
        let mut out_file = File::create(&part_path)?;
        io::copy(&mut resp, &mut out_file)?;
    }
    fs::rename(&part_path, dest)?;
    Ok(dest.to_path_buf())
}

pub struct PexelsProvider {
    api_key: String,
    cache_dir: PathBuf,
    search_url: String,
    client: Client,
    pub used_ids: HashSet<i64>,
}

fn is_loopback_url(search_url: &str) -> bool {
    let lower = search_url.to_ascii_lowercase();
    lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]")
}

fn build_stock_client(search_url: &str) -> Client {
    let mut builder = Client::builder()
        .user_agent(concat!("cutpilot/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30));
    if is_loopback_url(search_url) {
        builder = builder.no_proxy();
    }
    builder.build().expect("reqwest client")
}

impl PexelsProvider {
    pub const DEFAULT_SEARCH_URL: &'static str = "https://api.pexels.com/videos/search";

    pub fn new(api_key: String, cache_dir: PathBuf) -> Self {
        Self::with_search_url(api_key, cache_dir, Self::DEFAULT_SEARCH_URL.to_string())
    }

    pub fn with_search_url(api_key: String, cache_dir: PathBuf, search_url: String) -> Self {
        let client = build_stock_client(&search_url);
        Self {
            api_key,
            cache_dir,
            search_url,
            client,
            used_ids: HashSet::new(),
        }
    }

    fn pick_video_file<'a>(
        video: &'a Value,
        orientation: Orientation,
    ) -> Option<(String, (u8, u8, u64))> {
        let files = video.get("video_files")?.as_array()?;
        let mut best: Option<(String, (u8, u8, u64))> = None;

        for vf in files {
            let link = match vf.get("link").and_then(|l| l.as_str()) {
                Some(s) if !s.is_empty() => s,
                _ => continue,
            };
            let file_type = vf
                .get("file_type")
                .and_then(|t| t.as_str())
                .unwrap_or("video/mp4")
                .to_lowercase();
            if !file_type.contains("mp4") {
                continue;
            }

            let w = vf.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
            let h = vf.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
            let orient_ok = if matches_orientation(w, h, orientation) {
                1
            } else {
                0
            };
            let max_dim = w.max(h);
            let hd_tier = if (720..=1920).contains(&max_dim) {
                2
            } else if max_dim > 1920 {
                1
            } else {
                0
            };
            let score = (orient_ok, hd_tier, max_dim.min(1920));
            if best.as_ref().map(|b| score > b.1).unwrap_or(true) {
                best = Some((link.to_string(), score));
            }
        }
        best
    }

    pub fn find_match(&mut self, cue: &BrollCue, orientation: Orientation) -> Option<ResolvedBroll> {
        let needed_duration = (cue.end - cue.start).max(0.5);
        let pexels_orientation = orientation.as_str();

        for query in build_stock_search_queries(cue) {
            let resp = self
                .client
                .get(&self.search_url)
                .header("Authorization", &self.api_key)
                .query(&[
                    ("query", query.as_str()),
                    ("orientation", pexels_orientation),
                    ("per_page", "8"),
                ])
                .send()
                .ok()?;

            if !resp.status().is_success() {
                continue;
            }

            let Ok(data) = resp.json::<Value>() else {
                continue;
            };
            let Some(videos) = data.get("videos").and_then(|v| v.as_array()) else {
                continue;
            };

            let mut sorted: Vec<&Value> = videos.iter().collect();
            sorted.sort_by_key(|v| {
                let d = v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if d >= needed_duration { 0 } else { 1 }
            });

            for video in sorted {
                let Some(vid) = video.get("id").and_then(|x| x.as_i64()) else {
                    continue;
                };
                if self.used_ids.contains(&vid) {
                    continue;
                }
                let Some((link, _)) = Self::pick_video_file(video, orientation) else {
                    continue;
                };

                let dest = self.cache_dir.join(format!("pexels_{vid}.mp4"));
                let Ok(downloaded) = download_to_cache(&self.client, &link, &dest) else {
                    continue;
                };

                self.used_ids.insert(vid);
                let user_name = video
                    .get("user")
                    .and_then(|u| u.get("name"))
                    .and_then(|n| n.as_str());
                let credit = match user_name {
                    Some(name) if !name.is_empty() => format!("Pexels #{vid} ({name})"),
                    _ => format!("Pexels #{vid}"),
                };

                return Some(ResolvedBroll {
                    cue: cue.clone(),
                    source: BrollSource::Pexels,
                    file_path: downloaded,
                    clip_start: 0.0,
                    credit: Some(credit),
                    visual_note: None,
                });
            }
        }

        None
    }
}

pub struct PixabayProvider {
    api_key: String,
    cache_dir: PathBuf,
    search_url: String,
    client: Client,
    pub used_ids: HashSet<i64>,
    pub topic_tags: Vec<String>,
    search_cache: HashMap<String, Vec<Value>>,
    last_request: Option<Instant>,
    rate_limited: bool,
    is_loopback: bool,
}

impl PixabayProvider {
    pub const DEFAULT_SEARCH_URL: &'static str = "https://pixabay.com/api/videos/";

    pub fn new(api_key: String, cache_dir: PathBuf) -> Self {
        Self::with_search_url(api_key, cache_dir, Self::DEFAULT_SEARCH_URL.to_string())
    }

    pub fn with_search_url(api_key: String, cache_dir: PathBuf, search_url: String) -> Self {
        let is_loopback = is_loopback_url(&search_url);
        let client = build_stock_client(&search_url);
        Self {
            api_key,
            cache_dir,
            search_url,
            client,
            used_ids: HashSet::new(),
            topic_tags: Vec::new(),
            search_cache: HashMap::new(),
            last_request: None,
            rate_limited: false,
            is_loopback,
        }
    }

    pub fn set_topic_tags(&mut self, tags: Vec<String>) {
        self.topic_tags = tags;
    }

    fn extract_thumbnail_url(hit: &Value) -> Option<String> {
        let videos = hit.get("videos")?.as_object()?;
        for tier_name in ["medium", "small", "tiny", "large"] {
            if let Some(url) = videos
                .get(tier_name)
                .and_then(|v| v.get("thumbnail"))
                .and_then(|u| u.as_str())
                .map(str::trim)
                .filter(|u| !u.is_empty())
            {
                return Some(url.to_string());
            }
        }
        None
    }

    pub fn download_thumbnail_to(&self, url: &str, dest: &Path) -> Result<PathBuf> {
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut resp = self.client.get(url).send()?.error_for_status()?;
        let mut out_file = File::create(dest)?;
        io::copy(&mut resp, &mut out_file)?;
        Ok(dest.to_path_buf())
    }

    pub fn collect_candidates(
        &mut self,
        cue: &BrollCue,
        orientation: Orientation,
        max_candidates: usize,
    ) -> Vec<StockCandidate> {
        let needed_duration = (cue.end - cue.start).max(0.5);
        let limit = max_candidates.max(1);
        let mut out = Vec::new();
        let mut seen_ids: HashSet<i64> = HashSet::new();

        let primary_queries: Vec<String> = cue
            .queries
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let expanded_queries = build_stock_search_queries(cue);

        let collect_from_query = |provider: &mut PixabayProvider,
                                  query: &str,
                                  per_query_cap: usize,
                                  out: &mut Vec<StockCandidate>,
                                  seen_ids: &mut HashSet<i64>| {
            let Some(hits) = provider.fetch_hits_with_pacing(query) else {
                return;
            };
            let mut scored: Vec<(i32, &Value)> = hits
                .iter()
                .filter_map(|h| {
                    score_pixabay_hit(h, cue, &provider.topic_tags, needed_duration)
                        .map(|s| (s, h))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0));

            let mut taken_here = 0usize;
            for (_, hit) in scored {
                if out.len() >= limit || taken_here >= per_query_cap {
                    break;
                }
                let Some(hid) = hit.get("id").and_then(|x| x.as_i64()) else {
                    continue;
                };
                if provider.used_ids.contains(&hid) || !seen_ids.insert(hid) {
                    continue;
                }
                let Some(video_url) = Self::pick_video_variant(hit, orientation) else {
                    continue;
                };
                let user_name = hit.get("user").and_then(|u| u.as_str());
                let credit = match user_name {
                    Some(name) if !name.is_empty() => format!("Pixabay #{hid} ({name})"),
                    _ => format!("Pixabay #{hid}"),
                };
                out.push(StockCandidate {
                    id: hid,
                    source: BrollSource::Pixabay,
                    video_url,
                    thumbnail_url: Self::extract_thumbnail_url(hit),
                    tags: hit
                        .get("tags")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string(),
                    duration: hit.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0),
                    credit,
                });
                taken_here += 1;
            }
        };

        for q in &primary_queries {
            if out.len() >= limit {
                break;
            }
            collect_from_query(self, q, 3, &mut out, &mut seen_ids);
        }

        if out.len() < limit {
            for q in &expanded_queries {
                if out.len() >= limit {
                    break;
                }
                if primary_queries.iter().any(|p| p.eq_ignore_ascii_case(q)) {
                    continue;
                }
                collect_from_query(self, q, 2, &mut out, &mut seen_ids);
            }
        }

        out
    }

    pub fn download_candidate(
        &mut self,
        candidate: &StockCandidate,
        cue: &BrollCue,
        visual_note: Option<String>,
    ) -> Option<ResolvedBroll> {
        if self.used_ids.contains(&candidate.id) {
            return None;
        }
        let dest = self.cache_dir.join(format!("pixabay_{}.mp4", candidate.id));
        let Ok(downloaded) = download_to_cache(&self.client, &candidate.video_url, &dest) else {
            return None;
        };
        self.used_ids.insert(candidate.id);
        Some(ResolvedBroll {
            cue: cue.clone(),
            source: candidate.source,
            file_path: downloaded,
            clip_start: 0.0,
            credit: Some(candidate.credit.clone()),
            visual_note,
        })
    }

    fn pick_video_variant(hit: &Value, orientation: Orientation) -> Option<String> {
        let videos = hit.get("videos")?.as_object()?;
        let mut best: Option<(String, (u8, u8, u64, u8))> = None;

        for (tier_rank, tier_name) in [(3u8, "large"), (2, "medium"), (1, "small"), (0, "tiny")] {
            let Some(variant) = videos.get(tier_name).and_then(|v| v.as_object()) else {
                continue;
            };
            let Some(url) = variant.get("url").and_then(|u| u.as_str()) else {
                continue;
            };
            if url.is_empty() {
                continue;
            }
            let w = variant.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
            let h = variant.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
            let orient_ok = if matches_orientation(w, h, orientation) {
                1
            } else {
                0
            };
            let max_dim = w.max(h);
            let hd_tier = if (720..=1920).contains(&max_dim) {
                2
            } else if max_dim > 1920 {
                1
            } else {
                0
            };
            let score = (orient_ok, hd_tier, max_dim.min(1920), tier_rank);
            if best.as_ref().map(|b| score > b.1).unwrap_or(true) {
                best = Some((url.to_string(), score));
            }
        }

        best.map(|(url, _)| url)
    }

    fn send_pixabay_query(&mut self, query: &str, video_type: &str) -> Option<Vec<Value>> {
        if self.rate_limited {
            return None;
        }

        let min_pacing = Duration::from_millis(350);
        if !self.is_loopback {
            if let Some(prev) = self.last_request {
                let elapsed = prev.elapsed();
                if elapsed < min_pacing {
                    thread::sleep(min_pacing - elapsed);
                }
            }
        }

        let params = [
            ("key", self.api_key.as_str()),
            ("q", query),
            ("per_page", "25"),
            ("video_type", video_type),
            ("safesearch", "true"),
            ("order", "popular"),
        ];

        let mut resp = self
            .client
            .get(&self.search_url)
            .query(&params)
            .send()
            .ok()?;
        self.last_request = Some(Instant::now());

        if resp.status().as_u16() == 429 {
            if !self.is_loopback {
                let wait_secs = resp
                    .headers()
                    .get("Retry-After")
                    .or_else(|| resp.headers().get("X-RateLimit-Reset"))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(5)
                    .clamp(2, 15);
                thread::sleep(Duration::from_secs(wait_secs));

                if let Ok(retry_resp) = self.client.get(&self.search_url).query(&params).send() {
                    self.last_request = Some(Instant::now());
                    resp = retry_resp;
                } else {
                    eprintln!(
                        "Avviso Pixabay: rate limit HTTP 429 raggiunto, interruzione nuove ricerche stock."
                    );
                    self.rate_limited = true;
                    return None;
                }
            }

            if resp.status().as_u16() == 429 {
                eprintln!(
                    "Avviso Pixabay: rate limit HTTP 429 raggiunto, interruzione nuove ricerche stock."
                );
                self.rate_limited = true;
                return None;
            }
        }

        if !resp.status().is_success() {
            eprintln!(
                "Avviso Pixabay HTTP {} per query '{}'",
                resp.status(),
                query
            );
            return None;
        }

        let Ok(data) = resp.json::<Value>() else {
            return None;
        };
        Some(
            data.get("hits")
                .and_then(|h| h.as_array())
                .cloned()
                .unwrap_or_default(),
        )
    }

    fn fetch_hits_with_pacing(&mut self, query: &str) -> Option<Vec<Value>> {
        let cache_key = query.trim().to_ascii_lowercase();
        if let Some(cached) = self.search_cache.get(&cache_key) {
            return Some(cached.clone());
        }

        let mut hits = self.send_pixabay_query(query, "film")?;
        if hits.is_empty() && !self.is_loopback && !self.rate_limited {
            if let Some(fallback_hits) = self.send_pixabay_query(query, "all") {
                hits = fallback_hits;
            }
        }

        self.search_cache.insert(cache_key, hits.clone());
        Some(hits)
    }

    pub fn find_match(&mut self, cue: &BrollCue, orientation: Orientation) -> Option<ResolvedBroll> {
        let needed_duration = (cue.end - cue.start).max(0.5);

        for query in build_stock_search_queries(cue) {
            let Some(hits) = self.fetch_hits_with_pacing(&query) else {
                if self.rate_limited {
                    // Continua solo se rimangono query successive eventualmente in cache.
                    continue;
                }
                continue;
            };

            let mut scored: Vec<(i32, &Value)> = hits
                .iter()
                .filter_map(|h| {
                    score_pixabay_hit(h, cue, &self.topic_tags, needed_duration).map(|s| (s, h))
                })
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0));

            for (_, hit) in scored {
                let Some(hid) = hit.get("id").and_then(|x| x.as_i64()) else {
                    continue;
                };
                if self.used_ids.contains(&hid) {
                    continue;
                }
                let Some(url) = Self::pick_video_variant(hit, orientation) else {
                    continue;
                };

                let dest = self.cache_dir.join(format!("pixabay_{hid}.mp4"));
                let Ok(downloaded) = download_to_cache(&self.client, &url, &dest) else {
                    continue;
                };

                self.used_ids.insert(hid);
                let user_name = hit.get("user").and_then(|u| u.as_str());
                let credit = match user_name {
                    Some(name) if !name.is_empty() => format!("Pixabay #{hid} ({name})"),
                    _ => format!("Pixabay #{hid}"),
                };

                return Some(ResolvedBroll {
                    cue: cue.clone(),
                    source: BrollSource::Pixabay,
                    file_path: downloaded,
                    clip_start: 0.0,
                    credit: Some(credit),
                    visual_note: None,
                });
            }
        }

        None
    }
}
