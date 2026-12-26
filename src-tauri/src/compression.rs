//! Rate control shared by video, external-audio and Alpha encodes.
//!
//! Target size is a ceiling for the main output, in decimal MB. CRF cannot
//! predict bytes exactly: the initial quality estimate is constrained by a
//! bitrate budget, then corrected using the completed temporary file.

pub(crate) const DEFAULT_CRF: u8 = 23;
pub(crate) const DEFAULT_TARGET_SIZE_MB: f64 = 99.0;
pub(crate) const MIN_VIDEO_BITRATE: u64 = 16_000;
pub(crate) const MAX_TARGET_ATTEMPTS: usize = 3;
const MB: f64 = 1_000_000.0;

/// Shared CRF 23 baseline for the target-size budget and metadata forecast.
pub(crate) fn reference_bpp(codec: &str) -> f64 {
    match codec {
        "h265" => 0.065,
        "av1" => 0.05,
        _ => 0.10,
    }
}

pub(crate) fn crf_bpp(codec: &str, crf: u8) -> f64 {
    reference_bpp(codec) * 2.0_f64.powf((f64::from(DEFAULT_CRF) - f64::from(crf)) / 6.0)
}

/// Container headers and packet tables for both metadata and sampled forecasts.
pub(crate) fn muxed_bytes(payload: f64, frames: f64, audio_packets: f64, container: &str) -> u64 {
    let mux = match container {
        "mp4" | "mov" | "m4v" => 2048.0 + frames * 18.0 + audio_packets * 8.0,
        "webm" | "mkv" => 1024.0 + (frames + audio_packets) * 8.0,
        "ts" | "mts" | "m2ts" => 4096.0 + payload * 0.07,
        _ => 4096.0 + payload * 0.015,
    };
    (payload + mux).ceil() as u64
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TargetSizePlan {
    pub target_bytes: u64,
    pub video_bitrate: u64,
    /// Per output audio track. Zero when the output has no audio.
    pub audio_bitrate: u64,
    pub crf: u8,
    audio_tracks: u32,
    duration: f64,
    mux_reserve: u64,
}

pub(crate) fn target_bytes(size_mb: f64) -> Result<u64, String> {
    let bytes = size_mb * MB;
    if !size_mb.is_finite() || bytes < 1.0 || bytes > (u64::MAX / 4) as f64 {
        return Err("目标体积必须是有效的正数（MB）".into());
    }
    Ok(bytes.floor() as u64)
}

pub(crate) fn target_plan(
    size_mb: f64,
    duration: f64,
    audio_tracks: u32,
    width: u64,
    height: u64,
    fps: f64,
    codec: &str,
) -> Result<TargetSizePlan, String> {
    let target_bytes = target_bytes(size_mb)?;
    if !duration.is_finite() || duration <= 0.0 {
        return Err("目标体积模式需要有效的输出时长，请重新读取素材或检查片段范围".into());
    }
    if width == 0 || height == 0 || !fps.is_finite() || fps <= 0.0 {
        return Err("目标体积模式需要有效的输出尺寸和帧率".into());
    }
    // Reserve headers, interleaving, audio padding, and panorama metadata.
    let mux_reserve = ((target_bytes as f64 * 0.03).ceil() as u64).max(16_384);
    let available_bytes = target_bytes
        .checked_sub(mux_reserve)
        .ok_or_else(|| "目标体积过小，无法容纳封装信息，请增大目标体积".to_string())?;
    let total_bitrate = available_bytes as f64 * 8.0 / duration;
    // Keep the existing 320 kbps at generous budgets. Smaller targets allocate
    // approximately 15% to audio, within 64–320 kbps per track.
    let audio_bitrate = if audio_tracks == 0 {
        0
    } else {
        ((total_bitrate * 0.15 / f64::from(audio_tracks)).clamp(64_000.0, 320_000.0) / 1_000.0)
            .floor() as u64
            * 1_000
    };
    let video_bitrate = total_bitrate - audio_bitrate as f64 * f64::from(audio_tracks);
    if !video_bitrate.is_finite() || video_bitrate < MIN_VIDEO_BITRATE as f64 {
        return Err(format!(
            "目标体积过小，无法容纳 {:.2} 秒视频及 {} 条音轨，请增大目标体积或缩短片段",
            duration, audio_tracks
        ));
    }
    let video_bitrate = video_bitrate.floor() as u64;
    // Empirical starting point, not a content-independent CRF/size conversion.
    // Actual output bytes, rather than this estimate, decide success.
    let reference_bitrate = width as f64 * height as f64 * fps * reference_bpp(codec);
    let crf = (f64::from(DEFAULT_CRF) + 6.0 * (reference_bitrate / video_bitrate as f64).log2())
        .round()
        .clamp(5.0, 50.0) as u8;
    Ok(TargetSizePlan {
        target_bytes,
        video_bitrate,
        audio_bitrate,
        crf,
        audio_tracks,
        duration,
        mux_reserve,
    })
}

impl TargetSizePlan {
    pub fn corrected(self, actual_bytes: u64) -> Result<Self, String> {
        if actual_bytes <= self.target_bytes {
            return Ok(self);
        }
        let audio_bytes =
            self.audio_bitrate as f64 * f64::from(self.audio_tracks) * self.duration / 8.0;
        let video_budget = self.target_bytes as f64 - self.mux_reserve as f64 - audio_bytes;
        let measured_video = (actual_bytes as f64 - audio_bytes - self.mux_reserve as f64)
            .max(actual_bytes as f64 * 0.1);
        // Reduce both quality demand and the cap. Audio and mux bytes do not
        // shrink with video CRF, so exclude them from the correction ratio.
        let ratio = (video_budget / measured_video * 0.92).clamp(0.1, 0.9);
        let video_bitrate = (self.video_bitrate as f64 * ratio).floor() as u64;
        if video_bitrate < MIN_VIDEO_BITRATE {
            return Err("目标体积过小，校正后视频码率不足，请增大目标体积或缩短片段".into());
        }
        let crf = (f64::from(self.crf) + (6.0 * (1.0 / ratio).log2()).max(1.0))
            .ceil()
            .clamp(5.0, 50.0) as u8;
        Ok(Self {
            video_bitrate,
            crf,
            ..self
        })
    }
}

pub(crate) fn quality_args(encoder: &str, crf: u8, bitrate_cap: Option<u64>) -> Vec<String> {
    let quality = crf.clamp(5, 50).to_string();
    let mut args = if encoder.ends_with("_nvenc") {
        vec![
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            quality,
            "-b:v".into(),
            bitrate_cap.unwrap_or(0).to_string(),
        ]
    } else if encoder == "libaom-av1" {
        vec![
            "-crf".into(),
            quality,
            "-b:v".into(),
            bitrate_cap.unwrap_or(0).to_string(),
        ]
    } else {
        // x264/x265 ignore an average bitrate when CRF is enabled. VBV is the
        // explicit constraint in target mode; plain CRF has no bitrate cap.
        vec!["-crf".into(), quality]
    };
    if let Some(bitrate) = bitrate_cap {
        args.extend([
            "-maxrate".into(),
            bitrate.to_string(),
            "-bufsize".into(),
            bitrate.saturating_mul(2).to_string(),
        ]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_budget_uses_decimal_mb_trimmed_duration_and_all_audio_tracks() {
        let full = target_plan(99.0, 120.0, 2, 1920, 1080, 30.0, "h264").unwrap();
        let trimmed = target_plan(99.0, 60.0, 2, 1920, 1080, 30.0, "h264").unwrap();
        let silent = target_plan(99.0, 120.0, 0, 1920, 1080, 30.0, "h264").unwrap();
        assert_eq!(full.target_bytes, 99_000_000);
        assert_eq!(full.audio_bitrate, 320_000);
        assert_eq!(silent.video_bitrate - full.video_bitrate, 640_000);
        assert!(trimmed.video_bitrate > full.video_bitrate);
        assert!(trimmed.crf <= full.crf);
        let bytes = (full.video_bitrate + full.audio_bitrate * 2) as f64 * 120.0 / 8.0;
        assert!(bytes <= (full.target_bytes - full.mux_reserve) as f64);
    }

    #[test]
    fn small_targets_adapt_audio_and_reject_impossible_budgets() {
        let plan = target_plan(99.0, 3600.0, 1, 1920, 1080, 30.0, "h265").unwrap();
        assert_eq!(plan.audio_bitrate, 64_000);
        assert!(plan.video_bitrate >= MIN_VIDEO_BITRATE);
        assert!(target_plan(0.01, 60.0, 1, 320, 180, 24.0, "h264").is_err());
        assert!(target_plan(1.0, 3600.0, 1, 320, 180, 24.0, "h264").is_err());
        for size in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(target_bytes(size).is_err());
        }
        for duration in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(target_plan(99.0, duration, 1, 320, 180, 24.0, "h264").is_err());
        }
    }

    #[test]
    fn measured_overshoot_lowers_bitrate_and_quality_demand() {
        let plan = target_plan(99.0, 120.0, 1, 1920, 1080, 30.0, "h264").unwrap();
        let corrected = plan.corrected(120_000_000).unwrap();
        assert!(corrected.video_bitrate < plan.video_bitrate);
        assert!(corrected.crf > plan.crf);
        assert_eq!(corrected.target_bytes, plan.target_bytes);
        assert_eq!(corrected.audio_bitrate, plan.audio_bitrate);
        assert_eq!(
            plan.corrected(98_000_000).unwrap().video_bitrate,
            plan.video_bitrate
        );
    }

    #[test]
    fn software_and_hardware_quality_modes_use_their_own_rate_controls() {
        for crf in [5, 23, 50] {
            for encoder in ["libx264", "libx265"] {
                assert_eq!(quality_args(encoder, crf, None), ["-crf", &crf.to_string()]);
                let limited = quality_args(encoder, crf, Some(1_000_000));
                assert!(!limited.iter().any(|arg| arg == "-b:v"));
                assert!(limited
                    .windows(2)
                    .any(|pair| pair == ["-maxrate", "1000000"]));
            }
            let av1 = quality_args("libaom-av1", crf, None);
            assert!(av1.windows(2).any(|pair| pair == ["-b:v", "0"]));
            for encoder in ["h264_nvenc", "hevc_nvenc", "av1_nvenc"] {
                let args = quality_args(encoder, crf, None);
                assert!(args.windows(2).any(|pair| pair == ["-rc", "vbr"]));
                assert!(args
                    .windows(2)
                    .any(|pair| pair == ["-cq", &crf.to_string()]));
                assert!(args.windows(2).any(|pair| pair == ["-b:v", "0"]));
                assert!(!args.iter().any(|arg| arg == "-crf"));
            }
        }
    }
}
