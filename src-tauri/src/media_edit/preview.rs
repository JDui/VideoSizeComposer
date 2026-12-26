//! One foreground seek and one speculative window may run concurrently.
//! The editor owns the bounded image cache. Nothing is written to disk here.
use super::*;
use std::process::Output;
use std::sync::atomic::AtomicU64;

pub(super) static EXACT: Lane = Lane::new();
pub(super) static WINDOW: Lane = Lane::new();

pub(super) struct Lane {
    latest: AtomicU64,
    gate: Mutex<()>,
}

pub(super) struct Ticket<'a> {
    lane: &'a Lane,
    id: u64,
}

impl Lane {
    pub(super) const fn new() -> Self {
        Self {
            latest: AtomicU64::new(0),
            gate: Mutex::new(()),
        }
    }

    pub(super) fn request(&self, request_id: Option<u64>) -> Ticket<'_> {
        let id = if let Some(id) = request_id {
            self.latest.fetch_max(id, Ordering::Relaxed);
            id
        } else {
            self.latest.fetch_add(1, Ordering::Relaxed) + 1
        };
        Ticket { lane: self, id }
    }
}

impl Ticket<'_> {
    pub(super) fn check(&self) -> Result<(), String> {
        if self.id == self.lane.latest.load(Ordering::Relaxed) {
            Ok(())
        } else {
            Err("预览请求已过期".into())
        }
    }

    pub(super) fn run(&self, command: &mut Command) -> Result<Output, String> {
        self.check()?;
        let _permit = self.lane.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.check()?;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("无法启动预览：{e}"))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        // Drain both pipes even on Windows where the pipe capacity is small.
        // A newer request interrupts a long GOP decode, not just its UI update.
        let output = thread::scope(|scope| -> Result<Output, String> {
            let images = scope.spawn(move || read_capped(stdout, 24 * 1024 * 1024));
            let stats = scope.spawn(move || read_capped(stderr, 128 * 1024));
            let started = Instant::now();
            let status = loop {
                let poll = match self.check() {
                    Err(error) => Err(error),
                    Ok(()) if started.elapsed() >= Duration::from_secs(30) => {
                        Err("预览解码超时".into())
                    }
                    Ok(()) => child.try_wait().map_err(|e| e.to_string()),
                };
                match poll {
                    Ok(Some(status)) => break status,
                    Ok(None) => thread::sleep(Duration::from_millis(4)),
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                }
            };
            let stdout = images.join().map_err(|_| "预览图片读取失败")??;
            let stderr = stats.join().map_err(|_| "预览时间戳读取失败")??;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        })?;
        self.check()?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "预览失败：{}",
                detail.chars().take(1200).collect::<String>()
            ));
        }
        Ok(output)
    }
}

fn read_capped(reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("预览数据超出单次读取上限".into());
    }
    Ok(bytes)
}

/// One directory index for the open sequence. Reuse the sorted file list
/// (including any gaps in numbering), never the rendered pixels.
pub(super) fn sequence_image(item: &mut QueueItem, frame: usize) -> Result<String, String> {
    struct Index {
        source: String,
        stamp: SystemTime,
        paths: Vec<String>,
    }
    static INDEX: Mutex<Option<Index>> = Mutex::new(None);
    let stamp = Path::new(&item.source)
        .parent()
        .and_then(|dir| dir.metadata().ok()?.modified().ok());
    let mut index = INDEX.lock().unwrap_or_else(|e| e.into_inner());
    let selected = |paths: &[String]| {
        paths
            .get(frame.min(paths.len().saturating_sub(1)))
            .cloned()
            .ok_or_else(|| "序列没有可预览的帧".to_owned())
    };
    if let Some(cached) = index.as_ref() {
        if cached.source == item.source
            && Some(cached.stamp) == stamp
            && cached.paths.len() == item.sequence_frame_count as usize
        {
            return selected(&cached.paths);
        }
    }
    hydrate_sequence_frames(item)?;
    let paths = std::mem::take(&mut item.sequence_frames);
    let result = selected(&paths)?;
    if let Some(stamp) =
        stamp.filter(|_| paths.iter().map(|p| p.capacity() + 24).sum::<usize>() <= 16 * 1024 * 1024)
    {
        *index = Some(Index {
            source: item.source.clone(),
            stamp,
            paths,
        });
    }
    Ok(result)
}

pub(super) fn window(
    plan: &PreviewPlan,
    fps: f64,
    timeline_at: f64,
    ticket: &Ticket<'_>,
) -> Result<Vec<PreviewFrame>, String> {
    // Bound both source time and frame count. Never decode across a join.
    let radius = (20.0 / fps.max(1.0)).min(0.35);
    let start = (plan.at - radius)
        .min(plan.source_range.end - 2.0 * radius)
        .max(plan.source_range.start);
    let end = (start + 2.0 * radius).min(plan.source_range.end);
    if !start.is_finite() || !end.is_finite() || end <= start {
        return Ok(Vec::new());
    }
    let filter = format!(
        "settb=AVTB,trim=start={start:.6}:end={end:.6},{}",
        plan.filters
    );
    let mut ffmpeg = command_with_hidden_window(resolve_tool("ffmpeg"));
    // Preserve the true relative PTS across input seeking and nonzero stream
    // start times. Packet sizes delimit JPEGs without guessing byte markers.
    ffmpeg.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostats",
        "-copyts",
        "-start_at_zero",
        "-threads",
        &plan.decode_threads.min(8).to_string(),
        "-ss",
        &format!("{start:.6}"),
        "-i",
        &plan.input,
        "-map",
        "0:v:0",
        "-an",
        "-vf",
        &filter,
        "-filter_threads",
        "1",
        "-threads",
        "2",
        "-frames:v",
        "48",
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000000",
        "-stats_enc_post",
        "pipe:2",
        "-stats_enc_post_fmt",
        "VSC {pts} {tb} {size}",
        "-c:v",
        "mjpeg",
        "-q:v",
        "3",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    let output = ticket.run(&mut ffmpeg)?;
    let mut bytes = output.stdout.as_slice();
    let mut frames: Vec<PreviewFrame> = Vec::new();
    let stats = String::from_utf8_lossy(&output.stderr);
    const INVALID: &str = "预览帧与时间戳不匹配";
    for line in stats.lines().filter_map(|line| line.strip_prefix("VSC ")) {
        ticket.check()?;
        let mut fields = line.split_ascii_whitespace();
        let pts = fields
            .next()
            .and_then(|n| n.parse::<i64>().ok())
            .ok_or(INVALID)?;
        let tb = fields.next().and_then(rational_to_f64).ok_or(INVALID)?;
        let len = fields
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or(INVALID)?;
        let local = pts as f64 * tb;
        let seconds = (timeline_at - plan.at) + local;
        let jpeg = bytes.get(..len).ok_or(INVALID)?;
        if !seconds.is_finite()
            || local < start - 0.000001
            || local >= end + 0.000001
            || frames.last().is_some_and(|prev| prev.seconds >= seconds)
            || !jpeg.starts_with(&[0xff, 0xd8])
            || !jpeg.ends_with(&[0xff, 0xd9])
        {
            return Err(INVALID.into());
        }
        bytes = &bytes[len..];
        frames.push(PreviewFrame {
            seconds: seconds.max(0.0),
            src: format!("data:image/jpeg;base64,{}", BASE64_STANDARD.encode(jpeg)),
        });
    }
    if !bytes.is_empty() {
        return Err(INVALID.into());
    }
    Ok(frames)
}
