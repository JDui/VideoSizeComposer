//! Identify chapters of one recording without decoding the entire recording.
//! The UI keeps the original rows. Only confirmed runs of two or more are returned.
use super::*;
use chrono::{DateTime, NaiveDateTime};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Segment {
    pub(super) source: String,
    pub(super) duration: f64,
    pub(super) size_bytes: u64,
    pub(super) trim_start: f64,
    pub(super) trim_end: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) recorded_at: Option<i64>,
}

// GoPro's middle digits increment, not the final recording number. Legacy
// cameras start with GOPRxxxx and continue with GP01xxxx.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Series {
    GoPro(String, String),
    Dji(String),
    Numbered(String, String),
    Unnumbered,
}

fn chapter(stem: &str) -> (Series, Option<u64>, Option<i64>) {
    let stem = stem.to_ascii_uppercase();
    if stem.len() == 8 && stem.is_ascii() && stem[4..].bytes().all(|b| b.is_ascii_digit()) {
        let series = |prefix: &str| Series::GoPro(prefix.into(), stem[4..].into());
        if &stem[..4] == "GOPR" {
            return (series("GP"), Some(0), None);
        }
        if matches!(&stem[..2], "GP" | "GH" | "GX" | "GS" | "GR") {
            if let Ok(number) = stem[2..4].parse() {
                return (series(&stem[..2]), Some(number), None);
            }
        }
    }
    // DJI_20250717180003_0005_D.MP4 has a different timestamp per chapter.
    let mut name = stem.as_str();
    let mut captured = None;
    if let Some(rest) = stem.strip_prefix("DJI_") {
        name = rest;
        if let Some((date, tail)) = rest.split_once('_') {
            if let Some(at) = (date.len() == 14)
                .then(|| NaiveDateTime::parse_from_str(date, "%Y%m%d%H%M%S").ok())
                .flatten()
            {
                captured = Some(at.and_utc().timestamp_millis());
                name = tail;
            }
        }
        // Use the camera counter, not the last number in an export suffix
        // such as _h265_Dcine10 or _AV1_Dcine. Keep different exports apart.
        let digits = name.bytes().take_while(u8::is_ascii_digit).count();
        let (counter, suffix) = name.split_at(digits);
        if (4..=8).contains(&digits) && (suffix.is_empty() || suffix.starts_with(['_', '-', ' '])) {
            return (Series::Dji(suffix.into()), counter.parse().ok(), captured);
        }
        if captured.is_none() {
            name = &stem;
        }
    }
    if let Some((prefix, digits, suffix)) = split_sequence_stem(name) {
        if let Ok(number) = digits.parse() {
            let prefix = if captured.is_some() {
                format!("DJI_{prefix}")
            } else {
                prefix.to_owned()
            };
            return (
                Series::Numbered(prefix, suffix.into()),
                Some(number),
                captured,
            );
        }
    }
    (Series::Unnumbered, None, captured)
}

struct Probe {
    streams: Value,
    source: String,
    hevc_config: Option<String>,
    signature: OnceLock<Option<Vec<String>>>,
    duration: f64,
    fps: f64,
    captured: Option<i64>,
}

fn probe(source: &str) -> Result<Probe, String> {
    // The concat demuxer binds streams by index. Compare their ordered layouts,
    // including codec initialization data, audio layouts, time bases and rotation.
    let output = command_with_hidden_window(resolve_tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-show_data_hash",
            "crc32",
            "-show_entries",
            concat!(
                "stream=codec_type,codec_name,profile,codec_tag_string,extradata_hash,",
                "width,height,pix_fmt,sample_aspect_ratio,field_order,color_range,color_space,",
                "color_transfer,color_primaries,sample_rate,channels,channel_layout,sample_fmt,",
                "time_base,r_frame_rate,avg_frame_rate,duration:stream_tags=creation_time,rotate:",
                "stream_side_data=rotation:format=duration:format_tags=creation_time"
            ),
            "-of",
            "json",
            "-i",
            source,
        ])
        .output()
        .map_err(|e| format!("无法运行 ffprobe：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "无法分析分段 {source}：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut data: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let format = data["format"].take();
    let streams = data["streams"].as_array_mut().ok_or("无法读取分段轨道")?;
    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video")
        .ok_or_else(|| format!("分段没有视频轨道：{source}"))?;
    let duration = [&video["duration"], &format["duration"]]
        .into_iter()
        .find_map(|v| {
            v.as_str()?
                .parse::<f64>()
                .ok()
                .filter(|s| s.is_finite() && *s > 0.0)
        })
        .ok_or_else(|| format!("无法读取分段时长：{source}"))?;
    let fps = ["avg_frame_rate", "r_frame_rate"]
        .into_iter()
        .find_map(|key| {
            let (n, d) = video[key].as_str()?.split_once('/')?;
            let rate = n.parse::<f64>().ok()? / d.parse::<f64>().ok()?;
            (rate.is_finite() && rate > 0.0).then_some(rate)
        })
        .ok_or_else(|| format!("无法读取分段帧率：{source}"))?;
    let captured = [&video["tags"], &format["tags"]]
        .into_iter()
        .find_map(|tags| {
            DateTime::parse_from_rfc3339(tags["creation_time"].as_str()?)
                .ok()
                .map(|v| v.timestamp_millis())
        });
    let single_hevc = video["codec_name"] == "hevc"
        && streams
            .iter()
            .filter(|s| s["codec_type"] == "video")
            .count()
            == 1;
    let mut hevc_config = None;
    for stream in streams {
        if let Some(fields) = stream.as_object_mut() {
            if single_hevc && fields.get("codec_type").is_some_and(|kind| kind == "video") {
                hevc_config = fields
                    .remove("extradata_hash")
                    .and_then(|v| v.as_str().map(str::to_owned));
            }
            fields.remove("duration");
            fields.remove("avg_frame_rate");
            if let Some(tags) = fields.remove("tags") {
                if let Some(rotate) = tags.get("rotate") {
                    fields.insert("rotate".into(), rotate.clone());
                }
            }
        }
    }
    Ok(Probe {
        streams: data["streams"].take(),
        source: source.into(),
        hevc_config,
        signature: OnceLock::new(),
        duration,
        fps,
        captured,
    })
}

impl Probe {
    fn compatible(&self, other: &Self) -> bool {
        if self.streams != other.streams || (self.fps - other.fps).abs() > self.fps * 0.002 {
            return false;
        }
        if self.hevc_config == other.hevc_config {
            return true;
        }
        // Independently encoded HEVC chapters often differ in their HRD
        // buffering hints. Fail closed on a real VPS/SPS/PPS change.
        let headers = |info: &Self| hevc_config::parameter_signature(&info.source);
        self.hevc_config.is_some()
            && other.hevc_config.is_some()
            && self
                .signature
                .get_or_init(|| headers(self))
                .as_ref()
                .is_some_and(|sig| {
                    other.signature.get_or_init(|| headers(other)).as_ref() == Some(sig)
                })
    }
}

pub(super) fn validate(segments: &[Segment]) -> Result<(), String> {
    if segments.len() == 1 {
        return Err("合并至少需要两段视频".into());
    }
    let mut seen = HashSet::new();
    let mut first: Option<Probe> = None;
    for part in segments {
        let path = Path::new(&part.source);
        if !is_video(path)
            || is_insv(path)
            || part.source.contains(['\r', '\n', '\0'])
            || !path.is_file()
        {
            return Err(format!("分段文件无效或已丢失：{}", part.source));
        }
        let real = path.canonicalize().map_err(|e| e.to_string())?;
        if !seen.insert(real) {
            return Err(format!("合并包含重复分段：{}", part.source));
        }
        let info = probe(&part.source)?;
        if path.metadata().map_err(|e| e.to_string())?.len() != part.size_bytes
            || !part.duration.is_finite()
            || (part.duration - info.duration).abs() > 0.002
        {
            return Err(format!("分段文件已改变，请重新导入：{}", part.source));
        }
        let end = if part.trim_end == 0.0 {
            part.duration
        } else {
            part.trim_end
        };
        if !part.trim_start.is_finite()
            || !end.is_finite()
            || part.trim_start < 0.0
            || end <= part.trim_start
            || end > part.duration
        {
            return Err(format!("分段时间范围无效：{}", part.source));
        }
        if let Some(original) = &first {
            if !original.compatible(&info) {
                return Err(format!("分段轨道、时间基或编码参数不一致：{}", part.source));
            }
        } else {
            first = Some(info);
        }
    }
    Ok(())
}

struct Clip {
    part: Segment,
    number: Option<u64>,
    info: Probe,
}

// Decode native-rate frames on both sides of a candidate join, never a full
// action-camera chapter. RGB retains cuts between colours of similar luminance.
const FRAME_BYTES: usize = 48 * 27 * 3;

fn edge(clip: &Clip, tail: bool, count: usize) -> Result<Vec<u8>, String> {
    let mut cmd = command_with_hidden_window(resolve_tool("ffmpeg"));
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "2",
        "-filter_threads",
        "1",
    ]);
    if tail {
        let start = (clip.info.duration - (count + 3) as f64 / clip.info.fps).max(0.0);
        cmd.arg("-ss").arg(format!("{start:.6}"));
    }
    let limit = if tail { count * 2 + 8 } else { count };
    let output = cmd
        .args([
            "-i",
            &clip.part.source,
            "-map",
            "0:v:0",
            "-vf",
            "scale=48:27:flags=area,format=rgb24",
            "-fps_mode",
            "passthrough",
            "-frames:v",
        ])
        .arg(limit.to_string())
        .args(["-threads", "1", "-f", "rawvideo", "pipe:1"])
        .output()
        .map_err(|e| format!("无法运行 ffmpeg：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "无法读取首尾帧 {}：{}",
            clip.part.source,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    // If the estimated seek ran into a variable-rate burst we may not actually
    // have decoded the tail. Decline the match rather than remove the wrong frames.
    if tail && output.stdout.len() >= limit * FRAME_BYTES {
        return Ok(Vec::new());
    }
    Ok(output.stdout)
}

fn distance(a: &[u8], b: &[u8]) -> f64 {
    let sum: u32 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u32).sum();
    sum as f64 / FRAME_BYTES as f64
}

fn motion(frames: &[&[u8]]) -> f64 {
    let sum: f64 = frames.windows(2).map(|p| distance(p[0], p[1])).sum();
    sum / (frames.len() - 1) as f64
}

// A fade through a solid colour can have plenty of temporal motion but no
// spatial evidence that these are the same scene.
fn has_detail(frame: &[u8]) -> bool {
    let mut channels = [0u32; 3];
    for (i, value) in frame.iter().enumerate() {
        channels[i % 3] += *value as u32;
    }
    let means = channels.map(|sum| (sum / (FRAME_BYTES / 3) as u32) as u8);
    let contrast: u32 = frame
        .iter()
        .enumerate()
        .map(|(i, value)| value.abs_diff(means[i % 3]) as u32)
        .sum();
    contrast > 3 * FRAME_BYTES as u32
}

// Only remove frames when matching the full suffix against the prefix gives a
// significantly better result than a normal one-frame motion step. A stationary
// camera or a held frame provides no basis for estimating an overlap.
fn overlap(left: &[&[u8]], right: &[&[u8]], step: f64) -> usize {
    let mut best = (0, 0.40);
    let mut second = f64::INFINITY;
    for n in 1..=left.len().min(right.len()) {
        let a = &left[left.len() - n..];
        let b = &right[..n];
        if distance(a[0], b[0]) > 2.0 || distance(a[n - 1], b[n - 1]) > 2.0 {
            continue;
        }
        let baseline = if n == 1 { step } else { motion(b) };
        if baseline < 0.35 {
            continue;
        }
        let error = a.iter().zip(b).map(|(x, y)| distance(x, y)).sum::<f64>() / n as f64;
        let score = error / baseline;
        let tolerance = if n == 1 { 0.65 } else { 1.5 };
        if error > tolerance || score > 0.40 {
            continue;
        }
        if score <= best.1 {
            if best.0 != 0 {
                second = best.1;
            }
            best = (n, score);
        } else {
            second = second.min(score);
        }
    }
    // Repetitive motion can match several offsets. Keep all frames if unsure.
    if second < best.1 + 0.08 {
        0
    } else {
        best.0
    }
}

fn join(left: &Clip, right: &Clip, series: &Series) -> Result<Option<f64>, String> {
    if let (Some(a), Some(b)) = (left.number, right.number) {
        if a.checked_add(1) != Some(b) {
            return Ok(None);
        }
    }
    let delta = left
        .info
        .captured
        .zip(right.info.captured)
        .map(|(a, b)| (b - a) as f64 / 1000.0);
    // Some cameras copy the recording's single creation_time into every chapter.
    // In that case the tag offers no timing evidence, positive or negative.
    let dji = matches!(series, Series::Dji(_));
    let tolerance = if dji { 2.1 } else { 2.05 };
    if delta.is_some_and(|d| d != 0.0 && (d - left.info.duration).abs() > tolerance)
        || !left.info.compatible(&right.info)
    {
        return Ok(None);
    }
    let timed = delta.is_some_and(|d| {
        d > 0.0 && (d - left.info.duration).abs() <= if dji { tolerance } else { 1.05 }
    });
    let timed_chapter = dji && timed && left.info.duration >= 120.0;
    let count = left.info.fps.ceil().clamp(8.0, 60.0) as usize;
    let tail = edge(left, true, count)?;
    let head = edge(right, false, count)?;
    let a: Vec<_> = tail.chunks_exact(FRAME_BYTES).collect();
    let b: Vec<_> = head.chunks_exact(FRAME_BYTES).collect();
    if a.len() < 3 || b.len() < 3 {
        return Ok(None);
    }
    let a = &a[a.len().saturating_sub(count)..];
    let last = a[a.len() - 1];
    if !has_detail(last) || !has_detail(b[0]) {
        return Ok(None);
    }
    let before = motion(&a[a.len().saturating_sub(5)..]);
    let after = motion(&b[..b.len().min(5)]);
    let repeated = overlap(a, &b, before.min(after));
    if repeated > 0 && (!timed_chapter || repeated >= 3) {
        let seconds = repeated as f64 / left.info.fps;
        if seconds + 0.5 / left.info.fps >= left.info.duration.min(right.info.duration)
            || (matches!(series, Series::Unnumbered) && repeated < 3 && !timed)
        {
            return Ok(None);
        }
        return Ok(Some(left.info.duration - seconds));
    }
    let chapter = matches!(series, Series::GoPro(..));
    if !timed && matches!(series, Series::Unnumbered) {
        return Ok(None);
    }
    let step = (before + after) / 2.0;
    let difference = distance(last, b[0]);
    // A tripod can have almost no inter-frame motion. For long DJI chapters
    // with consecutive counters and matching recording clocks require a
    // detailed, close match both at the seam and in the neighbouring frames.
    if timed_chapter && difference <= 1.8 {
        let neighbours = a
            .iter()
            .rev()
            .zip(&b)
            .take(3)
            .map(|(x, y)| distance(x, y))
            .sum::<f64>()
            / 3.0;
        if neighbours <= 2.5 + 3.0 * step {
            return Ok(Some(0.0));
        }
    }
    // Flat black fades, identical title cards and locked-off scenes must not
    // chain unrelated clips just because their filenames are consecutive.
    if step < 0.35 && !(chapter && timed) {
        return Ok(None);
    }
    let limit = if timed || chapter {
        (2.0 * step + 1.6).min(25.0)
    } else {
        (1.5 * step + 0.7).min(12.0)
    };
    Ok((difference <= limit).then_some(0.0))
}

pub(super) fn detect(items: Vec<QueueItem>) -> Result<Vec<Vec<Segment>>, String> {
    detect_until(items, || false)
}

// Network seek latency dominates large camera imports. Limit the number of
// simultaneous readers, then consume results in the original order so a slow
// read cannot change the chapter sequence or the first error we report.
fn scan_ordered<T: Send>(
    len: usize,
    cancelled: &(impl Fn() -> bool + Sync),
    scan: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = thread::available_parallelism()
        .map_or(2, |n| n.get().div_ceil(4))
        .clamp(1, 4)
        .min(len);
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        for _ in 0..workers {
            let (tx, next, scan) = (tx.clone(), &next, &scan);
            scope.spawn(move || {
                while !cancelled() {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= len || tx.send((index, scan(index))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut results: Vec<_> = rx.into_iter().collect();
        results.sort_unstable_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, value)| value).collect()
    })
}

pub(super) fn detect_until(
    items: Vec<QueueItem>,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Vec<Vec<Segment>>, String> {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for item in items {
        let path = Path::new(&item.source);
        if item.media_kind != "video"
            || !item.segments.is_empty()
            || !is_video(path)
            || is_insv(path)
            || item.edits.is_some()
            || item.export_alpha_mask
            || audio_edit::mode(&item) != AudioMode::Original
            || !path.is_file()
            || item.source.contains(['\r', '\n', '\0'])
            || !seen.insert(item.source.clone())
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        let (series, number, captured) = chapter(stem);
        let key = (
            path.parent().map(Path::to_path_buf),
            path.extension().map(|v| v.to_ascii_lowercase()),
            series,
        );
        groups
            .entry(key)
            .or_default()
            .push((item, number, captured));
    }
    let mut result = Vec::new();
    // An unreadable clip should break its own run, not suppress good matches
    // elsewhere in a directory import. Surface the error if nothing matched.
    let mut first_error = None;
    for ((_, _, series), entries) in groups {
        if entries.len() < 2 {
            continue;
        }
        let probes = scan_ordered(entries.len(), &cancelled, |i| probe(&entries[i].0.source));
        if cancelled() {
            return Ok(Vec::new());
        }
        let mut clips = Vec::new();
        for ((item, number, captured), probed) in entries.into_iter().zip(probes) {
            let mut info = match probed {
                Ok(info) => info,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            let recorded_at = info.captured;
            info.captured = captured.or(info.captured);
            let part = Segment {
                source: item.source,
                duration: info.duration,
                size_bytes: item.size_bytes,
                trim_start: 0.0,
                trim_end: 0.0,
                recorded_at,
            };
            clips.push(Clip { part, number, info });
        }
        clips.sort_by(|a, b| {
            (a.number, a.info.captured, &a.part.source).cmp(&(
                b.number,
                b.info.captured,
                &b.part.source,
            ))
        });
        let matches = scan_ordered(clips.len().saturating_sub(1), &cancelled, |i| {
            let (left, right) = (&clips[i], &clips[i + 1]);
            // With two versions of the same chapter, neither is a safe choice.
            let ambiguous = left.number.is_some()
                && ((i > 0 && clips[i - 1].number == left.number)
                    || clips
                        .get(i + 2)
                        .is_some_and(|next| next.number == right.number));
            if ambiguous {
                Ok(None)
            } else {
                join(left, right, &series)
            }
        });
        if cancelled() {
            return Ok(Vec::new());
        }
        let mut run = Vec::new();
        for (left, result_at_join) in clips.iter().zip(matches) {
            let aligned = result_at_join.unwrap_or_else(|error| {
                first_error.get_or_insert(error);
                None
            });
            if let Some(trim_end) = aligned {
                let mut part = left.part.clone();
                part.trim_end = trim_end;
                run.push(part);
            } else if !run.is_empty() {
                run.push(left.part.clone());
                result.push(std::mem::take(&mut run));
            }
        }
        if !run.is_empty() {
            run.push(clips.last().unwrap().part.clone());
            result.push(run);
        }
    }
    if result.is_empty() {
        if let Some(error) = first_error {
            return Err(error);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dji_counter_precedes_export_suffix_and_order_survives_parallel_reads() {
        for suffix in ["_h265_Dcine10", "_h265_Dcine2", "_AV1_Dcine", ""] {
            let (series, number, _) = chapter(&format!("DJI_0191{suffix}"));
            let (next, n, _) = chapter(&format!("DJI_0192{suffix}"));
            assert!(series == next);
            assert_eq!((number, n), (Some(191), Some(192)));
        }
        let (dated, n, stamp) = chapter("DJI_20261226121423_0192_D");
        assert!(matches!(dated, Series::Dji(_)) && stamp.is_some());
        assert_eq!(n, Some(192));
        assert!(chapter("DJI_0191_h265_Dcine2").0 != chapter("DJI_0192_AV1_Dcine").0);
        assert_eq!(
            scan_ordered(20, &|| false, |i| i),
            (0..20).collect::<Vec<_>>()
        );
    }
}
