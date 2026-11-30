use super::*;

fn sample_item() -> QueueItem {
    QueueItem {
        source: "source.mp4".into(),
        file_name: "source.mp4".into(),
        width: 320,
        height: 180,
        fps: "24 fps".into(),
        duration: 10.0,
        bitrate: 2_000_000,
        bit_depth: 8,
        chroma: "420".into(),
        audio_tracks: 2,
        ..QueueItem::default()
    }
}

fn sample_preset(mode: &str) -> Preset {
    let mut preset = preset_with_defaults("compression-test", "Compression", "h264", "_test");
    preset.hardware = "cpu".into();
    preset.bitrate_mode = mode.into();
    preset.output_container = "mp4".into();
    preset.keep_times = false;
    preset
}

fn arg_value<'a>(args: &'a [String], option: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|pair| pair[0] == option)
        .map(|pair| pair[1].as_str())
}

#[test]
fn legacy_presets_keep_their_mode_and_gain_new_defaults() {
    for mode in ["source_multiplier", "target_mbps"] {
        let mut value = serde_json::to_value(sample_preset(mode)).unwrap();
        value.as_object_mut().unwrap().remove("crf");
        value.as_object_mut().unwrap().remove("targetSizeMb");
        let restored: Preset = serde_json::from_value(value).unwrap();
        assert_eq!(restored.bitrate_mode, mode);
        assert_eq!(restored.crf, 23);
        assert_eq!(restored.target_size_mb, 99.0);
        assert!(restored.target_size_plan.is_none());
    }
    let mut preset = sample_preset("target_size");
    preset.crf = 17;
    preset.target_size_mb = 50.5;
    preset.target_size_plan = Some(target_size_plan(&sample_item(), &preset).unwrap());
    let value = serde_json::to_value(&preset).unwrap();
    assert!(value.get("targetSizePlan").is_none());
    let restored: Preset = serde_json::from_value(value).unwrap();
    assert_eq!(restored.crf, 17);
    assert_eq!(restored.target_size_mb, 50.5);
    assert!(restored.target_size_plan.is_none());
}

#[test]
fn crf_reaches_normal_external_sequence_and_alpha_builders() {
    let item = sample_item();
    let preset = sample_preset("crf");
    let mut external = item.clone();
    external.external_audio = "audio.wav".into();
    let mut audio = item.clone();
    audio.media_kind = "audio".into();
    audio.audio_visual = "black".into();
    let mut sequence = item.clone();
    sequence.media_kind = "sequence".into();
    for args in [
        build_ffmpeg_args(&item, &preset, Path::new("out.mp4")),
        build_ffmpeg_args(&external, &preset, Path::new("out.mp4")),
        build_ffmpeg_args(&audio, &preset, Path::new("out.mp4")),
        build_ffmpeg_args_with_sequence(
            &sequence,
            &preset,
            Path::new("out.mp4"),
            Some(Path::new("frames.txt")),
        ),
        build_alpha_ffmpeg_args_with_sequence(&item, &preset, Path::new("alpha.mp4"), None),
    ] {
        assert_eq!(arg_value(&args, "-crf"), Some("23"));
        assert_eq!(arg_value(&args, "-b:v"), None);
        assert_eq!(arg_value(&args, "-maxrate"), None);
    }
}

#[test]
fn target_mode_budgets_effective_audio_and_edited_duration() {
    let mut item = sample_item();
    let mut preset = sample_preset("target_size");
    let original = target_size_plan(&item, &preset).unwrap();
    item.edits = Some(MediaEdits {
        trim_start: 2.0,
        trim_end: 7.0,
        ..MediaEdits::default()
    });
    let trimmed = target_size_plan(&item, &preset).unwrap();
    assert!(trimmed.video_bitrate > original.video_bitrate);
    assert_eq!(output_audio_tracks(&item), 2);
    item.external_audio = "external.wav".into();
    let external = target_size_plan(&item, &preset).unwrap();
    assert_eq!(output_audio_tracks(&item), 1);
    assert_eq!(external.video_bitrate - trimmed.video_bitrate, 320_000);
    preset.target_size_plan = Some(external.corrected(120_000_000).unwrap());
    let args = build_ffmpeg_args(&item, &preset, Path::new("out.mp4"));
    let plan = preset.target_size_plan.unwrap();
    assert_eq!(
        arg_value(&args, "-crf"),
        Some(plan.crf.to_string().as_str())
    );
    assert_eq!(
        arg_value(&args, "-maxrate"),
        Some(plan.video_bitrate.to_string().as_str())
    );
    assert_eq!(
        arg_value(&args, "-b:a"),
        Some(plan.audio_bitrate.to_string().as_str())
    );
    assert_eq!(arg_value(&args, "-t"), Some("5.000000"));
    assert_eq!(arg_value(&args, "-fs"), None);
}

#[test]
fn unsupported_outputs_bypass_compression_and_invalid_active_settings_fail() {
    let item = sample_item();
    let mut preset = sample_preset("crf");
    preset.crf = 51;
    assert!(validate_preset(&preset).is_err());
    preset.codec = "prores".into();
    assert!(validate_preset(&preset).is_ok());
    assert_eq!(
        arg_value(
            &build_ffmpeg_args(&item, &preset, Path::new("out.mov")),
            "-crf"
        ),
        None
    );
    preset.codec = "h264".into();
    preset.bitrate_mode = "target_size".into();
    preset.target_size_mb = 0.0;
    assert!(validate_preset(&preset).is_err());
    preset.output_container = "mp3".into();
    assert!(validate_preset(&preset).is_ok());
    assert!(!uses_target_size(&preset));
    preset.output_container = "mp4".into();
    preset.hdr_mode = "dolby_vision".into();
    assert!(validate_preset(&preset).is_ok());
    assert!(!uses_target_size(&preset));
    let args = build_ffmpeg_args(&item, &preset, Path::new("out.mp4"));
    assert_eq!(arg_value(&args, "-c:v"), Some("copy"));
    assert_eq!(arg_value(&args, "-crf"), None);
}

#[test]
fn target_attempt_progress_is_monotonic_and_reserves_final_success() {
    for stitched in [false, true] {
        for reserve_alpha in [false, true] {
            let mut previous = 0;
            for attempt in 0..compression::MAX_TARGET_ATTEMPTS {
                let phase = EncodePhase::TargetSize {
                    attempt,
                    reserve_alpha,
                    stitched,
                };
                for raw in [0, 25, 50, 75, 99] {
                    let progress = phase_progress(raw, &phase);
                    assert!(progress >= previous);
                    assert!(progress < 100);
                    assert!(!reserve_alpha || progress < 90);
                    assert!(phase_status(raw, &phase).contains("编码"));
                    previous = progress;
                }
            }
        }
    }
}

#[test]
fn real_target_encode_preserves_duration_and_audio_within_budget() {
    let root = std::env::temp_dir().join(format!("vsc-target-size-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.mp4");
    let create = command_with_hidden_window(resolve_tool("ffmpeg"))
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "4",
            "-c:v",
            "libx264",
            "-crf",
            "10",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "{}",
        String::from_utf8_lossy(&create.stderr)
    );
    let mut item = probe_video(&source, "compression-test").unwrap();
    item.edits = Some(MediaEdits {
        trim_start: 1.0,
        trim_end: 3.0,
        ..MediaEdits::default()
    });
    let output = root.join("target.mp4");
    let mut preset = sample_preset("target_size");
    preset.target_size_mb = 0.10;
    preset.target_size_plan = Some(target_size_plan(&item, &preset).unwrap());
    let mut within_budget = false;
    for _ in 0..compression::MAX_TARGET_ATTEMPTS {
        let encoded = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &preset, &output))
            .output()
            .unwrap();
        assert!(
            encoded.status.success(),
            "{}",
            String::from_utf8_lossy(&encoded.stderr)
        );
        let bytes = fs::metadata(&output).unwrap().len();
        let plan = preset.target_size_plan.unwrap();
        if bytes <= plan.target_bytes {
            within_budget = true;
            break;
        }
        preset.target_size_plan = Some(plan.corrected(bytes).unwrap());
    }
    assert!(within_budget, "output must fit target before publication");
    let result = probe_video(&output, "compression-test").unwrap();
    assert!(
        (result.duration - 2.0).abs() < 0.15,
        "output must not be truncated"
    );
    assert_eq!(result.audio_tracks, 1);
    fs::remove_dir_all(root).unwrap();
}
