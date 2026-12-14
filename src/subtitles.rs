// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::models::{
    EditorialRole, Orientation, ResolvedBroll, Transcript, TranscriptSegment, VideoInfo,
    WordTimestamp,
};

fn clean_word(word: &str) -> String {
    word.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn group_words(
    words: &[WordTimestamp],
    max_words: usize,
    max_chars: usize,
) -> Vec<(f64, f64, String)> {
    let mut cues: Vec<(f64, f64, String)> = Vec::new();
    let mut buf: Vec<&WordTimestamp> = Vec::new();

    let flush = |buf: &mut Vec<&WordTimestamp>, cues: &mut Vec<(f64, f64, String)>| {
        if buf.is_empty() {
            return;
        }
        let text = buf
            .iter()
            .map(|w| clean_word(&w.word))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let start = buf[0].start.max(0.0);
        let end = buf.last().map(|w| w.end).unwrap_or(start).max(start + 0.1);
        if !text.is_empty() {
            cues.push((start, end, text));
        }
        buf.clear();
    };

    for word in words {
        let w_text = clean_word(&word.word);
        if w_text.is_empty() {
            continue;
        }

        if let Some(prev) = buf.last() {
            let gap = word.start - prev.end;
            let mut projected_len = w_text.len();
            for item in &buf {
                projected_len += clean_word(&item.word).len() + 1;
            }
            if gap > 0.6 || buf.len() >= max_words || projected_len > max_chars {
                flush(&mut buf, &mut cues);
            }
        }

        buf.push(word);
        if w_text.ends_with('.') || w_text.ends_with('?') || w_text.ends_with('!') {
            flush(&mut buf, &mut cues);
        }
    }

    flush(&mut buf, &mut cues);
    cues
}

pub fn build_subtitle_cues(
    transcript: &Transcript,
    max_words: usize,
    max_chars: usize,
) -> Vec<(f64, f64, String)> {
    let all_words: Vec<WordTimestamp> = transcript
        .segments
        .iter()
        .flat_map(|s| s.words.iter().cloned())
        .collect();

    if !all_words.is_empty() {
        return group_words(&all_words, max_words, max_chars);
    }

    transcript
        .segments
        .iter()
        .filter_map(|seg| {
            let text = clean_word(&seg.text);
            if !text.is_empty() && seg.end > seg.start {
                Some((seg.start.max(0.0), seg.end, text))
            } else {
                None
            }
        })
        .collect()
}

pub fn format_ass_timestamp(seconds: f64) -> String {
    let total_cs = (seconds.max(0.0) * 100.0).round() as u64;
    let cs = total_cs % 100;
    let total_sec = total_cs / 100;
    let sec = total_sec % 60;
    let total_min = total_sec / 60;
    let minutes = total_min % 60;
    let hours = total_min / 60;
    format!("{hours}:{minutes:02}:{sec:02}.{cs:02}")
}

pub fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let sec = total_sec % 60;
    let total_min = total_sec / 60;
    let minutes = total_min % 60;
    let hours = total_min / 60;
    format!("{hours:02}:{minutes:02}:{sec:02},{ms:03}")
}

fn escape_ass_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('{', "\\{")
        .replace('}', "\\}")
}

pub fn generate_ass_subtitles(
    transcript: &Transcript,
    video_info: &VideoInfo,
    output_path: &Path,
    max_words: usize,
) -> Result<PathBuf> {
    let cues = build_subtitle_cues(transcript, max_words, 36);
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let width = video_info.width;
    let height = video_info.height;
    let is_portrait = video_info.orientation() == Orientation::Portrait;

    let font_size = if is_portrait {
        ((width as f64 * 0.065) as u32).max(18)
    } else {
        ((height as f64 * 0.045) as u32).max(18)
    };
    let outline = ((font_size as f64 * 0.08).round() as u32).max(2);
    let shadow = ((font_size as f64 * 0.04).round() as u32).max(1);
    let margin_v = (height as f64 * if is_portrait { 0.12 } else { 0.07 }) as u32;
    let margin_lr = ((width as f64 * 0.06) as u32).max(20);

    let mut content = format!(
        "[Script Info]\n\
         ScriptType: v4.00+\n\
         PlayResX: {width}\n\
         PlayResY: {height}\n\
         WrapStyle: 0\n\
         ScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, \
         Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, \
         Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,Arial,{font_size},&H00FFFFFF,&H0000FFFF,&H00000000,&H80000000,\
         -1,0,0,0,100,100,0,0,1,{outline},{shadow},2,{margin_lr},{margin_lr},{margin_v},1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );

    for (start, end, text) in cues {
        content.push_str(&format!(
            "Dialogue: 0,{},{},Default,,0,0,0,,{}\n",
            format_ass_timestamp(start),
            format_ass_timestamp(end),
            escape_ass_text(&text)
        ));
    }

    fs::write(output_path, content)
        .with_context(|| format!("Impossibile scrivere file ASS {}", output_path.display()))?;
    Ok(output_path.to_path_buf())
}

fn split_balanced_two_lines(text: &str, min_chars: usize) -> (String, bool) {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() >= 3 && text.chars().count() > min_chars {
        let mut best_split = words.len() / 2;
        let mut best_diff = usize::MAX;
        for idx in 1..words.len() {
            let left_len = words[..idx].join(" ").chars().count();
            let right_len = words[idx..].join(" ").chars().count();
            let diff = left_len.abs_diff(right_len);
            if diff < best_diff {
                best_diff = diff;
                best_split = idx;
            }
        }
        let line1 = escape_ass_text(&words[..best_split].join(" "));
        let line2 = escape_ass_text(&words[best_split..].join(" "));
        (format!("{line1}\\N{line2}"), true)
    } else {
        (escape_ass_text(text), false)
    }
}

fn format_slide_headline(raw: &str) -> (String, bool) {
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '«' | '»' | '“' | '”'))
        .trim();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return (String::new(), false);
    }

    let mut normalized = words.join(" ");
    let mut chars = normalized.chars();
    if let Some(first) = chars.next() {
        if first.is_lowercase() {
            normalized = format!("{}{}", first.to_uppercase(), chars.as_str());
        }
    }

    let (body, two_lines) = split_balanced_two_lines(&normalized, 20);
    (format!("“{body}”"), two_lines)
}

pub fn generate_slides_ass(
    slides: &[&ResolvedBroll],
    video_info: &VideoInfo,
    output_path: &Path,
) -> Result<PathBuf> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let width = video_info.width;
    let height = video_info.height;
    let is_portrait = video_info.orientation() == Orientation::Portrait;

    let font_size = if is_portrait {
        ((width as f64 * 0.08).round() as u32).max(22)
    } else {
        ((height as f64 * 0.095).round() as u32).max(22)
    };
    let outline = ((font_size as f64 * 0.08).round() as u32).max(2);
    let shadow = ((font_size as f64 * 0.05).round() as u32).max(1);
    let margin_lr = ((width as f64 * 0.08).round() as u32).max(24);
    let bar_w = ((width as f64 * 0.18).round() as u32).clamp(90, 260);
    let bar_h = ((height as f64 * 0.011).round() as u32).max(4);
    let bar_x = width.saturating_sub(bar_w) / 2;

    let mut content = format!(
        "[Script Info]\n\
         ScriptType: v4.00+\n\
         PlayResX: {width}\n\
         PlayResY: {height}\n\
         WrapStyle: 0\n\
         ScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, \
         Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, \
         Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: SlideTitle,Arial,{font_size},&H00FFFFFF,&H0000FFFF,&H00101828,&H80000000,\
         -1,-1,0,0,100,100,1,0,1,{outline},{shadow},5,{margin_lr},{margin_lr},0,1\n\
         Style: SlideAccent,Arial,{font_size},&H00F8BD38,&H00F8BD38,&H00000000,&H00000000,\
         0,0,0,0,100,100,0,0,1,0,0,5,0,0,0,1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );

    for item in slides {
        let start = format_ass_timestamp(item.cue.start);
        let end = format_ass_timestamp(item.cue.end);
        let headline = item.cue.resolved_slide_text();
        let (formatted_title, two_lines) = format_slide_headline(&headline);
        if formatted_title.is_empty() {
            continue;
        }
        let bar_offset = if two_lines {
            (font_size * 6 / 5) + 12
        } else {
            (font_size * 7 / 10) + 12
        };
        let bar_y = (height / 2 + bar_offset).min(height.saturating_sub(20));

        content.push_str(&format!(
            "Dialogue: 0,{start},{end},SlideTitle,,0,0,0,,{{\\fad(200,200)}}{formatted_title}\n"
        ));
        content.push_str(&format!(
            "Dialogue: 1,{start},{end},SlideAccent,,0,0,0,,{{\\an7\\pos({bar_x},{bar_y})\\fad(200,200)\\p1}}m 0 0 l {bar_w} 0 l {bar_w} {bar_h} l 0 {bar_h}{{\\p0}}\n"
        ));
    }

    fs::write(output_path, content)
        .with_context(|| format!("Impossibile scrivere file ASS slide {}", output_path.display()))?;
    Ok(output_path.to_path_buf())
}

pub fn generate_rsvp_slides_ass(
    slides: &[&ResolvedBroll],
    transcript: Option<&Transcript>,
    video_info: &VideoInfo,
    output_path: &Path,
) -> Result<PathBuf> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let width = video_info.width;
    let height = video_info.height;
    let is_portrait = video_info.orientation() == Orientation::Portrait;
    let font_size = if is_portrait {
        ((width as f64 * 0.13).round() as u32).max(32)
    } else {
        ((height as f64 * 0.145).round() as u32).max(32)
    };
    let impact_font_size = if is_portrait {
        ((width as f64 * 0.14).round() as u32).max(36)
    } else {
        ((height as f64 * 0.16).round() as u32).max(36)
    };
    let impact_phrase_font_size = if is_portrait {
        ((width as f64 * 0.10).round() as u32).max(26)
    } else {
        ((height as f64 * 0.105).round() as u32).max(26)
    };
    let margin_lr = ((width as f64 * 0.06).round() as u32).max(20);
    let bar_w = ((width as f64 * 0.16).round() as u32).clamp(80, 220);
    let bar_h = ((height as f64 * 0.011).round() as u32).max(4);
    let bar_x = width.saturating_sub(bar_w) / 2;

    let mut content = format!(
        "[Script Info]\n\
         ScriptType: v4.00+\n\
         PlayResX: {width}\n\
         PlayResY: {height}\n\
         WrapStyle: 0\n\
         ScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, \
         Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, \
         Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: RsvpWord,Arial,{font_size},&H00111111,&H00111111,&H00FFFFFF,&H00FFFFFF,\
         -1,0,0,0,100,100,0,0,1,0,0,5,{margin_lr},{margin_lr},0,1\n\
         Style: ImpactWord,Arial,{impact_font_size},&H00FFFFFF,&H00FFFFFF,&H00181A1F,&H00181A1F,\
         -1,0,0,0,100,100,1,0,1,0,0,5,{margin_lr},{margin_lr},0,1\n\
         Style: ImpactAccent,Arial,{impact_font_size},&H00F8BD38,&H00F8BD38,&H00000000,&H00000000,\
         0,0,0,0,100,100,0,0,1,0,0,5,0,0,0,1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );

    for item in slides {
        let slide_start = item.cue.start.max(0.0);
        let slide_end = item.cue.end;
        if slide_end <= slide_start {
            continue;
        }

        if item.cue.role == EditorialRole::ImpactWord {
            let impact_text = item
                .cue
                .resolved_slide_text()
                .trim()
                .trim_matches(|c: char| matches!(c, '"' | '\'' | '«' | '»' | '“' | '”'))
                .to_string();
            if !impact_text.is_empty() {
                let ts_start = format_ass_timestamp(slide_start);
                let ts_end = format_ass_timestamp(slide_end);
                let bar_y = if impact_text.chars().count() <= 14 {
                    content.push_str(&format!(
                        "Dialogue: 0,{ts_start},{ts_end},ImpactWord,,0,0,0,,{{\\fad(80,80)}}{}\n",
                        escape_ass_text(&impact_text)
                    ));
                    (height / 2 + (impact_font_size * 3 / 5) + 10).min(height.saturating_sub(20))
                } else {
                    let (body, two_lines) = split_balanced_two_lines(&impact_text, 14);
                    content.push_str(&format!(
                        "Dialogue: 0,{ts_start},{ts_end},ImpactWord,,0,0,0,,{{\\fad(80,80)\\fs{impact_phrase_font_size}}}{body}\n",
                    ));
                    let offset = if two_lines {
                        impact_phrase_font_size + 14
                    } else {
                        (impact_phrase_font_size * 3 / 4) + 14
                    };
                    (height / 2 + offset).min(height.saturating_sub(20))
                };
                content.push_str(&format!(
                    "Dialogue: 1,{ts_start},{ts_end},ImpactAccent,,0,0,0,,{{\\an7\\pos({bar_x},{bar_y})\\fad(80,80)\\p1}}m 0 0 l {bar_w} 0 l {bar_w} {bar_h} l 0 {bar_h}{{\\p0}}\n"
                ));
            }
            continue;
        }

        let mut word_timings: Vec<(f64, f64, String)> = Vec::new();
        if let Some(tr) = transcript {
            let mut matched: Vec<&WordTimestamp> = tr
                .segments
                .iter()
                .flat_map(|s| s.words.iter())
                .filter(|w| {
                    let mid = (w.start + w.end) * 0.5;
                    mid >= slide_start - 0.04 && mid <= slide_end + 0.04
                })
                .filter(|w| !clean_word(&w.word).is_empty())
                .collect();
            matched.sort_by(|a, b| a.start.total_cmp(&b.start));

            if !matched.is_empty() {
                for idx in 0..matched.len() {
                    let w_text = clean_word(&matched[idx].word);
                    let mut w_start = matched[idx].start.clamp(slide_start, slide_end);
                    if idx == 0 && (w_start - slide_start) < 0.25 {
                        w_start = slide_start;
                    }
                    let mut w_end = matched[idx].end.clamp(w_start, slide_end);
                    if idx + 1 < matched.len() {
                        let next_start = matched[idx + 1].start.clamp(w_start, slide_end);
                        if next_start >= w_end && (next_start - w_end) < 0.25 {
                            w_end = next_start;
                        }
                    } else if (slide_end - w_end) < 0.25 {
                        w_end = slide_end;
                    }
                    if w_end > w_start {
                        word_timings.push((w_start, w_end, w_text));
                    }
                }
            } else {
                let mut overlapping: Vec<&TranscriptSegment> = tr
                    .segments
                    .iter()
                    .filter(|seg| seg.end > slide_start + 0.02 && seg.start < slide_end - 0.02)
                    .collect();
                overlapping.sort_by(|a, b| a.start.total_cmp(&b.start));

                for (seg_idx, seg) in overlapping.iter().enumerate() {
                    let s_start = if seg_idx == 0 {
                        seg.start.max(slide_start)
                    } else {
                        seg.start.clamp(slide_start, slide_end)
                    };
                    let s_end = if seg_idx + 1 == overlapping.len() {
                        seg.end.min(slide_end)
                    } else {
                        seg.end.clamp(s_start, slide_end)
                    };
                    if s_end <= s_start {
                        continue;
                    }
                    let seg_words: Vec<&str> = seg.text.split_whitespace().collect();
                    if seg_words.is_empty() {
                        continue;
                    }
                    let total_weight: usize =
                        seg_words.iter().map(|w| w.chars().count().max(2)).sum();
                    let seg_dur = s_end - s_start;
                    let mut cursor = s_start;
                    for (w_idx, word) in seg_words.iter().enumerate() {
                        let w_end = if w_idx + 1 == seg_words.len() {
                            s_end
                        } else {
                            let weight = word.chars().count().max(2) as f64;
                            cursor + seg_dur * (weight / total_weight as f64)
                        };
                        if w_end > cursor {
                            word_timings.push((cursor, w_end, word.to_string()));
                        }
                        cursor = w_end;
                    }
                }
            }
        }

        if word_timings.is_empty() {
            let raw = item.cue.resolved_slide_text();
            let cleaned = raw
                .trim()
                .trim_matches(|c: char| matches!(c, '"' | '\'' | '«' | '»' | '“' | '”'));
            let words: Vec<&str> = cleaned.split_whitespace().collect();
            if words.is_empty() {
                continue;
            }
            let total_weight: usize = words.iter().map(|w| w.chars().count().max(2)).sum();
            let total_dur = slide_end - slide_start;
            let mut cursor = slide_start;
            for (idx, word) in words.iter().enumerate() {
                let w_end = if idx + 1 == words.len() {
                    slide_end
                } else {
                    let weight = word.chars().count().max(2) as f64;
                    cursor + total_dur * (weight / total_weight as f64)
                };
                if w_end > cursor {
                    word_timings.push((cursor, w_end, word.to_string()));
                }
                cursor = w_end;
            }
        }

        if let Some((_, _, last_w)) = word_timings.last_mut() {
            if last_w.ends_with(',') {
                last_w.pop();
            }
        }

        for (w_start, w_end, w_text) in word_timings {
            content.push_str(&format!(
                "Dialogue: 0,{},{},RsvpWord,,0,0,0,,{}\n",
                format_ass_timestamp(w_start),
                format_ass_timestamp(w_end),
                escape_ass_text(&w_text)
            ));
        }
    }

    fs::write(output_path, content)
        .with_context(|| format!("Impossibile scrivere file ASS RSVP {}", output_path.display()))?;
    Ok(output_path.to_path_buf())
}

pub fn generate_srt_subtitles(
    transcript: &Transcript,
    output_path: &Path,
    max_words: usize,
) -> Result<PathBuf> {
    generate_srt_subtitles_with_offset(transcript, output_path, max_words, 0.0)
}

/// Writes an SRT file shifting all cue timestamps forward by `time_offset_secs` (e.g. hook + intro duration).
pub fn generate_srt_subtitles_with_offset(
    transcript: &Transcript,
    output_path: &Path,
    max_words: usize,
    time_offset_secs: f64,
) -> Result<PathBuf> {
    let cues = build_subtitle_cues(transcript, max_words, 36);
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let offset = time_offset_secs.max(0.0);
    let blocks: Vec<String> = cues
        .into_iter()
        .enumerate()
        .map(|(idx, (start, end, text))| {
            format!(
                "{}\n{} --> {}\n{}",
                idx + 1,
                format_srt_timestamp(start + offset),
                format_srt_timestamp(end + offset),
                text
            )
        })
        .collect();

    let content = if blocks.is_empty() {
        String::new()
    } else {
        format!("{}\n", blocks.join("\n\n"))
    };

    fs::write(output_path, content)
        .with_context(|| format!("Impossibile scrivere file SRT {}", output_path.display()))?;
    Ok(output_path.to_path_buf())
}

fn parse_srt_timestamp(raw: &str) -> Option<f64> {
    let token = raw.split_whitespace().next()?.trim();
    let (hms, ms_str) = token
        .split_once(',')
        .or_else(|| token.split_once('.'))?;
    let mut parts = hms.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let millis: f64 = ms_str.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds + millis / 1000.0)
}

pub fn load_srt_transcript(srt_path: &Path, language: Option<&str>) -> Result<Transcript> {
    if !srt_path.exists() {
        bail!("File SRT non trovato: {}", srt_path.display());
    }
    let raw = fs::read_to_string(srt_path)
        .with_context(|| format!("Impossibile leggere il file SRT {}", srt_path.display()))?;
    let normalized = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");

    let mut segments = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let Some(arrow_pos) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_str, end_str)) = lines[arrow_pos].split_once("-->") else {
            continue;
        };
        let (Some(start), Some(end)) = (parse_srt_timestamp(start_str), parse_srt_timestamp(end_str))
        else {
            continue;
        };
        if end <= start {
            continue;
        }
        let text = lines[arrow_pos + 1..].join(" ").trim().to_string();
        if text.is_empty() {
            continue;
        }
        segments.push(TranscriptSegment {
            id: segments.len(),
            start,
            end,
            text,
            words: Vec::new(),
        });
    }

    Ok(Transcript {
        language: language
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string(),
        segments,
    })
}
