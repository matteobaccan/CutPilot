// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;

use cutpilot::broll::{
    adaptive_target_clips_for_cue, build_stock_search_queries, score_pixabay_hit, BrollResolver,
    LocalBrollProvider, PexelsProvider, PixabayProvider,
};
use cutpilot::composer::{
    compute_punch_in_intervals, escape_ffmpeg_filter_path, group_contiguous_broll_runs,
};
use cutpilot::director::{
    align_complete_statement, align_text_to_words, build_numbered_lines, clean_impact_word,
    curate_dramaturgy_beats, curate_dramaturgy_beats_with_density, is_valid_strong_answer,
    parse_hook_range, partition_into_acts, pass1_act_schema, pass1_act_schema_with_density,
    pass2_video_shots_schema, select_best_hook_clip, DirectorDensity, NarrativeBeat,
};
use cutpilot::media::{
    compute_packaging_gain_db, parse_volumedetect_output, AudioVolumeStats,
};
use cutpilot::models::{
    BrollCue, BrollSource, CueKind, EditPlan, EditorialRole, Orientation, ResolvedBroll,
    Transcript, TranscriptSegment, VideoInfo, WordTimestamp,
};
use cutpilot::planner::{
    align_slide_cues_after_speech, broll_cues_json_schema, broll_cues_json_schema_with_bounds,
    ensure_balanced_slide_mix, extract_json_payload, infer_topic_tags, plan_broll_cues,
    sanitize_stock_queries, sync_rsvp_slides_to_transcript, validate_and_normalize_cues,
};
use cutpilot::vision::{
    parse_vision_judgments, rank_indices_from_judgments, select_ranked_candidates, TileJudgment,
};
use cutpilot::silence::{compute_keep_intervals, parse_silencedetect_output};
use cutpilot::subtitles::{
    build_subtitle_cues, format_ass_timestamp, generate_ass_subtitles, generate_rsvp_slides_ass,
    generate_slides_ass, generate_srt_subtitles, generate_srt_subtitles_with_offset,
    load_srt_transcript,
};
use cutpilot::transcribe::parse_inga_transcript_json;
use serde_json::json;
use tempfile::TempDir;

fn spawn_mock_http_server<F>(max_requests: usize, handler: F) -> (String, thread::JoinHandle<()>)
where
    F: Fn(&str) -> (u16, String, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}");

    let handle = thread::spawn(move || {
        for _ in 0..max_requests {
            let (mut stream, _) = match listener.accept() {
                Ok(conn) => conn,
                Err(_) => break,
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_str.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("/");

            let (status, content_type, body) = handler(path);
            let status_text = match status {
                200 => "OK",
                404 => "Not Found",
                _ => "Error",
            };
            let header = format!(
                "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    (base_url, handle)
}

#[test]
fn test_silence_parse_and_keep_intervals() {
    let stderr = "\
[silencedetect @ 000001] silence_start: 1.500
[silencedetect @ 000001] silence_end: 3.250 | silence_duration: 1.750
[silencedetect @ 000001] silence_start: 7.000
";
    assert_eq!(
        parse_silencedetect_output(stderr, 9.0),
        vec![(1.5, 3.25), (7.0, 9.0)]
    );
    assert!(parse_silencedetect_output("clean output", 5.0).is_empty());

    let silences = vec![(2.0, 4.0), (4.1, 5.0), (9.8, 10.0)];
    let kept = compute_keep_intervals(10.0, &silences, 0.15, 0.5);
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].start, 0.0);
    assert_eq!(kept[0].end, 2.15);
    assert_eq!(kept[1].start, 4.85);
    assert_eq!(kept[1].end, 9.95);

    let merged = compute_keep_intervals(5.0, &[(2.0, 2.2)], 0.15, 0.25);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].start, 0.0);
    assert_eq!(merged[0].end, 5.0);

    let all_silent = compute_keep_intervals(6.0, &[(0.0, 6.0)], 0.12, 0.25);
    assert_eq!(all_silent.len(), 1);
    assert_eq!(all_silent[0].end, 6.0);
}

#[test]
fn test_parse_inga_verbose_json_words() {
    let sample = json!({
        "task": "transcribe",
        "language": "italian",
        "duration": 3.5,
        "text": "Pascolare le mucche. Sui monti.",
        "segments": [
            {
                "id": 0,
                "start": 0.2,
                "end": 2.1,
                "text": " Pascolare le mucche."
            },
            {
                "id": 1,
                "start": 2.1,
                "end": 3.5,
                "text": " Sui monti."
            }
        ],
        "words": [
            { "word": "Pascolare", "start": 0.2, "end": 0.9, "probability": 0.93 },
            { "word": "le", "start": 0.95, "end": 1.15, "probability": 0.99 },
            { "word": "mucche.", "start": 1.2, "end": 2.1, "probability": 0.92 },
            { "word": "Sui", "start": 2.05, "end": 2.15, "probability": 0.88 },
            { "word": "monti.", "start": 2.2, "end": 3.4, "probability": 0.97 }
        ]
    });

    let transcript =
        parse_inga_transcript_json(&sample.to_string(), None).expect("parse inga json");
    assert_eq!(transcript.language, "italian");
    assert_eq!(transcript.segments.len(), 2);

    let total_words: usize = transcript.segments.iter().map(|s| s.words.len()).sum();
    assert_eq!(total_words, 5, "words must not be duplicated across boundary");

    let seg0 = &transcript.segments[0];
    assert_eq!(seg0.text, "Pascolare le mucche.");
    assert_eq!(seg0.words[0].word, "Pascolare");
    assert!((seg0.words[0].probability - 0.93).abs() < 1e-6);
    assert!((seg0.words[0].start - 0.2).abs() < 1e-6);
    assert!((seg0.words[0].end - 0.9).abs() < 1e-6);

    let seg1 = &transcript.segments[1];
    assert_eq!(seg1.text, "Sui monti.");
    assert!(seg1.words.iter().any(|w| w.word == "monti."));
    let boundary_word = transcript
        .segments
        .iter()
        .flat_map(|s| s.words.iter())
        .find(|w| w.word == "Sui")
        .expect("boundary word present once");
    assert!((boundary_word.probability - 0.88).abs() < 1e-6);
}

#[test]
fn test_planner_json_normalization_and_inga_http() {
    let schema = broll_cues_json_schema();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["cues"]));
    assert_eq!(
        schema["properties"]["cues"]["items"]["required"],
        json!(["start", "end", "kind", "slide_text", "concept", "queries", "keywords", "reason"])
    );
    let bounded = broll_cues_json_schema_with_bounds(6, 11);
    assert_eq!(bounded["properties"]["cues"]["minItems"], 6);
    assert_eq!(bounded["properties"]["cues"]["maxItems"], 11);

    let raw = r#"{"cues": [{"start": 1.0, "end": 3.0, "concept": "cows", "queries": ["cows"]}]}"#;
    assert_eq!(extract_json_payload(raw).unwrap()["cues"][0]["concept"], "cows");

    let fenced = format!("```json\n{raw}\n```");
    assert_eq!(extract_json_payload(&fenced).unwrap()["cues"][0]["concept"], "cows");
    assert!(extract_json_payload("no json here").is_err());

    let raw_cues = vec![
        json!({"start": 1.0, "end": 1.8, "concept": "mucche", "queries": ["cows"]}),
        json!({"start": 3.0, "end": 5.0, "concept": "troppo vicino", "queries": ["mountains"]}),
        json!({"start": 6.0, "end": 12.0, "concept": "montagne", "queries": ["alps"]}),
        json!({"start": 18.5, "end": 25.0, "concept": "tramonto", "queries": ["sunset"]}),
        json!({"start": 13.0, "end": 15.0, "concept": "vuoto", "queries": []}),
        json!({"start": 13.0, "end": 15.0, "kind": "slide", "slide_text": "PHP VS JAVA", "concept": "confronto", "queries": []}),
    ];
    let cues = validate_and_normalize_cues(&raw_cues, 20.0, 2.0, 4.0, 2.0, 0.6);
    let concepts: Vec<&str> = cues.iter().map(|c| c.concept.as_str()).collect();
    assert_eq!(concepts, vec!["mucche", "montagne", "confronto", "tramonto"]);
    assert_eq!(cues[2].kind, CueKind::Slide);
    assert_eq!(cues[2].slide_text.as_deref(), Some("PHP VS JAVA"));
    assert!((cues[0].end - cues[0].start - 2.0).abs() < 0.01);
    assert!((cues[1].end - cues[1].start - 4.0).abs() < 0.01);
    assert!(cues[3].end <= 20.0);

    let transcript = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 0.0,
            end: 6.0,
            text: "Quanto è bello pascolare le mucche nelle montagne.".to_string(),
            words: Vec::new(),
        }],
    };

    let (base_url, handle) = spawn_mock_http_server(1, |path| {
        if path == "/api/chat" {
            let body = json!({
                "message": {
                    "content": json!({
                        "cues": [{
                            "start": 1.0,
                            "end": 3.5,
                            "concept": "mucche al pascolo",
                            "queries": ["cows grazing mountains"],
                            "keywords": ["mucche", "montagne"],
                            "reason": "Illustra il pascolo"
                        }]
                    }).to_string()
                }
            });
            (200, "application/json".to_string(), body.to_string().into_bytes())
        } else {
            (404, "text/plain".to_string(), b"not found".to_vec())
        }
    });

    let planned = plan_broll_cues(
        &transcript,
        8.0,
        Some(&base_url),
        None,
        "hf://Qwen/Qwen3-4B-GGUF",
        2.0,
        4.0,
        2.0,
        0.6,
    )
    .expect("inga http plan succeeds");
    assert_eq!(planned.len(), 1);
    assert_eq!(planned[0].queries, vec!["cows grazing mountains"]);

    // Second request hits 404 when model endpoint returns 404
    let (missing_url, missing_handle) = spawn_mock_http_server(1, |_| {
        (404, "text/plain".to_string(), b"model not found".to_vec())
    });
    let err_404 = plan_broll_cues(
        &transcript,
        8.0,
        Some(&missing_url),
        None,
        "hf://Qwen/Qwen3-4B-GGUF",
        2.0,
        4.0,
        2.0,
        0.6,
    )
    .unwrap_err()
    .to_string();
    assert!(err_404.contains("inga pull"));

    // Closed port triggers connection refused error
    handle.join().unwrap();
    missing_handle.join().unwrap();
    let unused_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = unused_listener.local_addr().unwrap().port();
    drop(unused_listener);
    let closed_url = format!("http://127.0.0.1:{closed_port}");
    let err_conn = plan_broll_cues(
        &transcript,
        8.0,
        Some(&closed_url),
        None,
        "hf://Qwen/Qwen3-4B-GGUF",
        2.0,
        4.0,
        2.0,
        0.6,
    )
    .unwrap_err()
    .to_string();
    assert!(err_conn.contains("inga serve"));

    let quote_transcript = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 0.5,
            end: 3.5,
            text: "È più efficiente PHP con poca RAM".to_string(),
            words: Vec::new(),
        }],
    };
    let mut all_video_cues: Vec<BrollCue> = (0..6)
        .map(|i| BrollCue {
            start: (i as f64) * 10.0,
            end: (i as f64) * 10.0 + 2.5,
            kind: CueKind::Video,
            slide_text: None,
            concept: format!("Concetto tecnico numero {i} extra"),
            queries: vec!["server".to_string()],
            keywords: vec!["server".to_string()],
            reason: String::new(),
            ..Default::default()
        })
        .collect();
    ensure_balanced_slide_mix(&mut all_video_cues, &quote_transcript);
    let promoted: Vec<&BrollCue> = all_video_cues
        .iter()
        .filter(|c| c.kind == CueKind::Slide)
        .collect();
    assert!(promoted.len() >= 2);
    assert!(promoted.iter().all(|c| c.slide_text.is_some() && c.queries.is_empty()));

    let mut already_mixed = vec![
        BrollCue {
            start: 0.0,
            end: 2.0,
            kind: CueKind::Slide,
            slide_text: Some("GIA PRESENTE".to_string()),
            concept: "slide".to_string(),
            queries: Vec::new(),
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        all_video_cues[0].clone(),
        all_video_cues[2].clone(),
        all_video_cues[4].clone(),
    ];
    let snapshot = already_mixed.clone();
    ensure_balanced_slide_mix(&mut already_mixed, &quote_transcript);
    assert_eq!(already_mixed, snapshot);

    let fragmented_transcript = Transcript {
        language: "it".to_string(),
        segments: vec![
            TranscriptSegment {
                id: 0,
                start: 8.0,
                end: 10.2,
                text: "Matteo è venuto qui al".to_string(),
                words: Vec::new(),
            },
            TranscriptSegment {
                id: 1,
                start: 10.2,
                end: 13.4,
                text: "CodeMotion presentando un esperimento su Raspberry Pi.".to_string(),
                words: Vec::new(),
            },
        ],
    };
    let mut frag_cues = vec![
        BrollCue {
            start: 0.5,
            end: 3.0,
            kind: CueKind::Video,
            slide_text: None,
            concept: "intro".to_string(),
            queries: vec!["conference".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 8.5,
            end: 11.0,
            kind: CueKind::Video,
            slide_text: None,
            concept: "esperimento".to_string(),
            queries: vec!["hardware".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 20.0,
            end: 22.5,
            kind: CueKind::Video,
            slide_text: None,
            concept: "server".to_string(),
            queries: vec!["server".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 30.0,
            end: 32.5,
            kind: CueKind::Video,
            slide_text: None,
            concept: "codice".to_string(),
            queries: vec!["code".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
    ];
    ensure_balanced_slide_mix(&mut frag_cues, &fragmented_transcript);
    align_slide_cues_after_speech(&mut frag_cues, &fragmented_transcript, 40.0, 2.0, 3.0, 2.0);
    let frag_slide = &frag_cues[1];
    assert_eq!(frag_slide.kind, CueKind::Slide);
    let frag_text = frag_slide.slide_text.as_deref().unwrap_or("");
    assert!(!frag_text.ends_with(" al") && !frag_text.ends_with(" per"), "got: {frag_text}");
    assert!(
        frag_text.contains("Raspberry Pi"),
        "expected merged sentence quote tail, got: {frag_text}"
    );
    assert!(
        frag_slide.start >= 13.4,
        "expected slide aligned after merged sentence end (13.4s), got {}",
        frag_slide.start
    );

    let topic_tags = infer_topic_tags(&fragmented_transcript, &[]);
    assert!(topic_tags.iter().any(|t| t == "computer"));
    let mut noisy_cues = vec![BrollCue {
        start: 0.0,
        end: 3.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "java".to_string(),
        queries: vec!["java".to_string(), "raspberry".to_string()],
        keywords: Vec::new(),
        reason: String::new(),
        ..Default::default()
    }];
    sanitize_stock_queries(&mut noisy_cues, &topic_tags);
    assert!(!noisy_cues[0].queries.iter().any(|q| q == "java" || q == "raspberry"));
    assert!(noisy_cues[0].queries.len() >= 3);

    let mut rsvp_cues = vec![BrollCue {
        start: 8.5,
        end: 13.0,
        kind: CueKind::Slide,
        slide_text: Some("keyword inventata".to_string()),
        concept: "esperimento".to_string(),
        queries: Vec::new(),
        keywords: Vec::new(),
        reason: String::new(),
        ..Default::default()
    }];
    sync_rsvp_slides_to_transcript(&mut rsvp_cues, &fragmented_transcript, 6.0);
    assert_eq!(
        rsvp_cues[0].slide_text.as_deref(),
        Some("Matteo è venuto qui al CodeMotion presentando un esperimento su Raspberry Pi.")
    );
    assert!((rsvp_cues[0].start - 8.0).abs() < 1e-3);
    assert!((rsvp_cues[0].end - 13.4).abs() < 1e-3);
}

#[test]
fn test_local_broll_stock_and_hybrid_resolver() {
    let dir = TempDir::new().unwrap();
    let local_dir = dir.path().join("local");
    fs::create_dir_all(local_dir.join("natura")).unwrap();
    let cows_clip = local_dir.join("natura").join("mucca_alpeggio.mp4");
    let city_clip = local_dir.join("clip_01.mp4");
    fs::write(&cows_clip, b"fake-mp4-cows").unwrap();
    fs::write(&city_clip, b"fake-mp4-city").unwrap();

    fs::write(
        local_dir.join("catalog.json"),
        json!({"clip_01.mp4": ["milano", "traffico", "city"]}).to_string(),
    )
    .unwrap();

    let mut local = LocalBrollProvider::new(local_dir.clone(), 1.0);
    assert_eq!(local.clip_count(), 2);

    let cue_cows = BrollCue {
        start: 1.0,
        end: 3.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "mucche in montagna".to_string(),
        queries: vec!["cows mountains".to_string()],
        keywords: vec!["mucche".to_string(), "montagne".to_string()],
        reason: String::new(),
        ..Default::default()
    };
    let m1 = local.find_match(&cue_cows).expect("match mucca stem");
    assert_eq!(m1.source, BrollSource::Local);
    assert_eq!(m1.file_path, cows_clip);
    // Deduplication prevents reusing the same clip
    assert!(local.find_match(&cue_cows).is_none());

    let cue_city = BrollCue {
        start: 5.0,
        end: 7.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "traffico in città".to_string(),
        queries: vec!["city traffic".to_string()],
        keywords: vec!["traffico".to_string()],
        reason: String::new(),
        ..Default::default()
    };
    let m_city = local.find_match(&cue_city).expect("match catalog");
    assert_eq!(m_city.file_path, city_clip);

    // Mock stock server serving Pexels search + download, and Pixabay search + download
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_base = format!("http://{addr}");
    let srv_base_clone = srv_base.clone();
    let srv_handle = thread::spawn(move || {
        for _ in 0..7 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let path = req_str
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");

            let (status, ct, body): (u16, &str, Vec<u8>) = if path.starts_with("/pexels/search") {
                if path.contains("mountains") {
                    let b = json!({
                        "videos": [{
                            "id": 11,
                            "duration": 5,
                            "user": {"name": "Mario"},
                            "video_files": [{
                                "width": 1280,
                                "height": 720,
                                "file_type": "video/mp4",
                                "link": format!("{srv_base_clone}/dl/11.mp4")
                            }]
                        }]
                    });
                    (200, "application/json", b.to_string().into_bytes())
                } else {
                    (200, "application/json", br#"{"videos":[]}"#.to_vec())
                }
            } else if path.starts_with("/pixabay/search") {
                if path.contains("forest") {
                    let b = json!({
                        "hits": [{
                            "id": 22,
                            "duration": 4,
                            "user": "Lucia",
                            "videos": {
                                "medium": {
                                    "width": 1280,
                                    "height": 720,
                                    "url": format!("{srv_base_clone}/dl/22.mp4")
                                }
                            }
                        }]
                    });
                    (200, "application/json", b.to_string().into_bytes())
                } else {
                    (200, "application/json", br#"{"hits":[]}"#.to_vec())
                }
            } else {
                (200, "video/mp4", b"stock-mp4-bytes".to_vec())
            };

            let hdr = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    let cache_dir = dir.path().join("cache");
    let mut resolver = BrollResolver {
        local_provider: Some(LocalBrollProvider::new(local_dir, 1.0)),
        pexels_provider: Some(PexelsProvider::with_search_url(
            "pk".to_string(),
            cache_dir.clone(),
            format!("{srv_base}/pexels/search"),
        )),
        pixabay_provider: Some(PixabayProvider::with_search_url(
            "px".to_string(),
            cache_dir.clone(),
            format!("{srv_base}/pixabay/search"),
        )),
        vision_config: None,
        local_only: false,
    };

    let cues = vec![
        BrollCue {
            start: 0.0,
            end: 2.0,
            kind: CueKind::Video,
            slide_text: None,
            concept: "mucche".to_string(),
            queries: vec!["mountains".to_string()],
            keywords: vec!["mucche".to_string()],
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 4.0,
            end: 6.0,
            kind: CueKind::Video,
            slide_text: None,
            concept: "montagne".to_string(),
            queries: vec!["mountains".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 8.0,
            end: 10.0,
            kind: CueKind::Video,
            slide_text: None,
            concept: "bosco".to_string(),
            queries: vec!["forest".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 12.0,
            end: 14.0,
            kind: CueKind::Video,
            slide_text: None,
            concept: "astratto".to_string(),
            queries: vec!["unfindable_xyz".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        BrollCue {
            start: 16.0,
            end: 18.0,
            kind: CueKind::Slide,
            slide_text: Some("JAVA SU RASPBERRY".to_string()),
            concept: "slide tecnica".to_string(),
            queries: Vec::new(),
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
    ];

    let (resolved, missed) = resolver.resolve_all(&cues, Orientation::Landscape);
    assert_eq!(
        resolved.iter().map(|r| r.source).collect::<Vec<_>>(),
        vec![
            BrollSource::Local,
            BrollSource::Pexels,
            BrollSource::Pixabay,
            BrollSource::Slide
        ]
    );
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].concept, "astratto");
    assert!(cache_dir.join("pexels_11.mp4").exists());
    assert!(cache_dir.join("pixabay_22.mp4").exists());

    let single_cue = BrollCue {
        start: 0.0,
        end: 2.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "test".to_string(),
        queries: vec!["unfindable_xyz".to_string()],
        keywords: Vec::new(),
        reason: String::new(),
        ..Default::default()
    };
    assert_eq!(
        build_stock_search_queries(&single_cue),
        vec!["unfindable_xyz"]
    );

    let multi_cue = BrollCue {
        start: 0.0,
        end: 4.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "Raspberry Pi con PHP e Java".to_string(),
        queries: vec!["Raspberry Pi with PHP and Java".to_string()],
        keywords: vec!["server optimization".to_string()],
        reason: String::new(),
        ..Default::default()
    };
    let expanded = build_stock_search_queries(&multi_cue);
    assert!(expanded.len() <= 7);
    assert_eq!(expanded[0], "Raspberry Pi with PHP and Java");
    assert!(expanded.iter().any(|q| q == "PHP Java"));
    assert!(expanded
        .iter()
        .any(|q| q == "Java" || q == "optimization" || q == "server"));
    assert!(!expanded
        .iter()
        .any(|q| q.eq_ignore_ascii_case("with") || q.eq_ignore_ascii_case("and")));

    drop(srv_handle);

    let seq_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let seq_addr = seq_listener.local_addr().unwrap();
    let seq_base = format!("http://{seq_addr}");
    let seq_base_clone = seq_base.clone();
    let seq_handle = thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = seq_listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let path = req_str
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");

            let (status, ct, body): (u16, &str, Vec<u8>) = if path.starts_with("/pixabay/search") {
                let b = json!({
                    "hits": [
                        {
                            "id": 22,
                            "duration": 4,
                            "user": "Lucia",
                            "videos": {
                                "medium": {
                                    "width": 1280,
                                    "height": 720,
                                    "url": format!("{seq_base_clone}/dl/22.mp4")
                                }
                            }
                        },
                        {
                            "id": 23,
                            "duration": 5,
                            "user": "Marco",
                            "videos": {
                                "medium": {
                                    "width": 1280,
                                    "height": 720,
                                    "url": format!("{seq_base_clone}/dl/23.mp4")
                                }
                            }
                        }
                    ]
                });
                (200, "application/json", b.to_string().into_bytes())
            } else {
                (200, "video/mp4", b"seq-mp4-bytes".to_vec())
            };

            let hdr = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    let mut seq_resolver = BrollResolver {
        local_provider: None,
        pexels_provider: None,
        pixabay_provider: Some(PixabayProvider::with_search_url(
            "px".to_string(),
            cache_dir.clone(),
            format!("{seq_base}/pixabay/search"),
        )),
        vision_config: None,
        local_only: false,
    };
    let seq_cues = vec![BrollCue {
        start: 0.0,
        end: 3.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "server".to_string(),
        queries: vec!["server".to_string()],
        keywords: Vec::new(),
        reason: String::new(),
        ..Default::default()
    }];
    let (seq_res, seq_missed) =
        seq_resolver.resolve_all_with_sequence(&seq_cues, Orientation::Landscape, 2);
    assert!(seq_missed.is_empty());
    assert_eq!(seq_res.len(), 2);
    assert_ne!(seq_res[0].file_path, seq_res[1].file_path);
    assert!((seq_res[0].cue.start - 0.0).abs() < 1e-3);
    assert!((seq_res[0].cue.end - 1.5).abs() < 1e-3);
    assert!((seq_res[1].cue.start - 1.5).abs() < 1e-3);
    assert!((seq_res[1].cue.end - 3.0).abs() < 1e-3);
    drop(seq_handle);
}

#[test]
fn test_subtitles_and_escape_ffmpeg_path() {
    assert_eq!(format_ass_timestamp(0.0), "0:00:00.00");
    assert_eq!(format_ass_timestamp(65.25), "0:01:05.25");

    let transcript = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 0.0,
            end: 3.5,
            text: "Quanto è bello pascolare le mucche. Davvero!".to_string(),
            words: vec![
                WordTimestamp { word: "Quanto".to_string(), start: 0.0, end: 0.4, probability: 1.0 },
                WordTimestamp { word: "è".to_string(), start: 0.4, end: 0.5, probability: 1.0 },
                WordTimestamp { word: "bello".to_string(), start: 0.5, end: 0.9, probability: 1.0 },
                WordTimestamp { word: "pascolare".to_string(), start: 0.9, end: 1.4, probability: 1.0 },
                WordTimestamp { word: "le".to_string(), start: 1.4, end: 1.5, probability: 1.0 },
                WordTimestamp { word: "mucche.".to_string(), start: 1.5, end: 2.0, probability: 1.0 },
                WordTimestamp { word: "Davvero!".to_string(), start: 3.0, end: 3.5, probability: 1.0 },
            ],
        }],
    };
    let cues = build_subtitle_cues(&transcript, 4, 36);
    assert_eq!(cues.len(), 3);
    assert_eq!(cues[0].2, "Quanto è bello pascolare");
    assert_eq!(cues[1].2, "le mucche.");
    assert_eq!(cues[2].2, "Davvero!");

    let fallback = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 1.0,
            end: 2.5,
            text: "Solo segmento".to_string(),
            words: Vec::new(),
        }],
    };
    assert_eq!(
        build_subtitle_cues(&fallback, 5, 36),
        vec![(1.0, 2.5, "Solo segmento".to_string())]
    );

    let dir = TempDir::new().unwrap();
    let info_16_9 = VideoInfo {
        path: dir.path().join("in.mp4"),
        width: 1920,
        height: 1080,
        fps: 30.0,
        duration: 5.0,
        has_audio: true,
    };
    let ass_16_9 = dir.path().join("landscape.ass");
    generate_ass_subtitles(&transcript, &info_16_9, &ass_16_9, 4).unwrap();
    let text_16_9 = fs::read_to_string(&ass_16_9).unwrap();
    assert!(text_16_9.contains("PlayResX: 1920"));
    assert!(text_16_9.contains("PlayResY: 1080"));
    assert!(text_16_9.contains("Quanto è bello pascolare"));

    let info_9_16 = VideoInfo {
        path: dir.path().join("in_v.mp4"),
        width: 1080,
        height: 1920,
        fps: 30.0,
        duration: 5.0,
        has_audio: true,
    };
    let ass_9_16 = dir.path().join("portrait.ass");
    generate_ass_subtitles(&transcript, &info_9_16, &ass_9_16, 4).unwrap();
    let text_9_16 = fs::read_to_string(&ass_9_16).unwrap();
    assert!(text_9_16.contains("PlayResX: 1080"));
    assert!(text_9_16.contains("PlayResY: 1920"));

    let srt_path = dir.path().join("subs.srt");
    generate_srt_subtitles(&transcript, &srt_path, 4).unwrap();
    let srt_text = fs::read_to_string(&srt_path).unwrap();
    assert!(srt_text.contains("00:00:00,000 --> 00:00:01,400"));

    // Verify canonicalized Windows path strips `\\?\` and escapes drive colon `:`
    let escaped = escape_ffmpeg_filter_path(&ass_16_9).unwrap();
    assert!(!escaped.contains(r"\\?\"), "must strip verbatim prefix: {escaped}");
    assert!(!escaped.contains("//?/"), "must strip verbatim prefix: {escaped}");
    if cfg!(windows) {
        assert!(escaped.contains(r"\:/"), "must escape drive colon: {escaped}");
    }
    assert!(Path::new(&ass_16_9).exists());

    let slide_item = ResolvedBroll {
        cue: BrollCue {
            start: 1.0,
            end: 3.0,
            kind: CueKind::Slide,
            slide_text: Some("PHP vs Java su Raspberry".to_string()),
            concept: "confronto".to_string(),
            queries: Vec::new(),
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        source: BrollSource::Slide,
        file_path: std::path::PathBuf::new(),
        clip_start: 0.0,
        credit: None,
        visual_note: None,
    };
    let slides_ass = dir.path().join("slides.ass");
    generate_slides_ass(&[&slide_item], &info_16_9, &slides_ass).unwrap();
    let slides_text = fs::read_to_string(&slides_ass).unwrap();
    assert!(slides_text.contains("Style: SlideTitle"));
    assert!(slides_text.contains("Style: SlideAccent"));
    assert!(slides_text.contains("“PHP vs Java\\Nsu Raspberry”"));

    // RSVP con WordTimestamp reali dal transcript
    let rsvp_item_words = ResolvedBroll {
        cue: BrollCue {
            start: 0.0,
            end: 2.0,
            kind: CueKind::Slide,
            slide_text: Some("Quanto è bello".to_string()),
            concept: "rsvp".to_string(),
            queries: Vec::new(),
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        source: BrollSource::Slide,
        file_path: std::path::PathBuf::new(),
        clip_start: 0.0,
        credit: None,
        visual_note: None,
    };
    let rsvp_ass_words = dir.path().join("rsvp_words.ass");
    generate_rsvp_slides_ass(&[&rsvp_item_words], Some(&transcript), &info_16_9, &rsvp_ass_words)
        .unwrap();
    let rsvp_words_text = fs::read_to_string(&rsvp_ass_words).unwrap();
    assert!(rsvp_words_text.contains("Style: RsvpWord"));
    assert!(rsvp_words_text.contains(",,Quanto\n"));
    assert!(rsvp_words_text.contains(",,pascolare\n"));
    assert!(rsvp_words_text.contains(",,mucche.\n"));

    // RSVP senza WordTimestamp (fallback proporzionale alle parole di slide_text)
    let rsvp_ass_fallback = dir.path().join("rsvp_fallback.ass");
    generate_rsvp_slides_ass(&[&rsvp_item_words], None, &info_16_9, &rsvp_ass_fallback).unwrap();
    let rsvp_fallback_text = fs::read_to_string(&rsvp_ass_fallback).unwrap();
    assert!(rsvp_fallback_text.contains(",,Quanto\n"));
    assert!(rsvp_fallback_text.contains(",,è\n"));
    assert!(rsvp_fallback_text.contains(",,bello\n"));

    // compute_punch_in_intervals seleziona gli intervalli visibili dispari dello speaker
    let punch = compute_punch_in_intervals(
        20.0,
        &[
            ResolvedBroll {
                cue: BrollCue {
                    start: 2.0,
                    end: 4.0,
                    kind: CueKind::Video,
                    slide_text: None,
                    concept: "a".to_string(),
                    queries: vec!["a".to_string()],
                    keywords: Vec::new(),
                    reason: String::new(),
                    ..Default::default()
                },
                source: BrollSource::Local,
                file_path: std::path::PathBuf::new(),
                clip_start: 0.0,
                credit: None,
                visual_note: None,
            },
            ResolvedBroll {
                cue: BrollCue {
                    start: 8.0,
                    end: 11.0,
                    kind: CueKind::Video,
                    slide_text: None,
                    concept: "b".to_string(),
                    queries: vec!["b".to_string()],
                    keywords: Vec::new(),
                    reason: String::new(),
                    ..Default::default()
                },
                source: BrollSource::Local,
                file_path: std::path::PathBuf::new(),
                clip_start: 0.0,
                credit: None,
                visual_note: None,
            },
        ],
    );
    assert_eq!(punch, vec![(4.0, 8.0)]);

    let tech_tags = vec![
        "computer".to_string(),
        "coding".to_string(),
        "server".to_string(),
        "technology".to_string(),
    ];
    let cue_ref = BrollCue {
        start: 0.0,
        end: 3.0,
        kind: CueKind::Video,
        slide_text: None,
        concept: "coding".to_string(),
        queries: vec!["software coding laptop".to_string()],
        keywords: Vec::new(),
        reason: String::new(),
        ..Default::default()
    };
    assert!(score_pixabay_hit(
        &json!({"tags": "green screen, laptop, background", "duration": 10}),
        &cue_ref,
        &tech_tags,
        3.0
    )
    .is_none());
    assert!(score_pixabay_hit(
        &json!({"tags": "volcano, java, indonesia, mountain", "duration": 10}),
        &cue_ref,
        &tech_tags,
        3.0
    )
    .is_none());
    assert!(score_pixabay_hit(
        &json!({"tags": "cake, raspberry, dessert, pastry", "duration": 10}),
        &cue_ref,
        &tech_tags,
        3.0
    )
    .is_none());
    let good_score = score_pixabay_hit(
        &json!({"tags": "coding, computer, developer, laptop", "duration": 10}),
        &cue_ref,
        &tech_tags,
        3.0,
    )
    .expect("tech hit accepted");
    assert!(good_score >= 6);

    for junk in [
        "countdown, timer, numbers, computer",
        "ecg, heartbeat, monitor, computer",
        "padlock, security, 3d, computer",
        "matrix, binary code, green, computer",
    ] {
        assert!(
            score_pixabay_hit(&json!({"tags": junk, "duration": 10}), &cue_ref, &tech_tags, 3.0)
                .is_none(),
            "expected junk rejected: {junk}"
        );
    }

    let film_score = score_pixabay_hit(
        &json!({"id": 80_000, "type": "film", "tags": "coding, computer", "duration": 10}),
        &cue_ref,
        &tech_tags,
        3.0,
    )
    .unwrap();
    let anim_score = score_pixabay_hit(
        &json!({"id": 80_000, "type": "animation", "tags": "coding, computer", "duration": 10}),
        &cue_ref,
        &tech_tags,
        3.0,
    )
    .unwrap();
    assert!(film_score > anim_score);

    let make_broll = |start: f64, end: f64| ResolvedBroll {
        cue: BrollCue {
            start,
            end,
            kind: CueKind::Video,
            ..Default::default()
        },
        source: BrollSource::Local,
        file_path: std::path::PathBuf::new(),
        clip_start: 0.0,
        credit: None,
        visual_note: None,
    };
    let r1 = make_broll(1.0, 2.5);
    let r2 = make_broll(2.5, 4.0);
    let r3 = make_broll(10.0, 12.0);
    assert_eq!(
        group_contiguous_broll_runs(&[&r1, &r2, &r3]),
        vec![vec![0, 1], vec![2]]
    );
}

#[test]
fn test_srt_roundtrip_load_transcript() {
    let dir = TempDir::new().unwrap();
    let transcript = Transcript {
        language: "it".to_string(),
        segments: vec![
            TranscriptSegment {
                id: 0,
                start: 0.5,
                end: 2.25,
                text: "Ottimizziamo Java su Raspberry Pi.".to_string(),
                words: Vec::new(),
            },
            TranscriptSegment {
                id: 1,
                start: 3.0,
                end: 5.1,
                text: "E anche PHP con OPcache!".to_string(),
                words: Vec::new(),
            },
        ],
    };

    let srt_path = dir.path().join("roundtrip.srt");
    generate_srt_subtitles(&transcript, &srt_path, 10).unwrap();

    let loaded = load_srt_transcript(&srt_path, Some("it")).unwrap();
    assert_eq!(loaded.language, "it");
    assert_eq!(loaded.segments.len(), 2);
    assert_eq!(loaded.segments[0].text, "Ottimizziamo Java su Raspberry Pi.");
    assert!((loaded.segments[0].start - 0.5).abs() < 1e-3);
    assert!((loaded.segments[0].end - 2.25).abs() < 1e-3);
    assert_eq!(loaded.segments[1].text, "E anche PHP con OPcache!");
    assert!((loaded.segments[1].start - 3.0).abs() < 1e-3);
    assert!((loaded.segments[1].end - 5.1).abs() < 1e-3);
}

#[test]
fn test_director_think_stripping_transcript_json_vision_and_impact() {
    // 1. <think>...</think> con parentesi graffe interne prima del JSON
    let with_think = "<think>\nAnalizzo {questo test} e poi decido {cosa scrivere}.\n</think>\n```json\n{\"cues\":[{\"start\":1.0,\"end\":3.0}]}\n```";
    let parsed = extract_json_payload(with_think).expect("strip think block with braces");
    assert_eq!(parsed["cues"][0]["start"], 1.0);

    // 2. Retrocompatibilità EditorialRole da JSON precedente privo di campo `role`
    let legacy_cue: BrollCue = serde_json::from_value(json!({
        "start": 2.0,
        "end": 5.0,
        "concept": "vecchio piano",
        "queries": ["server room"]
    }))
    .expect("legacy cue deserializes");
    assert_eq!(legacy_cue.role, EditorialRole::Literal);

    // 3. Transcript::save e Transcript::load preservando i WordTimestamp (e caricando da EditPlan)
    let dir = TempDir::new().unwrap();
    let tr_with_words = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 10.0,
            end: 13.0,
            text: "Sicuramente è più efficiente PHP.".to_string(),
            words: vec![
                WordTimestamp { word: "Sicuramente".to_string(), start: 10.0, end: 10.7, probability: 0.99 },
                WordTimestamp { word: "è".to_string(), start: 10.7, end: 10.9, probability: 0.99 },
                WordTimestamp { word: "più".to_string(), start: 10.9, end: 11.2, probability: 0.99 },
                WordTimestamp { word: "efficiente".to_string(), start: 11.2, end: 11.9, probability: 0.99 },
                WordTimestamp { word: "PHP.".to_string(), start: 11.9, end: 12.6, probability: 0.99 },
            ],
        }],
    };
    let tr_path = dir.path().join("transcript.json");
    tr_with_words.save(&tr_path).unwrap();
    let loaded_tr = Transcript::load(&tr_path).unwrap();
    assert_eq!(loaded_tr, tr_with_words);

    let edit_plan_wrapped = dir.path().join("wrapped_plan.json");
    fs::write(
        &edit_plan_wrapped,
        json!({ "transcript": tr_with_words }).to_string(),
    )
    .unwrap();
    let extracted_tr = Transcript::load(&edit_plan_wrapped).unwrap();
    assert_eq!(extracted_tr.segments[0].words.len(), 5);

    // 4. Vision judgment parsing e ranking (scarta reject=true e score < min_score)
    let raw_vision = "<think>valutazione {interna}</think>{\"tiles\":[\
        {\"tile\":1,\"visual_description\":\"volcano erupting in indonesia\",\"score\":9,\"reject\":true},\
        {\"tile\":2,\"visual_description\":\"developer coding on laptop\",\"score\":7,\"reject\":false},\
        {\"tile\":3,\"visual_description\":\"raspberry cake dessert\",\"score\":3,\"reject\":false},\
        {\"tile\":4,\"visual_description\":\"hourglass sand running dramatic\",\"score\":9,\"reject\":false}\
    ]}";
    let judgments = parse_vision_judgments(raw_vision, 4).expect("parse vision json");
    let ranked = rank_indices_from_judgments(&judgments, 4, 5);
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].0, 3); // tile 4 -> idx 3 (score 9)
    assert_eq!(ranked[1].0, 1); // tile 2 -> idx 1 (score 7)

    // 5. ImpactWord preservato da sync_rsvp_slides_to_transcript e renderizzato con Style: ImpactWord
    let mut mixed_slides = vec![
        BrollCue {
            start: 10.0,
            end: 11.2,
            kind: CueKind::Slide,
            role: EditorialRole::ImpactWord,
            slide_text: Some("limiti.".to_string()),
            concept: "svolta".to_string(),
            ..Default::default()
        },
        BrollCue {
            start: 10.1,
            end: 12.5,
            kind: CueKind::Slide,
            role: EditorialRole::StrongAnswer,
            slide_text: Some("parola sbagliata".to_string()),
            concept: "risposta forte".to_string(),
            ..Default::default()
        },
    ];
    sync_rsvp_slides_to_transcript(&mut mixed_slides, &tr_with_words, 4.0);
    assert_eq!(mixed_slides[0].slide_text.as_deref(), Some("limiti."));
    assert_eq!(
        mixed_slides[1].slide_text.as_deref(),
        Some("Sicuramente è più efficiente PHP.")
    );

    let resolved_slides: Vec<ResolvedBroll> = mixed_slides
        .into_iter()
        .map(|cue| ResolvedBroll {
            cue,
            source: BrollSource::Slide,
            file_path: std::path::PathBuf::new(),
            clip_start: 0.0,
            credit: None,
            visual_note: None,
        })
        .collect();
    let slide_refs: Vec<&ResolvedBroll> = resolved_slides.iter().collect();
    let info_hd = VideoInfo {
        path: dir.path().join("hd.mp4"),
        width: 1280,
        height: 720,
        fps: 30.0,
        duration: 20.0,
        has_audio: true,
    };
    let dual_ass = dir.path().join("dual.ass");
    generate_rsvp_slides_ass(&slide_refs, Some(&tr_with_words), &info_hd, &dual_ass).unwrap();
    let dual_text = fs::read_to_string(&dual_ass).unwrap();
    assert!(dual_text.contains("Style: ImpactWord"));
    assert!(dual_text.contains("ImpactWord,,0,0,0,,{\\fad(80,80)}limiti."));
    assert!(dual_text.contains("RsvpWord,,0,0,0,,Sicuramente"));

    // 6. curate_dramaturgy_beats scarta domande StrongAnswer con '?', rispetta min_gap e cap Atto 1 / ruoli
    let raw_beats = vec![
        NarrativeBeat {
            start: 10.0,
            end: 13.0,
            spoken_excerpt: "Ci racconti com'è andata?".to_string(),
            role: EditorialRole::StrongAnswer,
            emotion: "curiosity".to_string(),
            visual_idea: "Ci racconti com'è andata?".to_string(),
        },
        NarrativeBeat {
            start: 16.0,
            end: 19.0,
            spoken_excerpt: "Ho voluto approcciarlo da un punto di vista diverso.".to_string(),
            role: EditorialRole::Allusion,
            emotion: "challenge".to_string(),
            visual_idea: "piccolo dispositivo su grande banco".to_string(),
        },
        NarrativeBeat {
            start: 22.0,
            end: 25.0,
            spoken_excerpt: "Applicazioni lato server.".to_string(),
            role: EditorialRole::Contrast,
            emotion: "scale".to_string(),
            visual_idea: "contrasto tra tavolo artigianale e sala server".to_string(),
        },
        NarrativeBeat {
            start: 27.0,
            end: 30.0,
            spoken_excerpt: "WordPress e JBoss.".to_string(),
            role: EditorialRole::Emotion,
            emotion: "focus".to_string(),
            visual_idea: "mani su ingranaggi".to_string(),
        },
        NarrativeBeat {
            start: 35.0,
            end: 38.0,
            spoken_excerpt: "Limiti e difetti.".to_string(),
            role: EditorialRole::ImpactWord,
            emotion: "tension".to_string(),
            visual_idea: "limiti.".to_string(),
        },
        NarrativeBeat {
            start: 71.8,
            end: 74.5,
            spoken_excerpt: "Sicuramente è più efficiente PHP.".to_string(),
            role: EditorialRole::StrongAnswer,
            emotion: "clarity".to_string(),
            visual_idea: "Sicuramente è più efficiente PHP.".to_string(),
        },
        NarrativeBeat {
            start: 75.0,
            end: 77.0,
            spoken_excerpt: "Troppo vicino al precedente".to_string(),
            role: EditorialRole::Allusion,
            emotion: "rush".to_string(),
            visual_idea: "scartato per min_gap".to_string(),
        },
        NarrativeBeat {
            start: 185.0,
            end: 188.0,
            spoken_excerpt: "Sicuramente sì, ma in produzione meglio carrozzata.".to_string(),
            role: EditorialRole::StrongAnswer,
            emotion: "conviction".to_string(),
            visual_idea: "Sicuramente sì.".to_string(),
        },
    ];
    let curated = curate_dramaturgy_beats(raw_beats, 200.0, 2.0);
    assert!(!curated.iter().any(|b| b.spoken_excerpt.ends_with('?')));
    assert!(!curated.iter().any(|b| b.spoken_excerpt.contains("Troppo vicino")));
    assert_eq!(
        curated
            .iter()
            .filter(|b| b.role == EditorialRole::StrongAnswer)
            .count(),
        2
    );

    let p2_schema = pass2_video_shots_schema(3);
    assert_eq!(p2_schema["properties"]["shots"]["minItems"], 3);
    assert_eq!(p2_schema["properties"]["shots"]["maxItems"], 3);

    // 7. clean_impact_word + per-Act schema + build_numbered_lines/partition_into_acts + align_text_to_words
    assert_eq!(
        clean_impact_word("Una parola nera 'LIMITI'", "Vedendo quali sono i limiti"),
        Some("LIMITI".to_string())
    );
    assert_eq!(clean_impact_word("Una parola nera 'GRAZIE'", "Grazie."), None);
    assert_eq!(clean_impact_word("ANDATA", "Ci racconti com'è andata?"), None);
    assert_eq!(clean_impact_word("macchina", "una macchina con le risorse limitate"), None);
    assert_eq!(clean_impact_word("mancante", "in quanto mancante attualmente"), None);
    assert_eq!(
        clean_impact_word("macchina con risorse limitate", "una macchina con le risorse limitate"),
        Some("Macchina con risorse limitate".to_string())
    );

    let p1_schema = pass1_act_schema(10, 21);
    assert_eq!(
        p1_schema["required"],
        json!(["theme", "tone", "video_scenes", "strong_answer", "impact_word"])
    );
    assert_eq!(p1_schema["properties"]["video_scenes"]["minItems"], 2);
    assert_eq!(p1_schema["properties"]["video_scenes"]["maxItems"], 3);
    assert_eq!(
        p1_schema["properties"]["video_scenes"]["items"]["properties"]["line_id"]["minimum"],
        10
    );
    assert_eq!(
        p1_schema["properties"]["video_scenes"]["items"]["properties"]["line_id"]["maximum"],
        21
    );

    let synth_tr = Transcript {
        language: "it".to_string(),
        segments: (0..9)
            .map(|i| {
                let s = (i as f64) * 22.0;
                TranscriptSegment {
                    id: i,
                    start: s,
                    end: s + 18.0,
                    text: format!("Frase completa numero {i}."),
                    words: Vec::new(),
                }
            })
            .collect(),
    };
    let n_lines = build_numbered_lines(&synth_tr);
    assert_eq!(n_lines.len(), 9);
    let acts = partition_into_acts(&n_lines, 202.0);
    assert_eq!(acts.len(), 3);
    assert_eq!(acts[0].0, 0);
    assert_eq!(acts.last().unwrap().1, 8);

    // align_text_to_words con hint errato (65.7s = domanda) deve agganciarsi alla risposta reale (71.8s)
    let qa_tr = Transcript {
        language: "it".to_string(),
        segments: vec![
            TranscriptSegment {
                id: 0,
                start: 65.7,
                end: 71.0,
                text: "Alla fine, cosa hai trovato che funziona meglio?".to_string(),
                words: vec![
                    WordTimestamp { word: "Alla".to_string(), start: 65.7, end: 66.2, probability: 1.0 },
                    WordTimestamp { word: "fine,".to_string(), start: 66.2, end: 66.9, probability: 1.0 },
                    WordTimestamp { word: "cosa".to_string(), start: 68.0, end: 68.6, probability: 1.0 },
                    WordTimestamp { word: "meglio?".to_string(), start: 70.2, end: 71.0, probability: 1.0 },
                ],
            },
            TranscriptSegment {
                id: 1,
                start: 71.2,
                end: 76.0,
                text: "Allora, sicuramente è più efficiente PHP, ma non tanto.".to_string(),
                words: vec![
                    WordTimestamp { word: "Allora,".to_string(), start: 71.2, end: 71.7, probability: 1.0 },
                    WordTimestamp { word: "sicuramente".to_string(), start: 71.8, end: 72.5, probability: 1.0 },
                    WordTimestamp { word: "è".to_string(), start: 72.5, end: 72.6, probability: 1.0 },
                    WordTimestamp { word: "più".to_string(), start: 72.6, end: 72.9, probability: 1.0 },
                    WordTimestamp { word: "efficiente".to_string(), start: 72.9, end: 73.5, probability: 1.0 },
                    WordTimestamp { word: "PHP,".to_string(), start: 73.5, end: 74.0, probability: 1.0 },
                    WordTimestamp { word: "ma".to_string(), start: 74.2, end: 74.5, probability: 1.0 },
                    WordTimestamp { word: "non".to_string(), start: 74.5, end: 74.9, probability: 1.0 },
                    WordTimestamp { word: "tanto.".to_string(), start: 74.9, end: 75.5, probability: 1.0 },
                ],
            },
        ],
    };
    let (as_s, as_e, as_txt) = align_text_to_words(
        &qa_tr,
        "Allora, sicuramente è più efficiente PHP",
        65.7,
        3.6,
    )
    .expect("align exact answer despite wrong hint");
    assert!(as_s >= 71.0 && as_e <= 74.5, "got {as_s}..{as_e}");
    assert!(as_txt.contains("sicuramente") && as_txt.contains("PHP"), "got: {as_txt}");

    // 8. is_valid_strong_answer + curate_dramaturgy_beats scarta saluti finali
    assert!(!is_valid_strong_answer("Grazie.", 199.0, 200.0));
    assert!(!is_valid_strong_answer("Raspberry. Grazie.", 199.0, 200.0));
    assert!(!is_valid_strong_answer("Grazie mille a tutti voi.", 195.0, 200.0));
    assert!(!is_valid_strong_answer("Grazie per averci seguito oggi.", 100.0, 200.0));
    assert!(is_valid_strong_answer(
        "In produzione serve una macchina più carrozzata.",
        194.5,
        200.0
    ));
    assert!(is_valid_strong_answer(
        "È possibile farlo grazie alla cache.",
        100.0,
        200.0
    ));

    let closing_beats = vec![
        NarrativeBeat {
            start: 185.0,
            end: 188.0,
            spoken_excerpt: "Sicuramente sì, ma in produzione meglio carrozzata.".to_string(),
            role: EditorialRole::StrongAnswer,
            emotion: "chiarezza".to_string(),
            visual_idea: "Sicuramente sì.".to_string(),
        },
        NarrativeBeat {
            start: 199.0,
            end: 200.0,
            spoken_excerpt: "Raspberry. Grazie.".to_string(),
            role: EditorialRole::StrongAnswer,
            emotion: "chiarezza".to_string(),
            visual_idea: "Raspberry. Grazie.".to_string(),
        },
    ];
    let curated_closing = curate_dramaturgy_beats(closing_beats, 200.0, 2.0);
    assert_eq!(curated_closing.len(), 1);
    assert!(curated_closing[0].spoken_excerpt.contains("Sicuramente"));

    // 9. select_ranked_candidates preferisce >= 8/10 senza diluire con clip mediocri
    let make_judgments = |scores: &[u8]| -> Vec<TileJudgment> {
        scores
            .iter()
            .enumerate()
            .map(|(i, &s)| TileJudgment {
                tile: i + 1,
                visual_description: format!("tile {}", i + 1),
                score: s,
                reject: false,
            })
            .collect()
    };

    let sel_9876 = select_ranked_candidates(&make_judgments(&[9, 8, 7, 6]), 4, 3, 6, 8);
    assert_eq!(
        sel_9876.iter().map(|(_, s, _)| *s).collect::<Vec<_>>(),
        vec![9, 8]
    );

    let sel_9887 = select_ranked_candidates(&make_judgments(&[9, 8, 8, 7]), 4, 3, 6, 8);
    assert_eq!(
        sel_9887.iter().map(|(_, s, _)| *s).collect::<Vec<_>>(),
        vec![9, 8, 8]
    );

    let sel_976 = select_ranked_candidates(&make_judgments(&[9, 7, 6]), 3, 3, 6, 8);
    assert_eq!(
        sel_976.iter().map(|(_, s, _)| *s).collect::<Vec<_>>(),
        vec![9]
    );

    let sel_776 = select_ranked_candidates(&make_judgments(&[7, 7, 6]), 3, 3, 6, 8);
    assert_eq!(
        sel_776.iter().map(|(_, s, _)| *s).collect::<Vec<_>>(),
        vec![7]
    );

    let sel_54 = select_ranked_candidates(&make_judgments(&[5, 4]), 2, 3, 6, 8);
    assert!(sel_54.is_empty());

    // 10. adaptive_target_clips_for_cue scala 1-2 clip in base a ruolo editoriale e durata
    let make_role_cue = |role: EditorialRole, start: f64, end: f64| BrollCue {
        start,
        end,
        kind: CueKind::Video,
        role,
        ..Default::default()
    };
    assert_eq!(
        adaptive_target_clips_for_cue(&make_role_cue(EditorialRole::Emotion, 0.0, 3.5), 2),
        1
    );
    assert_eq!(
        adaptive_target_clips_for_cue(&make_role_cue(EditorialRole::Contrast, 0.0, 3.2), 2),
        2
    );
    assert_eq!(
        adaptive_target_clips_for_cue(&make_role_cue(EditorialRole::Contrast, 0.0, 2.2), 2),
        1
    );
    assert_eq!(
        adaptive_target_clips_for_cue(&make_role_cue(EditorialRole::Allusion, 0.0, 3.6), 2),
        2
    );
    assert_eq!(
        adaptive_target_clips_for_cue(&make_role_cue(EditorialRole::Allusion, 0.0, 2.8), 2),
        1
    );

    // 11. Validazione affermazioni complete + align_complete_statement + card scura multi-parola
    assert!(!is_valid_strong_answer(
        "modo che sia compilato su processori ARM, che è appunto il",
        129.8,
        200.0
    ));
    assert!(!is_valid_strong_answer(
        "usare una struttura molto meno",
        188.0,
        200.0
    ));
    assert!(!is_valid_strong_answer(
        "Sicuramente è più efficiente PHP,",
        71.8,
        200.0
    ));
    assert!(is_valid_strong_answer(
        "Sicuramente è più efficiente PHP.",
        71.8,
        200.0
    ));

    let stmt_tr = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 186.0,
            end: 193.5,
            text: "Sicuramente sì, è un modo per de-ottimizzare la macchina, usare una struttura molto meno ottimizzata.".to_string(),
            words: vec![
                WordTimestamp { word: "Sicuramente".to_string(), start: 186.4, end: 187.0, probability: 1.0 },
                WordTimestamp { word: "sì,".to_string(), start: 187.0, end: 187.3, probability: 1.0 },
                WordTimestamp { word: "è".to_string(), start: 187.3, end: 187.4, probability: 1.0 },
                WordTimestamp { word: "un".to_string(), start: 187.4, end: 187.6, probability: 1.0 },
                WordTimestamp { word: "modo".to_string(), start: 187.6, end: 187.9, probability: 1.0 },
                WordTimestamp { word: "per".to_string(), start: 187.9, end: 188.1, probability: 1.0 },
                WordTimestamp { word: "de-ottimizzare".to_string(), start: 188.1, end: 188.9, probability: 1.0 },
                WordTimestamp { word: "la".to_string(), start: 188.9, end: 189.1, probability: 1.0 },
                WordTimestamp { word: "macchina,".to_string(), start: 189.1, end: 189.6, probability: 1.0 },
                WordTimestamp { word: "usare".to_string(), start: 189.7, end: 190.1, probability: 1.0 },
                WordTimestamp { word: "una".to_string(), start: 190.1, end: 190.3, probability: 1.0 },
                WordTimestamp { word: "struttura".to_string(), start: 190.3, end: 190.8, probability: 1.0 },
                WordTimestamp { word: "molto".to_string(), start: 190.8, end: 191.1, probability: 1.0 },
                WordTimestamp { word: "meno".to_string(), start: 191.1, end: 191.4, probability: 1.0 },
                WordTimestamp { word: "ottimizzata.".to_string(), start: 191.4, end: 192.2, probability: 1.0 },
            ],
        }],
    };
    let (st_s, st_e, st_txt) = align_complete_statement(
        &stmt_tr,
        "modo per de-ottimizzare la macchina",
        187.6,
        6.0,
    )
    .expect("align complete statement without truncation");
    assert!(st_s <= 186.5 && st_e >= 189.5, "got {st_s}..{st_e}");
    assert!(st_txt.starts_with("Sicuramente"), "expected full left recovery, got: {st_txt}");
    assert!(!st_txt.ends_with(',') && !st_txt.ends_with("meno"), "got: {st_txt}");

    let multi_impact = ResolvedBroll {
        cue: BrollCue {
            start: 10.0,
            end: 12.1,
            kind: CueKind::Slide,
            role: EditorialRole::ImpactWord,
            slide_text: Some("Macchina con risorse limitate".to_string()),
            concept: "Macchina con risorse limitate".to_string(),
            ..Default::default()
        },
        source: BrollSource::Slide,
        file_path: std::path::PathBuf::new(),
        clip_start: 0.0,
        credit: None,
        visual_note: None,
    };
    let multi_ass = dir.path().join("multi_impact.ass");
    generate_rsvp_slides_ass(&[&multi_impact], None, &info_hd, &multi_ass).unwrap();
    let multi_text = fs::read_to_string(&multi_ass).unwrap();
    assert!(
        multi_text.contains("ImpactWord,,0,0,0,,{\\fad(80,80)\\fs") && multi_text.contains("\\N"),
        "expected scaled two-line ImpactWord card, got:\n{multi_text}"
    );

    // 12. parse_hook_range, select_best_hook_clip, generate_srt_subtitles_with_offset, EditPlan retrocompat
    let hook_tr = Transcript {
        language: "it".to_string(),
        segments: vec![
            TranscriptSegment {
                id: 0,
                start: 5.0,
                end: 8.5,
                text: "Benvenuti al canale oggi parliamo.".to_string(),
                words: Vec::new(),
            },
            TranscriptSegment {
                id: 1,
                start: 71.8,
                end: 75.2,
                text: "Sicuramente è più efficiente PHP.".to_string(),
                words: Vec::new(),
            },
            TranscriptSegment {
                id: 2,
                start: 166.2,
                end: 171.6,
                text: "in quanto mancante attualmente una distro server.".to_string(),
                words: Vec::new(),
            },
        ],
    };

    let parsed_s = parse_hook_range("71.8-75.2", 200.0, Some(&hook_tr)).unwrap();
    assert!((parsed_s.start - 71.8).abs() < 1e-3);
    assert!((parsed_s.end - 75.2).abs() < 1e-3);
    assert!(parsed_s.text.contains("PHP"));

    let parsed_mmss = parse_hook_range("1:11.8..1:15.2", 200.0, Some(&hook_tr)).unwrap();
    assert!((parsed_mmss.start - 71.8).abs() < 1e-3);
    assert!((parsed_mmss.end - 75.2).abs() < 1e-3);

    assert!(parse_hook_range("75.0-72.0", 200.0, None).is_err());
    assert!(parse_hook_range("75.0-75.2", 200.0, None).is_err());
    assert!(parse_hook_range("195.0-205.0", 200.0, None).is_err());

    let hook_cues = vec![
        BrollCue {
            start: 5.0,
            end: 8.5,
            kind: CueKind::Slide,
            role: EditorialRole::StrongAnswer,
            slide_text: Some("Benvenuti al canale oggi parliamo.".to_string()),
            ..Default::default()
        },
        BrollCue {
            start: 71.8,
            end: 75.2,
            kind: CueKind::Slide,
            role: EditorialRole::StrongAnswer,
            slide_text: Some("Sicuramente è più efficiente PHP.".to_string()),
            ..Default::default()
        },
        BrollCue {
            start: 166.2,
            end: 170.2,
            kind: CueKind::Slide,
            role: EditorialRole::StrongAnswer,
            slide_text: Some("in quanto mancante attualmente una distro server.".to_string()),
            ..Default::default()
        },
    ];
    let best_hook = select_best_hook_clip(&hook_tr, &hook_cues, 200.0, 2.0, 4.5)
        .expect("select best hook clip");
    assert!(best_hook.text.contains("PHP"), "got: {}", best_hook.text);
    assert!((best_hook.start - 71.72).abs() < 0.02);
    assert!((best_hook.end - 75.30).abs() < 0.02);

    // Fallback sui segmenti quando non ci sono StrongAnswer
    let fallback_hook = select_best_hook_clip(&hook_tr, &[], 200.0, 2.0, 4.5)
        .expect("fallback hook from segments");
    assert!(fallback_hook.text.contains("PHP"));

    let srt_offset_path = dir.path().join("offset.srt");
    generate_srt_subtitles_with_offset(&hook_tr, &srt_offset_path, 8, 6.0).unwrap();
    let srt_offset_txt = fs::read_to_string(&srt_offset_path).unwrap();
    assert!(srt_offset_txt.contains("00:00:11,000 --> 00:00:14,500"), "got:\n{srt_offset_txt}");

    let legacy_plan_json = json!({
        "input_video": "in.mp4",
        "working_video": "in.mp4",
        "video_info": {
            "path": "in.mp4",
            "width": 640,
            "height": 360,
            "fps": 25.0,
            "duration": 10.0,
            "has_audio": true
        },
        "cut_silences": false,
        "transcript": { "language": "it", "segments": [] }
    });
    let legacy_plan: EditPlan = serde_json::from_value(legacy_plan_json).expect("legacy EditPlan");
    assert!(legacy_plan.intro_path.is_none());
    assert!(legacy_plan.outro_path.is_none());
    assert!(legacy_plan.hook.is_none());

    // 13. Rich density schemas & curation + subordinate prefix filter + packaging audio gain + ImpactAccent bar
    let rich_schema = pass1_act_schema_with_density(5, 18, DirectorDensity::Rich);
    assert_eq!(rich_schema["properties"]["video_scenes"]["minItems"], 4);
    assert_eq!(rich_schema["properties"]["video_scenes"]["maxItems"], 5);
    assert_eq!(rich_schema["properties"]["strong_answer"]["minItems"], 1);
    assert_eq!(rich_schema["properties"]["strong_answer"]["maxItems"], 3);
    assert_eq!(rich_schema["properties"]["impact_word"]["minItems"], 1);
    assert_eq!(rich_schema["properties"]["impact_word"]["maxItems"], 3);

    assert!(!is_valid_strong_answer(
        "in quanto mancante attualmente una distro server.",
        166.0,
        200.0
    ));
    assert!(!is_valid_strong_answer(
        "in modo che sia compilato su ARM.",
        129.0,
        200.0
    ));
    assert!(!is_valid_strong_answer(
        "in un qualcosa che sia meglio dal punto di vista server.",
        51.6,
        200.0
    ));

    let hook_frag_tr = Transcript {
        language: "it".to_string(),
        segments: vec![
            TranscriptSegment {
                id: 0,
                start: 51.6,
                end: 54.9,
                text: "in un qualcosa che sia meglio dal punto di vista server.".to_string(),
                words: Vec::new(),
            },
            TranscriptSegment {
                id: 1,
                start: 71.8,
                end: 75.2,
                text: "Allora, sicuramente è più efficiente PHP.".to_string(),
                words: Vec::new(),
            },
        ],
    };
    let clean_hook = select_best_hook_clip(&hook_frag_tr, &[], 200.0, 2.0, 4.5)
        .expect("select clean non-subordinate hook");
    assert!(
        clean_hook.text.contains("PHP"),
        "expected PHP hook instead of fragment, got: {}",
        clean_hook.text
    );

    let mut dense_beats = Vec::new();
    for i in 0..5 {
        let base_t = 25.0 + (i as f64) * 32.0;
        dense_beats.push(NarrativeBeat {
            start: base_t,
            end: base_t + 3.0,
            spoken_excerpt: format!("Risposta netta numero {i} molto chiara."),
            role: EditorialRole::StrongAnswer,
            emotion: "chiarezza".to_string(),
            visual_idea: format!("Risposta netta numero {i} molto chiara."),
        });
        dense_beats.push(NarrativeBeat {
            start: base_t + 12.0,
            end: base_t + 14.0,
            spoken_excerpt: format!("Concetto chiave numero {i} su server."),
            role: EditorialRole::ImpactWord,
            emotion: "svolta".to_string(),
            visual_idea: format!("Server compatto numero {i}"),
        });
    }
    let curated_rich =
        curate_dramaturgy_beats_with_density(dense_beats, 200.0, 1.2, DirectorDensity::Rich);
    let rich_strong_count = curated_rich
        .iter()
        .filter(|b| b.role == EditorialRole::StrongAnswer)
        .count();
    let rich_impact_count = curated_rich
        .iter()
        .filter(|b| b.role == EditorialRole::ImpactWord)
        .count();
    assert_eq!(rich_strong_count, 5);
    assert_eq!(rich_impact_count, 5);

    let vd_sample = "[Parsed_volumedetect_0 @ 0x1] mean_volume: -27.4 dB\n[Parsed_volumedetect_0 @ 0x1] max_volume: -4.4 dB\n";
    let parsed_vd = parse_volumedetect_output(vd_sample).expect("parse volumedetect");
    assert_eq!(
        parsed_vd,
        AudioVolumeStats {
            mean_db: -27.4,
            max_db: -4.4
        }
    );
    let intro_gain = compute_packaging_gain_db(
        AudioVolumeStats {
            mean_db: -17.5,
            max_db: -0.6,
        },
        -19.0,
    );
    let outro_gain = compute_packaging_gain_db(
        AudioVolumeStats {
            mean_db: -20.2,
            max_db: -4.2,
        },
        -19.0,
    );
    let main_gain = compute_packaging_gain_db(parsed_vd, -19.0);
    assert!((intro_gain - (-1.5)).abs() < 0.05, "intro_gain={intro_gain}");
    assert!((outro_gain - 1.2).abs() < 0.05, "outro_gain={outro_gain}");
    assert!((main_gain - 6.9).abs() < 0.05, "main_gain={main_gain}");

    assert!(dual_text.contains("Style: ImpactAccent"));
    assert!(dual_text.contains("Dialogue: 1,") && dual_text.contains("ImpactAccent,,0,0,0,,"));
}
