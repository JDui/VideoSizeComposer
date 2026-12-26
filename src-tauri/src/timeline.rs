//! A stack is one job. Preview, estimates and export share its trimmed timeline.
use super::*;
use segments::Segment;
use std::sync::atomic::AtomicU64;

static SCAN_GENERATION: AtomicU64 = AtomicU64::new(0);

#[tauri::command]
pub(super) fn cancel_segment_detection() {
    SCAN_GENERATION.fetch_add(1, Ordering::Relaxed);
}

#[tauri::command]
pub(super) async fn detect_segments(items: Vec<QueueItem>) -> Result<Vec<Vec<Segment>>, String> {
    let generation = SCAN_GENERATION
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    tauri::async_runtime::spawn_blocking(move || {
        segments::detect_until(items, || {
            SCAN_GENERATION.load(Ordering::Relaxed) != generation
        })
    })
    .await
    .map_err(|e| format!("识别分段失败：{e}"))?
}

fn length(part: &Segment) -> f64 {
    let end = if part.trim_end > 0.0 {
        part.trim_end
    } else {
        part.duration
    };
    end - part.trim_start
}

pub(super) fn retained_bytes(item: &QueueItem) -> f64 {
    if item.segments.is_empty() {
        return item.size_bytes as f64;
    }
    item.segments
        .iter()
        .map(|p| p.size_bytes as f64 * length(p) / p.duration.max(0.001))
        .sum()
}

pub(super) fn group_segments(items: Vec<QueueItem>) -> Result<Vec<QueueItem>, String> {
    let groups = segments::detect(items.clone())?;
    let mut by_source = HashMap::new();
    for (index, parts) in groups.iter().enumerate() {
        for part in parts {
            by_source.insert(part.source.as_str(), index);
        }
    }
    let mut order = HashSet::new();
    let mut rows = Vec::new();
    for item in &items {
        let Some(&index) = by_source.get(item.source.as_str()) else {
            rows.push(item.clone());
            continue;
        };
        if !order.insert(index) {
            continue;
        }
        let parts = &groups[index];
        let mut row = items
            .iter()
            .find(|row| row.source == parts[0].source)
            .ok_or("缺少合并组的起始素材")?
            .clone();
        row.duration = parts.iter().map(length).sum();
        row.size_bytes = parts.iter().map(|p| p.size_bytes).sum();
        row.segments = parts.clone();
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn validate(item: &QueueItem) -> Result<(), String> {
    if let Some(first) = item.segments.first() {
        if item.media_kind != "video" || item.source != first.source {
            return Err("合并任务必须使用首段视频作为源文件".into());
        }
        segments::validate(&item.segments)?;
        let duration: f64 = item.segments.iter().map(length).sum();
        if (duration - item.duration).abs() > 0.001 {
            return Err("合并时长与分段不符，请重新识别分段".into());
        }
    }
    Ok(())
}

/// Forward seeks at a boundary select the next clip. An exclusive out point
/// at that same boundary must show the frame before it in the preceding clip.
pub(super) fn preview_position(
    item: &QueueItem,
    at: f64,
    before: Option<f64>,
) -> Result<(&str, f64, Option<f64>), String> {
    let target = before.unwrap_or(at);
    let mut offset = 0.0;
    for part in &item.segments {
        let next = offset + length(part);
        if target < next || (before.is_some() && (target - next).abs() < 1e-7) {
            let local = part.trim_start + (target - offset).max(0.0);
            return Ok((&part.source, local, before.map(|_| local)));
        }
        offset = next;
    }
    Err("预览位置超出合并素材时长".into())
}

// The concat demuxer's outpoint uses DTS. With B frames the first packet
// displayed at the join can be decoded several frames earlier. Find the
// actual packet boundary, and never silently drop a required reference.
pub(super) fn copy_cut(part: &Segment) -> Result<f64, String> {
    let interval = format!("{:.6}%", (part.trim_end - 2.0).max(0.0));
    let probe = command_with_hidden_window(resolve_tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            &interval,
            "-show_entries",
            "packet=pts_time,dts_time:stream=start_time",
            "-of",
            "json",
            "-i",
            &part.source,
        ])
        .output()
        .map_err(|e| format!("无法读取分段时间戳：{e}"))?;
    let unsafe_cut = || {
        format!(
            "“{}”的重叠处无法按解码顺序无损分割，请改用转码以精确去重",
            part.source
        )
    };
    if !probe.status.success() {
        return Err(unsafe_cut());
    }
    let json: Value = serde_json::from_slice(&probe.stdout).map_err(|_| unsafe_cut())?;
    let seconds = |value: &Value| {
        value
            .as_str()?
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
    };
    let start = seconds(&json["streams"][0]["start_time"]).unwrap_or_default();
    let mut cut = None;
    let mut previous = None;
    for packet in json["packets"].as_array().ok_or_else(unsafe_cut)? {
        let pts = seconds(&packet["pts_time"]).ok_or_else(unsafe_cut)?;
        let dts = seconds(&packet["dts_time"]).ok_or_else(unsafe_cut)?;
        if pts >= start + part.trim_end - 0.00001 {
            if cut.is_none() {
                // Use a point between packets to avoid rounding a fractional
                // frame up past the first packet of the duplicate region.
                cut = Some((previous.ok_or_else(unsafe_cut)? + dts) / 2.0);
            }
        } else if cut.is_some() {
            return Err(unsafe_cut());
        }
        previous = Some(dts);
    }
    cut.ok_or_else(unsafe_cut)
}

pub(super) fn has_overlap(item: &QueueItem) -> bool {
    item.segments.iter().any(|part| part.trim_end > 0.0)
}

pub(super) fn write_concat(
    item: &QueueItem,
    output: &Path,
    copy_video: bool,
) -> Result<PathBuf, String> {
    let mut text = String::from("ffconcat version 1.0\n");
    for part in &item.segments {
        let absolute = std::path::absolute(&part.source).map_err(|e| e.to_string())?;
        let path = absolute.to_str().ok_or("分段路径不是有效的 UTF-8")?;
        if path.contains(['\r', '\n']) {
            return Err("分段路径不能包含换行符".into());
        }
        #[cfg(windows)]
        let path = path.replace('\\', "/");
        let escaped = path.replace('\'', "'\\''");
        text.push_str(&format!("file '{escaped}'\n"));
        if part.trim_start > 0.0 {
            text.push_str(&format!("inpoint {:.9}\n", part.trim_start));
        }
        if part.trim_end > 0.0 {
            let cut = if copy_video {
                copy_cut(part)?
            } else {
                part.trim_end
            };
            text.push_str(&format!("outpoint {cut:.9}\n"));
        }
        // Supplying every duration makes the concat demuxer seekable for copy cuts.
        text.push_str(&format!("duration {:.9}\n", length(part)));
    }
    let path = output.with_file_name(format!(".vsc-segments-{}.ffconcat", Uuid::new_v4()));
    fs::write(&path, text).map_err(|e| {
        let _ = fs::remove_file(&path);
        format!("无法创建分段清单：{e}")
    })?;
    Ok(path)
}
