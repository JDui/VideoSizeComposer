//! An opt-in estimate using the same FFmpeg output options as a real CRF job.
//! Only packet statistics leave FFmpeg. No trial file or output path is created.
use super::*;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SampleEstimate {
    pub(super) bytes: u64,
    pub(super) samples: usize,
    pub(super) seconds: f64,
    pub(super) encoder: String,
}

const TOTAL_LIMIT: Duration = Duration::from_secs(45);
const CLIP_LIMIT: Duration = Duration::from_secs(18);
const TIMEOUT: &str = "试编码耗时过长，已停止抽样，请使用基础估算";
const STATS_ERROR: &str = "未能读取可靠的编码包统计，已保留基础估算";

pub(super) fn sample(
    item: &QueueItem,
    preset: &Preset,
    cancel: &AtomicBool,
) -> Result<SampleEstimate, String> {
    let started = Instant::now();
    check(cancel, started)?;
    if preset.bitrate_mode != "crf"
        || !compression_controls_apply(preset)
        || !matches!(preset.codec.as_str(), "h264" | "h265" | "av1")
        || !(5..=50).contains(&preset.crf)
    {
        return Err("试编码估算仅适用于 H.264、H.265 或 AV1 的 CRF 模式".into());
    }
    let path = Path::new(&item.source);
    if item.media_kind != "video"
        || !item.segments.is_empty()
        || item.is_panorama
        || is_insv(path)
        || item.export_alpha_mask
        || !item.external_audio.trim().is_empty()
    {
        return Err(
            "仅支持普通单个视频。分段合并、全景、序列帧、外接音频和独立 Alpha 遮罩请使用基础估算"
                .into(),
        );
    }
    if !is_video(path) || !path.is_file() {
        return Err("无法读取试编码的源视频，请检查文件位置".into());
    }
    let duration = media_edit::duration(item);
    let fps = output_fps(preset)
        .or_else(|| rational_to_f64(&item.frame_rate))
        .unwrap_or_else(|| estimated_output_fps(item, preset));
    if !fps.is_finite()
        || !(1.0..=240.0).contains(&fps)
        || !duration.is_finite()
        || duration < 0.25
        || duration * fps < 5.0
    {
        return Err("有效片段过短或帧率不适合抽样，请使用基础估算".into());
    }
    let (width, height) = estimated_output_dimensions(item, preset);
    let pixels = width.saturating_mul(height);
    let (canvas_w, canvas_h) = media_edit::dimensions(item);
    let largest = pixels
        .max(u64::from(item.width) * u64::from(item.height))
        .max(canvas_w.saturating_mul(canvas_h));
    if largest >= LARGE_FRAME_PIXEL_THRESHOLD || width.max(height) > 8192 || item.audio_tracks > 8 {
        return Err("画面过大或音轨过多，已跳过试编码，请使用基础估算".into());
    }
    let mut preset = media_edit::effective_preset(item, preset);
    if preset.hdr_mode == "sdr"
        && matches!(preset.tone_map.as_str(), "" | "auto")
        && source_color(item).hdr_mode == "hlg"
        && item.peak_luminance < 600.0
        && item.max_cll < 300
    {
        return Err("此 HLG 转 SDR 任务需要额外检测高光，自动映射请使用基础估算".into());
    }
    // Only accept the metadata syntax produced by our probe. A colon in
    // x265-params would be interpreted as another (possibly file-writing) option.
    if preset.hdr_mode == "hdr10" && item.mastering_display.contains([':', '=']) {
        return Err("母版显示元数据无效，无法试编码".into());
    }
    if preset.lut_enabled {
        let lut = resolve_stored_lut_path(&executable_dir_path()?, &preset.lut_name);
        if !is_lut(&lut)
            || !lut.is_file()
            || lut.to_string_lossy().contains(['\r', '\n', '\'', ';'])
        {
            return Err("试编码无法安全读取此 LUT，请检查文件名与路径".into());
        }
    }

    let offset = item.edits.as_ref().map_or(0.0, |e| e.trim_start);
    let mut source = item.clone();
    // Seek at the input for each sample. Applying the full job's output-side
    // trim again would move the window by trim_start a second time.
    if let Some(edit) = &mut source.edits {
        edit.trim_start = 0.0;
        edit.trim_end = 0.0;
    }
    loop {
        check(cancel, started)?;
        let encoder = video_encoder(&source, &preset);
        let hardware = encoder.ends_with("_nvenc") || encoder.ends_with("_videotoolbox");
        let frames = if hardware {
            75.0
        } else if pixels > 4_000_000 || encoder == "libaom-av1" {
            30.0
        } else {
            48.0
        };
        let span = (frames / fps).clamp(0.5, 2.0);
        let samples = if duration <= span * 1.25 {
            1
        } else if duration < 3.0 * span {
            2
        } else if duration >= 120.0 {
            4
        } else {
            3
        };
        let section = duration / samples as f64;
        let length = span.min(section);
        let options = trial_options(&source, &preset, &encoder)?;
        let mut total = Totals::default();
        let mut fallback = false;
        for i in 0..samples {
            check(cancel, started)?;
            let at = offset + i as f64 * section + (section - length) * 0.5;
            let stats = match trial(&source.source, &options, at, length, cancel, started) {
                Ok(stats) => stats,
                Err(e) if hardware && preset.cpu_fallback && e.starts_with("试编码失败") => {
                    // Match the regular export's CPU fallback. Restart every
                    // sample so a single result never mixes two encoders.
                    preset.hardware = "cpu".into();
                    fallback = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            total.add(&stats, fps, length)?;
        }
        if fallback {
            continue;
        }
        check(cancel, started)?;
        return Ok(SampleEstimate {
            bytes: total.project(duration, fps, samples, &output_extension(&source, &preset)),
            samples,
            seconds: total.seconds,
            encoder,
        });
    }
}

fn trial_options(item: &QueueItem, preset: &Preset, encoder: &str) -> Result<Vec<String>, String> {
    let mut original = build_ffmpeg_args_with_sequence(item, preset, Path::new("-"), None);
    if audio_edit::mode(item) == AudioMode::Mute {
        // The explicit video-only map already excludes audio. The flag has
        // no value and would otherwise shift every subsequent option pair.
        original.retain(|arg| arg != "-an");
    }
    let input = original.iter().position(|s| s == "-i").ok_or(STATS_ERROR)?;
    // The ordinary video path has one input and paired output options.
    // Discard muxer-only flags, retaining maps, filters, CRF/CQ, pixel
    // format, color, encoder settings, output FPS and every audio track.
    let pairs = original
        .get(input + 2..original.len() - 1)
        .ok_or(STATS_ERROR)?;
    if pairs.len() % 2 != 0 || original.last().map(String::as_str) != Some("-") {
        return Err(STATS_ERROR.into());
    }
    let mut args = Vec::new();
    let mut x265 = "pools=2:frame-threads=2:log-level=error".to_string();
    for pair in pairs.chunks_exact(2) {
        match pair[0].as_str() {
            "-movflags" | "-tag:v" | "-map_metadata" => {}
            "-x265-params" => x265 = format!("{}:{x265}", pair[1]),
            "-map" | "-c:v" | "-vf" | "-rc" | "-cq" | "-crf" | "-b:v" | "-pix_fmt" | "-preset"
            | "-cpu-used" | "-row-mt" | "-color_primaries" | "-color_trc" | "-colorspace"
            | "-color_range" | "-c:a" | "-b:a" | "-r" => args.extend_from_slice(pair),
            // Never forward an output filename, additional input, log/pass
            // file or a new, unreviewed option into a background trial.
            _ => return Err(STATS_ERROR.into()),
        }
    }
    if encoder == "libx265" {
        args.extend(["-x265-params".into(), x265]);
    }
    Ok(args)
}

fn check(cancel: &AtomicBool, started: Instant) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("已取消试编码估算".into())
    } else if started.elapsed() >= TOTAL_LIMIT {
        Err(TIMEOUT.into())
    } else {
        Ok(())
    }
}

fn trial(
    source: &str,
    options: &[String],
    at: f64,
    length: f64,
    cancel: &AtomicBool,
    started: Instant,
) -> Result<String, String> {
    check(cancel, started)?;
    let mut child = command_with_hidden_window(resolve_tool("ffmpeg"))
        // FFREPORT can otherwise enable an on-disk log independently of
        // command-line options, including a user-configured file name.
        .env_remove("FFREPORT")
        .args([
            "-nostdin",
            "-n",
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostats",
            "-filter_threads",
            "2",
            "-filter_complex_threads",
            "2",
            "-threads:v",
            "2",
            "-protocol_whitelist",
            "file,pipe",
            "-ss",
            &format!("{at:.6}"),
            "-i",
            source,
            "-t",
            &format!("{length:.6}"),
        ])
        .args(options)
        .args([
            "-threads:v",
            "3",
            "-threads:a",
            "1",
            "-stats_mux_pre",
            "pipe:1",
            "-stats_mux_pre_fmt",
            "{sidx} {size} {key} {pts}",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动试编码：{e}"))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let clip_start = Instant::now();
    thread::scope(|scope| {
        let stats = scope.spawn(move || read_stream(stdout, 512 * 1024));
        let errors = scope.spawn(move || read_stream(stderr, 32 * 1024));
        let status = loop {
            let poll = check(cancel, started).and_then(|_| {
                if clip_start.elapsed() >= CLIP_LIMIT {
                    return Err(TIMEOUT.into());
                }
                child
                    .try_wait()
                    .map_err(|e| format!("无法查询试编码进程：{e}"))
            });
            match poll {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            }
        };
        let stats = stats.join().map_err(|_| STATS_ERROR)??;
        let errors = errors.join().map_err(|_| STATS_ERROR)??;
        if !status.success() {
            if errors.contains("stats_mux_pre") {
                return Err("当前 FFmpeg 不支持编码包统计，请使用基础估算".into());
            }
            return Err(format!(
                "试编码失败：{}",
                errors.trim().chars().take(300).collect::<String>()
            ));
        }
        Ok(stats)
    })
}

fn read_stream(reader: impl Read, limit: u64) -> Result<String, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| STATS_ERROR)?;
    if bytes.len() as u64 > limit {
        return Err(STATS_ERROR.into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Default)]
struct Totals {
    seconds: f64,
    video: f64,
    first_extra: f64,
    audio: f64,
    audio_packets: usize,
}

impl Totals {
    fn add(&mut self, stats: &str, fps: f64, length: f64) -> Result<(), String> {
        let mut count = 0;
        let mut video = 0.0;
        let mut key = 0.0;
        for line in stats.lines() {
            let mut fields = line.split_ascii_whitespace();
            let index = fields
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or(STATS_ERROR)?;
            let bytes = fields
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or(STATS_ERROR)? as f64;
            let kind = fields.next().ok_or(STATS_ERROR)?;
            let pts = fields
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or(STATS_ERROR)?;
            if index == 0 {
                if count == 0 && kind == "K" {
                    key = bytes;
                }
                video += bytes;
                count += 1;
            } else if pts >= 0 {
                // AAC encoder delay produces one extra packet per trial.
                self.audio += bytes;
                self.audio_packets += 1;
            }
        }
        if count < 3
            || video <= 0.0
            || (count as f64 - length * fps).abs() > (length * fps * 0.4).max(2.0)
        {
            return Err("有效抽样帧不足或帧率波动过大，请使用基础估算".into());
        }
        let extra = (key - (video - key) / (count - 1) as f64).max(0.0);
        self.video += video - extra;
        self.first_extra += extra;
        self.seconds += length;
        Ok(())
    }

    fn project(&self, duration: f64, fps: f64, samples: usize, container: &str) -> u64 {
        let scale = duration / self.seconds;
        // Do not extrapolate an artificial IDR every 0.5–2 seconds.
        // Keep natural scene changes, then budget one initial IDR per
        // typical 250-frame group, including one for a very short output.
        let frames = duration * fps;
        let video =
            self.video * scale + self.first_extra / samples as f64 * (frames / 250.0).ceil();
        let payload = video + self.audio * scale;
        let audio_packets = self.audio_packets as f64 * scale;
        compression::muxed_bytes(payload, frames, audio_packets, container)
    }
}
