// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Matteo Baccan
// https://github.com/matteobaccan/CutPilot

use std::path::Path;
use std::process::Command;

use cutpilot::composer::{compose_video, compose_video_with_options, ComposeOptions};
use cutpilot::media::{ensure_ffmpeg, probe_video};
use cutpilot::models::{
    BrollCue, BrollSource, CueKind, EditorialRole, HookClip, ResolvedBroll, SlideStyle, Transcript,
    TranscriptSegment, WordTimestamp,
};
use cutpilot::silence::{compute_keep_intervals, cut_video_to_intervals, detect_silences};
use cutpilot::subtitles::generate_ass_subtitles;
use cutpilot::vision::build_candidate_grid_image;
use tempfile::TempDir;

fn sample_top_center_rgb(ffmpeg_bin: &Path, video_path: &Path, timestamp: f64) -> (u8, u8, u8) {
    let info = probe_video(video_path).expect("probe output video");
    let ts_str = format!("{timestamp:.3}");
    let out = Command::new(ffmpeg_bin)
        .args(["-v", "error", "-ss", &ts_str, "-i"])
        .arg(video_path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .expect("run ffmpeg rawvideo frame extract");
    assert!(out.status.success(), "ffmpeg rawvideo extraction failed");

    let cx = (info.width / 2) as usize;
    let sample_y = 40usize;
    let offset = (sample_y * (info.width as usize) + cx) * 3;
    assert!(out.stdout.len() >= offset + 3);
    (
        out.stdout[offset],
        out.stdout[offset + 1],
        out.stdout[offset + 2],
    )
}

#[test]
fn test_ffmpeg_jumpcut_broll_and_ass_subtitles_end_to_end() {
    let (ffmpeg_bin, _) = ensure_ffmpeg().expect("ffmpeg installed");
    let dir = TempDir::new().unwrap();

    let talking_video = dir.path().join("talking.mp4");
    let broll_video = dir.path().join("red_broll.mp4");
    let cut_video = dir.path().join("talking_cut.mp4");
    let ass_path = dir.path().join("subs.ass");
    let final_video = dir.path().join("final_edited.mp4");

    // 6s blue talking video with two 2s speech-like sine bursts (0-2s, 4-6s) and 2s silence (2-4s).
    let status1 = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=25:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=2",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=mono:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=f=520:d=2",
            "-filter_complex",
            "[1:a][2:a][3:a]concat=n=3:v=0:a=1[aout]",
            "-map",
            "0:v",
            "-map",
            "[aout]",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&talking_video)
        .status()
        .expect("generate talking video");
    assert!(status1.success());

    // 2s red B-roll video (with silent audio that compositor must drop).
    let status2 = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=640x360:r=25:d=2",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=mono:d=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&broll_video)
        .status()
        .expect("generate broll video");
    assert!(status2.success());

    let orig_info = probe_video(&talking_video).unwrap();
    assert_eq!(orig_info.width, 640);
    assert_eq!(orig_info.height, 360);
    assert!(orig_info.has_audio);
    assert!((5.8..=6.2).contains(&orig_info.duration));

    let silences = detect_silences(&talking_video, orig_info.duration, -35.0, 0.5).unwrap();
    assert!(!silences.is_empty());

    let intervals = compute_keep_intervals(orig_info.duration, &silences, 0.12, 0.25);
    cut_video_to_intervals(
        &talking_video,
        &intervals,
        &cut_video,
        orig_info.has_audio,
        Some(orig_info.duration),
    )
    .unwrap();

    let cut_info = probe_video(&cut_video).unwrap();
    assert!(cut_info.has_audio);
    assert!((3.8..=4.7).contains(&cut_info.duration));

    let transcript = Transcript {
        language: "it".to_string(),
        segments: vec![TranscriptSegment {
            id: 0,
            start: 0.2,
            end: 3.5,
            text: "Pascolare le mucche in montagna".to_string(),
            words: vec![
                WordTimestamp { word: "Pascolare".to_string(), start: 0.2, end: 0.9, probability: 1.0 },
                WordTimestamp { word: "le".to_string(), start: 0.9, end: 1.2, probability: 1.0 },
                WordTimestamp { word: "mucche".to_string(), start: 1.2, end: 2.2, probability: 1.0 },
                WordTimestamp { word: "in".to_string(), start: 2.2, end: 2.6, probability: 1.0 },
                WordTimestamp { word: "montagna".to_string(), start: 2.6, end: 3.5, probability: 1.0 },
            ],
        }],
    };
    generate_ass_subtitles(&transcript, &cut_info, &ass_path, 5).unwrap();
    assert!(ass_path.exists());

    let resolved = vec![ResolvedBroll {
        cue: BrollCue {
            start: 1.0,
            end: 2.5,
            kind: CueKind::Video,
            slide_text: None,
            concept: "mucche".to_string(),
            queries: vec!["cows".to_string()],
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        source: BrollSource::Local,
        file_path: broll_video,
        clip_start: 0.0,
        credit: None,
        visual_note: None,
    }];

    compose_video(
        &cut_video,
        &cut_info,
        &resolved,
        &final_video,
        Some(&ass_path),
        20,
        "ultrafast",
    )
    .unwrap();

    let out_info = probe_video(&final_video).unwrap();
    assert_eq!(out_info.width, 640);
    assert_eq!(out_info.height, 360);
    assert!(out_info.has_audio);
    assert!((out_info.duration - cut_info.duration).abs() <= 0.3);

    let (r0, g0, b0) = sample_top_center_rgb(&ffmpeg_bin, &final_video, 0.3);
    assert!(b0 > 180 && r0 < 50 && g0 < 50, "expected blue at 0.3s, got ({r0},{g0},{b0})");

    let (r1, g1, b1) = sample_top_center_rgb(&ffmpeg_bin, &final_video, 1.5);
    assert!(r1 > 180 && b1 < 50 && g1 < 50, "expected red B-roll at 1.5s, got ({r1},{g1},{b1})");

    let (r2, g2, b2) = sample_top_center_rgb(&ffmpeg_bin, &final_video, 3.2);
    assert!(b2 > 180 && r2 < 50 && g2 < 50, "expected blue at 3.2s, got ({r2},{g2},{b2})");
}

#[test]
fn test_ffmpeg_keyword_slide_overlay() {
    let (ffmpeg_bin, _) = ensure_ffmpeg().expect("ffmpeg installed");
    let dir = TempDir::new().unwrap();

    let base_video = dir.path().join("blue_base.mp4");
    let out_video = dir.path().join("slide_out.mp4");

    let status = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=25:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=4",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&base_video)
        .status()
        .expect("generate base blue video");
    assert!(status.success());

    let base_info = probe_video(&base_video).unwrap();
    let slides = vec![ResolvedBroll {
        cue: BrollCue {
            start: 1.0,
            end: 2.5,
            kind: CueKind::Slide,
            slide_text: Some("PHP VS JAVA".to_string()),
            concept: "confronto linguaggi".to_string(),
            queries: Vec::new(),
            keywords: Vec::new(),
            reason: String::new(),
            ..Default::default()
        },
        source: BrollSource::Slide,
        file_path: std::path::PathBuf::new(),
        clip_start: 0.0,
        credit: Some("Slide: PHP VS JAVA".to_string()),
        visual_note: None,
    }];

    compose_video(&base_video, &base_info, &slides, &out_video, None, 20, "ultrafast").unwrap();
    let out_info = probe_video(&out_video).unwrap();
    assert!(out_info.has_audio);
    assert!((out_info.duration - base_info.duration).abs() <= 0.3);

    let (_, _, b_before) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 0.3);
    assert!(b_before > 180, "expected bright blue before slide, got b={b_before}");

    let (_, _, b_during) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 1.7);
    assert!(
        b_during < 140,
        "expected darkened blurred background during slide, got b={b_during}"
    );

    let (_, _, b_after) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 3.2);
    assert!(b_after > 180, "expected bright blue after slide, got b={b_after}");
}

#[test]
fn test_ffmpeg_rsvp_punchin_and_bgm_ducking() {
    let (ffmpeg_bin, _) = ensure_ffmpeg().expect("ffmpeg installed");
    let dir = TempDir::new().unwrap();

    let base_video = dir.path().join("blue_base.mp4");
    let bgm_wav = dir.path().join("bgm.wav");
    let out_video = dir.path().join("rsvp_punchin_bgm.mp4");

    let status1 = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=25:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=6",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&base_video)
        .status()
        .expect("generate base blue video");
    assert!(status1.success());

    let status2 = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=f=220:d=2",
        ])
        .arg(&bgm_wav)
        .status()
        .expect("generate bgm wav");
    assert!(status2.success());

    let base_info = probe_video(&base_video).unwrap();
    let slides = vec![ResolvedBroll {
        cue: BrollCue {
            start: 1.5,
            end: 3.5,
            kind: CueKind::Slide,
            slide_text: Some("Io ti pago quando".to_string()),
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
    }];

    let opts = ComposeOptions {
        ass_subtitle_path: None,
        transcript: None,
        slide_style: SlideStyle::Rsvp,
        punch_in: true,
        punch_in_scale: 1.10,
        bgm_path: Some(&bgm_wav),
        bgm_volume_db: -22.0,
        crf: 20,
        preset: "ultrafast",
        ..Default::default()
    };

    compose_video_with_options(&base_video, &base_info, &slides, &out_video, &opts).unwrap();
    let out_info = probe_video(&out_video).unwrap();
    assert!(out_info.has_audio);
    assert!((out_info.duration - base_info.duration).abs() <= 0.3);

    let (r_b, g_b, b_b) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 0.5);
    assert!(b_b > 180 && r_b < 50 && g_b < 50, "expected blue before slide, got ({r_b},{g_b},{b_b})");

    let (r_d, g_d, b_d) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 2.5);
    assert!(
        r_d > 230 && g_d > 230 && b_d > 230,
        "expected pure white RSVP background during slide, got ({r_d},{g_d},{b_d})"
    );

    let (r_a, g_a, b_a) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 4.5);
    assert!(b_a > 180 && r_a < 50 && g_a < 50, "expected blue after slide, got ({r_a},{g_a},{b_a})");
}

#[test]
fn test_ffmpeg_dual_impact_dark_and_rsvp_white_and_vision_grid() {
    let (ffmpeg_bin, _) = ensure_ffmpeg().expect("ffmpeg installed");
    let dir = TempDir::new().unwrap();

    // 1. Verifica dual slides (ImpactWord scura #181a1f + StrongAnswer bianca #ffffff)
    let base_video = dir.path().join("blue_base.mp4");
    let out_video = dir.path().join("dual_slides.mp4");
    let status = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=25:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=6",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&base_video)
        .status()
        .expect("generate base blue video");
    assert!(status.success());

    let base_info = probe_video(&base_video).unwrap();
    let slides = vec![
        ResolvedBroll {
            cue: BrollCue {
                start: 1.0,
                end: 2.2,
                kind: CueKind::Slide,
                role: EditorialRole::ImpactWord,
                slide_text: Some("limiti.".to_string()),
                concept: "impact".to_string(),
                ..Default::default()
            },
            source: BrollSource::Slide,
            file_path: std::path::PathBuf::new(),
            clip_start: 0.0,
            credit: None,
            visual_note: None,
        },
        ResolvedBroll {
            cue: BrollCue {
                start: 3.5,
                end: 5.0,
                kind: CueKind::Slide,
                role: EditorialRole::StrongAnswer,
                slide_text: Some("Sicuramente PHP".to_string()),
                concept: "risposta".to_string(),
                ..Default::default()
            },
            source: BrollSource::Slide,
            file_path: std::path::PathBuf::new(),
            clip_start: 0.0,
            credit: None,
            visual_note: None,
        },
    ];
    let opts = ComposeOptions {
        slide_style: SlideStyle::Rsvp,
        preset: "ultrafast",
        ..Default::default()
    };
    compose_video_with_options(&base_video, &base_info, &slides, &out_video, &opts).unwrap();

    let (r_dark, g_dark, b_dark) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 1.6);
    assert!(
        r_dark < 50 && g_dark < 50 && b_dark < 55,
        "expected charcoal dark ImpactWord bg, got ({r_dark},{g_dark},{b_dark})"
    );
    let (r_white, g_white, b_white) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 4.2);
    assert!(
        r_white > 230 && g_white > 230 && b_white > 230,
        "expected white StrongAnswer RSVP bg, got ({r_white},{g_white},{b_white})"
    );

    // 2. Verifica build_candidate_grid_image con 4 PNG colorati -> 640x360
    let mut tiles = Vec::new();
    for (idx, color) in ["red", "green", "yellow", "purple"].iter().enumerate() {
        let p = dir.path().join(format!("tile_{idx}.png"));
        let st = Command::new(&ffmpeg_bin)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:s=160x90:d=1"),
                "-frames:v",
                "1",
            ])
            .arg(&p)
            .status()
            .expect("generate test tile png");
        assert!(st.success());
        tiles.push(p);
    }
    let grid_png = dir.path().join("grid.png");
    let (cols, rows) = build_candidate_grid_image(&tiles, &grid_png).unwrap();
    assert_eq!((cols, rows), (2, 2));
    assert!(grid_png.exists());
    let grid_info = probe_video(&grid_png).unwrap();
    assert_eq!(grid_info.width, 640);
    assert_eq!(grid_info.height, 360);
}

#[test]
fn test_ffmpeg_contiguous_broll_sequence_has_no_flash() {
    let (ffmpeg_bin, _) = ensure_ffmpeg().expect("ffmpeg installed");
    let dir = TempDir::new().unwrap();

    let base_video = dir.path().join("blue_base.mp4");
    let out_video = dir.path().join("contiguous_out.mp4");

    let st_base = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=24.9901:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=6",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&base_video)
        .status()
        .expect("generate base blue video");
    assert!(st_base.success());

    let mut clip_paths = Vec::new();
    for (idx, color) in ["red", "green", "yellow"].iter().enumerate() {
        let clip = dir.path().join(format!("clip_{idx}.mp4"));
        let st = Command::new(&ffmpeg_bin)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:s=640x360:r=30:d=2"),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&clip)
            .status()
            .expect("generate 30fps broll clip");
        assert!(st.success());
        clip_paths.push(clip);
    }

    let base_info = probe_video(&base_video).unwrap();
    let seq = vec![
        ResolvedBroll {
            cue: BrollCue {
                start: 1.0,
                end: 2.0,
                kind: CueKind::Video,
                concept: "red".to_string(),
                ..Default::default()
            },
            source: BrollSource::Local,
            file_path: clip_paths[0].clone(),
            clip_start: 0.0,
            credit: None,
            visual_note: None,
        },
        ResolvedBroll {
            cue: BrollCue {
                start: 2.0,
                end: 3.0,
                kind: CueKind::Video,
                concept: "green".to_string(),
                ..Default::default()
            },
            source: BrollSource::Local,
            file_path: clip_paths[1].clone(),
            clip_start: 0.0,
            credit: None,
            visual_note: None,
        },
        ResolvedBroll {
            cue: BrollCue {
                start: 3.0,
                end: 4.0,
                kind: CueKind::Video,
                concept: "yellow".to_string(),
                ..Default::default()
            },
            source: BrollSource::Local,
            file_path: clip_paths[2].clone(),
            clip_start: 0.0,
            credit: None,
            visual_note: None,
        },
    ];

    let opts = ComposeOptions {
        preset: "ultrafast",
        ..Default::default()
    };
    compose_video_with_options(&base_video, &base_info, &seq, &out_video, &opts).unwrap();

    // Verifica assenza di flash blu alle giunture (1.92..2.08 e 2.92..3.08)
    for step in 0..=8 {
        let t1 = 1.92 + (step as f64) * 0.02;
        let (r1, g1, b1) = sample_top_center_rgb(&ffmpeg_bin, &out_video, t1);
        assert!(
            !(b1 > 120 && r1 < 60 && g1 < 60),
            "flash del video base rilevato alla giuntura 2.0s (t={t1:.2}s): ({r1},{g1},{b1})"
        );

        let t2 = 2.92 + (step as f64) * 0.02;
        let (r2, g2, b2) = sample_top_center_rgb(&ffmpeg_bin, &out_video, t2);
        assert!(
            !(b2 > 120 && r2 < 60 && g2 < 60),
            "flash del video base rilevato alla giuntura 3.0s (t={t2:.2}s): ({r2},{g2},{b2})"
        );
    }

    let (r_before, g_before, b_before) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 0.5);
    assert!(b_before > 180 && r_before < 50 && g_before < 50);
    let (r_after, g_after, b_after) = sample_top_center_rgb(&ffmpeg_bin, &out_video, 4.5);
    assert!(b_after > 180 && r_after < 50 && g_after < 50);
}

#[test]
fn test_ffmpeg_cold_open_hook_intro_outro_packaging() {
    let (ffmpeg_bin, _) = ensure_ffmpeg().expect("ffmpeg installed");
    let dir = TempDir::new().unwrap();

    let base_video = dir.path().join("base.mp4");
    let intro_video = dir.path().join("intro_720p_silent.mp4");
    let outro_video = dir.path().join("outro.mp4");
    let packaged_video = dir.path().join("packaged.mp4");

    // 6s base video: blue 0-3s, magenta 3-5s (hook target), blue 5-6s, 640x360 @25fps + 440Hz audio
    let st_base = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=25:d=3",
            "-f",
            "lavfi",
            "-i",
            "color=c=magenta:s=640x360:r=25:d=2",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:r=25:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=6",
            "-filter_complex",
            "[0:v][1:v][2:v]concat=n=3:v=1:a=0[vout]",
            "-map",
            "[vout]",
            "-map",
            "3:a",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&base_video)
        .status()
        .expect("generate base video");
    assert!(st_base.success());

    // 1.5s silent 1280x720 @30fps green intro (tests resolution/fps normalization + anullsrc synthesis)
    let st_intro = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=1280x720:r=30:d=1.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&intro_video)
        .status()
        .expect("generate silent intro");
    assert!(st_intro.success());

    // 1.5s red 640x360 @25fps outro with 220Hz audio
    let st_outro = Command::new(&ffmpeg_bin)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=640x360:r=25:d=1.5",
            "-f",
            "lavfi",
            "-i",
            "sine=f=220:d=1.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&outro_video)
        .status()
        .expect("generate outro");
    assert!(st_outro.success());

    let base_info = probe_video(&base_video).unwrap();
    let hook = HookClip {
        start: 3.0,
        end: 4.5,
        text: "Hook test".to_string(),
    };
    let opts = ComposeOptions {
        intro_path: Some(&intro_video),
        outro_path: Some(&outro_video),
        hook: Some(&hook),
        preset: "ultrafast",
        ..Default::default()
    };

    compose_video_with_options(&base_video, &base_info, &[], &packaged_video, &opts).unwrap();

    let out_info = probe_video(&packaged_video).unwrap();
    assert_eq!(out_info.width, 640);
    assert_eq!(out_info.height, 360);
    assert!(out_info.has_audio);
    assert!(
        (10.1..=10.9).contains(&out_info.duration),
        "expected ~10.5s total duration, got {:.2}s",
        out_info.duration
    );

    // 0.7s -> Hook (magenta)
    let (rh, gh, bh) = sample_top_center_rgb(&ffmpeg_bin, &packaged_video, 0.7);
    assert!(rh > 180 && bh > 180 && gh < 60, "expected magenta hook at 0.7s, got ({rh},{gh},{bh})");

    // 2.2s -> Intro (green)
    let (ri, gi, bi) = sample_top_center_rgb(&ffmpeg_bin, &packaged_video, 2.2);
    assert!(gi > 100 && ri < 60 && bi < 60, "expected green intro at 2.2s, got ({ri},{gi},{bi})");

    // 4.0s -> Main start (blue)
    let (rm, gm, bm) = sample_top_center_rgb(&ffmpeg_bin, &packaged_video, 4.0);
    assert!(bm > 180 && rm < 60 && gm < 60, "expected blue main at 4.0s, got ({rm},{gm},{bm})");

    // 9.7s -> Outro (red)
    let (ro, go, bo) = sample_top_center_rgb(&ffmpeg_bin, &packaged_video, 9.7);
    assert!(ro > 180 && go < 60 && bo < 60, "expected red outro at 9.7s, got ({ro},{go},{bo})");
}
