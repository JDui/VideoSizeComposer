//! Console entry point. No webview, Tauri event loop or config migration.
use super::*;
use serde_json::{json, Map};
use std::process::ExitCode;

const HELP: &str = r#"VideoSize Composer CLI
  vsc tools | presets
  vsc probe  [--merge | --sequence-fps FPS] INPUT...
  vsc plan   [--sample] [OPTIONS] INPUT...
  vsc encode [OPTIONS] INPUT...
  vsc probe|plan|encode --json FILE      Use - for a UTF-8 JSON request on stdin

Inputs are files or directories (recursive). Paths are relative to the current directory.
  --merge              Detect related video chapters before trimming
  --sequence-fps FPS   Import numbered image sequences instead of video/audio
  --preset ID          Saved preset from "vsc presets" (default: built-in H.265 CRF 23)
  --codec CODEC        h265, h264, av1, prores, copy (stream copy, keyframe-limited)
  --crf N              Set constant quality, integer 5-50
  --sample             Refine a CRF plan by encoding short samples in memory
  --container NAME     recommended, source, mp4, mov, avi, mkv, webm, m4v, m4a, wav, mp3
  --start SEC          Trim start in seconds (default 0)
  --end SEC            Absolute end in seconds (0 = through the end)
  --output-dir DIR     Write into this single directory, avoiding name collisions
  --dry-run            Alias for plan when used with encode
  --                   Treat all remaining arguments as paths

Example plans
  vsc plan --sample --crf 23 A.mp4
  vsc plan --json request.json

Example JSON requests for --json
  {"inputs":["A.mp4"],"sample":true,"settings":{"bitrateMode":"crf","crf":23}}
  {"inputs":["A.mp4","B.mp4"],"merge":true,"settings":{"codec":"copy","outputMode":"single_folder","outputDir":"out"},"edits":{"trimStart":1,"trimEnd":0}}
Audio: use externalAudio with audioEdit.mode "replace" or "mix", or "mute" without it.
  {"inputs":["A.mp4"],"settings":{"codec":"copy"},"externalAudio":"sound.wav","audioEdit":{"mode":"mix","sourceVolume":80,"externalVolume":40}}
Gain percentages range from 0 to 200. The default is 100 for both inputs.
Additional fields: preset (ID), sequenceFps, externalAudio, audioEdit, exportAlphaMask,
sourceColorOverride, audioVisual. "settings" overrides fields from "vsc presets".
All inputs in a request share settings and edits. Use separate requests for different edits.
Each plan job returns estimatedBytes, estimateMethod (standard, crf_fast or crf_sample)
and reservationBytes for the main output. For plan or encode --dry-run, --sample
returns sample with measurement details or sampleWarning explaining a fallback.
One JSON response on stdout. Encode progress is JSON Lines on stderr.
Exit codes: 0 success, 1 unsuccessful result, 2 request or preflight error.
"#;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct Request {
    inputs: Vec<String>,
    merge: bool,
    sample: bool,
    sequence_fps: Option<f64>,
    preset: Option<String>,
    settings: Map<String, Value>,
    edits: Map<String, Value>,
    external_audio: Option<String>,
    audio_edit: Option<audio_edit::AudioEdit>,
    export_alpha_mask: bool,
    source_color_override: Option<String>,
    audio_visual: Option<String>,
}

pub fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--help" | "-h" | "help") => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some("--version" | "-V") => {
            println!("vsc {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let (response, code) = match execute(&args[0], &args[1..]) {
        Ok(response) => {
            let code = if response["ok"] == true { 0 } else { 1 };
            (response, code)
        }
        Err(message) => (json!({"ok": false, "error": message}), 2),
    };
    println!("{response}");
    ExitCode::from(code)
}

fn execute(command: &str, args: &[String]) -> Result<Value, String> {
    match command {
        "presets" | "tools" if !args.is_empty() => return Err(format!("{command} 不接受参数")),
        "presets" => return Ok(json!({"ok": true, "presets": presets()?})),
        "tools" => {
            let tools = get_tool_status();
            return Ok(json!({"ok": tools.ok, "tools": tools}));
        }
        "probe" | "plan" | "encode" => {}
        _ => return Err(format!("未知命令 {command}，请参阅 vsc --help")),
    }
    let (request, dry_run) = parse_request(command, args)?;
    if command == "probe" {
        if request.preset.is_some()
            || !request.settings.is_empty()
            || !request.edits.is_empty()
            || request.external_audio.is_some()
            || request.audio_edit.is_some()
            || request.export_alpha_mask
            || request.source_color_override.is_some()
            || request.audio_visual.is_some()
        {
            return Err("probe 仅接受 inputs、merge、sequenceFps".into());
        }
        return Ok(json!({"ok": true, "items": request.probe("")?}));
    }
    let jobs = request.jobs()?;
    if command == "plan" || dry_run {
        plan(jobs, request.sample)
    } else {
        preflight_jobs(&jobs)?;
        Ok(encode(jobs))
    }
}

fn parse_request(command: &str, args: &[String]) -> Result<(Request, bool), String> {
    let mut request = Request::default();
    let mut dry_run = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut next = || {
            iter.next()
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .ok_or_else(|| format!("{arg} 缺少参数"))
        };
        match arg.as_str() {
            "--" => {
                request.inputs.extend(iter.cloned());
                break;
            }
            "--json" => {
                if args.len() != 2 || args[0] != "--json" {
                    return Err("--json FILE 不可与其它参数混用".into());
                }
                let path = next()?;
                let text = if path == "-" {
                    io::read_to_string(io::stdin())
                } else {
                    fs::read_to_string(path)
                }
                .map_err(|e| format!("无法读取 JSON {path}：{e}"))?;
                request = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                    .map_err(|e| format!("请求 JSON 无效：{e}"))?;
            }
            "--merge" => request.merge = true,
            "--sample" => request.sample = true,
            "--crf" => {
                let crf = next()?.parse::<u8>().ok()
                    .filter(|n| (5..=50).contains(n))
                    .ok_or("--crf 需要 5–50 之间的整数")?;
                request.settings.insert("bitrateMode".into(), json!("crf"));
                request.settings.insert("crf".into(), json!(crf));
            }
            "--dry-run" if command == "encode" => dry_run = true,
            "--preset" => request.preset = Some(next()?.clone()),
            "--codec" | "--container" => {
                let key = if arg == "--codec" {
                    "codec"
                } else {
                    "outputContainer"
                };
                request.settings.insert(key.into(), json!(next()?));
            }
            "--output-dir" => {
                request
                    .settings
                    .insert("outputMode".into(), json!("single_folder"));
                request.settings.insert("outputDir".into(), json!(next()?));
            }
            "--start" | "--end" | "--sequence-fps" => {
                let number = next()?
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| format!("{arg} 需要有效数值"))?;
                if arg == "--sequence-fps" {
                    request.sequence_fps = Some(number);
                } else {
                    let key = if arg == "--start" {
                        "trimStart"
                    } else {
                        "trimEnd"
                    };
                    request.edits.insert(key.into(), json!(number));
                }
            }
            flag if flag.starts_with('-') => return Err(format!("未知选项 {flag}")),
            _ => request.inputs.push(arg.clone()),
        }
    }
    if request.inputs.is_empty() {
        return Err("请输入至少一个文件或目录".into());
    }
    if request.sample && command != "plan" && !dry_run {
        return Err("抽样估算仅支持 plan 或 encode --dry-run".into());
    }
    if request.sequence_fps.is_some_and(|fps| fps <= 0.0) {
        return Err("序列帧率必须大于 0".into());
    }
    if request.merge && request.sequence_fps.is_some() {
        return Err("自动合并仅适用于视频，不能与序列帧一起使用".into());
    }
    Ok((request, dry_run))
}

fn presets() -> Result<Vec<Preset>, String> {
    let exe_dir = executable_dir_path()?;
    let portable = exe_dir.join("config");
    let user_config = dirs::config_dir().map(|p| p.join("com.videosize.composer"));
    let (config, legacy) = if cfg!(target_os = "macos") {
        (user_config.ok_or("无法定位配置目录")?, Some(portable))
    } else {
        (portable, user_config)
    };
    // Mirror the desktop's first-run migration in memory only. Even before
    // the first GUI launch, legacy presets can use their original LUT files.
    let legacy = legacy.as_ref().filter(|_| !config.exists());
    let source = legacy.unwrap_or(&config);
    let path = source.join("presets.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(default_presets()),
        Err(e) => return Err(format!("无法读取 {}：{e}", path.display())),
    };
    let mut presets: Vec<Preset> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("预设文件 {} 无效：{e}", path.display()))?;
    migrate_preset_defaults(&mut presets);
    if legacy.is_some() {
        rewrite_legacy_lut_references(&mut presets, source, &source.join("luts"), &exe_dir);
    } else {
        normalize_preset_lut_names(&mut presets, &exe_dir);
    }
    Ok(presets)
}

// Accept partial preset/edit objects, but report typos rather than silently
// producing an output using unintended defaults.
fn apply_fields(base: &mut Value, fields: &Map<String, Value>, label: &str) -> Result<(), String> {
    for (key, value) in fields {
        let previous = base
            .get_mut(key)
            .ok_or_else(|| format!("未知参数 {label}.{key}"))?;
        if let (true, Some(nested)) = (previous.is_object(), value.as_object()) {
            apply_fields(previous, nested, &format!("{label}.{key}"))?;
        } else {
            *previous = value.clone();
        }
    }
    Ok(())
}

fn absolute(path: &str) -> Result<String, String> {
    if path.trim().is_empty() {
        return Err("路径不能为空".into());
    }
    std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("无效路径 {path}：{e}"))
}

impl Request {
    fn probe(&self, preset_id: &str) -> Result<Vec<QueueItem>, String> {
        let paths = self
            .inputs
            .iter()
            .map(|input| {
                let path = absolute(input)?;
                let p = Path::new(&path);
                if !p.is_dir()
                    && !(p.is_file()
                        && if self.sequence_fps.is_some() {
                            is_sequence_frame(p)
                        } else {
                            is_media(p)
                        })
                {
                    return Err(format!("输入不存在或格式不受支持：{path}"));
                }
                Ok(path)
            })
            .collect::<Result<Vec<_>, String>>()?;
        let items = if let Some(fps) = self.sequence_fps {
            collect_sequence_groups(paths)
                .into_iter()
                .map(|frames| {
                    let mut item = probe_sequence(&frames, preset_id, fps)?;
                    item.thumbnail.clear();
                    item.sequence_frames = frames
                        .into_iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    Ok(item)
                })
                .collect::<Result<Vec<_>, String>>()?
        } else {
            collect_media_files(paths)
                .into_iter()
                .map(|path| {
                    probe_video_metadata(&path, preset_id)
                        .map_err(|e| format!("无法探测 {}：{e}", path.display()))
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        if items.is_empty() {
            return Err("没有找到支持的媒体文件".into());
        }
        if self.merge {
            group_segments(items)
        } else {
            Ok(items)
        }
    }

    fn preset(&self) -> Result<Preset, String> {
        let base = if let Some(id) = &self.preset {
            presets()?
                .into_iter()
                .find(|p| p.id == *id)
                .ok_or_else(|| format!("未找到预设 {id}，可用 vsc presets 查看"))?
        } else {
            let mut preset = default_presets().remove(0);
            if let Some(codec) = self.settings.get("codec").and_then(Value::as_str) {
                preset.suffix = format!("_{codec}");
            }
            preset
        };
        let mut value = json!(base);
        apply_fields(&mut value, &self.settings, "settings")?;
        let mut preset: Preset =
            serde_json::from_value(value).map_err(|e| format!("settings 无效：{e}"))?;
        if preset.codec == "copy" {
            if self.settings.contains_key("outputContainer")
                && !matches!(preset.output_container.as_str(), "source" | "recommended")
            {
                return Err("无损编辑固定使用源封装".into());
            }
            preset.output_container = "source".into();
        }
        match preset.output_mode.as_str() {
            "single_folder" => preset.output_dir = absolute(&preset.output_dir)?,
            "in_place" | "subfolder" => {}
            _ => return Err("outputMode 无效".into()),
        }
        if !matches!(preset.naming_mode.as_str(), "original" | "suffix_prefix")
            || [&preset.prefix, &preset.suffix]
                .iter()
                .any(|s| s.contains(['/', '\\', ':']))
        {
            return Err("命名方式无效，前后缀不能含路径分隔符".into());
        }
        if preset.lut_enabled && !preset.lut_name.is_empty() {
            preset.lut_name = resolve_stored_lut_path(&executable_dir_path()?, &preset.lut_name)
                .to_string_lossy()
                .into_owned();
        }
        Ok(preset)
    }

    fn jobs(&self) -> Result<Vec<EncodeJob>, String> {
        let preset = self.preset()?;
        let edits = if self.edits.is_empty() {
            None
        } else {
            let mut value = json!(MediaEdits::default());
            apply_fields(&mut value, &self.edits, "edits")?;
            Some(
                serde_json::from_value::<MediaEdits>(value)
                    .map_err(|e| format!("edits 无效：{e}"))?,
            )
        };
        let audio = self
            .external_audio
            .as_deref()
            .map(absolute)
            .transpose()?
            .unwrap_or_default();
        let color = self.source_color_override.as_deref().unwrap_or("auto");
        let visual = self.audio_visual.as_deref().unwrap_or("timecode");
        if !matches!(color, "auto" | "sdr" | "hlg" | "hdr10")
            || !matches!(visual, "timecode" | "black" | "white")
        {
            return Err("sourceColorOverride 或 audioVisual 无效".into());
        }
        Ok(self
            .probe(&preset.id)?
            .into_iter()
            .map(|mut item| {
                item.edits = edits.clone();
                item.external_audio = audio.clone();
                item.audio_edit = self.audio_edit;
                item.export_alpha_mask = self.export_alpha_mask;
                item.source_color_override = color.into();
                item.audio_visual = visual.into();
                EncodeJob {
                    item,
                    preset: preset.clone(),
                }
            })
            .collect())
    }
}

fn plan(jobs: Vec<EncodeJob>, sample: bool) -> Result<Value, String> {
    // Match the encoder's collision policy without creating directories or files.
    let mut reserved = Vec::new();
    let mut plans = Vec::new();
    for job in jobs {
        validate_job(&job)?;
        timeline::validate(&job.item)?;
        let EncodeJob { item, preset } = job;
        if preset.codec == "copy" {
            for part in item.segments.iter().filter(|part| part.trim_end > 0.0) {
                timeline::copy_cut(part)?;
            }
        }
        let output = ReservedOutput::new(&build_output_path(&item, &preset));
        let alpha = item
            .export_alpha_mask
            .then(|| ReservedOutput::new(&alpha_output_base(&output.0)));
        let reservation = estimated_output_bytes(&item, &preset);
        let quick = crf_forecast::estimate(&item, &preset);
        let mut entry = json!({
            "item": item, "preset": preset, "output": output.0,
            "alphaOutput": alpha.as_ref().map(|v| &v.0),
            "duration": media_edit::duration(&item),
            "estimatedBytes": quick.unwrap_or(reservation),
            "estimateMethod": if quick.is_some() { "crf_fast" } else { "standard" },
            "reservationBytes": reservation
        });
        if sample {
            if quick.is_some() && item.media_kind == "video" {
                match crf_sample::sample(&item, &preset, &AtomicBool::new(false)) {
                    Ok(measurement) => {
                        entry["estimatedBytes"] = json!(measurement.bytes);
                        entry["estimateMethod"] = json!("crf_sample");
                        entry["sample"] = json!(measurement);
                    }
                    Err(error) => entry["sampleWarning"] = json!(format!("抽样失败，已使用快速估算。{error}")),
                }
            } else {
                entry["sampleWarning"] = json!("仅支持对 CRF 视频抽样，已保留当前估算。");
            }
        }
        plans.push(entry);
        reserved.push(output);
        reserved.extend(alpha);
    }
    Ok(json!({"ok": true, "jobs": plans}))
}

#[derive(Default)]
struct ConsoleProgress(Mutex<Option<EncodeProgress>>);

impl ProgressSink for ConsoleProgress {
    fn report(&self, progress: EncodeProgress) {
        let _ = writeln!(io::stderr().lock(), "{}", json!(progress));
        if progress.ok.is_some() {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(progress);
        }
    }
}

fn encode(jobs: Vec<EncodeJob>) -> Value {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut results = Vec::new();
    let mut ok = true;
    for job in jobs {
        let source = job.item.source.clone();
        let sink = ConsoleProgress::default();
        if let Err((item_id, error)) = encode_job(&sink, job, &cancel) {
            sink.report(EncodeProgress {
                item_id,
                status: "失败".into(),
                progress: 0,
                output: None,
                alpha_output: None,
                ok: Some(false),
                message: Some(error),
            });
        }
        let outcome = sink.0.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut result = outcome
            .map(|p| json!(p))
            .unwrap_or_else(|| json!({"ok": false, "message": "编码结束但没有终态通知"}));
        result["source"] = json!(source);
        ok &= result["ok"] == true;
        results.push(result);
    }
    json!({"ok": ok, "results": results})
}
