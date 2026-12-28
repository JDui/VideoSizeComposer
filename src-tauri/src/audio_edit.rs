//! Per-item audio routing. The video stream selection and codec stay independent.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Mode {
    Original,
    Replace,
    Mute,
    Mix,
}

fn unity() -> u16 {
    100
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AudioEdit {
    mode: Mode,
    #[serde(default = "unity")]
    source_volume: u16,
    #[serde(default = "unity")]
    external_volume: u16,
}

pub(super) fn mode(item: &QueueItem) -> Mode {
    item.audio_edit.map(|edit| edit.mode).unwrap_or_else(|| {
        // Older requests used externalAudio alone to attach a soundtrack.
        if item.external_audio.trim().is_empty() {
            Mode::Original
        } else {
            Mode::Replace
        }
    })
}

pub(super) fn validate(item: &QueueItem, preset: &Preset) -> Result<(), String> {
    let mode = mode(item);
    let external = !item.external_audio.trim().is_empty();
    if item
        .audio_edit
        .is_some_and(|a| a.source_volume > 200 || a.external_volume > 200)
    {
        return Err("原声和外接音量须在 0% 至 200% 之间".into());
    }
    if item.media_kind == "audio"
        && mode != Mode::Original
        && (preset.codec == "copy" || mode != Mode::Replace)
    {
        return Err("移除原声和混音需要视频素材".into());
    }
    if matches!(mode, Mode::Mix | Mode::Replace) != external {
        return Err(if external {
            "保留或移除原声时请清除外接音频"
        } else {
            "请先选择外接音频"
        }
        .into());
    }
    if mode == Mode::Mix && item.audio_tracks == 0 {
        return Err("素材没有原声，无法混音，请改用替换音频".into());
    }
    if mode == Mode::Mute
        && matches!(
            output_extension(item, preset).as_str(),
            "m4a" | "mp3" | "wav"
        )
    {
        return Err("移除原声后无法仅导出音频，请选择视频封装或更改音频设置".into());
    }
    if external {
        let path = Path::new(&item.external_audio);
        if !path.is_file() {
            return Err(format!("外接音频不存在：{}", path.display()));
        }
        if !has_audio_stream(path) {
            return Err(format!("外接文件没有可读音轨：{}", path.display()));
        }
        if media_edit::duration(item) <= 0.0 {
            return Err("无法确定素材时长，不能对齐外接音频".into());
        }
    }
    Ok(())
}

pub(super) fn add_input(args: &mut Vec<String>, item: &QueueItem) {
    if matches!(mode(item), Mode::Mix | Mode::Replace) {
        args.extend(["-i".into(), item.external_audio.clone()]);
    }
}

// For re-encodes the trim is output-side, so delay the external audio by
// the discarded prefix. Copy-mode input seeking already resets the timeline.
pub(super) fn map_audio(
    args: &mut Vec<String>,
    item: &QueueItem,
    source: usize,
    copy: bool,
    audio_only: bool,
) {
    let external = source + 1;
    let offset = if copy {
        0.0
    } else {
        item.edits.as_ref().map_or(0.0, |e| e.trim_start)
    };
    let delay = if offset > 0.0 {
        format!("adelay={:.0}:all=1,", offset * 1000.0)
    } else {
        String::new()
    };
    let pad = if copy {
        // Limit the audio filter, never the copied video, to the desired length.
        format!("apad,atrim=duration={:.6}", media_edit::duration(item))
    } else {
        "apad".into()
    };
    match mode(item) {
        Mode::Original => args.extend([
            "-map".into(),
            if audio_only {
                format!("{source}:a:0?")
            } else {
                format!("{source}:a?")
            },
        ]),
        Mode::Mute => args.push("-an".into()),
        Mode::Replace => args.extend([
            "-map".into(),
            format!("{external}:a:0?"),
            "-af".into(),
            format!("{delay}{pad}"),
        ]),
        Mode::Mix => {
            let edit = item
                .audio_edit
                .expect("mix requires explicit audio settings");
            // Keep user gains fixed after one track ends. Limit peaks rather
            // than normalizing both inputs and changing their level over time.
            let graph = format!(
                "[{source}:a:0]aresample=async=1:first_pts=0,volume={:.2}[original];\
                 [{external}:a:0]asetpts=PTS-STARTPTS,{delay}volume={:.2}[external];\
                 [original][external]amix=inputs=2:duration=longest:normalize=0,\
                 alimiter=limit=0.98:level=false:latency=true,{pad}[mixed]",
                f64::from(edit.source_volume) / 100.0,
                f64::from(edit.external_volume) / 100.0
            );
            args.extend([
                "-filter_complex".into(),
                graph,
                "-map".into(),
                "[mixed]".into(),
            ]);
        }
    }
    if !copy
        && matches!(mode(item), Mode::Replace | Mode::Mix)
        && !item
            .edits
            .as_ref()
            .is_some_and(|e| e.trim_start > 0.0 || e.trim_end > 0.0)
    {
        args.extend(["-t".into(), format!("{:.6}", media_edit::duration(item))]);
    }
}

pub(super) fn encoder(container: &str) -> &'static str {
    match container {
        "webm" => "libopus",
        "avi" => "libmp3lame",
        "wmv" | "asf" => "wmav2",
        "mpg" | "mpeg" => "mp2",
        _ => "aac",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_routing_preserves_copy_video_and_overlap_inputs() {
        let mut item = QueueItem {
            source: "camera.mp4".into(),
            media_kind: "video".into(),
            audio_tracks: 2,
            duration: 12.0,
            external_audio: "music.wav".into(),
            audio_edit: Some(AudioEdit {
                mode: Mode::Mix,
                source_volume: 35,
                external_volume: 75,
            }),
            ..QueueItem::default()
        };
        let args = build_copy_args(
            &item,
            Path::new("out.mp4"),
            Some(Path::new("video.ffconcat")),
            Some(Path::new("audio.ffconcat")),
        );
        assert!(args.windows(2).any(|p| p == ["-c:v", "copy"]));
        assert!(args.iter().any(|a| a.contains("[1:a:0]")
            && a.contains("[2:a:0]")
            && a.contains("volume=0.35")
            && a.contains("volume=0.75")));
        assert_eq!(output_audio_tracks(&item), 1);
        item.audio_edit = None;
        assert_eq!(mode(&item), Mode::Replace);
        item.external_audio.clear();
        assert_eq!(output_audio_tracks(&item), 2);
        item.audio_edit = Some(AudioEdit {
            mode: Mode::Mute,
            source_volume: 100,
            external_volume: 100,
        });
        assert_eq!(output_audio_tracks(&item), 0);
        let args = build_copy_args(&item, Path::new("out.mp4"), None, None);
        assert!(args.iter().any(|a| a == "-an"));
        assert!(!args.iter().any(|a| a == "0:a?"));
    }
}
