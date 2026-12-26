//! Fast CRF estimates for the workbench and CLI. No file, encoder or filter probes.
//! Disk checks intentionally use the independent, conservative preflight budget.
use super::*;

#[tauri::command]
pub(super) fn estimate_crf_batch(jobs: Vec<EncodeJob>) -> Vec<Option<u64>> {
    jobs.iter().map(|job| estimate(&job.item, &job.preset)).collect()
}

fn complexity(item: &QueueItem, fps: f64) -> f64 {
    // Image sequences and mezzanine/raw codecs have no comparable inter-frame
    // rate. Their storage cost tells us little about motion in the picture.
    if item.media_kind != "video" {
        return 1.0;
    }
    let codec = match item.codec.to_ascii_lowercase().as_str() {
        "hevc" | "h265" | "h.265" | "hvc1" | "hev1" => "h265",
        "av1" | "av01" => "av1",
        "h264" | "h.264" | "avc" | "avc1" => "h264",
        _ => return 1.0,
    };
    let bitrate = if item.segments.is_empty() && item.bitrate > 0 {
        item.bitrate as f64
    } else {
        // The row's bitrate belongs to the first chapter. Weight the whole run
        // by duration, excluding repeated frames and approximate source audio.
        timeline::retained_bytes(item) * 8.0 / item.duration - f64::from(item.audio_tracks) * 192_000.0
    };
    if !bitrate.is_finite() || bitrate <= 0.0 {
        return 1.0;
    }
    let reference =
        f64::from(item.width) * f64::from(item.height) * fps * compression::reference_bpp(codec);
    // Camera bitrate also reflects its own quality settings. Dampen that
    // influence so a high-rate master never dominates the output CRF.
    (bitrate / reference).powf(0.4).clamp(0.35, 2.5)
}

pub(super) fn estimate(item: &QueueItem, preset: &Preset) -> Option<u64> {
    if preset.bitrate_mode != "crf"
        || !compression_controls_apply(preset)
        || !matches!(preset.codec.as_str(), "h264" | "h265" | "av1")
        || !(5..=50).contains(&preset.crf)
        || !item.duration.is_finite()
        || item.duration <= 0.0
        || media_edit::validate(item, preset).is_err()
    {
        return None;
    }
    let container = output_extension(item, preset);
    if matches!(container.as_str(), "m4a" | "wav" | "mp3") || (container == "webm" && preset.codec != "av1")
    {
        return None;
    }
    let hdr_output = matches!(preset.hdr_mode.as_str(), "hlg" | "hdr10")
        || (preset.hdr_mode == "source" && source_color(item).is_hdr());
    if hdr_output && (preset.codec == "h264" || resolved_bit_depth(item, preset) != 10) {
        return None;
    }
    let duration = media_edit::duration(item);
    let source_fps = match item.media_kind.as_str() {
        "audio" => 30.0,
        "sequence" => item.sequence_fps,
        "video" => rational_to_f64(&item.frame_rate)
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| item.fps.split_whitespace().next()?.parse().ok())?,
        _ => return None,
    };
    let fps = match preset.fps_mode.as_str() {
        "source" => source_fps,
        "preset" | "custom" => output_fps(preset)?,
        _ => return None,
    };
    if !source_fps.is_finite() || source_fps <= 0.0 || !fps.is_finite() || fps <= 0.0 || duration <= 0.0 {
        return None;
    }
    let quality = compression::crf_bpp(&preset.codec, preset.crf);
    let video_bps = if item.media_kind == "audio" {
        // The encoder generates a solid 1080p background with optional timecode.
        let base = if item.audio_visual == "timecode" { 96_000.0 } else { 16_000.0 };
        base * quality / compression::reference_bpp(&preset.codec)
    } else {
        if item.width < 2 || item.height < 2 {
            return None;
        }
        let (w, h) = estimated_output_dimensions(item, preset);
        let pixels = w as f64 * h as f64;
        let chroma = match resolved_chroma(item, preset) {
            "422" => 1.22,
            "444" => 1.5,
            _ => 1.0,
        };
        let depth = if resolved_bit_depth(item, preset) == 10 { 1.12 } else { 1.0 };
        // A larger raster and shorter frame intervals add redundant samples.
        // Anchor the heuristic at 1080p30 without assuming an available GPU.
        let density = (pixels / (1920.0 * 1080.0)).powf(-0.15).clamp(0.6, 1.8)
            * (fps / 30.0).powf(-0.35).clamp(0.5, 2.0);
        pixels * fps * quality * complexity(item, source_fps) * density * chroma * depth
    };
    let tracks = f64::from(output_audio_tracks(item));
    let audio_bps = tracks * output_audio_bitrate(item, preset) as f64;
    let payload = (video_bps.max(compression::MIN_VIDEO_BITRATE as f64) + audio_bps) * duration / 8.0;
    let frames = (duration * fps).ceil();
    let packets = tracks * (duration * 48_000.0 / 1024.0).ceil();
    if !payload.is_finite() || !frames.is_finite() || !packets.is_finite() {
        return None;
    }
    let bytes = compression::muxed_bytes(payload, frames, packets, &container);
    (bytes < u64::MAX).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forecast_tracks_quality_geometry_audio_and_trim_without_probing() {
        let mut item = QueueItem {
            source: "absent.mp4".into(),
            media_kind: "video".into(),
            codec: "HEVC".into(),
            width: 1920,
            height: 1080,
            duration: 60.0,
            frame_rate: "30/1".into(),
            bitrate: 6_000_000,
            ..QueueItem::default()
        };
        let mut preset = preset_with_defaults("test", "test", "h265", "");
        preset.bitrate_mode = "crf".into();
        preset.crf = 23;
        let baseline = estimate(&item, &preset).unwrap();
        preset.crf = 29;
        assert!(estimate(&item, &preset).unwrap() < baseline);
        preset.crf = 23;
        item.external_audio = "absent.wav".into();
        assert!(estimate(&item, &preset).unwrap() > baseline);
        item.external_audio.clear();
        item.edits = Some(MediaEdits { trim_start: 30.0, ..MediaEdits::default() });
        let trimmed = estimate(&item, &preset).unwrap();
        assert!(trimmed < baseline);
        preset.resolution_mode = "scale_percent".into();
        preset.scale_percent = 50;
        assert!(estimate(&item, &preset).unwrap() < trimmed);
        preset.codec = "copy".into();
        assert!(estimate(&item, &preset).is_none());
        preset.codec = "h265".into();
        preset.output_container = "wav".into();
        assert!(estimate(&item, &preset).is_none());
    }
}
