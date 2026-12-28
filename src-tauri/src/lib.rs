use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use filetime::{set_file_mtime, FileTime};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager};
use uuid::Uuid;
use walkdir::WalkDir;

mod insta360;
use insta360::{is_insv, PanoramaPreferences};
mod audio_edit;
use audio_edit::Mode as AudioMode;
mod media_edit;
use media_edit::MediaEdits;
mod media_import;
mod hevc_config;
mod segments;
mod timeline;
use timeline::group_segments;
pub mod cli;
mod sdk_setup;
mod compression;
mod crf_forecast;
mod crf_sample;
use compression::TargetSizePlan;
#[cfg(test)]
mod compression_tests;

const VIDEO_EXTENSIONS: &[&str] = &[
    "3g2", "3gp", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "mxf",
    "ogv", "ts", "webm", "wmv", "insv",
];
const SEQUENCE_EXTENSIONS: &[&str] = &[
    "bmp", "dpx", "exr", "jpeg", "jpg", "png", "tga", "tif", "tiff", "webp",
];
const AUDIO_EXTENSIONS: &[&str] = &[
    "aac", "ac3", "aif", "aiff", "eac3", "flac", "m4a", "mp3", "oga", "ogg", "opus", "wav", "wma",
];
const CANCELLED_ERROR: &str = "__VSC_CANCELLED__";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlatformInfo {
    os: String,
    accelerators: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct AppPreferences {
    theme: serde_json::Value,
    default_hardware: String,
    default_output_mode: String,
    default_output_dir: String,
    keep_times_by_default: bool,
    confirm_before_clear: bool,
    auto_open_details: bool,
    default_sequence_fps: f64,
    insta360_sdk_path: String,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            theme: serde_json::json!({
                "background": "#111116", "surface": "#202027", "text": "#f0eff4",
                "muted": "#aaa7b5", "accent": "#c2ace9", "action": "#b69cde"
            }),
            default_hardware: "auto".into(),
            default_output_mode: "subfolder".into(),
            default_output_dir: String::new(),
            keep_times_by_default: true,
            confirm_before_clear: true,
            auto_open_details: true,
            default_sequence_fps: 30.0,
            insta360_sdk_path: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolStatus {
    ffmpeg: String,
    ffprobe: String,
    encoders: Vec<String>,
    ok: bool,
    insta360_sdk: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PresetGroup {
    #[default]
    #[serde(rename = "")]
    Auto,
    Common,
    Hdr,
    Editing,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PresetOrderEntry {
    id: String,
    #[serde(default)]
    group_id: PresetGroup,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preset {
    id: String,
    name: String,
    #[serde(default)]
    group_id: PresetGroup,
    codec: String,
    resolution_mode: String,
    #[serde(default = "default_short_edge")]
    short_edge: u32,
    #[serde(default = "default_scale_percent")]
    scale_percent: u32,
    #[serde(default = "default_custom_width")]
    custom_width: u32,
    #[serde(default = "default_custom_height")]
    custom_height: u32,
    #[serde(default = "default_fps_mode")]
    fps_mode: String,
    #[serde(default = "default_fps_value")]
    fps_value: f64,
    bitrate_mode: String,
    bitrate_multiplier: f64,
    target_bitrate_mbps: f64,
    #[serde(default = "default_crf")]
    crf: u8,
    #[serde(default = "default_target_size_mb")]
    target_size_mb: f64,
    /// Per-attempt settings; never persist an automatic correction in a preset.
    #[serde(skip)]
    target_size_plan: Option<TargetSizePlan>,
    hardware: String,
    output_mode: String,
    output_dir: String,
    #[serde(default = "default_output_container")]
    output_container: String,
    /// Keep the v1 wire name. v1 introduced recommended containers, v2 CRF 23.
    #[serde(default, rename = "containerDefaultsVersion")]
    defaults_version: u8,
    #[serde(default = "default_wav_encoding")]
    wav_encoding: String,
    naming_mode: String,
    prefix: String,
    suffix: String,
    keep_times: bool,
    keep_panorama: bool,
    #[serde(default)]
    panorama: PanoramaPreferences,
    #[serde(default = "default_alpha_background")]
    alpha_background: String,
    #[serde(default = "default_color_space")]
    color_space: String,
    #[serde(default = "default_hdr_mode")]
    hdr_mode: String,
    /// 高光映射策略：auto（按源自动选择）/ bt2408（显示域直映射）/
    /// tonemap（软膝色调映射）/ clip（硬截顶）。仅 HDR→SDR 时生效。
    #[serde(default = "default_tone_map")]
    tone_map: String,
    #[serde(
        default = "default_preset_bit_depth",
        deserialize_with = "deserialize_bit_depth"
    )]
    bit_depth: String,
    #[serde(default = "default_preset_chroma")]
    chroma: String,
    #[serde(default)]
    lut_enabled: bool,
    #[serde(default)]
    lut_name: String,
    #[serde(default = "default_lut_intensity")]
    lut_intensity: u8,
    #[serde(default = "default_true")]
    cpu_fallback: bool,
    // Keep fields written by other app versions when reordering this library.
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

impl Preset {
    fn automatic_group(&self) -> PresetGroup {
        if matches!(self.codec.as_str(), "copy" | "prores") {
            PresetGroup::Editing
        } else if matches!(self.hdr_mode.as_str(), "hlg" | "hdr10" | "dolby_vision") {
            PresetGroup::Hdr
        } else {
            PresetGroup::Common
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueItem {
    id: String,
    source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    segments: Vec<segments::Segment>,
    file_name: String,
    codec: String,
    width: u32,
    height: u32,
    fps: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    frame_rate: String,
    bitrate: u64,
    duration: f64,
    size_bytes: u64,
    #[serde(default, skip_deserializing)]
    thumbnail: String,
    #[serde(default)]
    has_alpha: bool,
    is_panorama: bool,
    #[serde(default)]
    panorama_tagged: bool,
    #[serde(default = "default_bit_depth_u32")]
    bit_depth: u32,
    #[serde(default = "default_chroma")]
    chroma: String,
    #[serde(default = "default_color_space")]
    color_space: String,
    #[serde(default)]
    color_transfer: String,
    #[serde(default = "default_hdr_mode")]
    hdr_mode: String,
    /// 探测到的源 HDR 信号，含“疑似”态：sdr / hlg / hdr10 / dolby_vision /
    /// hlg_suspect / hdr10_suspect。hdr_mode 保持传统四态，未确认的疑似源仍按 SDR 处理。
    #[serde(default)]
    hdr_signal: String,
    /// 用户手动指定的源色彩解释：""|auto / sdr / hlg / hdr10。
    /// 用于未标注或错标 HLG/PQ 的素材（ffprobe 读不到 arib-std-b67 时）。
    #[serde(default)]
    source_color_override: String,
    /// ffprobe color_range：tv / pc / unspecified / unknown。
    #[serde(default)]
    color_range: String,
    /// ffprobe color_space（矩阵），用于 primaries 缺失时的回退判断。
    #[serde(default)]
    color_matrix: String,
    /// 来自帧 side_data 的母版显示元数据，x265 风格字符串；空表示未检出。
    #[serde(default)]
    mastering_display: String,
    #[serde(default)]
    max_cll: u32,
    #[serde(default)]
    max_fall: u32,
    /// 母版峰值亮度 cd/m2；0 表示未携带 MDCV。
    #[serde(default)]
    peak_luminance: f64,
    /// 抽样得到的编码域峰值（归一化到 0..1，1.0 = HLG/PQ 码值满量程）；0 表示未测。
    #[serde(default)]
    coded_peak_ratio: f64,
    #[serde(default)]
    audio_tracks: u32,
    #[serde(default)]
    subtitle_tracks: u32,
    preset_id: String,
    selected: bool,
    output: String,
    status: String,
    progress: u8,
    #[serde(default = "default_media_kind")]
    media_kind: String,
    #[serde(default)]
    sequence_pattern: String,
    #[serde(default)]
    sequence_start_number: u64,
    #[serde(default)]
    sequence_frame_count: u32,
    #[serde(default = "default_sequence_fps")]
    sequence_fps: f64,
    #[serde(default = "default_pixel_aspect")]
    sequence_pixel_aspect: f64,
    // Keep the complete frame list inside the Rust backend. Serializing thousands of
    // absolute paths through Tauri IPC made large sequence imports unnecessarily expensive.
    #[serde(default, skip_serializing, skip_deserializing)]
    sequence_frames: Vec<String>,
    #[serde(default)]
    export_alpha_mask: bool,
    #[serde(default)]
    alpha_output: String,
    #[serde(default)]
    external_audio: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_edit: Option<audio_edit::AudioEdit>,
    #[serde(default = "default_audio_visual")]
    audio_visual: String,
    #[serde(default)]
    edits: Option<MediaEdits>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncodeJob {
    item: QueueItem,
    preset: Preset,
}

/// Defaults mirror a pure-audio import so tests and callers can fill a
/// `QueueItem` with `..QueueItem::default()` instead of repeating 40 fields.
impl Default for QueueItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            source: String::new(),
            segments: Vec::new(),
            file_name: "video".into(),
            codec: String::new(),
            width: 0,
            height: 0,
            fps: "30 fps".into(),
            frame_rate: String::new(),
            bitrate: 0,
            duration: 0.0,
            size_bytes: 0,
            thumbnail: String::new(),
            has_alpha: false,
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 0,
            chroma: "none".into(),
            color_space: "n/a".into(),
            color_transfer: "n/a".into(),
            hdr_mode: "sdr".into(),
            hdr_signal: "sdr".into(),
            source_color_override: String::new(),
            color_range: String::new(),
            color_matrix: String::new(),
            mastering_display: String::new(),
            max_cll: 0,
            max_fall: 0,
            peak_luminance: 0.0,
            coded_peak_ratio: 0.0,
            audio_tracks: 0,
            subtitle_tracks: 0,
            preset_id: String::new(),
            selected: true,
            output: String::new(),
            status: "等待中".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            edits: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncodeProgress {
    item_id: String,
    progress: u8,
    status: String,
    output: Option<String>,
    ok: Option<bool>,
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alpha_output: Option<String>,
}

// A session owns its event channel. Even an event already in the webview's
// message queue must not update the next run of the same media.
trait ProgressSink {
    fn report(&self, progress: EncodeProgress);
}

#[derive(Clone)]
struct DesktopProgress {
    app: tauri::AppHandle,
    session_id: String,
}

impl ProgressSink for DesktopProgress {
    fn report(&self, progress: EncodeProgress) {
        #[derive(Clone, Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Event<'a> {
            session_id: &'a str,
            #[serde(flatten)]
            progress: EncodeProgress,
        }
        let _ = self.app.emit("encode-progress", Event { session_id: &self.session_id, progress });
    }
}

#[derive(Debug, Clone)]
enum EncodePhase {
    Copy,
    Main {
        reserve_alpha: bool,
    },
    InsvEncode,
    TargetSize {
        attempt: usize,
        reserve_alpha: bool,
        stitched: bool,
    },
    Alpha {
        main_output: String,
        alpha_output: String,
    },
}

/// Keep the final success event as the only 100% event while reserving 90–99%
/// for the independent Alpha pass.
fn phase_progress(raw: u8, phase: &EncodePhase) -> u8 {
    let raw = raw.min(99) as u16;
    match phase {
        EncodePhase::Main {
            reserve_alpha: true,
        } => raw.min(89) as u8,
        EncodePhase::Main {
            reserve_alpha: false,
        } | EncodePhase::Copy => raw as u8,
        EncodePhase::InsvEncode => (35 + raw * 64 / 100) as u8,
        EncodePhase::TargetSize { attempt, reserve_alpha, stitched } => {
            let index = (*attempt).min(2);
            let starts = [0, 70, 85];
            let spans = [70, 15, 14];
            let within = starts[index] + raw * spans[index] / 99;
            let start = if *stitched { 35 } else { 0 };
            let end = if *reserve_alpha { 89 } else { 99 };
            (start + within * (end - start) / 99) as u8
        }
        EncodePhase::Alpha { .. } => (90 + ((raw * 9 + 99) / 100)) as u8,
    }
}

fn phase_status(raw: u8, phase: &EncodePhase) -> String {
    let progress = phase_progress(raw, phase);
    match phase {
        EncodePhase::Main { .. } | EncodePhase::InsvEncode => format!("编码中 {progress}%"),
        EncodePhase::Copy => format!("正在复制 {progress}%"),
        EncodePhase::TargetSize { attempt: 0, .. } => format!("目标体积编码 {progress}%"),
        EncodePhase::TargetSize { attempt, .. } => format!("体积校正编码 {attempt}/2 · {progress}%"),
        EncodePhase::Alpha { .. } => format!("生成 Alpha 遮罩 {progress}%"),
    }
}

fn phase_output_paths(output: &Path, phase: &EncodePhase) -> (String, Option<String>) {
    match phase {
        EncodePhase::Main { .. } | EncodePhase::Copy | EncodePhase::InsvEncode | EncodePhase::TargetSize { .. } => {
            (output.to_string_lossy().to_string(), None)
        }
        EncodePhase::Alpha {
            main_output,
            alpha_output,
        } => (main_output.clone(), Some(alpha_output.clone())),
    }
}

/// release 版是 GUI 子系统程序（`windows_subsystem = "windows"`），stderr 句柄无效，
/// panic 与错误信息都会被系统直接丢弃，“双击后一闪而过”事后查不到任何痕迹。
/// 这里把启动阶段和崩溃现场写进 exe 同目录的 `startup.log`（并在临时目录留一份副本），
/// 让闪退可以被事后定位。定位完成后应连同 `install_startup_diagnostics` 一起移除。
const STARTUP_LOG_NAME: &str = "startup.log";

fn startup_log(message: &str) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let line = format!("[{stamp}] {message}\n");
    for target in startup_log_targets() {
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(target) {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }
}

fn startup_log_targets() -> Vec<PathBuf> {
    let mut targets = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(directory) = exe.parent() {
            targets.push(directory.join(STARTUP_LOG_NAME));
        }
    }
    targets.push(std::env::temp_dir().join(format!("videosize-composer-{STARTUP_LOG_NAME}")));
    targets
}

fn install_startup_diagnostics() {
    std::panic::set_hook(Box::new(|info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        startup_log(&format!("panic：{info}\n{backtrace}"));
    }));
    let exe = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "未知".into());
    let cwd = std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "未知".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    startup_log(&format!(
        "启动：版本 {}（{profile}）；exe={exe}；cwd={cwd}；参数={args:?}",
        env!("CARGO_PKG_VERSION")
    ));
}

pub fn run() {
    install_startup_diagnostics();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            get_platform_info,
            get_tool_status,
            load_presets,
            save_preset,
            reorder_presets,
            delete_preset,
            load_preferences,
            save_preferences,
            import_lut_files,
            probe_paths,
            timeline::detect_segments,
            timeline::cancel_segment_detection,
            media_import::prepare_media_import,
            media_import::probe_media_file,
            media_import::load_media_thumbnail,
            probe_sequence_paths,
            crf_forecast::estimate_crf_batch,
            sample_crf,
            cancel_crf_sample,
            start_encode,
            cancel_encode,
            set_adaptive_concurrency,
            media_edit::preview_media_edit,
            media_edit::preview_media_window,
            media_edit::cancel_media_preview,
            sdk_setup::detect_insta360_sdk,
            sdk_setup::setup_insta360_sdk,
            sdk_setup::open_insta360_sdk_download,
            reveal_path
        ])
        .on_window_event(|_, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                stop_crf_sample(None);
            }
        })
        .setup(|app| {
            startup_log("设置：窗口已创建，进入 setup");
            let path = presets_path(app.handle()).map_err(io::Error::other)?;
            if !path.exists() {
                write_presets(&path, &default_presets())?;
            }
            startup_log("设置：预设文件就绪，交给事件循环");
            Ok(())
        })
        .run(tauri::generate_context!())
        .unwrap_or_else(|error| startup_log(&format!("错误：事件循环返回 {error}")));
    startup_log("退出：run 正常返回（窗口已全部关闭）");
}

#[tauri::command]
fn get_platform_info() -> PlatformInfo {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    };

    let accelerators = if cfg!(target_os = "windows") {
        vec!["auto", "cuda", "cpu"]
    } else if cfg!(target_os = "macos") {
        vec!["auto", "metal", "cpu"]
    } else {
        vec!["auto", "cpu"]
    };

    PlatformInfo {
        os: os.to_string(),
        accelerators: accelerators.into_iter().map(str::to_string).collect(),
    }
}

#[tauri::command]
fn get_tool_status() -> ToolStatus {
    let ffmpeg = resolve_tool("ffmpeg").to_string_lossy().to_string();
    let ffprobe = resolve_tool("ffprobe").to_string_lossy().to_string();
    let encoders = detected_encoders();
    let ffmpeg_ok = PathBuf::from(&ffmpeg).exists() || command_exists("ffmpeg");
    let ffprobe_ok = PathBuf::from(&ffprobe).exists() || command_exists("ffprobe");
    ToolStatus {
        ffmpeg,
        ffprobe,
        encoders,
        ok: ffmpeg_ok && ffprobe_ok,
        insta360_sdk: insta360::resolve_sdk().map(|path| path.to_string_lossy().to_string()),
    }
}

#[tauri::command]
fn reveal_path(path: String) -> Result<(), String> {
    let requested = PathBuf::from(path);
    let existing_directory = nearest_existing_directory(&requested);

    #[cfg(target_os = "windows")]
    {
        let mut command = Command::new("explorer.exe");
        if requested.is_file() {
            command.arg(format!("/select,{}", requested.display()));
        } else {
            command.arg(existing_directory);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("无法打开文件夹：{error}"))
    }

    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        if requested.is_file() {
            command.arg("-R").arg(&requested);
        } else {
            command.arg(existing_directory);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("无法打开文件夹：{error}"))
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(existing_directory)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("无法打开文件夹：{error}"))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = existing_directory;
        Err("当前平台不支持打开文件夹".into())
    }
}

fn nearest_existing_directory(path: &Path) -> PathBuf {
    let mut candidate = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };
    while !candidate.exists() {
        let Some(parent) = candidate.parent() else {
            return PathBuf::from(".");
        };
        if parent == candidate {
            return PathBuf::from(".");
        }
        candidate = parent.to_path_buf();
    }
    candidate
}

fn detected_encoders() -> Vec<String> {
    static ENCODERS: OnceLock<Vec<String>> = OnceLock::new();
    ENCODERS
        .get_or_init(|| {
            let mut encoders = Vec::new();
            let output = command_with_hidden_window(resolve_tool("ffmpeg"))
                .args(["-hide_banner", "-encoders"])
                .output();
            if let Ok(output) = output {
                let text = String::from_utf8_lossy(&output.stdout);
                for encoder in [
                    "libx264",
                    "libx265",
                    "libaom-av1",
                    "av1_nvenc",
                    "prores_ks",
                    "h264_nvenc",
                    "hevc_nvenc",
                    "h264_videotoolbox",
                    "hevc_videotoolbox",
                    "libmp3lame",
                ] {
                    if text.contains(encoder) {
                        encoders.push(encoder.to_string());
                    }
                }
            }
            encoders
        })
        .clone()
}

// Serialize read-modify-write operations, including the LUT migration on load.
static PRESET_LIBRARY: Mutex<()> = Mutex::new(());

#[tauri::command]
fn load_presets(app: tauri::AppHandle) -> Result<Vec<Preset>, String> {
    let _guard = PRESET_LIBRARY.lock().unwrap_or_else(|e| e.into_inner());
    let config = portable_config_dir(&app)?;
    let exe_dir = executable_dir_path()?;
    let path = config.join("presets.json");
    if !path.exists() {
        write_presets(&path, &default_presets())
            .map_err(|error| format_portable_write_error(&path, error))?;
    }
    let mut presets = read_presets(&path).map_err(|error| error.to_string())?;
    if normalize_preset_lut_names(&mut presets, &exe_dir) {
        write_presets(&path, &presets)
            .map_err(|error| format_portable_write_error(&path, error))?;
    }
    Ok(presets)
}

#[tauri::command]
fn save_preset(app: tauri::AppHandle, preset: Preset) -> Result<Vec<Preset>, String> {
    let _guard = PRESET_LIBRARY.lock().unwrap_or_else(|e| e.into_inner());
    let config = portable_config_dir(&app)?;
    let exe_dir = executable_dir_path()?;
    let path = config.join("presets.json");
    let mut preset = preset;
    preset.defaults_version = PRESET_DEFAULTS_VERSION;
    normalize_preset_lut_name(&mut preset, &exe_dir);
    let mut presets = read_presets(&path).map_err(|error| error.to_string())?;
    normalize_preset_lut_names(&mut presets, &exe_dir);
    if let Some(existing) = presets.iter_mut().find(|item| item.id == preset.id) {
        // Overwriting edits the target in place. Only an explicit drag can move it.
        preset.group_id = match existing.group_id {
            PresetGroup::Auto if existing.automatic_group() != preset.automatic_group() => existing.automatic_group(),
            group => group,
        };
        preset.extra = std::mem::take(&mut existing.extra);
        *existing = preset;
    } else {
        presets.push(preset);
    }
    write_presets(&path, &presets).map_err(|error| format_portable_write_error(&path, error))?;
    Ok(presets)
}

#[tauri::command]
fn reorder_presets(app: tauri::AppHandle, order: Vec<PresetOrderEntry>) -> Result<Vec<Preset>, String> {
    let _guard = PRESET_LIBRARY.lock().unwrap_or_else(|e| e.into_inner());
    let path = presets_path(&app)?;
    let saved = read_presets(&path).map_err(|error| error.to_string())?;
    let presets = ordered_presets(saved, order)?;
    write_presets(&path, &presets).map_err(|error| format_portable_write_error(&path, error))?;
    Ok(presets)
}

fn ordered_presets(saved: Vec<Preset>, order: Vec<PresetOrderEntry>) -> Result<Vec<Preset>, String> {
    const STALE: &str = "预设列表已变化或包含重复项，请重新加载后再排序";
    if order.len() != saved.len() {
        return Err(STALE.into());
    }
    // Accept only a complete permutation. Settings always come from disk.
    let mut by_id: HashMap<_, _> = saved.into_iter().map(|p| (p.id.clone(), p)).collect();
    let mut sorted = Vec::with_capacity(order.len());
    for entry in order {
        let mut preset = by_id.remove(&entry.id).ok_or(STALE)?;
        preset.group_id = entry.group_id;
        sorted.push(preset);
    }
    Ok(sorted)
}

#[tauri::command]
fn delete_preset(app: tauri::AppHandle, id: String) -> Result<Vec<Preset>, String> {
    let _guard = PRESET_LIBRARY.lock().unwrap_or_else(|e| e.into_inner());
    let config = portable_config_dir(&app)?;
    let exe_dir = executable_dir_path()?;
    let path = config.join("presets.json");
    let mut presets = read_presets(&path).map_err(|error| error.to_string())?;
    normalize_preset_lut_names(&mut presets, &exe_dir);
    presets.retain(|preset| preset.id != id);
    write_presets(&path, &presets).map_err(|error| format_portable_write_error(&path, error))?;
    Ok(presets)
}

#[tauri::command]
fn load_preferences(app: tauri::AppHandle) -> Result<Option<AppPreferences>, String> {
    let config = portable_config_dir(&app)?;
    let path = config.join("preferences.json");
    read_preferences(&path)
        .map_err(|error| format!("无法读取便携偏好设置 {}：{error}", path.display()))
}

#[tauri::command]
fn save_preferences(app: tauri::AppHandle, preferences: AppPreferences) -> Result<(), String> {
    let config = portable_config_dir(&app)?;
    let path = config.join("preferences.json");
    write_preferences(&path, &preferences)
        .map_err(|error| format_portable_write_error(&path, error))
}

#[tauri::command]
fn import_lut_files(app: tauri::AppHandle, paths: Vec<String>) -> Result<Vec<String>, String> {
    let config = portable_config_dir(&app)?;
    let exe_dir = executable_dir_path()?;
    let base = config.join("luts");
    fs::create_dir_all(&base).map_err(|error| format_portable_write_error(&base, error))?;
    let mut imported = Vec::new();

    for raw in paths {
        let source = PathBuf::from(&raw);
        if !source.is_file() || !is_lut(&source) {
            continue;
        }
        let Some(file_name) = source.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let target = unique_child_path(&base, file_name);
        if source != target {
            fs::copy(&source, &target)
                .map_err(|error| format!("无法导入 LUT {}: {error}", source.display()))?;
        }
        imported.push(normalize_lut_storage_path(&exe_dir, &target));
    }

    Ok(imported)
}

#[tauri::command]
async fn probe_paths(paths: Vec<String>, preset_id: String) -> Result<Vec<QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || probe_paths_impl(paths, preset_id))
        .await
        .map_err(|error| format!("媒体探测任务异常：{error}"))?
}

fn probe_paths_impl(paths: Vec<String>, preset_id: String) -> Result<Vec<QueueItem>, String> {
    let media_paths = collect_media_files(paths);
    if media_paths.is_empty() {
        return Err("没有找到支持的媒体文件（视频或音频）".into());
    }
    let mut items = Vec::new();
    let mut errors = Vec::new();
    for path in media_paths {
        match probe_video(&path, &preset_id) {
            Ok(item) => items.push(item),
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    if items.is_empty() {
        return Err(format!("无法读取媒体信息：\n{}", errors.join("\n")));
    }
    for error in errors {
        eprintln!("probe failed: {error}");
    }
    Ok(items)
}

#[tauri::command]
async fn probe_sequence_paths(
    paths: Vec<String>,
    preset_id: String,
    default_fps: f64,
) -> Result<Vec<QueueItem>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let groups = collect_sequence_groups(paths);
        if groups.is_empty() {
            return Err("没有找到支持的序列帧（PNG/JPEG/TIFF/BMP/WebP/EXR/DPX/TGA）".into());
        }
        let fps = if default_fps.is_finite() && default_fps > 0.0 {
            default_fps
        } else {
            default_sequence_fps()
        };
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for frames in groups {
            match probe_sequence(&frames, &preset_id, fps) {
                Ok(item) => items.push(item),
                Err(error) => errors.push(error),
            }
        }
        if items.is_empty() {
            return Err(format!("无法读取序列帧信息：\n{}", errors.join("\n")));
        }
        Ok(items)
    })
    .await
    .map_err(|error| format!("序列探测任务异常：{error}"))?
}

fn collect_sequence_groups(paths: Vec<String>) -> Vec<Vec<PathBuf>> {
    let mut groups: HashMap<String, Vec<(u64, PathBuf)>> = HashMap::new();
    let mut selected_by_parent: HashMap<PathBuf, HashSet<String>> = HashMap::new();

    for raw in paths {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            for entry in WalkDir::new(&path).into_iter().filter_map(Result::ok) {
                let candidate = entry.path();
                if is_sequence_frame(candidate) && (entry.file_type().is_file() || (entry.path_is_symlink() && candidate.is_file())) {
                    if let Some((key, frame)) = sequence_key(candidate) {
                        groups
                            .entry(key)
                            .or_default()
                            .push((frame, candidate.to_path_buf()));
                    }
                }
            }
        } else if path.is_file() && is_sequence_frame(&path) {
            if let (Some(parent), Some((key, _))) = (path.parent(), sequence_key(&path)) {
                selected_by_parent.entry(parent.to_owned()).or_default().insert(key);
            }
        }
    }

    // Several selected frames can belong to one folder. Enumerate its entries once.
    for (parent, keys) in selected_by_parent {
        let Ok(entries) = fs::read_dir(parent) else { continue };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !is_sequence_frame(&path) { continue; }
            if let Some((key, frame)) = sequence_key(&path) {
                if keys.contains(&key) && entry.file_type().is_ok_and(|kind| kind.is_file() || (kind.is_symlink() && path.is_file())) {
                    groups.entry(key).or_default().push((frame, path));
                }
            }
        }
    }
    let mut result: Vec<Vec<PathBuf>> = groups
        .into_values()
        .filter_map(|mut entries| {
            entries.sort_by(|(left_number, left_path), (right_number, right_path)| {
                left_number
                    .cmp(right_number)
                    .then_with(|| left_path.cmp(right_path))
            });
            entries.dedup_by(|left, right| left.1 == right.1);
            (!entries.is_empty()).then(|| entries.into_iter().map(|(_, path)| path).collect())
        })
        .collect();
    result.sort_by(|left, right| left.first().cmp(&right.first()));
    result
}

fn sequence_key(path: &Path) -> Option<(String, u64)> {
    let stem = path.file_stem()?.to_str()?;
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let (prefix, suffix, frame) = if let Some((prefix, digits, suffix)) = split_sequence_stem(stem)
    {
        (prefix, suffix, digits.parse::<u64>().unwrap_or(0))
    } else {
        (stem, "", 0)
    };
    let parent = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_string_lossy();
    Some((
        format!(
            "{}|{}|{}|{}",
            parent.to_lowercase(),
            prefix.to_lowercase(),
            suffix.to_lowercase(),
            extension
        ),
        frame,
    ))
}

fn split_sequence_stem(stem: &str) -> Option<(&str, &str, &str)> {
    let chars: Vec<(usize, char)> = stem.char_indices().collect();
    let last_index = chars
        .iter()
        .rposition(|(_, value)| value.is_ascii_digit())?;
    let mut first_index = last_index;
    while first_index > 0 && chars[first_index - 1].1.is_ascii_digit() {
        first_index -= 1;
    }
    let start = chars[first_index].0;
    let end = chars[last_index].0 + chars[last_index].1.len_utf8();
    Some((&stem[..start], &stem[start..end], &stem[end..]))
}

fn sequence_base_name(stem: &str) -> String {
    let (prefix, _, suffix) = split_sequence_stem(stem).unwrap_or((stem, "", ""));
    let prefix = prefix.trim_end_matches(['_', '-', '.', ' ']);
    let suffix = suffix.trim_start_matches(['_', '-', '.', ' ']);
    match (prefix.is_empty(), suffix.is_empty()) {
        (false, false) => format!("{prefix}_{suffix}"),
        (false, true) => prefix.to_string(),
        (true, false) => suffix.to_string(),
        (true, true) => "sequence".into(),
    }
}

fn is_sequence_frame(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|extension| SEQUENCE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn estimate_sequence_size_bytes(frames: &[PathBuf]) -> u64 {
    if frames.is_empty() {
        return 0;
    }
    // Frame sizes within one render sequence are normally close. Sampling at most
    // eight evenly distributed frames avoids an O(N) metadata pass during import.
    let sample_count = frames.len().min(8);
    let mut sampled_bytes = 0u128;
    let mut successful_samples = 0u128;
    for sample_index in 0..sample_count {
        let index = if sample_count == 1 {
            0
        } else {
            sample_index * (frames.len() - 1) / (sample_count - 1)
        };
        if let Ok(metadata) = frames[index].metadata() {
            sampled_bytes = sampled_bytes.saturating_add(u128::from(metadata.len()));
            successful_samples += 1;
        }
    }
    if successful_samples == 0 {
        return 0;
    }
    sampled_bytes
        .saturating_mul(frames.len() as u128)
        .saturating_div(successful_samples)
        .min(u128::from(u64::MAX)) as u64
}

fn hydrate_sequence_frames(item: &mut QueueItem) -> Result<(), String> {
    if item.media_kind != "sequence" {
        return Ok(());
    }
    let frames = collect_sequence_groups(vec![item.source.clone()])
        .into_iter()
        .next()
        .ok_or_else(|| format!("序列“{}”已无法从源目录解析，请重新载入", item.file_name))?;
    if item.sequence_frame_count > 0 && frames.len() != item.sequence_frame_count as usize {
        return Err(format!(
            "序列“{}”的帧数已从 {} 变为 {}，请重新载入",
            item.file_name,
            item.sequence_frame_count,
            frames.len()
        ));
    }
    item.sequence_frames = frames
        .into_iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    Ok(())
}

fn probe_sequence(frames: &[PathBuf], preset_id: &str, fps: f64) -> Result<QueueItem, String> {
    let first = frames.first().ok_or_else(|| "空序列".to_string())?;
    let mut item = probe_video(first, preset_id)?;
    let size_bytes = estimate_sequence_size_bytes(frames);
    let (start_number, end_number) = (
        sequence_key(first).map(|(_, frame)| frame).unwrap_or(0),
        frames
            .last()
            .and_then(|path| sequence_key(path))
            .map(|(_, frame)| frame)
            .unwrap_or(0),
    );
    let extension = first
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("image")
        .to_ascii_uppercase();
    let stem = first
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("sequence");
    let display_stem = sequence_base_name(stem);
    item.file_name = if frames.len() > 1 {
        format!(
            "{display_stem} [{start_number}–{end_number}].{}",
            extension.to_ascii_lowercase()
        )
    } else {
        first
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("sequence")
            .to_string()
    };
    item.codec = format!("{extension} 序列");
    item.fps = format_fps(fps);
    item.bitrate = if frames.len() > 0 {
        ((size_bytes as f64 * 8.0) / (frames.len() as f64 / fps)).max(0.0) as u64
    } else {
        0
    };
    item.duration = frames.len() as f64 / fps;
    item.size_bytes = size_bytes;
    item.media_kind = "sequence".into();
    item.sequence_pattern = sequence_display_pattern(first);
    item.sequence_start_number = start_number;
    item.sequence_frame_count = frames.len() as u32;
    item.sequence_fps = fps;
    item.sequence_pixel_aspect = default_pixel_aspect();
    // Do not materialize the full path list during import. It is reconstructed
    // backend-side immediately before encoding.
    item.sequence_frames.clear();
    item.audio_tracks = 0;
    item.subtitle_tracks = 0;
    item.is_panorama = false;
    item.panorama_tagged = false;
    Ok(item)
}

fn sequence_display_pattern(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("sequence");
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("image");
    let Some((prefix, digits, suffix)) = split_sequence_stem(stem) else {
        return format!("{stem}.{extension}");
    };
    format!("{prefix}%0{}d{suffix}.{extension}", digits.len())
}

fn format_fps(fps: f64) -> String {
    if (fps.fract()).abs() < 0.001 {
        format!("{fps:.0} fps")
    } else {
        format!(
            "{} fps",
            format!("{fps:.3}")
                .trim_end_matches('0')
                .trim_end_matches('.')
        )
    }
}

// Sampling has its own cancellation scope. A delayed cancel from a previous
// selection must never interrupt a newer sample or the actual encode queue.
static ACTIVE_SAMPLE: Mutex<Option<(String, Arc<AtomicBool>)>> = Mutex::new(None);

fn stop_crf_sample(request: Option<&str>) {
    let mut active = ACTIVE_SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((id, cancel)) = active.as_ref() {
        if request.is_none() || request == Some(id.as_str()) {
            cancel.store(true, Ordering::Relaxed);
            *active = None;
        }
    }
}

#[tauri::command]
fn cancel_crf_sample(request_id: String) {
    stop_crf_sample(Some(&request_id));
}

#[tauri::command]
async fn sample_crf(mut job: EncodeJob, request_id: String) -> Result<crf_sample::SampleEstimate, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut active = ACTIVE_SAMPLE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, previous)) = active.replace((request_id.clone(), Arc::clone(&cancel))) {
            previous.store(true, Ordering::Relaxed);
        }
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        if job.preset.lut_enabled && !job.preset.lut_name.is_empty() {
            job.preset.lut_name = resolve_stored_lut_path(&executable_dir_path()?, &job.preset.lut_name)
                .to_string_lossy().into_owned();
        }
        validate_job(&job)?;
        crf_sample::sample(&job.item, &job.preset, &cancel)
    }).await;
    stop_crf_sample(Some(&request_id));
    result.map_err(|error| format!("抽样任务失败：{error}"))?
}

#[tauri::command]
async fn start_encode(app: tauri::AppHandle, jobs: Vec<EncodeJob>, adaptive: bool, session_id: Option<String>) -> Result<String, String> {
    if jobs.is_empty() {
        return Err("没有可编码的任务".into());
    }
    stop_crf_sample(None);
    let exe_dir = executable_dir_path()?;
    let jobs = jobs
        .into_iter()
        .map(|mut job| -> Result<EncodeJob, String> {
            if job.preset.lut_enabled && !job.preset.lut_name.trim().is_empty() {
                job.preset.lut_name = resolve_stored_lut_path(&exe_dir, &job.preset.lut_name)
                    .to_string_lossy()
                    .to_string();
            }
            hydrate_sequence_frames(&mut job.item)?;
            Ok(job)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let jobs = tauri::async_runtime::spawn_blocking(move || {
        preflight_jobs(&jobs)?;
        Ok::<_, String>(jobs)
    })
    .await
    .map_err(|error| format!("编码预检查异常：{error}"))??;
    let session_id = session_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let app = DesktopProgress { app, session_id: session_id.clone() };
    let session = Arc::new(EncodeSession {
        cancel: Arc::new(AtomicBool::new(false)),
        adaptive: AtomicBool::new(adaptive),
    });
    {
        let mut sessions = encode_sessions().lock().map_err(|_| "无法创建编码会话".to_string())?;
        if sessions.contains_key(&session_id) {
            return Err("编码会话已存在".into());
        }
        sessions.insert(session_id.clone(), session.clone());
    }
    let thread_session_id = session_id.clone();
    thread::spawn(move || {
        let mut pending: VecDeque<EncodeJob> = jobs.into();
        let (finished_tx, finished_rx) = mpsc::channel();
        let mut running = 0usize;
        let mut heavy_running = false;
        loop {
            if session.cancel.load(Ordering::Relaxed) {
                for job in pending.drain(..) {
                    emit_cancelled(&app, job.item.id);
                }
            }
            let limit = if session.adaptive.load(Ordering::Relaxed) {
                adaptive_limit(running)
            } else { 1 };
            while running < limit && !session.cancel.load(Ordering::Relaxed) {
                if !session.adaptive.load(Ordering::Relaxed) && running >= 1 { break; }
                let Some(next) = pending.front() else { break };
                let heavy = is_heavy_job(next);
                if !can_start_job(running, limit, heavy_running, heavy) { break; }
                let job = pending.pop_front().expect("pending job exists");
                let worker_app = app.clone();
                let worker_session = session.clone();
                let tx = finished_tx.clone();
                running += 1;
                heavy_running |= heavy;
                thread::spawn(move || {
                    let item_id = job.item.id.clone();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                        encode_job(&worker_app, job, &worker_session.cancel)
                    ));
                    let failure = match result {
                        Ok(Err((id, message))) => Some((id, message)),
                        Err(_) => Some((item_id, "编码任务异常退出".into())),
                        _ => None,
                    };
                    if let Some((item_id, message)) = failure {
                        worker_app.report(EncodeProgress {
                            item_id, progress: 0, status: "失败".into(), output: None,
                            ok: Some(false), message: Some(message), alpha_output: None,
                        });
                    }
                    let _ = tx.send(heavy);
                });
            }
            if pending.is_empty() && running == 0 { break; }
            if let Ok(heavy) = finished_rx.recv_timeout(Duration::from_millis(500)) {
                running -= 1;
                if heavy { heavy_running = false; }
            }
        }
        if let Ok(mut sessions) = encode_sessions().lock() {
            sessions.remove(&thread_session_id);
        }
    });
    Ok(session_id)
}

/// `build_ffmpeg_args` 必须保持纯函数（单元测试直接调用它），所以高光映射策略要用的
/// 编码域峰值在这里抽样一次写回 item；只在「HDR→SDR 且策略为 auto」时才解码。
fn prepare_source_peak(job: &mut EncodeJob, cancel: &AtomicBool) {
    job.item.coded_peak_ratio = 0.0;
    if job.preset.codec == "copy" {
        return;
    }
    if matches!(output_extension(&job.item, &job.preset).as_str(), "m4a" | "wav" | "mp3") {
        return;
    }
    if job.preset.hdr_mode != "sdr" || !matches!(job.preset.tone_map.as_str(), "" | "auto") {
        return;
    }
    let src = source_color(&job.item);
    if src.hdr_mode != "hlg" {
        return;
    }
    if job.item.peak_luminance >= 600.0 || job.item.max_cll >= 300 {
        return;
    }
    if let Some(ratio) = sample_coded_peak_ratio(
        Path::new(&job.item.source),
        job.item.bit_depth,
        src.range == "pc",
        job.item.duration,
        cancel,
    ) {
        job.item.coded_peak_ratio = ratio;
    } else {
        // A failed or incomplete sample must not be mistaken for a low peak.
        job.item.coded_peak_ratio = 1.0;
    }
}

fn preflight_jobs(jobs: &[EncodeJob]) -> Result<(), String> {
    let mut required_by_directory: HashMap<PathBuf, u64> = HashMap::new();
    for job in jobs {
        validate_job(job)?;
        timeline::validate(&job.item)?;
        let source = Path::new(&job.item.source);
        if !source.is_file() {
            return Err(format!("源媒体不存在：{}", source.display()));
        }
        if job.item.media_kind == "sequence" && job.item.sequence_frames.is_empty() {
            return Err(format!(
                "序列“{}”没有可用帧，请重新载入",
                job.item.file_name
            ));
        }
        let output = build_output_path(&job.item, &job.preset);
        let directory = output
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        fs::create_dir_all(&directory)
            .map_err(|error| format!("无法创建输出目录 {}：{error}", directory.display()))?;
        let probe = directory.join(format!(".vsc-write-test-{}.tmp", Uuid::new_v4()));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .map_err(|error| format!("输出目录不可写 {}：{error}", directory.display()))?;
        let _ = fs::remove_file(&probe);
        let required = estimated_output_bytes(&job.item, &job.preset)
            .saturating_add(insta360::intermediate_bytes(&job.item, &job.preset));
        required_by_directory
            .entry(directory)
            .and_modify(|total| *total = total.saturating_add(required))
            .or_insert(required);
        if job.item.export_alpha_mask {
            let alpha_output = build_alpha_output_path(&output);
            let alpha_directory = alpha_output
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            required_by_directory
                .entry(alpha_directory)
                .and_modify(|total| {
                    *total = total.saturating_add(
                        estimated_output_bytes(&job.item, &job.preset)
                            .saturating_mul(30)
                            .saturating_div(100),
                    )
                })
                .or_insert(
                    estimated_output_bytes(&job.item, &job.preset)
                        .saturating_mul(30)
                        .saturating_div(100),
                );
        }
    }

    for (directory, required) in required_by_directory {
        let available = fs2::available_space(&directory).map_err(|error| {
            format!("无法读取输出目录剩余空间 {}：{error}", directory.display())
        })?;
        let reserve = 64 * 1024 * 1024;
        if available < required.saturating_add(reserve) {
            return Err(format!(
                "输出空间不足：{} 需要约 {} MB，可用 {} MB",
                directory.display(),
                required / 1024 / 1024,
                available / 1024 / 1024
            ));
        }
    }
    Ok(())
}

fn validate_preset(preset: &Preset) -> Result<(), String> {
    // A stream-copy preset can retain the previous encoder's inactive options.
    if preset.codec == "copy" {
        return Ok(());
    }
    preset.panorama.validate()?;
    if !matches!(preset.bitrate_mode.as_str(), "crf" | "target_size" | "source_multiplier" | "target_mbps") {
        return Err(format!("不支持的压缩模式：{}", preset.bitrate_mode));
    }
    if compression_controls_apply(preset) {
        if preset.bitrate_mode == "crf" && !(5..=50).contains(&preset.crf) {
            return Err("CRF 必须在 5–50 之间".into());
        }
        if preset.bitrate_mode == "target_size" {
            compression::target_bytes(preset.target_size_mb)?;
        }
    }
    if !matches!(preset.codec.as_str(), "h264" | "h265" | "av1" | "prores") {
        return Err(format!("不支持的编码格式：{}", preset.codec));
    }
    if !matches!(preset.color_space.as_str(), "source" | "rec709" | "rec2020") {
        return Err(format!("不支持的色彩空间：{}", preset.color_space));
    }
    if !matches!(
        preset.hdr_mode.as_str(),
        "source" | "sdr" | "hlg" | "hdr10" | "dolby_vision"
    ) {
        return Err(format!("不支持的 HDR 模式：{}", preset.hdr_mode));
    }
    if !matches!(preset.bit_depth.as_str(), "source" | "8" | "10") {
        return Err(format!("不支持的色深：{}", preset.bit_depth));
    }
    if !matches!(preset.chroma.as_str(), "source" | "420" | "422") {
        return Err(format!("不支持的色度采样：{}", preset.chroma));
    }
    if !matches!(preset.fps_mode.as_str(), "source" | "preset" | "custom") {
        return Err(format!("不支持的帧率模式：{}", preset.fps_mode));
    }
    if matches!(preset.fps_mode.as_str(), "preset" | "custom")
        && !(preset.fps_value.is_finite() && preset.fps_value > 0.0)
    {
        return Err("帧率模式需要有效的目标帧率".into());
    }
    if !matches!(
        preset.alpha_background.as_str(),
        "checkerboard" | "black" | "white"
    ) {
        return Err(format!("不支持的 Alpha 背景：{}", preset.alpha_background));
    }
    if !matches!(
        preset.output_container.as_str(),
        "recommended" | "source" | "mp4" | "mov" | "avi" | "mkv" | "webm" | "m4v" | "m4a" | "wav" | "mp3"
    ) {
        return Err(format!("不支持的封装格式：{}", preset.output_container));
    }
    let exe_dir = executable_dir_path()?;
    if preset.lut_enabled && !resolve_stored_lut_path(&exe_dir, &preset.lut_name).is_file() {
        return Err(format!("LUT 文件不存在：{}", preset.lut_name));
    }
    if preset.lut_enabled && !filter_available("lut3d") {
        return Err("当前 FFmpeg 不包含 lut3d 滤镜，无法套用 LUT".into());
    }
    if !matches!(
        preset.tone_map.as_str(),
        "auto" | "bt2408" | "tonemap" | "clip"
    ) {
        return Err(format!("不支持的高光映射方式：{}", preset.tone_map));
    }
    if (preset.color_space != "source"
        || !matches!(preset.hdr_mode.as_str(), "source" | "dolby_vision"))
        && !filter_available("zscale")
    {
        return Err("当前 FFmpeg 不包含 zscale 滤镜，无法执行 HDR/色彩转换".into());
    }
    if matches!(preset.hdr_mode.as_str(), "hlg" | "hdr10")
        && (!matches!(preset.codec.as_str(), "h265" | "av1" | "prores")
            || preset_bit_depth(preset).is_some_and(|depth| depth != 10))
    {
        return Err("HLG/HDR10 输出需要 H.265、AV1 或 ProRes，并使用 10-bit".into());
    }
    Ok(())
}

fn validate_job(job: &EncodeJob) -> Result<(), String> {
    let mut effective_job = EncodeJob { item: job.item.clone(), preset: media_edit::effective_preset(&job.item, &job.preset) };
    if matches!(output_extension(&job.item, &job.preset).as_str(), "m4a" | "wav" | "mp3") {
        effective_job.preset.hdr_mode = "source".into();
        effective_job.preset.color_space = "source".into();
        effective_job.preset.lut_enabled = false;
    }
    let job = &effective_job;
    media_edit::validate(&job.item, &job.preset)?;
    validate_preset(&job.preset)?;
    audio_edit::validate(&job.item, &job.preset)?;
    if job.preset.codec == "copy" {
        if !matches!(job.item.media_kind.as_str(), "video" | "audio") || is_insv(Path::new(&job.item.source)) {
            return Err(format!("“{}”需要先生成音视频流。序列帧和 INSV 原片请使用转码模式", job.item.file_name));
        }
        if job.item.export_alpha_mask {
            return Err("无损编辑不能导出 Alpha 遮罩，请改用转码模式".into());
        }
        return Ok(());
    }
    if is_insv(Path::new(&job.item.source)) {
        insta360::validate_insv_job(&job.item, &job.preset)?;
    }
    let container = output_extension(&job.item, &job.preset);
    if matches!(container.as_str(), "m4a" | "wav" | "mp3")
        && output_audio_tracks(&job.item) == 0
    {
        return Err(format!(
            "“{}”没有音轨，不能导出为 {}",
            job.item.file_name,
            container.to_uppercase()
        ));
    }
    if job.item.export_alpha_mask {
        if job.item.media_kind == "audio" || !job.item.has_alpha {
            return Err(format!("“{}”没有可导出的 Alpha 通道", job.item.file_name));
        }
        if !matches!(
            container.as_str(),
            "mp4" | "mov" | "avi" | "mkv" | "webm" | "m4v"
        ) {
            return Err(format!(
                "Alpha 遮罩只能使用视频封装，当前为 {}",
                container.to_uppercase()
            ));
        }
    }
    if !matches!(container.as_str(), "m4a" | "wav" | "mp3") && job.item.media_kind == "audio"
        && job.item.audio_visual == "timecode"
        && !filter_available("drawtext")
    {
        return Err(
            "当前 FFmpeg 不包含 drawtext 滤镜，无法生成音频时间码画面；请选择纯黑或纯白画面".into(),
        );
    }
    if matches!(container.as_str(), "m4a" | "wav" | "mp3") {
        if container == "mp3" && !encoder_available("libmp3lame") {
            return Err("当前 FFmpeg 不包含 libmp3lame 编码器，无法导出 MP3".into());
        }
        return Ok(());
    }
    if uses_target_size(&job.preset) {
        target_size_plan(&job.item, &job.preset)?;
    }
    if container == "webm" && job.preset.codec != "av1" {
        return Err(format!(
            "WebM 封装当前仅支持 AV1 输出；“{}”请改用 AV1 或选择 MP4/MOV/MKV",
            job.item.file_name
        ));
    }
    if matches!(job.preset.hdr_mode.as_str(), "hlg" | "hdr10")
        && resolved_bit_depth(&job.item, &job.preset) != 10
    {
        return Err(format!(
            "{} 的原视频不是 10-bit，HLG/HDR10 输出请明确选择 10-bit",
            job.item.file_name
        ));
    }
    let source_color = source_color(&job.item);
    let source_label = if source_color.transfer == "arib-std-b67" {
        "HLG"
    } else {
        "HDR10/PQ"
    };
    // 色调映射链依赖 tonemap 滤镜；不可用时明确指向可用的直映射，别让任务默默失败。
    if job.preset.hdr_mode == "sdr"
        && source_color.is_hdr()
        && matches!(
            tone_map_strategy(&job.item, &job.preset, &source_color),
            ToneMapStrategy::ToneMap(_)
        )
        && !filter_available("tonemap")
    {
        return Err(
            "当前 FFmpeg 不包含 tonemap 滤镜，无法压缩 HDR 高光；请把高光映射改为「BT.2408 直映射」"
                .into(),
        );
    }
    if source_color.is_hdr() && job.preset.hdr_mode == "source" {
        // 「跟随源文件」下必须保住 HDR 信号，别悄悄退化成 8-bit BT.709。
        if !matches!(job.preset.codec.as_str(), "h265" | "av1" | "prores") {
            return Err(format!(
                "“{}”是 {} 源视频，保持源色彩时请使用 H.265、AV1 或 ProRes；H.264 承载不了该传输曲线",
                job.item.file_name, source_label
            ));
        }
        if job.preset.color_space == "rec709" {
            return Err(format!(
                "“{}”是 {} 源视频，BT.709 色域承载不了该传输曲线；请改用「跟随源文件」或 Rec.2020",
                job.item.file_name, source_label
            ));
        }
        if resolved_bit_depth(&job.item, &job.preset) != 10 {
            return Err(format!(
                "“{}”是 {} 源视频，保持源色彩时必须使用 10-bit",
                job.item.file_name, source_label
            ));
        }
    }
    if job.preset.hdr_mode == "dolby_vision" {
        if job.item.has_alpha {
            return Err("含 Alpha 通道的媒体不能使用杜比视界保留导出；请改用普通 H.265 输出并选择 Alpha 背景".into());
        }
        if job.item.hdr_mode != "dolby_vision" {
            return Err(format!(
                "{} 不是 Dolby Vision 源视频，无法执行杜比视界保留导出",
                job.item.file_name
            ));
        }
        if job.preset.codec != "h265"
            || job.preset.resolution_mode != "source"
            || job.preset.lut_enabled
        {
            return Err("杜比视界保留导出必须使用 H.265、保持原分辨率且不套用 LUT；该模式会无损复制原视频流以保留 RPU 元数据".into());
        }
    }
    Ok(())
}

fn estimated_output_bytes(item: &QueueItem, preset: &Preset) -> u64 {
    let duration = media_edit::duration(item).max(0.001);
    let fraction = (duration / item.duration.max(0.001)).min(1.0);
    if preset.codec == "copy" {
        let original = (timeline::retained_bytes(item) * fraction) as u64;
        let extra = if matches!(audio_edit::mode(item), AudioMode::Replace | AudioMode::Mix) {
            (duration * 320_000.0 / 8.0) as u64
        } else { 0 };
        return original.saturating_add(extra);
    }
    let container = output_extension(item, preset);
    if container == "wav" {
        let bytes = match preset.wav_encoding.as_str() { "float32" => 4.0, "pcm24" => 3.0, _ => 2.0 };
        return (duration * 2.0 * 48_000.0 * bytes * 1.10) as u64 + 4096;
    }
    if matches!(container.as_str(), "m4a" | "mp3") {
        return (duration * 320_000.0 / 8.0 * 1.10) as u64 + 8192;
    }
    if preset.hdr_mode == "dolby_vision" {
        return (item.size_bytes as f64 * fraction) as u64;
    }
    if preset.codec == "prores" {
        // ProRes 422 LT is a frame-oriented mezzanine codec.  A source-size
        // multiplier is not useful when a small H.264 source is expanded to
        // 4K or a long duration, so estimate from the actual output raster
        // and frame rate.  2.0 bits/pixel/frame is slightly conservative for
        // 422 LT across common camera content; audio and a 15% write margin
        // are added below.
        const PRORES_422_LT_BITS_PER_PIXEL_FRAME: f64 = 2.0;
        let (width, height) = estimated_output_dimensions(item, preset);
        let fps = estimated_output_fps(item, preset);
        let video_bits =
            (width as f64) * (height as f64) * fps * duration * PRORES_422_LT_BITS_PER_PIXEL_FRAME;
        let audio_bits = if output_audio_tracks(item) > 0 {
            320_000.0 * duration
        } else {
            0.0
        };
        let encoded_bytes = ((video_bits + audio_bits) / 8.0) as u64;
        let with_margin = encoded_bytes
            .saturating_mul(115)
            .saturating_div(100)
            .saturating_add(64 * 1024 * 1024);
        return ((item.size_bytes as f64 * fraction) as u64)
            .saturating_mul(2)
            .max(with_margin)
            .max(64 * 1024 * 1024);
    }
    if uses_target_size(preset) {
        return compression::target_bytes(preset.target_size_mb).unwrap_or(0)
            .saturating_mul(110).saturating_div(100);
    }
    if preset.bitrate_mode == "crf" {
        // CRF has no fixed output size. Reserve a conservative raster-based
        // allowance instead of treating a stale target Mbps value as a promise.
        let (width, height) = estimated_output_dimensions(item, preset);
        let raster_rate = width as f64 * height as f64 * estimated_output_fps(item, preset)
            * 0.2 * 2_f64.powf((23.0 - f64::from(preset.crf)) / 6.0);
        let bitrate = raster_rate.max(item.bitrate as f64)
            + f64::from(output_audio_tracks(item)) * 320_000.0;
        return ((bitrate * duration / 8.0 * 1.15) as u64)
            .saturating_add(64 * 1024 * 1024);
    }
    let audio_bits = u64::from(output_audio_tracks(item)).saturating_mul(320_000);
    let bits_per_second = target_bitrate(item, preset).saturating_add(audio_bits);
    ((bits_per_second as f64 * duration / 8.0) * 1.10) as u64
}

fn estimated_output_dimensions(item: &QueueItem, preset: &Preset) -> (u64, u64) {
    let (source_width, source_height) = media_edit::dimensions(item);
    match preset.resolution_mode.as_str() {
        "short_edge" => {
            let short_edge = u64::from(preset.short_edge.max(120));
            if source_width >= source_height {
                (
                    even_ceil(source_width.saturating_mul(short_edge) / source_height),
                    short_edge,
                )
            } else {
                (
                    short_edge,
                    even_ceil(source_height.saturating_mul(short_edge) / source_width),
                )
            }
        }
        "scale_percent" => {
            let percent = u64::from(preset.scale_percent.clamp(10, 90));
            (
                (source_width.saturating_mul(percent) / 100).max(2) / 2 * 2,
                (source_height.saturating_mul(percent) / 100).max(2) / 2 * 2,
            )
        }
        "custom" => (
            u64::from((preset.custom_width.max(2) / 2) * 2),
            u64::from((preset.custom_height.max(2) / 2) * 2),
        ),
        _ => (source_width, source_height),
    }
}

fn even_ceil(value: u64) -> u64 {
    value.saturating_add(1) / 2 * 2
}

fn estimated_output_fps(item: &QueueItem, preset: &Preset) -> f64 {
    if let Some(fps) = output_fps(preset) {
        return fps;
    }
    if item.media_kind == "sequence" && item.sequence_fps.is_finite() && item.sequence_fps > 0.0 {
        return item.sequence_fps;
    }
    item.fps
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(30.0)
}

struct EncodeSession {
    cancel: Arc<AtomicBool>,
    adaptive: AtomicBool,
}

#[tauri::command]
fn cancel_encode(session_id: String) -> Result<(), String> {
    let sessions = encode_sessions().lock().map_err(|_| "无法访问编码会话".to_string())?;
    let session = sessions.get(&session_id).ok_or_else(|| "编码会话已结束或不存在".to_string())?;
    session.cancel.store(true, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
fn set_adaptive_concurrency(session_id: String, enabled: bool) -> Result<(), String> {
    let sessions = encode_sessions().lock().map_err(|_| "无法访问编码会话".to_string())?;
    let session = sessions.get(&session_id).ok_or_else(|| "编码会话已结束或不存在".to_string())?;
    session.adaptive.store(enabled, Ordering::Relaxed);
    Ok(())
}

fn encode_sessions() -> &'static Mutex<HashMap<String, Arc<EncodeSession>>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<EncodeSession>>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn can_start_job(running: usize, limit: usize, heavy_running: bool, next_heavy: bool) -> bool {
    running < limit && !heavy_running && (!next_heavy || running == 0)
}

// Keep high-resolution frame pipelines exclusive: each can require hundreds of MiB per frame.
fn is_heavy_job(job: &EncodeJob) -> bool {
    let (w, h) = estimated_output_dimensions(&job.item, &job.preset);
    let source = u64::from(job.item.width) * u64::from(job.item.height);
    source.max(w * h) >= LARGE_FRAME_PIXEL_THRESHOLD || is_insv(Path::new(&job.item.source))
}

fn adaptive_limit_for(cores: usize, available_bytes: Option<u64>, running: usize) -> usize {
    let cpu_limit = (cores / 4).clamp(1, 4);
    // Available memory already excludes running workers. Reserve 2 GiB for the system,
    // then require another 2 GiB per new worker; never interrupt existing workers.
    let additional = available_bytes.map(|bytes| bytes.saturating_sub(2 * 1024_u64.pow(3)) / (2 * 1024_u64.pow(3))).unwrap_or(0) as usize;
    cpu_limit.min(running.saturating_add(additional)).max(1)
}

fn adaptive_limit(running: usize) -> usize {
    // The scheduler recalculates while running. The additional-memory allowance
    // is converted to a total by counting active workers at the call site below.
    let cores = thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    adaptive_limit_for(cores, available_memory(), running)
}

#[cfg(windows)]
fn available_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 { Some(status.ullAvailPhys) } else { None }
}

#[cfg(target_os = "linux")]
fn available_memory() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|line| line.starts_with("MemAvailable:"))?;
    line.split_whitespace().nth(1)?.parse::<u64>().ok()?.checked_mul(1024)
}

#[cfg(target_os = "macos")]
fn available_memory() -> Option<u64> {
    // Reclaimable pages are sampled at most once every three seconds.
    static SAMPLE: OnceLock<Mutex<Option<(std::time::Instant, Option<u64>)>>> = OnceLock::new();
    let mut sample = SAMPLE.get_or_init(|| Mutex::new(None)).lock().ok()?;
    if let Some((at, value)) = *sample {
        if at.elapsed() < Duration::from_secs(3) { return value; }
    }
    let value = (|| {
        let output = Command::new("vm_stat").output().ok()?;
        if !output.status.success() { return None; }
        let text = String::from_utf8(output.stdout).ok()?;
        let page_size = text.lines().next()?.split("page size of ").nth(1)?
            .split_whitespace().next()?.parse::<u64>().ok()?;
        let pages: u64 = text.lines().filter(|line|
            line.starts_with("Pages free:") || line.starts_with("Pages inactive:") || line.starts_with("Pages speculative:")
        ).filter_map(|line| line.split(':').nth(1)?.trim().trim_end_matches('.').parse::<u64>().ok()).sum();
        pages.checked_mul(page_size)
    })();
    *sample = Some((std::time::Instant::now(), value));
    value
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn available_memory() -> Option<u64> { None }

fn emit_cancelled(app: &dyn ProgressSink, item_id: String) {
    app.report(
        EncodeProgress {
            item_id,
            progress: 0,
            status: "已取消".into(),
            output: None,
            ok: Some(false),
            message: None,
            alpha_output: None,
        },
    );
}

const PRESET_DEFAULTS_VERSION: u8 = 2;
const DEFAULT_PRESET_ID: &str = "h265-crf-23";

fn default_crf_preset(previous: Option<&Preset>) -> Preset {
    let mut preset = preset_with_defaults(DEFAULT_PRESET_ID, "H.265 CRF 23", "h265", "_h265_crf23");
    preset.bitrate_mode = "crf".into();
    // Keep the user's output location and hardware preferences, without
    // turning a crop, LUT, color override or bitrate into a new default.
    if let Some(old) = previous {
        preset.output_mode.clone_from(&old.output_mode);
        preset.output_dir.clone_from(&old.output_dir);
        preset.keep_times = old.keep_times;
        preset.hardware.clone_from(&old.hardware);
        preset.cpu_fallback = old.cpu_fallback;
    }
    preset
}

fn default_presets() -> Vec<Preset> {
    vec![
        default_crf_preset(None),
        preset_with_defaults(
            "h265-source-30",
            "H.265 原视频参数 30%码率",
            "h265",
            "_h265_source",
        ),
        {
            let mut preset = preset_with_defaults(
                "h264-source-30",
                "H.264 原分辨率 30%码率",
                "h264",
                "_h264_30pct",
            );
            preset.bit_depth = "8".into();
            preset
        },
        {
            let mut preset =
                preset_with_defaults("av1-1080-10bit", "AV1 1080p 10bit", "av1", "_av1_1080p");
            preset.resolution_mode = "short_edge".into();
            preset.short_edge = 1080;
            preset.bitrate_mode = "target_mbps".into();
            preset.target_bitrate_mbps = 8.0;
            preset.bit_depth = "10".into();
            preset
        },
        {
            let mut preset =
                preset_with_defaults("prores-422-lt", "ProRes 422 LT", "prores", "_prores422lt");
            preset.hardware = "cpu".into();
            preset.bitrate_multiplier = 1.0;
            preset.target_bitrate_mbps = 100.0;
            preset.chroma = "422".into();
            preset
        },
        {
            let mut preset =
                preset_with_defaults("h265-hlg-10bit", "H.265 HLG 10bit", "h265", "_hlg");
            preset.color_space = "rec2020".into();
            preset.hdr_mode = "hlg".into();
            preset.bit_depth = "10".into();
            preset.hardware = "cpu".into();
            preset
        },
        {
            let mut preset =
                preset_with_defaults("h265-hdr10-10bit", "H.265 HDR10 10bit", "h265", "_hdr10");
            preset.color_space = "rec2020".into();
            preset.hdr_mode = "hdr10".into();
            preset.bit_depth = "10".into();
            preset.hardware = "cpu".into();
            preset
        },
        {
            let mut preset = preset_with_defaults(
                "dolby-vision-preserve",
                "Dolby Vision 保留导出",
                "h265",
                "_dovi",
            );
            preset.hdr_mode = "dolby_vision".into();
            preset.bit_depth = "10".into();
            preset.chroma = "420".into();
            preset
        },
    ]
}

fn preset_with_defaults(id: &str, name: &str, codec: &str, suffix: &str) -> Preset {
    Preset {
        id: id.into(),
        name: name.into(),
        group_id: PresetGroup::Auto,
        extra: serde_json::Map::new(),
        codec: codec.into(),
        resolution_mode: "source".into(),
        short_edge: default_short_edge(),
        scale_percent: default_scale_percent(),
        custom_width: default_custom_width(),
        custom_height: default_custom_height(),
        fps_mode: default_fps_mode(),
        fps_value: default_fps_value(),
        bitrate_mode: "source_multiplier".into(),
        bitrate_multiplier: 0.30,
        target_bitrate_mbps: 20.0,
        crf: default_crf(),
        target_size_mb: default_target_size_mb(),
        target_size_plan: None,
        hardware: "auto".into(),
        output_mode: "subfolder".into(),
        output_dir: String::new(),
        output_container: default_output_container(),
        defaults_version: PRESET_DEFAULTS_VERSION,
        naming_mode: "suffix_prefix".into(),
        wav_encoding: default_wav_encoding(),
        prefix: String::new(),
        suffix: suffix.into(),
        keep_times: true,
        keep_panorama: true,
        panorama: PanoramaPreferences::default(),
        alpha_background: default_alpha_background(),
        color_space: default_color_space(),
        hdr_mode: default_hdr_mode(),
        tone_map: default_tone_map(),
        bit_depth: default_preset_bit_depth(),
        chroma: default_preset_chroma(),
        lut_enabled: false,
        lut_name: String::new(),
        lut_intensity: default_lut_intensity(),
        cpu_fallback: true,
    }
}

fn default_short_edge() -> u32 {
    1080
}

fn default_crf() -> u8 {
    compression::DEFAULT_CRF
}

fn default_target_size_mb() -> f64 {
    compression::DEFAULT_TARGET_SIZE_MB
}

fn default_scale_percent() -> u32 {
    50
}

fn default_custom_width() -> u32 {
    1920
}

fn default_custom_height() -> u32 {
    1080
}

fn default_output_container() -> String {
    "recommended".into()
}

fn default_wav_encoding() -> String {
    "pcm16".into()
}

fn wav_audio_codec(preset: &Preset) -> &'static str {
    match preset.wav_encoding.as_str() {
        "pcm24" => "pcm_s24le",
        "float32" => "pcm_f32le",
        _ => "pcm_s16le",
    }
}

fn default_fps_mode() -> String {
    "source".into()
}

fn default_fps_value() -> f64 {
    30.0
}

fn default_media_kind() -> String {
    "video".into()
}

fn default_audio_visual() -> String {
    "timecode".into()
}

fn default_sequence_fps() -> f64 {
    30.0
}

fn default_pixel_aspect() -> f64 {
    1.0
}

fn default_color_space() -> String {
    "source".into()
}

fn default_hdr_mode() -> String {
    "source".into()
}

fn default_tone_map() -> String {
    "auto".into()
}

fn default_alpha_background() -> String {
    "checkerboard".into()
}

fn default_preset_bit_depth() -> String {
    "source".into()
}

fn default_bit_depth_u32() -> u32 {
    10
}

fn default_chroma() -> String {
    "420".into()
}

fn default_preset_chroma() -> String {
    "source".into()
}

fn deserialize_bit_depth<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(number) => number.to_string(),
        Value::String(value) => value,
        _ => default_preset_bit_depth(),
    })
}

fn default_lut_intensity() -> u8 {
    80
}

fn default_true() -> bool {
    true
}

fn executable_dir_path() -> Result<PathBuf, String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("无法定位运行中的程序：{error}"))?;
    executable
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "无法定位运行中的程序目录".into())
}

fn portable_config_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let exe_dir = executable_dir_path()?;
    if cfg!(target_os = "macos") {
        let config = app
            .path()
            .app_config_dir()
            .map_err(|error| format!("无法读取配置目录：{error}"))?;
        initialize_portable_config(&config, &exe_dir.join("config"), &exe_dir)
            .map_err(|error| format!("无法创建配置目录 {}：{error}", config.display()))?;
        return Ok(config);
    }
    let config = exe_dir.join("config");
    if config.exists() {
        if !config.is_dir() {
            return Err(format!("便携配置路径不是文件夹：{}", config.display()));
        }
    } else {
        let legacy = app
            .path()
            .app_config_dir()
            .map_err(|error| format!("无法读取旧版配置目录：{error}"))?;
        initialize_portable_config(&config, &legacy, &exe_dir)
            .map_err(|error| format!("无法创建便携配置目录 {}：{error}", config.display()))?;
    }
    Ok(config)
}

fn presets_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(portable_config_dir(app)?.join("presets.json"))
}

fn read_presets(path: &Path) -> io::Result<Vec<Preset>> {
    let text = fs::read_to_string(path)?;
    let mut presets: Vec<Preset> = serde_json::from_str(&text).map_err(|error| {
        io::Error::new(io::ErrorKind::InvalidData, format!("无法读取预设 {}：{error}", path.display()))
    })?;
    migrate_preset_defaults(&mut presets);
    Ok(presets)
}

fn migrate_preset_defaults(presets: &mut Vec<Preset>) {
    if !presets.iter().any(|p| p.defaults_version < PRESET_DEFAULTS_VERSION) {
        return;
    }
    // Record this migration on the surviving rows, not only on the new one.
    // A later deletion, including clearing the library, must stay deleted.
    let add_crf = presets.iter().all(|p| p.defaults_version < 2 && p.id != DEFAULT_PRESET_ID);
    let defaults = default_presets();
    for preset in presets.iter_mut().filter(|p| p.defaults_version < PRESET_DEFAULTS_VERSION) {
        if preset.defaults_version == 0 && preset.id != DEFAULT_PRESET_ID {
            let built_in = defaults.iter().any(|p| p.id == preset.id && p.codec == preset.codec)
                || (preset.id == "prores-422-hq" && preset.codec == "prores");
            if built_in && (preset.output_container == "source"
                || (preset.codec == "prores" && preset.output_container == "mov"))
            {
                preset.output_container = default_output_container();
            }
        }
        preset.defaults_version = PRESET_DEFAULTS_VERSION;
    }
    if add_crf {
        let previous = presets.iter().find(|p| p.id == "h265-source-30");
        let preset = default_crf_preset(previous);
        presets.insert(0, preset);
    }
}

fn read_preferences(path: &Path) -> io::Result<Option<AppPreferences>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn write_preferences(path: &Path, preferences: &AppPreferences) -> io::Result<()> {
    write_json_atomic(path, preferences)
}

fn write_presets(path: &Path, presets: &[Preset]) -> io::Result<()> {
    write_json_atomic(path, presets)
}

fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("config.json");
    let temporary = parent.join(format!(".{file_name}.vsc-tmp-{}", Uuid::new_v4()));
    let payload = serde_json::to_vec_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if let Err(error) = fs::write(&temporary, payload) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    replace_file_with_backup(path, &temporary, false)
}

fn replace_file_with_backup(
    path: &Path,
    temporary: &Path,
    simulate_replacement_failure: bool,
) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("config.json");
    let primary = if simulate_replacement_failure {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "simulated replacement failure",
        ))
    } else {
        fs::rename(temporary, path)
    };
    match primary {
        Ok(()) => Ok(()),
        Err(primary_error) if path.exists() => {
            // Windows cannot rename over an existing file. Move the previous
            // good value aside first, then restore it if the replacement fails.
            let backup = parent.join(format!(".{file_name}.vsc-backup-{}", Uuid::new_v4()));
            fs::rename(path, &backup).map_err(|backup_error| {
                let _ = fs::remove_file(&temporary);
                io::Error::new(
                    backup_error.kind(),
                    format!("无法为配置替换创建备份（原始错误：{primary_error}）：{backup_error}"),
                )
            })?;
            let replacement = if simulate_replacement_failure {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated replacement failure",
                ))
            } else {
                fs::rename(temporary, path)
            };
            match replacement {
                Ok(()) => {
                    let _ = fs::remove_file(&backup);
                    Ok(())
                }
                Err(replacement_error) => {
                    let _ = fs::remove_file(path);
                    let restore_result = fs::rename(&backup, path);
                    let _ = fs::remove_file(temporary);
                    match restore_result {
                        Ok(()) => Err(replacement_error),
                        Err(restore_error) => Err(io::Error::new(
                            restore_error.kind(),
                            format!(
                                "配置替换失败且无法恢复旧文件（替换：{replacement_error}；恢复：{restore_error}）"
                            ),
                        )),
                    }
                }
            }
        }
        Err(error) => {
            let _ = fs::remove_file(temporary);
            Err(error)
        }
    }
}

fn format_portable_write_error(path: &Path, error: io::Error) -> String {
    format!("无法写入便携配置 {}：{error}", path.display())
}

fn initialize_portable_config(
    config_dir: &Path,
    legacy_dir: &Path,
    exe_dir: &Path,
) -> io::Result<()> {
    initialize_portable_config_internal(config_dir, legacy_dir, exe_dir, false)
}

fn initialize_portable_config_internal(
    config_dir: &Path,
    legacy_dir: &Path,
    exe_dir: &Path,
    simulate_failure_after_prepare: bool,
) -> io::Result<()> {
    if config_dir.exists() {
        if !config_dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} 不是文件夹", config_dir.display()),
            ));
        }
        return Ok(());
    }

    let parent = config_dir.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = parent.join(format!(".config.vsc-staging-{}", Uuid::new_v4()));
    fs::create_dir(&staging)?;

    let result = (|| {
        let legacy_luts = legacy_dir.join("luts");
        let staging_luts = staging.join("luts");
        if legacy_luts.is_dir() {
            copy_directory_tree(&legacy_luts, &staging_luts)?;
        }

        let legacy_presets = legacy_dir.join("presets.json");
        if legacy_presets.is_file() {
            let mut presets = read_presets(&legacy_presets)?;
            let final_luts = config_dir.join("luts");
            rewrite_legacy_lut_references(&mut presets, legacy_dir, &final_luts, exe_dir);
            write_presets(&staging.join("presets.json"), &presets)?;
        }

        let legacy_preferences = legacy_dir.join("preferences.json");
        if legacy_preferences.is_file() {
            fs::copy(&legacy_preferences, staging.join("preferences.json"))?;
        }

        if simulate_failure_after_prepare {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "simulated portable migration failure",
            ));
        }

        if config_dir.exists() {
            // A second process won the first-run race. Never replace its config.
            return Ok(());
        }
        match fs::rename(&staging, config_dir) {
            Ok(()) => Ok(()),
            Err(_error) if config_dir.exists() => {
                // A second process won the race between the check and rename.
                // Keep its final config and let the caller continue with it.
                let _ = fs::remove_dir_all(&staging);
                Ok(())
            }
            Err(error) => Err(error),
        }
    })();

    match result {
        Ok(()) => {
            if staging.exists() {
                let _ = fs::remove_dir_all(&staging);
            }
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

fn copy_directory_tree(source: &Path, target: &Path) -> io::Result<()> {
    for entry in WalkDir::new(source) {
        let entry = entry.map_err(|error| io::Error::new(io::ErrorKind::Other, error))?;
        let relative = entry
            .path()
            .strip_prefix(source)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let destination = target.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&destination)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn rewrite_legacy_lut_references(
    presets: &mut [Preset],
    legacy_dir: &Path,
    portable_luts: &Path,
    exe_dir: &Path,
) {
    let legacy_luts = legacy_dir.join("luts");
    for preset in presets {
        if preset.lut_name.trim().is_empty() {
            continue;
        }
        if let Some(relative) = legacy_lut_relative_path(&preset.lut_name, legacy_dir, &legacy_luts)
        {
            preset.lut_name = normalize_lut_storage_path(exe_dir, &portable_luts.join(relative));
        } else {
            normalize_preset_lut_name(preset, exe_dir);
        }
    }
}

fn legacy_lut_relative_path(raw: &str, legacy_dir: &Path, legacy_luts: &Path) -> Option<PathBuf> {
    let path = PathBuf::from(raw);
    let candidates = if path.is_absolute() {
        vec![path]
    } else {
        vec![
            legacy_dir.join(&path),
            legacy_luts.join(&path),
            legacy_dir.join("luts").join(&path),
        ]
    };
    candidates.into_iter().find_map(|candidate| {
        relative_path_between(legacy_luts, &candidate).and_then(|relative| {
            if relative
                .components()
                .any(|component| component == Component::ParentDir)
            {
                None
            } else {
                Some(relative)
            }
        })
    })
}

fn normalize_preset_lut_names(presets: &mut [Preset], exe_dir: &Path) -> bool {
    let mut changed = false;
    for preset in presets {
        changed |= normalize_preset_lut_name(preset, exe_dir);
    }
    changed
}

fn normalize_preset_lut_name(preset: &mut Preset, exe_dir: &Path) -> bool {
    if preset.lut_name.trim().is_empty() {
        return false;
    }
    let normalized = normalize_lut_storage_path(exe_dir, Path::new(&preset.lut_name));
    if normalized == preset.lut_name {
        false
    } else {
        preset.lut_name = normalized;
        true
    }
}

fn normalize_lut_storage_path(exe_dir: &Path, path: &Path) -> String {
    if !path.is_absolute() {
        return path.to_string_lossy().replace('\\', "/");
    }
    relative_path_between(exe_dir, path)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

fn resolve_stored_lut_path(exe_dir: &Path, stored: &str) -> PathBuf {
    let path = PathBuf::from(stored);
    if path.is_absolute() {
        path
    } else {
        exe_dir.join(path)
    }
}

fn relative_path_between(base: &Path, target: &Path) -> Option<PathBuf> {
    let base_components: Vec<Component<'_>> = base.components().collect();
    let target_components: Vec<Component<'_>> = target.components().collect();
    if base_components.is_empty() || target_components.is_empty() {
        return None;
    }
    let common = base_components
        .iter()
        .zip(target_components.iter())
        .take_while(|(left, right)| path_components_equal(left, right))
        .count();
    if common == 0 {
        return None;
    }
    let mut relative = PathBuf::new();
    for component in &base_components[common..] {
        if !matches!(
            component,
            Component::CurDir | Component::RootDir | Component::Prefix(_)
        ) {
            relative.push("..");
        }
    }
    for component in &target_components[common..] {
        if !matches!(
            component,
            Component::CurDir | Component::RootDir | Component::Prefix(_)
        ) {
            relative.push(component.as_os_str());
        }
    }
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    Some(relative)
}

fn path_components_equal(left: &Component<'_>, right: &Component<'_>) -> bool {
    #[cfg(windows)]
    {
        left.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn collect_media_files(paths: Vec<String>) -> Vec<PathBuf> {
    let mut files: Vec<_> = collect_files(paths, is_media)
        .into_iter()
        .map(|path| insta360::primary_path(&path))
        .collect();
    files.sort();
    files.dedup();
    files
}

fn collect_files<F>(paths: Vec<String>, accepts: F) -> Vec<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    let mut files = Vec::new();
    for raw in paths {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            for entry in WalkDir::new(path).into_iter().filter_map(Result::ok) {
                let candidate = entry.path();
                if accepts(candidate) && (entry.file_type().is_file() || (entry.path_is_symlink() && candidate.is_file())) {
                    files.push(candidate.to_path_buf());
                }
            }
        } else if path.is_file() && accepts(&path) {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    files
}

fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|extension| VIDEO_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|extension| AUDIO_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_media(path: &Path) -> bool {
    is_video(path) || is_audio(path)
}

fn is_lut(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "cube" | "3dl" | "lut"
            )
        })
        .unwrap_or(false)
}

fn unique_child_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("lut");
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("cube");
    for index in 1..10_000 {
        let candidate = dir.join(format!("{stem}-{index}.{extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.{}", Uuid::new_v4(), extension))
}

fn display_dimensions(video: &Value) -> (u32, u32) {
    let width = video["width"].as_u64().unwrap_or(0) as u32;
    let height = video["height"].as_u64().unwrap_or(0) as u32;
    let rotation = video["side_data_list"].as_array()
        .and_then(|side| side.iter().find_map(|data| data["rotation"].as_f64()))
        .or_else(|| video["tags"]["rotate"].as_str().and_then(|v| v.parse::<f64>().ok()))
        .unwrap_or(0.0);
    if rotation.is_finite() && (rotation.rem_euclid(180.0) - 90.0).abs() < 1.0 {
        (height, width)
    } else {
        (width, height)
    }
}

fn probe_video(path: &Path, preset_id: &str) -> Result<QueueItem, String> {
    let mut item = probe_video_metadata(path, preset_id)?;
    if item.media_kind != "audio" {
        item.thumbnail = generate_thumbnail(path, item.duration);
    }
    Ok(item)
}

fn probe_video_metadata(path: &Path, preset_id: &str) -> Result<QueueItem, String> {
    let output = command_with_hidden_window(resolve_tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-print_format",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    let json: Value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let video = json["streams"]
        .as_array()
        .and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream["codec_type"] == "video")
        })
        .cloned()
        .unwrap_or(Value::Null);
    let audio = json["streams"]
        .as_array()
        .and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream["codec_type"] == "audio")
        })
        .cloned()
        .unwrap_or(Value::Null);
    let has_video = !video.is_null();
    let primary_stream = if has_video { &video } else { &audio };
    let format = &json["format"];
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("video")
        .to_string();
    let bit_rate = primary_stream["bit_rate"]
        .as_str()
        .or_else(|| format["bit_rate"].as_str())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let duration = primary_stream["duration"]
        .as_str()
        .or_else(|| format["duration"].as_str())
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let streams = json["streams"].as_array().cloned().unwrap_or_default();
    let pixel_format = video["pix_fmt"].as_str().unwrap_or("");
    let color_transfer = video["color_transfer"].as_str().unwrap_or("").to_string();
    let hdr_mode = detect_hdr_mode(&video);
    let bit_depth = if has_video {
        detect_bit_depth(&video, pixel_format)
    } else {
        0
    };
    // 母版显示元数据与 MaxCLL 只在 `-show_frames` 的帧 side_data 里出现，
    // `-show_streams` 读不到；只对可能是 HDR 的素材多花一次 ~180 ms 的单帧探测。
    let hdr_meta = if has_video && (bit_depth >= 10 || mentions_bt2020(&video)) {
        probe_hdr_metadata(path)
    } else {
        HdrMetadata::default()
    };
    let hdr_signal = detect_hdr_signal(&video, &hdr_mode, &hdr_meta);
    let (display_width, display_height) = display_dimensions(&video);
    let frame_rate = ["avg_frame_rate", "r_frame_rate"]
        .into_iter()
        .filter_map(|key| video[key].as_str())
        .find(|rate| !rate.is_empty() && *rate != "0/0" && *rate != "0/1")
        .unwrap_or("");

    let mut item = QueueItem {
        segments: Vec::new(),
        id: Uuid::new_v4().to_string(),
        source: path.to_string_lossy().to_string(),
        file_name,
        codec: primary_stream["codec_name"]
            .as_str()
            .unwrap_or("unknown")
            .to_uppercase(),
        width: if has_video {
            display_width
        } else {
            1920
        },
        height: if has_video {
            display_height
        } else {
            1080
        },
        fps: if has_video { fps_label(frame_rate) } else { "30 fps".into() },
        frame_rate: frame_rate.to_owned(),
        bitrate: bit_rate,
        duration,
        size_bytes: path.metadata().map(|meta| meta.len()).unwrap_or(0),
        thumbnail: String::new(),
        has_alpha: has_video && detect_alpha_pixel_format(pixel_format),
        is_panorama: has_video && detect_panorama(&json),
        panorama_tagged: has_video && detect_panorama_tagged(&json),
        bit_depth,
        chroma: if has_video {
            detect_chroma(pixel_format)
        } else {
            "none".into()
        },
        color_space: if has_video {
            valid_color_tag(&video, "color_primaries")
                .or_else(|| valid_color_tag(&video, "color_space"))
                .unwrap_or_else(|| "unknown".to_string())
        } else {
            "n/a".into()
        },
        color_matrix: if has_video {
            valid_color_tag(&video, "color_space").unwrap_or_default()
        } else {
            String::new()
        },
        color_range: if has_video {
            video["color_range"].as_str().unwrap_or("").to_string()
        } else {
            String::new()
        },
        color_transfer: if has_video {
            color_transfer
        } else {
            "n/a".into()
        },
        hdr_mode: if has_video { hdr_mode } else { "sdr".into() },
        hdr_signal: if has_video { hdr_signal } else { "sdr".into() },
        source_color_override: String::new(),
        mastering_display: hdr_meta.mastering_display,
        max_cll: hdr_meta.max_cll,
        max_fall: hdr_meta.max_fall,
        peak_luminance: hdr_meta.peak_luminance,
        coded_peak_ratio: 0.0,
        audio_tracks: streams
            .iter()
            .filter(|stream| stream["codec_type"] == "audio")
            .count() as u32,
        subtitle_tracks: streams
            .iter()
            .filter(|stream| stream["codec_type"] == "subtitle")
            .count() as u32,
        preset_id: preset_id.to_string(),
        selected: true,
        output: String::new(),
        status: "等待中".into(),
        progress: 0,
        media_kind: if has_video {
            default_media_kind()
        } else {
            "audio".into()
        },
        sequence_pattern: String::new(),
        sequence_start_number: 0,
        sequence_frame_count: 0,
        sequence_fps: default_sequence_fps(),
        sequence_pixel_aspect: default_pixel_aspect(),
        sequence_frames: Vec::new(),
        export_alpha_mask: false,
        alpha_output: String::new(),
        external_audio: String::new(),
        audio_edit: None,
        audio_visual: default_audio_visual(),
        edits: None,
    };
    if is_insv(path) {
        insta360::describe_insv(&mut item, &json)?;
    }
    Ok(item)
}

fn has_audio_stream(path: &Path) -> bool {
    let output = command_with_hidden_window(resolve_tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output();
    matches!(output, Ok(output) if output.status.success() && !output.stdout.is_empty())
}

fn generate_thumbnail(path: &Path, duration: f64) -> String {
    let mut command = command_with_hidden_window(resolve_tool("ffmpeg"));
    // A single small JPEG needs little parallelism. Leave cores available
    // for metadata probes and other thumbnails in the same import.
    command.args(["-v", "error", "-threads", "2", "-filter_threads", "1"]);
    if duration >= 1.0 && !is_sequence_frame(path) {
        command.arg("-ss").arg(format!("{:.3}", (duration * 0.1).min(3.0)));
    }
    let output = command
        .arg("-i")
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=280:-2",
            "-f",
            "image2pipe",
            "-c:v",
            "mjpeg",
            "-threads",
            "1",
            "pipe:1",
        ])
        .output();

    match output {
        Ok(output) if output.status.success() && !output.stdout.is_empty() => {
            format!(
                "data:image/jpeg;base64,{}",
                BASE64_STANDARD.encode(output.stdout)
            )
        }
        _ => String::new(),
    }
}

struct TemporaryFileGuard(PathBuf);

impl Drop for TemporaryFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn encode_job(
    app: &dyn ProgressSink,
    mut job: EncodeJob,
    cancel: &Arc<AtomicBool>,
) -> Result<(), (String, String)> {
    let item_id = job.item.id.clone();
    if cancel.load(Ordering::Relaxed) {
        emit_cancelled(app, item_id);
        return Ok(());
    }
    let source = PathBuf::from(&job.item.source);
    let output_guard = ReservedOutput::new(&build_output_path(&job.item, &job.preset));
    let output = output_guard.0.clone();
    let alpha_guard = job.item.export_alpha_mask.then(|| ReservedOutput::new(&alpha_output_base(&output)));
    let temporary_output = temporary_output_path(&output);
    let _temporary_output_guard = TemporaryFileGuard(temporary_output.clone());
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(|error| (item_id.clone(), error.to_string()))?;
    }

    let mut stitched = if is_insv(&source)
        && !matches!(
            output_extension(&job.item, &job.preset).as_str(),
            "m4a" | "wav" | "mp3"
        ) {
        match insta360::prepare_insv(app, &job.item, &job.preset, &output, cancel) {
            Ok(prepared) => Some(prepared),
            Err(error) if error == CANCELLED_ERROR => {
                emit_cancelled(app, item_id);
                return Ok(());
            }
            Err(error) => return Err((item_id, error)),
        }
    } else {
        None
    };
    if let Some(prepared) = stitched.as_mut() {
        prepared.item.edits = job.item.edits.clone();
        let mut sample_job = EncodeJob { item: prepared.item.clone(), preset: job.preset.clone() };
        prepare_source_peak(&mut sample_job, cancel);
        prepared.item.coded_peak_ratio = sample_job.item.coded_peak_ratio;
        job.item.coded_peak_ratio = sample_job.item.coded_peak_ratio;
    } else {
        prepare_source_peak(&mut job, cancel);
    }
    if cancel.load(Ordering::Relaxed) {
        emit_cancelled(app, item_id);
        return Ok(());
    }
    validate_job(&job).map_err(|error| (item_id.clone(), error))?;
    let encoding_item = stitched
        .as_ref()
        .map(|prepared| &prepared.item)
        .unwrap_or(&job.item);
    let mut encoding_preset = media_edit::effective_preset(&job.item, &job.preset);
    encoding_preset.output_container = output_extension(&job.item, &job.preset);

    let copying_overlap = encoding_preset.codec == "copy" && timeline::has_overlap(&job.item);
    let sequence_list = if !job.item.segments.is_empty() {
        Some(timeline::write_concat(&job.item, &temporary_output, copying_overlap)
            .map_err(|error| (item_id.clone(), error))?)
    } else if job.item.media_kind == "sequence" {
        Some(
            write_sequence_concat_file(&job.item, &temporary_output)
                .map_err(|error| (item_id.clone(), error))?,
        )
    } else {
        None
    };
    let _sequence_list_guard = sequence_list.clone().map(TemporaryFileGuard);
    // Reordered video packets may need an earlier DTS cutoff. Audio and
    // subtitles still end at the presentation time of the join.
    let other_tracks = if copying_overlap && (job.item.audio_tracks > 0 || job.item.subtitle_tracks > 0) {
        Some(TemporaryFileGuard(timeline::write_concat(&job.item, &temporary_output, false)
            .map_err(|error| (item_id.clone(), error))?))
    } else {
        None
    };
    if uses_target_size(&encoding_preset) {
        encoding_preset.target_size_plan = Some(
            target_size_plan(encoding_item, &encoding_preset)
                .map_err(|error| (item_id.clone(), error))?
        );
    }
    let attempts = if encoding_preset.target_size_plan.is_some() {
        compression::MAX_TARGET_ATTEMPTS
    } else {
        1
    };
    for attempt in 0..attempts {
        if cancel.load(Ordering::Relaxed) {
            emit_cancelled(app, item_id);
            return Ok(());
        }
        let main_phase = if encoding_preset.codec == "copy" {
            EncodePhase::Copy
        } else if encoding_preset.target_size_plan.is_some() {
            EncodePhase::TargetSize {
                attempt,
                reserve_alpha: job.item.export_alpha_mask,
                stitched: stitched.is_some(),
            }
        } else if stitched.is_some() {
            EncodePhase::InsvEncode
        } else {
            EncodePhase::Main { reserve_alpha: job.item.export_alpha_mask }
        };
        if let Err(error) = run_main_encode_attempt(
            app, &item_id, encoding_item, &mut encoding_preset, &temporary_output,
            &output, sequence_list.as_deref(), other_tracks.as_ref().map(|g| g.0.as_path()), cancel, &main_phase,
        ) {
            if error == CANCELLED_ERROR {
                emit_cancelled(app, item_id);
                return Ok(());
            }
            return Err((item_id, error));
        }
        if cancel.load(Ordering::Relaxed) {
            emit_cancelled(app, item_id);
            return Ok(());
        }
        if media_edit::preserve_panorama(encoding_item, &job.preset) && is_isobmff_path(&temporary_output) {
            inject_spherical_metadata(&temporary_output)
                .map_err(|error| (item_id.clone(), format!("无法写入标准全景元数据: {error}")))?;
            verify_spherical_metadata(&temporary_output)
                .map_err(|error| (item_id.clone(), error))?;
        }
        if let Some(plan) = encoding_preset.target_size_plan {
            // Verify the final muxed file, including injected panorama metadata,
            // before publishing it. Never truncate video with FFmpeg's -fs.
            let actual_bytes = fs::metadata(&temporary_output)
                .map_err(|error| (item_id.clone(), format!("无法检查输出体积：{error}")))?.len();
            if actual_bytes > plan.target_bytes {
                if attempt + 1 == attempts {
                    return Err((item_id, format!(
                        "经过 {} 次编码仍超过目标体积（实际 {:.2} MB / 目标 {:.2} MB），请增大目标体积、降低分辨率或缩短片段",
                        attempts, actual_bytes as f64 / 1_000_000.0,
                        plan.target_bytes as f64 / 1_000_000.0,
                    )));
                }
                encoding_preset.target_size_plan = Some(plan.corrected(actual_bytes)
                    .map_err(|error| (item_id.clone(), error))?);
                continue;
            }
        }
        break;
    }
    if cancel.load(Ordering::Relaxed) {
        emit_cancelled(app, item_id);
        return Ok(());
    }

    let mut timestamp_error = if job.preset.keep_times {
        preserve_times(&source, &temporary_output).err()
    } else {
        None
    };

    if let Err(error) = fs::rename(&temporary_output, &output) {
        let _ = fs::remove_file(&temporary_output);
        return Err((item_id, format!("无法完成输出文件：{error}")));
    }

    let alpha_output = if job.item.export_alpha_mask {
        let alpha_output = alpha_guard.as_ref().expect("alpha path reserved").0.clone();
        let alpha_temporary = temporary_output_path(&alpha_output);
        let alpha_args = build_alpha_ffmpeg_args_with_sequence(
            encoding_item,
            &encoding_preset,
            &alpha_temporary,
            sequence_list.as_deref(),
        );
        let alpha_phase = EncodePhase::Alpha {
            main_output: output.to_string_lossy().to_string(),
            alpha_output: alpha_output.to_string_lossy().to_string(),
        };
        app.report(
            EncodeProgress {
                item_id: item_id.clone(),
                progress: phase_progress(0, &alpha_phase),
                status: phase_status(0, &alpha_phase),
                output: Some(output.to_string_lossy().to_string()),
                ok: None,
                message: Some(format!("alpha ffmpeg {}", shell_join(&alpha_args))),
                alpha_output: Some(alpha_output.to_string_lossy().to_string()),
            },
        );
        let alpha_result = run_ffmpeg(
            app,
            &item_id,
            encoding_item,
            &alpha_args,
            &alpha_temporary,
            cancel,
            &alpha_phase,
        );
        if let Err(error) = alpha_result {
            let _ = fs::remove_file(&alpha_temporary);
            let _ = fs::remove_file(&output);
            if error == CANCELLED_ERROR {
                emit_cancelled(app, item_id);
                return Ok(());
            }
            return Err((item_id, format!("Alpha 遮罩生成失败：{error}")));
        }
        if let Err(error) = fs::rename(&alpha_temporary, &alpha_output) {
            let _ = fs::remove_file(&alpha_temporary);
            let _ = fs::remove_file(&output);
            return Err((item_id, format!("无法完成 Alpha 输出文件：{error}")));
        }
        Some(alpha_output)
    } else {
        None
    };

    if job.preset.keep_times && timestamp_error.is_none() {
        timestamp_error = verify_preserved_times(&source, &output).err();
    }

    if let Some(error) = timestamp_error {
        app.report(
            EncodeProgress {
                item_id: job.item.id,
                progress: 100,
                status: "时间恢复失败".into(),
                output: Some(output.to_string_lossy().to_string()),
                ok: Some(false),
                message: Some(format!(
                    "视频已编码，但无法同时恢复源文件的创建日期和修改时间：{error}"
                )),
                alpha_output: None,
            },
        );
        return Ok(());
    }
    app.report(
        EncodeProgress {
            item_id: job.item.id,
            progress: 100,
            status: if job.preset.keep_times {
                "完成 · 已保留原始时间".into()
            } else {
                "完成".into()
            },
            output: Some(output.to_string_lossy().to_string()),
            ok: Some(true),
            message: if let Some(plan) = encoding_preset.target_size_plan {
                let actual = fs::metadata(&output).map(|metadata| metadata.len()).unwrap_or(0);
                Some(format!(
                    "目标 {:.2} MB，实际 {:.2} MB；自动画质 {}，视频码率上限 {:.3} Mbps{}",
                    plan.target_bytes as f64 / 1_000_000.0, actual as f64 / 1_000_000.0,
                    plan.crf, plan.video_bitrate as f64 / 1_000_000.0,
                    if job.preset.keep_times { "；已保留原始时间" } else { "" },
                ))
            } else {
                job.preset.keep_times.then(|| "输出完成；创建日期和修改时间已恢复为源视频时间".into())
            },
            alpha_output: alpha_output.map(|path| path.to_string_lossy().to_string()),
        },
    );
    Ok(())
}

fn run_main_encode_attempt(
    app: &dyn ProgressSink,
    item_id: &str,
    item: &QueueItem,
    preset: &mut Preset,
    temporary_output: &Path,
    output: &Path,
    sequence_list: Option<&Path>,
    other_tracks: Option<&Path>,
    cancel: &Arc<AtomicBool>,
    phase: &EncodePhase,
) -> Result<(), String> {
    let mut first_error: Option<String> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_ERROR.into());
        }
        let args = if other_tracks.is_some() {
            build_copy_args(item, temporary_output, sequence_list, other_tracks)
        } else {
            build_ffmpeg_args_with_sequence(item, preset, temporary_output, sequence_list)
        };
        let encoder = video_encoder(item, preset);
        let quality_label = if encoder.ends_with("_nvenc") { "CQ" } else { "CRF" };
        let plan_message = preset.target_size_plan.map(|plan| format!(
            "目标 {:.2} MB；自动 {} {}；视频上限 {:.3} Mbps；每条音轨 {} kbps\n",
            plan.target_bytes as f64 / 1_000_000.0, quality_label, plan.crf,
            plan.video_bitrate as f64 / 1_000_000.0, plan.audio_bitrate / 1_000,
        )).unwrap_or_default();
        app.report(EncodeProgress {
            item_id: item_id.into(),
            progress: phase_progress(0, phase),
            status: if first_error.is_some() { "正在切换 CPU 编码".into() } else { phase_status(0, phase) },
            output: Some(output.to_string_lossy().to_string()),
            ok: None,
            message: Some(format!("{}{}ffmpeg {}",
                first_error.as_ref().map(|error| format!("{error}\n")).unwrap_or_default(),
                plan_message, shell_join(&args))),
            alpha_output: None,
        });
        match run_ffmpeg(app, item_id, item, &args, output, cancel, phase) {
            Ok(()) => return Ok(()),
            Err(error) if error == CANCELLED_ERROR => return Err(error),
            Err(error) if first_error.is_none() && preset.cpu_fallback
                && preset.hdr_mode != "dolby_vision"
                && (encoder.ends_with("_nvenc") || encoder.ends_with("_videotoolbox")) => {
                first_error = Some(error);
                // Subsequent size-correction passes stay on the working CPU
                // encoder and rebuild quality flags for that encoder.
                preset.hardware = "cpu".into();
            }
            Err(error) => return Err(first_error
                .map(|first| format!("{first}\nCPU 回退失败: {error}"))
                .unwrap_or(error)),
        }
    }
}

fn run_ffmpeg(
    app: &dyn ProgressSink,
    item_id: &str,
    item: &QueueItem,
    args: &[String],
    output: &Path,
    cancel: &Arc<AtomicBool>,
    phase: &EncodePhase,
) -> Result<(), String> {
    let child = Arc::new(Mutex::new(
        command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(args)
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|error| format!("无法启动 FFmpeg: {error}"))?,
    ));

    // 独立线程监听取消标志：即使 FFmpeg 不再向 stderr 输出进度（例如进入收尾阶段），
    // 也能立即终止进程，保证任务可靠进入“已取消”终态。进程正常结束后线程自行退出。
    let cancel_watch = cancel.clone();
    let watcher_child = child.clone();
    thread::spawn(move || loop {
        if cancel_watch.load(Ordering::Relaxed) {
            if let Ok(mut guard) = watcher_child.lock() {
                let _ = guard.kill();
            }
            return;
        }
        let exited = match watcher_child.lock() {
            Ok(mut guard) => guard.try_wait().ok().flatten().is_some(),
            Err(_) => true,
        };
        if exited {
            return;
        }
        thread::sleep(Duration::from_millis(60));
    });

    let mut tail = Vec::new();
    if let Some(stderr) = child.lock().ok().and_then(|mut guard| guard.stderr.take()) {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.lock().map(|mut guard| guard.kill());
                let _ = child.lock().map(|mut guard| guard.wait());
                return Err(CANCELLED_ERROR.into());
            }
            if !line.trim().is_empty() {
                tail.push(line.clone());
                if tail.len() > 14 {
                    tail.remove(0);
                }
            }
            if let Some(progress) = parse_progress(&line, media_edit::duration(item)) {
                let (reported_output, alpha_output) = phase_output_paths(output, phase);
                app.report(
                    EncodeProgress {
                        item_id: item_id.to_string(),
                        progress: phase_progress(progress, phase),
                        status: phase_status(progress, phase),
                        output: Some(reported_output),
                        ok: None,
                        message: None,
                        alpha_output,
                    },
                );
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        let _ = child.lock().map(|mut guard| guard.kill());
        let _ = child.lock().map(|mut guard| guard.wait());
        return Err(CANCELLED_ERROR.into());
    }

    let status = child
        .lock()
        .ok()
        .and_then(|mut guard| guard.wait().ok())
        .ok_or_else(|| "无法等待 FFmpeg 结束".to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("FFmpeg 失败: {status}\n{}", tail.join("\n")))
    }
}

fn build_output_path(item: &QueueItem, preset: &Preset) -> PathBuf {
    let source = PathBuf::from(&item.source);
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    let output_dir = match preset.output_mode.as_str() {
        "single_folder" if !preset.output_dir.trim().is_empty() => {
            PathBuf::from(&preset.output_dir)
        }
        "in_place" => parent.to_path_buf(),
        _ => parent.join("VideoSizeComposer"),
    };
    let source_stem = source
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("output");
    let sequence_stem;
    let stem = if item.media_kind == "sequence" {
        sequence_stem = sequence_base_name(source_stem);
        if sequence_stem.is_empty() {
            "sequence"
        } else {
            &sequence_stem
        }
    } else {
        source_stem
    };
    let name = if preset.naming_mode == "suffix_prefix" {
        format!("{}{}{}", preset.prefix, stem, preset.suffix)
    } else {
        stem.to_string()
    };
    let extension = output_extension(item, preset);
    output_dir.join(format!("{name}.{extension}"))
}

fn output_extension(item: &QueueItem, preset: &Preset) -> String {
    if preset.codec != "copy" {
        match preset.output_container.as_str() {
            "recommended" if matches!(preset.codec.as_str(), "h264" | "h265" | "av1") => return "mp4".into(),
            "recommended" | "source" => {}
            explicit => return explicit.to_owned(),
        }
        if is_insv(Path::new(&item.source)) || matches!(item.media_kind.as_str(), "sequence" | "audio") {
            return if preset.codec == "prores" { "mov" } else { "mp4" }.into();
        }
    }
    Path::new(&item.source)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(if preset.codec == "prores" {
            "mov"
        } else {
            "mp4"
        })
        .to_ascii_lowercase()
}

/// Stream copying cannot re-time frames, so it always stays on the source rate.
fn output_fps(preset: &Preset) -> Option<f64> {
    match preset.fps_mode.as_str() {
        "preset" | "custom"
            if preset.fps_value.is_finite()
                && preset.fps_value > 0.0
                && preset.codec != "copy" && preset.hdr_mode != "dolby_vision" =>
        {
            Some(preset.fps_value)
        }
        _ => None,
    }
}

fn fps_value_string(value: f64) -> String {
    let value = value.max(0.001);
    if (value.fract()).abs() < 0.001 {
        format!("{value:.0}")
    } else {
        format!("{value:.3}")
    }
}

/// Append an output `-r` (target frame rate) flag before the output path.
fn append_output_fps(args: &mut Vec<String>, preset: &Preset) {
    if let Some(fps) = output_fps(preset) {
        args.extend(["-r".into(), fps_value_string(fps)]);
    }
}

fn alpha_output_base(main_output: &Path) -> PathBuf {
    let parent = main_output.parent().unwrap_or_else(|| Path::new("."));
    let stem = main_output
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("output");
    let extension = main_output
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("mp4");
    parent.join(format!("{stem}_alpha.{extension}"))
}

fn build_alpha_output_path(main_output: &Path) -> PathBuf {
    unique_output_path(&alpha_output_base(main_output))
}

fn is_isobmff_path(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp4" | "mov" | "m4v"
            )
        })
        .unwrap_or(false)
}

fn movflags_for_output(codec: &str, extension: &str, panorama: bool) -> Option<&'static str> {
    if !matches!(
        extension.to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "m4v"
    ) {
        return None;
    }
    // Panorama injection requires moov after mdat. ProRes MOV is also kept
    // in that layout so FFmpeg does not perform a second full-file faststart
    // pass over very large mezzanine files.
    if panorama || (codec.eq_ignore_ascii_case("prores") && extension.eq_ignore_ascii_case("mov")) {
        Some("+use_metadata_tags")
    } else {
        Some("+faststart+use_metadata_tags")
    }
}

const LARGE_FRAME_PIXEL_THRESHOLD: u64 = 16_000_000;

fn should_limit_frame_threads(item: &QueueItem, preset: &Preset) -> bool {
    let (target_width, target_height) = estimated_output_dimensions(item, preset);
    let source_pixels = u64::from(item.width.max(2)).saturating_mul(u64::from(item.height.max(2)));
    let target_pixels = target_width.saturating_mul(target_height);
    let large_frame = source_pixels.max(target_pixels) >= LARGE_FRAME_PIXEL_THRESHOLD;
    let has_alpha_path = item.has_alpha;
    let has_hdr_filter = color_conversion_filter(item, preset).is_some();
    large_frame && (has_alpha_path || has_hdr_filter || preset.codec == "prores")
}

fn append_frame_memory_safety_args(args: &mut Vec<String>, item: &QueueItem, preset: &Preset) {
    if should_limit_frame_threads(item, preset) {
        // A single decoded 8K RGBA/HDR frame is already hundreds of MiB.
        // Keep FFmpeg from retaining several such frames in parallel while
        // preserving the unavoidable working set for the current frame.
        args.extend([
            "-filter_threads".into(),
            "1".into(),
            "-filter_complex_threads".into(),
            "1".into(),
            "-threads".into(),
            "2".into(),
        ]);
    }
}

fn reservation_key(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let full = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf())
        .join(path.file_name().unwrap_or_default());
    if cfg!(windows) { PathBuf::from(full.to_string_lossy().to_lowercase()) } else { full }
}

fn reserved_outputs() -> &'static Mutex<HashSet<PathBuf>> {
    static RESERVED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    RESERVED.get_or_init(|| Mutex::new(HashSet::new()))
}

struct ReservedOutput(PathBuf);
impl ReservedOutput {
    fn new(base: &Path) -> Self {
        let mut reserved = reserved_outputs().lock().unwrap_or_else(|e| e.into_inner());
        let parent = base.parent().unwrap_or_else(|| Path::new("."));
        let stem = base.file_stem().and_then(|v| v.to_str()).unwrap_or("output");
        let ext = base.extension().and_then(|v| v.to_str()).unwrap_or("mp4");
        let mut candidate = base.to_path_buf();
        let mut index = 1usize;
        while candidate.exists() || reserved.contains(&reservation_key(&candidate)) {
            candidate = parent.join(format!("{stem}-{index}.{ext}"));
            index += 1;
        }
        reserved.insert(reservation_key(&candidate));
        Self(candidate)
    }
}
impl Drop for ReservedOutput {
    fn drop(&mut self) {
        reserved_outputs().lock().unwrap_or_else(|e| e.into_inner()).remove(&reservation_key(&self.0));
    }
}

fn unique_output_path(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let stem = base
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("output");
    let extension = base
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("mp4");
    for index in 1..10_000 {
        let candidate = parent.join(format!("{stem}-{index}.{extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}-{}.{}", Uuid::new_v4(), extension))
}

fn temporary_output_path(final_output: &Path) -> PathBuf {
    let parent = final_output.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_output
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("output");
    let extension = final_output
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("mp4");
    parent.join(format!(".{stem}.vsc-part-{}.{}", Uuid::new_v4(), extension))
}

fn write_sequence_concat_file(item: &QueueItem, output: &Path) -> Result<PathBuf, String> {
    if item.sequence_frames.is_empty() {
        return Err(format!("序列“{}”没有可用帧", item.file_name));
    }
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    let path = parent.join(format!(".vsc-sequence-{}.txt", Uuid::new_v4()));
    let mut text = String::from("ffconcat version 1.0\n");
    for frame in &item.sequence_frames {
        let escaped = frame.replace('\\', "/").replace('\'', "'\\''");
        text.push_str(&format!("file '{escaped}'\nduration {:.9}\n", 1.0 / item.sequence_fps.max(0.001)));
    }
    fs::write(&path, text).map_err(|error| format!("无法创建序列帧清单：{error}"))?;
    Ok(path)
}

#[cfg(test)]
fn build_ffmpeg_args(item: &QueueItem, preset: &Preset, output: &Path) -> Vec<String> {
    build_ffmpeg_args_with_sequence(item, preset, output, None)
}

fn append_media_input(args: &mut Vec<String>, item: &QueueItem, list: Option<&Path>, decoding: bool) {
    if let Some(list) = list {
        if decoding && timeline::has_overlap(item) {
            args.extend(["-segment_time_metadata".into(), "1".into()]);
        }
        args.extend([
            "-f".into(), "concat".into(), "-safe".into(), "0".into(),
            "-i".into(), list.to_string_lossy().to_string(),
        ]);
        // Video chapters already carry timestamps. Only still sequences need -r.
        if item.media_kind == "sequence" {
            args.extend(["-r".into(), format!("{:.6}", item.sequence_fps.max(0.001))]);
        }
    } else {
        args.extend(["-i".into(), item.source.clone()]);
    }
}

fn build_copy_args(item: &QueueItem, output: &Path, concat: Option<&Path>, other_tracks: Option<&Path>) -> Vec<String> {
    let mut args = vec![
        "-y".into(), "-hide_banner".into(), "-progress".into(), "pipe:2".into(), "-nostats".into(),
    ];
    // Input seeking retains keyframe preroll. An output-side -ss could skip
    // the first GOP and leave audio playing over black video.
    let trim = item.edits.as_ref();
    for list in std::iter::once(concat).chain(other_tracks.map(Some)) {
        if let Some(edit) = trim.filter(|edit| edit.trim_start > 0.0) {
            args.extend(["-ss".into(), format!("{:.6}", edit.trim_start)]);
        }
        append_media_input(&mut args, item, list, false);
    }
    audio_edit::add_input(&mut args, item);
    if trim.is_some_and(|edit| edit.trim_end > 0.0) {
        args.extend(["-t".into(), format!("{:.6}", media_edit::duration(item))]);
    }
    // Do not map opaque camera data tracks which many muxers cannot rewrite.
    let aux = usize::from(other_tracks.is_some());
    // The concat demuxer has no container-level creation_time of its own.
    if let Some(time) = item.segments.first().and_then(|s| s.recorded_at)
        .and_then(chrono::DateTime::from_timestamp_millis)
    {
        args.extend(["-metadata".into(), format!("creation_time={}", time.to_rfc3339())]);
    }
    args.extend(["-map".into(), "0:v?".into()]);
    audio_edit::map_audio(&mut args, item, aux, true, false);
    args.extend([
        "-map".into(), format!("{aux}:s?"), "-map".into(), "0:t?".into(),
        "-map_metadata".into(), "0".into(),
    ]);
    if matches!(audio_edit::mode(item), AudioMode::Mix | AudioMode::Replace) {
        let container = item.source.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        args.extend([
            "-c:v".into(), "copy".into(), "-c:s".into(), "copy".into(), "-c:t".into(), "copy".into(),
            "-c:a".into(), audio_edit::encoder(&container).into(), "-b:a".into(), "320k".into(),
        ]);
    } else {
        args.extend(["-c".into(), "copy".into()]);
    }
    args.push(output.to_string_lossy().into_owned());
    args
}

fn build_ffmpeg_args_with_sequence(
    item: &QueueItem,
    preset: &Preset,
    output: &Path,
    sequence_list: Option<&Path>,
) -> Vec<String> {
    if preset.codec == "copy" {
        return build_copy_args(item, output, sequence_list, None);
    }
    let effective = media_edit::effective_preset(item, preset);
    let preset = &effective;
    if item.media_kind == "audio" {
        return build_ffmpeg_args_with_audio(item, preset, output, sequence_list);
    }
    let encoder = video_encoder(item, preset);
    let dolby_vision_copy = preset.hdr_mode == "dolby_vision" && !item.has_alpha;
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-progress".into(),
        "pipe:2".into(),
        "-nostats".into(),
    ];
    append_media_input(&mut args, item, sequence_list, true);
    audio_edit::add_input(&mut args, item);
    media_edit::append_trim(&mut args, item);
    let container = output_extension(item, preset);
    if matches!(container.as_str(), "m4a" | "wav" | "mp3") {
        audio_edit::map_audio(&mut args, item, 0, false, true);
        args.extend(["-vn".into(), "-c:a".into()]);
        args.push(match container.as_str() {
            "wav" => wav_audio_codec(preset),
            "mp3" => "libmp3lame",
            _ => "aac",
        }.into());
        if container != "wav" { args.extend(["-b:a".into(), "320k".into()]); }
        if container == "mp3" { args.extend(["-ar".into(), "48000".into()]); }
        args.push(output.to_string_lossy().into_owned());
        return args;
    }
    args.extend(["-map".into(), "0:v:0".into()]);
    audio_edit::map_audio(&mut args, item, 0, false, false);
    args.extend(["-map_metadata".into(), "0".into()]);

    if dolby_vision_copy {
        args.extend(["-c:v".into(), "copy".into(), "-tag:v".into(), "hvc1".into()]);
    } else {
        args.extend(["-c:v".into(), encoder.clone()]);
        if let Some(filter) = encoding_filter(item, preset) {
            args.extend(["-vf".into(), filter]);
        }

        if preset.codec == "prores" {
            args.extend([
                "-profile:v".into(),
                "1".into(),
                "-pix_fmt".into(),
                "yuv422p10le".into(),
            ]);
        } else {
            append_video_rate_control(&mut args, item, preset, &encoder, false);
            args.extend(["-pix_fmt".into(), pixel_format(item, preset)]);
        }

        match encoder.as_str() {
            "libx265" | "libx264" => args.extend(["-preset".into(), "medium".into()]),
            "libaom-av1" => {
                args.extend(["-cpu-used".into(), "6".into(), "-row-mt".into(), "1".into()])
            }
            _ => {}
        }
        add_color_output_args(&mut args, item, preset, &encoder);
        if preset.codec == "h265"
            && matches!(
                output_extension(item, preset).as_str(),
                "mp4" | "mov" | "m4v"
            )
        {
            args.extend(["-tag:v".into(), "hvc1".into()]);
        }
    }
    append_frame_memory_safety_args(&mut args, item, preset);

    if media_edit::has_geometry(item) && item.is_panorama {
        args.extend(["-map_metadata:s:v:0".into(), "-1".into(), "-metadata:s:v:0".into(), "projection=".into(), "-metadata:s:v:0".into(), "stereo_mode=".into()]);
    }
    if audio_edit::mode(item) != AudioMode::Mute {
        args.extend([
            "-c:a".into(), audio_edit::encoder(&container).into(),
            "-b:a".into(), output_audio_bitrate(item, preset).to_string(),
        ]);
    }
    if media_edit::preserve_panorama(item, preset) {
        args.extend([
            "-metadata:s:v:0".into(),
            "projection=equirectangular".into(),
            "-metadata:s:v:0".into(),
            "stereo_mode=mono".into(),
        ]);
    }
    if let Some(movflags) = movflags_for_output(
        &preset.codec,
        &output_extension(item, preset),
        media_edit::preserve_panorama(item, preset),
    ) {
        args.extend(["-movflags".into(), movflags.into()]);
    }
    append_output_fps(&mut args, preset);
    args.push(output.to_string_lossy().to_string());
    args
}

fn build_ffmpeg_args_with_audio(
    item: &QueueItem,
    preset: &Preset,
    output: &Path,
    sequence_list: Option<&Path>,
) -> Vec<String> {
    let extension = output_extension(item, preset);
    let encoder = video_encoder(item, preset);
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-progress".into(),
        "pipe:2".into(),
        "-nostats".into(),
    ];

    if matches!(extension.as_str(), "m4a" | "wav" | "mp3") {
        if let Some(list) = sequence_list {
            args.extend([
                "-f".into(),
                "concat".into(),
                "-safe".into(),
                "0".into(),
                "-i".into(),
                list.to_string_lossy().to_string(),
            ]);
        } else {
            args.extend(["-i".into(), item.source.clone()]);
        }
        let audio_index = if item.external_audio.trim().is_empty() {
            0
        } else {
            args.extend(["-i".into(), item.external_audio.clone()]);
            1
        };
        media_edit::append_trim(&mut args, item);
        args.extend([
            "-map".into(),
            format!("{audio_index}:a:0?"),
            "-vn".into(),
            "-c:a".into(),
            if extension == "wav" {
                wav_audio_codec(preset).into()
            } else if extension == "mp3" {
                "libmp3lame".into()
            } else {
                "aac".into()
            },
        ]);
        if matches!(extension.as_str(), "m4a" | "mp3") {
            args.extend(["-b:a".into(), "320k".into()]);
        }
        if extension == "mp3" {
            args.extend(["-ar".into(), "48000".into()]);
        }
        if audio_index == 1 {
            args.extend(["-af".into(), "apad".into(), "-t".into(), format!("{:.6}", media_edit::duration(item).max(0.001))]);
        }
        args.push(output.to_string_lossy().to_string());
        return args;
    }

    let color = match item.audio_visual.as_str() {
        "white" => "white",
        _ => "black",
    };
    if item.media_kind == "audio" {
        args.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            format!("color=c={color}:s=1920x1080:r=30"),
            "-i".into(),
            if item.external_audio.trim().is_empty() {
                item.source.clone()
            } else {
                item.external_audio.clone()
            },
        ]);
    } else {
        append_media_input(&mut args, item, sequence_list, true);
        args.extend(["-i".into(), item.external_audio.clone()]);
    }

    media_edit::append_trim(&mut args, item);
    args.extend([
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "1:a:0?".into(),
        "-map_metadata".into(),
        if item.media_kind == "audio" {
            "-1".into()
        } else {
            "0".into()
        },
        "-c:v".into(),
        encoder.clone(),
    ]);
    if item.media_kind == "audio" {
        if item.audio_visual == "timecode" {
            args.extend([
                "-vf".into(),
                "drawtext=text='%{pts\\:hms}':fontcolor=white:fontsize=48:x=(w-text_w)/2:y=(h-text_h)/2".into(),
            ]);
        }
    } else if let Some(filter) = encoding_filter(item, preset) {
        args.extend(["-vf".into(), filter]);
    }
    if preset.codec == "prores" {
        args.extend([
            "-profile:v".into(),
            "1".into(),
            "-pix_fmt".into(),
            "yuv422p10le".into(),
        ]);
    } else {
        append_video_rate_control(&mut args, item, preset, &encoder, false);
        args.extend([
            "-pix_fmt".into(),
            if item.media_kind == "audio" {
                "yuv420p".into()
            } else {
                pixel_format(item, preset)
            },
        ]);
    }
    match encoder.as_str() {
        "libx265" | "libx264" => args.extend(["-preset".into(), "medium".into()]),
        "libaom-av1" => args.extend(["-cpu-used".into(), "6".into(), "-row-mt".into(), "1".into()]),
        _ => {}
    }
    if item.media_kind != "audio" {
        add_color_output_args(&mut args, item, preset, &encoder);
    }
    append_frame_memory_safety_args(&mut args, item, preset);
    let audio_codec = if extension == "webm" {
        "libopus"
    } else {
        "aac"
    };
    args.extend([
        "-c:a".into(),
        audio_codec.into(),
        "-b:a".into(),
        output_audio_bitrate(item, preset).to_string(),
        "-af".into(),
        "apad".into(),
        "-t".into(),
        format!("{:.6}", media_edit::duration(item).max(0.001)),
    ]);
    let panorama = media_edit::preserve_panorama(item, preset);
    if media_edit::has_geometry(item) && item.is_panorama {
        args.extend(["-map_metadata:s:v:0".into(), "-1".into(), "-metadata:s:v:0".into(), "projection=".into(), "-metadata:s:v:0".into(), "stereo_mode=".into()]);
    }
    if panorama {
        args.extend([
            "-metadata:s:v:0".into(),
            "projection=equirectangular".into(),
            "-metadata:s:v:0".into(),
            "stereo_mode=mono".into(),
        ]);
    }
    if let Some(movflags) = movflags_for_output(&preset.codec, &extension, panorama) {
        args.extend(["-movflags".into(), movflags.into()]);
    }
    append_output_fps(&mut args, preset);
    args.push(output.to_string_lossy().to_string());
    args
}

fn build_alpha_ffmpeg_args_with_sequence(
    item: &QueueItem,
    preset: &Preset,
    output: &Path,
    sequence_list: Option<&Path>,
) -> Vec<String> {
    let encoder = video_encoder(item, preset);
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-progress".into(),
        "pipe:2".into(),
        "-nostats".into(),
    ];
    append_media_input(&mut args, item, sequence_list, true);
    media_edit::append_trim(&mut args, item);
    let mut filters = vec!["format=rgba".into(), "alphaextract".into()];
    if timeline::has_overlap(item) {
        filters.insert(0, "select=concatdec_select".into());
    }
    if item.media_kind == "sequence" {
        filters.push(format!("setpts=N/({:.6}*TB)", item.sequence_fps.max(0.001)));
        filters.push(format!("scale={}:{},setsar={:.6}", item.width.max(2), item.height.max(2), item.sequence_pixel_aspect.max(0.001)));
    }
    media_edit::append_geometry(&mut filters, item);
    match preset.resolution_mode.as_str() {
        "short_edge" => {
            let edge = preset.short_edge.max(120);
            filters.push(format!(
                "scale=if(gte(iw\\,ih)\\,-2\\,{edge}):if(gte(iw\\,ih)\\,{edge}\\,-2)"
            ));
        }
        "scale_percent" => {
            let ratio = (preset.scale_percent.clamp(10, 90) as f64) / 100.0;
            filters.push(format!("scale=trunc(iw*{ratio}/2)*2:trunc(ih*{ratio}/2)*2"));
        }
        "custom" => {
            let width = preset.custom_width.max(2) / 2 * 2;
            let height = preset.custom_height.max(2) / 2 * 2;
            filters.push(format!(
                "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
            ));
        }
        _ => {}
    }
    filters.push("format=gray,format=yuv420p".into());
    args.extend([
        "-map".into(),
        "0:v:0".into(),
        "-map_metadata".into(),
        "-1".into(),
        "-an".into(),
        "-vf".into(),
        filters.join(","),
        "-c:v".into(),
        encoder.clone(),
    ]);
    if preset.codec == "prores" {
        args.extend([
            "-profile:v".into(),
            "1".into(),
            "-pix_fmt".into(),
            "yuv422p10le".into(),
        ]);
    } else {
        append_video_rate_control(&mut args, item, preset, &encoder, true);
        args.extend(["-pix_fmt".into(), "yuv420p".into()]);
    }
    match encoder.as_str() {
        "libx265" | "libx264" => args.extend(["-preset".into(), "medium".into()]),
        "libaom-av1" => args.extend(["-cpu-used".into(), "6".into(), "-row-mt".into(), "1".into()]),
        _ => {}
    }
    append_frame_memory_safety_args(&mut args, item, preset);
    let extension = output
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if let Some(movflags) = movflags_for_output(&preset.codec, extension, false) {
        args.extend(["-movflags".into(), movflags.into()]);
    }
    append_output_fps(&mut args, preset);
    args.push(output.to_string_lossy().to_string());
    args
}

// Outpoints are packet-based, so a decoder may still display a reordered
// frame from the overlap. Only concat exports have segment time metadata.
fn encoding_filter(item: &QueueItem, preset: &Preset) -> Option<String> {
    let filter = video_filter(item, preset);
    if timeline::has_overlap(item) {
        let select = "select=concatdec_select";
        Some(filter.map_or_else(|| select.to_string(), |rest| format!("{select},{rest}")))
    } else {
        filter
    }
}

fn video_filter(item: &QueueItem, preset: &Preset) -> Option<String> {
    let exe_dir = executable_dir_path().unwrap_or_else(|_| PathBuf::from("."));
    video_filter_with_exe_dir(item, preset, &exe_dir)
}

fn video_filter_with_exe_dir(item: &QueueItem, preset: &Preset, exe_dir: &Path) -> Option<String> {
    if preset.codec == "copy" {
        return None;
    }
    let effective = media_edit::effective_preset(item, preset);
    let preset = &effective;
    let mut filters = Vec::new();
    if matches!(item.source_color_override.as_str(), "sdr" | "hlg" | "hdr10") {
        let color = source_color(item);
        filters.push(format!(
            "setparams=range={}:color_primaries={}:color_trc={}:colorspace={}",
            color.range, color.primaries, color.transfer, color.matrix
        ));
    }
    if item.media_kind == "sequence" {
        filters.push(format!("setpts=N/({:.6}*TB)", item.sequence_fps.max(0.001)));
        filters.push(format!(
            "scale={}:{},setsar={:.6}",
            item.width.max(2),
            item.height.max(2),
            item.sequence_pixel_aspect.max(0.001)
        ));
    }
    media_edit::append_geometry(&mut filters, item);
    match preset.resolution_mode.as_str() {
        "short_edge" => {
            let edge = preset.short_edge.max(120);
            filters.push(format!(
                "scale=if(gte(iw\\,ih)\\,-2\\,{edge}):if(gte(iw\\,ih)\\,{edge}\\,-2)"
            ));
        }
        "scale_percent" => {
            let ratio = (preset.scale_percent.clamp(10, 90) as f64) / 100.0;
            filters.push(format!("scale=trunc(iw*{ratio}/2)*2:trunc(ih*{ratio}/2)*2"));
        }
        "custom" => {
            let width = preset.custom_width.max(2) / 2 * 2;
            let height = preset.custom_height.max(2) / 2 * 2;
            filters.push(format!(
                "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
            ));
        }
        _ => {}
    }
    if item.has_alpha {
        filters.push(alpha_background_filter(&preset.alpha_background));
    }
    if let Some(color_filter) = color_conversion_filter(item, preset) {
        filters.push(color_filter);
    }
    if preset.lut_enabled {
        let lut = resolve_stored_lut_path(exe_dir, &preset.lut_name);
        if lut.exists() {
            let lut_filter = format!(
                "lut3d=file='{}'",
                escape_filter_path(&lut.to_string_lossy())
            );
            let strength = preset.lut_intensity.min(100);
            if strength >= 100 {
                filters.push(lut_filter);
            } else if strength > 0 {
                let mix = strength as f64 / 100.0;
                filters.push(format!(
                    "split=2[vsc_base][vsc_grade];[vsc_grade]{lut_filter}[vsc_lut];[vsc_base][vsc_lut]blend=all_expr='A*(1-{mix:.4})+B*{mix:.4}'"
                ));
            }
        }
    }
    if filters.is_empty() {
        None
    } else {
        Some(filters.join(","))
    }
}

fn alpha_background_filter(background: &str) -> String {
    let background_expression = match background {
        "black" => "0".to_string(),
        "white" => "255".to_string(),
        _ => "if(gt(mod(floor(X/32)+floor(Y/32),2),0),192,96)".to_string(),
    };
    let composite = |channel: &str| {
        format!("{channel}(X,Y)*alpha(X,Y)/255+({background_expression})*(1-alpha(X,Y)/255)")
    };
    format!(
        "format=rgba,geq=r='{}':g='{}':b='{}':a='255'",
        composite("r"),
        composite("g"),
        composite("b")
    )
}

/// 源素材的色彩解释。用户可以用 `source_color_override` 覆盖探测结果，
/// 这是未标注/错标 HLG 素材唯一的纠正入口。
#[derive(Debug, Clone, PartialEq)]
struct SourceColor {
    primaries: &'static str,
    transfer: &'static str,
    matrix: &'static str,
    range: &'static str,
    hdr_mode: &'static str,
}

impl SourceColor {
    fn is_hdr(&self) -> bool {
        matches!(self.hdr_mode, "hlg" | "hdr10" | "dolby_vision")
    }
}

/// 用户确认过的源色彩解释。未确认的“疑似 HDR”仍按 SDR 处理，
/// 以免把普通 10-bit 宽色域素材误当 HDR。
fn effective_hdr_mode(item: &QueueItem) -> &'static str {
    match item.source_color_override.as_str() {
        "sdr" => return "sdr",
        "hlg" => return "hlg",
        "hdr10" => return "hdr10",
        _ => {}
    }
    match item.hdr_signal.as_str() {
        "dolby_vision" => "dolby_vision",
        "hlg" => "hlg",
        "hdr10" => "hdr10",
        _ => "sdr",
    }
}

fn source_color(item: &QueueItem) -> SourceColor {
    if item.source_color_override == "sdr" {
        return SourceColor {
            primaries: "bt709",
            transfer: "bt709",
            matrix: "bt709",
            range: normalized_range(&item.color_range),
            hdr_mode: "sdr",
        };
    }
    let hdr_mode = effective_hdr_mode(item);
    let transfer = match hdr_mode {
        "hlg" => "arib-std-b67",
        "hdr10" => "smpte2084",
        _ => normalized_transfer(&item.color_transfer),
    };
    // 色域判定顺序：显式的 BT.2020 标注（三原色或矩阵任一）→ HDR 传输曲线
    // （HLG/PQ 必然配 BT.2020）→ 兜底 BT.709。
    let wide_gamut = item.color_space.contains("2020")
        || item.color_matrix.contains("2020")
        || matches!(transfer, "arib-std-b67" | "smpte2084");
    let primaries = if wide_gamut { "bt2020" } else { "bt709" };
    let matrix = if item.color_matrix.contains("709") {
        "bt709"
    } else if item.color_matrix.contains("2020") || wide_gamut {
        "bt2020nc"
    } else {
        "bt709"
    };
    SourceColor {
        primaries,
        transfer,
        matrix,
        range: normalized_range(&item.color_range),
        hdr_mode,
    }
}

/// 输出侧要写的标签。滤镜链的目标色彩也必须由它算出——两边各自算一遍时
/// 出现过“像素已转成 709、标签仍写 bt2020”的错配。
fn output_color(item: &QueueItem, preset: &Preset) -> (&'static str, &'static str, &'static str) {
    let src = source_color(item);
    match preset.hdr_mode.as_str() {
        "sdr" => ("bt709", "bt709", "bt709"),
        "hlg" => ("bt2020", "arib-std-b67", "bt2020nc"),
        "hdr10" => ("bt2020", "smpte2084", "bt2020nc"),
        _ => {
            let primaries = match preset.color_space.as_str() {
                "rec2020" => "bt2020",
                "rec709" => "bt709",
                _ => src.primaries,
            };
            // HLG/PQ 传输曲线只能配 BT.2020；validate_job 会先拦住这种组合，
            // 这里再兜一层，保证任何路径下标签和像素都不会自相矛盾。
            let primaries = if matches!(src.transfer, "arib-std-b67" | "smpte2084") {
                "bt2020"
            } else {
                primaries
            };
            let matrix = if primaries == "bt2020" { "bt2020nc" } else { "bt709" };
            (primaries, src.transfer, matrix)
        }
    }
}

/// HDR→SDR 的高光映射策略。
enum ToneMapStrategy {
    /// BT.2408 的显示域匹配：一次 zscale 直接换传递函数。
    Display,
    /// 线性化后套软膝色调映射（保留超过 SDR 白电平的高光）。
    ToneMap(&'static str),
}

/// auto 的判据：HLG 是场景参考信号，未标注的“HLG”常常只是 SDR 亮度域，
/// 此时直映射实测 23.4 dB（无脑色调映射只有 15.3 dB、Ymax 被压到 140）；
/// 而真有 1000 cd/m2 峰值的广电 HLG 直映射会让 Ymax 冲到 255，必须软膝。
/// 有 MDCV/MaxCLL 或实测编码域峰值 ≥0.80 才认定“真的是 HDR”。
fn tone_map_strategy(item: &QueueItem, preset: &Preset, src: &SourceColor) -> ToneMapStrategy {
    match preset.tone_map.as_str() {
        "bt2408" => return ToneMapStrategy::Display,
        "tonemap" => return ToneMapStrategy::ToneMap("hable"),
        "clip" => return ToneMapStrategy::ToneMap("clip"),
        _ => {}
    }
    if src.hdr_mode != "hlg" {
        // PQ/杜比视界是显示参考信号，峰值固定远超 SDR，永远需要压缩高光。
        return ToneMapStrategy::ToneMap("hable");
    }
    if item.peak_luminance >= 600.0 || item.max_cll >= 300 || item.coded_peak_ratio >= 0.80 {
        ToneMapStrategy::ToneMap("hable")
    } else {
        ToneMapStrategy::Display
    }
}

fn color_conversion_filter(item: &QueueItem, preset: &Preset) -> Option<String> {
    if preset.color_space == "source" && preset.hdr_mode == "source" {
        return None;
    }
    let src = source_color(item);
    let pixel = pixel_format(item, preset);
    let input = format!(
        "primariesin={}:transferin={}:matrixin={}:rangein={}",
        src.primaries, src.transfer, src.matrix, src.range
    );

    if preset.hdr_mode == "sdr" && src.is_hdr() {
        return Some(match tone_map_strategy(item, preset, &src) {
            ToneMapStrategy::Display => format!(
                "zscale={input}:primaries=bt709:transfer=bt709:matrix=bt709:range=tv,format={pixel}"
            ),
            ToneMapStrategy::ToneMap(algorithm) => format!(
                "zscale={input}:primaries=bt2020:transfer=linear,format=gbrpf32le,tonemap={algorithm}:desat=0,zscale=primaries=bt709:transfer=bt709:matrix=bt709:range=tv,format={pixel}"
            ),
        });
    }

    let (primaries, transfer, matrix) = output_color(item, preset);
    if (primaries, transfer, matrix) == (src.primaries, src.transfer, src.matrix) {
        // 同域转换交给 -pix_fmt 就够了，省掉一次 float 往返。
        return None;
    }
    if matches!(transfer, "arib-std-b67" | "smpte2084") {
        // 编成 HDR：必须经线性光再套目标 OETF。
        return Some(format!(
            "zscale={input}:primaries={}:transfer=linear,format=gbrpf32le,zscale=primaries={primaries}:transfer={transfer}:matrix={matrix}:range=tv,format={pixel}",
            src.primaries
        ));
    }
    Some(format!(
        "zscale={input}:primaries={primaries}:transfer={transfer}:matrix={matrix}:range=tv,format={pixel}"
    ))
}

fn normalized_transfer(value: &str) -> &'static str {
    match value {
        "arib-std-b67" => "arib-std-b67",
        "smpte2084" => "smpte2084",
        _ => "bt709",
    }
}

/// ffprobe 的 color_range：pc/full/jpeg 是全范围，其余按有限范围处理。
/// 之前 rangein 被写死成 tv，真·全范围的 HLG 素材（录屏、部分手机代理）会被
/// 整体错位约 1 档（实测 31–32 dB）。
fn normalized_range(value: &str) -> &'static str {
    match value.to_ascii_lowercase().as_str() {
        "pc" | "full" | "jpeg" => "pc",
        _ => "tv",
    }
}

fn add_color_output_args(args: &mut Vec<String>, item: &QueueItem, preset: &Preset, encoder: &str) {
    let (primaries, transfer, matrix) = output_color(item, preset);
    args.extend([
        "-color_primaries".into(),
        primaries.into(),
        "-color_trc".into(),
        transfer.into(),
        "-colorspace".into(),
        matrix.into(),
        "-color_range".into(),
        if color_conversion_filter(item, preset).is_some() {
            "tv".into()
        } else {
            source_color(item).range.into()
        },
    ]);
    if preset.hdr_mode == "hdr10" && encoder == "libx265" {
        // 优先沿用源素材自带的母版显示元数据与 MaxCLL，没有才回落到 BT.2020 默认值。
        let mastering_display = if item.mastering_display.is_empty() {
            "master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)".to_string()
        } else {
            format!("master-display={}", item.mastering_display)
        };
        let max_cll = if item.max_cll > 0 && item.max_fall > 0 {
            format!("max-cll={},{}", item.max_cll, item.max_fall)
        } else {
            "max-cll=1000,400".to_string()
        };
        args.extend([
            "-x265-params".into(),
            format!(
                "hdr-opt=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:{mastering_display}:{max_cll}"
            ),
        ]);
    }
}

fn escape_filter_path(path: &str) -> String {
    path.replace('\\', "/")
        .chars()
        .flat_map(|value| match value {
            '\'' | ':' | ',' | '[' | ']' | ';' => vec!['\\', value],
            _ => vec![value],
        })
        .collect()
}

fn preset_bit_depth(preset: &Preset) -> Option<u8> {
    preset.bit_depth.parse::<u8>().ok()
}

fn resolved_bit_depth(item: &QueueItem, preset: &Preset) -> u8 {
    preset_bit_depth(preset).unwrap_or(if item.bit_depth > 8 { 10 } else { 8 })
}

fn resolved_chroma<'a>(item: &'a QueueItem, preset: &'a Preset) -> &'a str {
    if preset.chroma == "source" {
        item.chroma.as_str()
    } else {
        preset.chroma.as_str()
    }
}

fn pixel_format(item: &QueueItem, preset: &Preset) -> String {
    match (
        resolved_bit_depth(item, preset),
        resolved_chroma(item, preset),
    ) {
        (10, "444") => "yuv444p10le",
        (10, "422") => "yuv422p10le",
        (10, _) => "yuv420p10le",
        (_, "444") => "yuv444p",
        (_, "422") => "yuv422p",
        _ => "yuv420p",
    }
    .into()
}

fn video_encoder(item: &QueueItem, preset: &Preset) -> String {
    if preset.codec == "copy" {
        return "copy".into();
    }
    if matches!(preset.hdr_mode.as_str(), "hlg" | "hdr10")
        || matches!(resolved_chroma(item, preset), "422" | "444")
        || (preset.codec == "h264" && resolved_bit_depth(item, preset) == 10)
        // VideoToolbox's quality scale is not CRF. Use the software encoder
        // for these modes rather than silently passing an ignored -crf flag.
        || (cfg!(target_os = "macos") && matches!(preset.bitrate_mode.as_str(), "crf" | "target_size"))
    {
        return match preset.codec.as_str() {
            "h265" => "libx265",
            "h264" => "libx264",
            "av1" => "libaom-av1",
            "prores" => "prores_ks",
            _ => "libx264",
        }
        .into();
    }
    match (preset.codec.as_str(), preset.hardware.as_str()) {
        ("h265", "auto") if cfg!(target_os = "windows") && encoder_available("hevc_nvenc") => {
            "hevc_nvenc"
        }
        ("h264", "auto") if cfg!(target_os = "windows") && encoder_available("h264_nvenc") => {
            "h264_nvenc"
        }
        ("av1", "auto") if cfg!(target_os = "windows") && encoder_available("av1_nvenc") => {
            "av1_nvenc"
        }
        ("h265", "auto") if cfg!(target_os = "macos") && encoder_available("hevc_videotoolbox") => {
            "hevc_videotoolbox"
        }
        ("h264", "auto") if cfg!(target_os = "macos") && encoder_available("h264_videotoolbox") => {
            "h264_videotoolbox"
        }
        ("h265", "cuda") if cfg!(target_os = "windows") => "hevc_nvenc",
        ("h264", "cuda") if cfg!(target_os = "windows") => "h264_nvenc",
        ("av1", "cuda") if cfg!(target_os = "windows") => "av1_nvenc",
        ("h265", "metal") if cfg!(target_os = "macos") => "hevc_videotoolbox",
        ("h264", "metal") if cfg!(target_os = "macos") => "h264_videotoolbox",
        ("h265", _) => "libx265",
        ("h264", _) => "libx264",
        ("av1", _) => "libaom-av1",
        ("prores", _) => "prores_ks",
        _ => "libx264",
    }
    .to_string()
}

fn encoder_available(name: &str) -> bool {
    detected_encoders().iter().any(|encoder| encoder == name)
}

fn filter_available(name: &str) -> bool {
    static FILTERS: OnceLock<String> = OnceLock::new();
    FILTERS
        .get_or_init(|| {
            command_with_hidden_window(resolve_tool("ffmpeg"))
                .args(["-hide_banner", "-filters"])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default()
        })
        .contains(name)
}

fn compression_controls_apply(preset: &Preset) -> bool {
    !matches!(preset.codec.as_str(), "prores" | "copy") && preset.hdr_mode != "dolby_vision"
        && !matches!(preset.output_container.as_str(), "m4a" | "wav" | "mp3")
}

fn uses_target_size(preset: &Preset) -> bool {
    preset.bitrate_mode == "target_size" && compression_controls_apply(preset)
}

fn output_audio_tracks(item: &QueueItem) -> u32 {
    match audio_edit::mode(item) {
        AudioMode::Mute => 0,
        AudioMode::Mix | AudioMode::Replace => 1,
        AudioMode::Original if item.media_kind == "audio" => 1,
        AudioMode::Original => item.audio_tracks,
    }
}

fn target_size_plan(item: &QueueItem, preset: &Preset) -> Result<TargetSizePlan, String> {
    if let Some(plan) = preset.target_size_plan {
        return Ok(plan);
    }
    let (width, height) = if item.media_kind == "audio" {
        (1920, 1080)
    } else {
        estimated_output_dimensions(item, preset)
    };
    compression::target_plan(
        preset.target_size_mb, media_edit::duration(item), output_audio_tracks(item),
        width, height, estimated_output_fps(item, preset), &preset.codec,
    )
}

fn output_audio_bitrate(item: &QueueItem, preset: &Preset) -> u64 {
    if uses_target_size(preset) {
        target_size_plan(item, preset).map(|plan| plan.audio_bitrate).unwrap_or(320_000).max(64_000)
    } else {
        320_000
    }
}

fn append_video_rate_control(
    args: &mut Vec<String>, item: &QueueItem, preset: &Preset, encoder: &str, alpha: bool,
) {
    if preset.bitrate_mode == "crf" {
        args.extend(compression::quality_args(encoder, preset.crf, None));
    } else if uses_target_size(preset) {
        // validate_job rejects impossible budgets before a command can run.
        if let Ok(plan) = target_size_plan(item, preset) {
            let cap = if alpha {
                plan.video_bitrate.saturating_mul(30).saturating_div(100)
                    .max(compression::MIN_VIDEO_BITRATE)
            } else {
                plan.video_bitrate
            };
            args.extend(compression::quality_args(encoder, plan.crf, Some(cap)));
        }
    } else {
        let bitrate = target_bitrate(item, preset);
        let bitrate = if alpha { bitrate.saturating_mul(30).saturating_div(100).max(100_000) } else { bitrate };
        args.extend(["-b:v".into(), bitrate.to_string()]);
    }
}

fn target_bitrate(item: &QueueItem, preset: &Preset) -> u64 {
    if uses_target_size(preset) {
        target_size_plan(item, preset).map(|plan| plan.video_bitrate).unwrap_or(0)
    } else if preset.bitrate_mode == "source_multiplier" && item.bitrate > 0 {
        ((item.bitrate as f64) * preset.bitrate_multiplier).max(1.0) as u64
    } else {
        (preset.target_bitrate_mbps * 1_000_000.0).max(1.0) as u64
    }
}

fn preserve_times(source: &Path, output: &Path) -> Result<(), String> {
    let metadata = fs::metadata(source).map_err(|error| error.to_string())?;
    let modified = metadata.modified().map_err(|error| error.to_string())?;
    let created = metadata
        .created()
        .map_err(|error| format!("无法读取源文件创建日期：{error}"))?;
    set_file_mtime(output, FileTime::from_system_time(modified))
        .map_err(|error| error.to_string())?;
    #[cfg(windows)]
    {
        set_windows_creation_time(output, created)?;
    }
    #[cfg(target_os = "macos")]
    {
        set_macos_creation_time(output, created)?;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = created;
        return Err("当前平台无法可靠写入文件创建日期".into());
    }

    verify_preserved_times(source, output)
}

fn verify_preserved_times(source: &Path, output: &Path) -> Result<(), String> {
    let source_metadata = fs::metadata(source).map_err(|error| error.to_string())?;
    let output_metadata = fs::metadata(output).map_err(|error| error.to_string())?;
    let source_modified = source_metadata
        .modified()
        .map_err(|error| error.to_string())?;
    let output_modified = output_metadata
        .modified()
        .map_err(|error| error.to_string())?;
    if !system_times_match(source_modified, output_modified) {
        return Err("输出文件修改时间与源视频不一致".into());
    }
    let source_created = source_metadata
        .created()
        .map_err(|error| format!("无法读取源文件创建日期：{error}"))?;
    let output_created = output_metadata
        .created()
        .map_err(|error| format!("无法读取输出文件创建日期：{error}"))?;
    if !system_times_match(source_created, output_created) {
        return Err("输出文件创建日期与源视频不一致".into());
    }
    Ok(())
}

fn system_times_match(left: SystemTime, right: SystemTime) -> bool {
    left.duration_since(right)
        .or_else(|_| right.duration_since(left))
        .map(|difference| difference.as_secs_f64() <= 2.0)
        .unwrap_or(false)
}

#[cfg(windows)]
fn set_windows_creation_time(path: &Path, created: SystemTime) -> Result<(), String> {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::{SetFileTime, FILE_FLAG_BACKUP_SEMANTICS};

    let duration = created
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let intervals =
        (duration.as_secs() + 11_644_473_600) * 10_000_000 + (duration.subsec_nanos() as u64 / 100);
    let filetime = FILETIME {
        dwLowDateTime: intervals as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    };
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|error| error.to_string())?;
    let ok = unsafe {
        SetFileTime(
            file.as_raw_handle() as _,
            &filetime,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        Err("无法设置 Windows 创建时间".into())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn set_macos_creation_time(path: &Path, created: SystemTime) -> Result<(), String> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let duration = created
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_CRTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut timestamp = libc::timespec {
        tv_sec: duration.as_secs() as libc::time_t,
        tv_nsec: duration.subsec_nanos() as libc::c_long,
    };
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
    let result = unsafe {
        libc::setattrlist(
            path.as_ptr(),
            &mut attributes as *mut _ as *mut libc::c_void,
            &mut timestamp as *mut _ as *mut libc::c_void,
            std::mem::size_of::<libc::timespec>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(format!(
            "无法设置 macOS 创建日期：{}",
            std::io::Error::last_os_error()
        ))
    }
}

fn fps_label(rate: &str) -> String {
    let Some((num, den)) = rate.split_once('/') else {
        return rate.to_string();
    };
    let Ok(num) = num.parse::<f64>() else {
        return rate.to_string();
    };
    let Ok(den) = den.parse::<f64>() else {
        return rate.to_string();
    };
    if den == 0.0 {
        String::new()
    } else {
        format!("{:.2} fps", num / den)
    }
}

fn detect_panorama(json: &Value) -> bool {
    detect_panorama_tagged(json) || detect_panorama_shape(json)
}

fn detect_panorama_tagged(json: &Value) -> bool {
    let text = json.to_string().to_ascii_lowercase();
    [
        "spherical mapping",
        "equirectangular",
        "stereo_mode",
        "projection",
        "sv3d",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn detect_panorama_shape(json: &Value) -> bool {
    json["streams"]
        .as_array()
        .and_then(|streams| {
            streams
                .iter()
                .find(|stream| stream["codec_type"] == "video")
        })
        .and_then(|video| Some((video["width"].as_f64()?, video["height"].as_f64()?)))
        // An unlabeled 2:1 equirectangular frame is a useful candidate, but
        // ordinary cinematic 2.39:1/32:9 footage must not be treated as VR.
        .map(|(width, height)| height > 0.0 && (1.95..=2.05).contains(&(width / height)))
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
struct Mp4BoxInfo {
    start: usize,
    size: usize,
    header_size: usize,
}

impl Mp4BoxInfo {
    fn end(self) -> usize {
        self.start + self.size
    }
}

fn read_mp4_box(data: &[u8], start: usize, end: usize) -> Option<(Mp4BoxInfo, [u8; 4])> {
    if start.checked_add(8)? > end || end > data.len() {
        return None;
    }
    let size32 = u32::from_be_bytes(data[start..start + 4].try_into().ok()?);
    let name: [u8; 4] = data[start + 4..start + 8].try_into().ok()?;
    let (size, header_size) = if size32 == 1 {
        if start + 16 > end {
            return None;
        }
        (
            u64::from_be_bytes(data[start + 8..start + 16].try_into().ok()?) as usize,
            16,
        )
    } else if size32 == 0 {
        (end - start, 8)
    } else {
        (size32 as usize, 8)
    };
    if size < header_size || start.checked_add(size)? > end {
        return None;
    }
    Some((
        Mp4BoxInfo {
            start,
            size,
            header_size,
        },
        name,
    ))
}

fn child_boxes(data: &[u8], start: usize, end: usize) -> Vec<(Mp4BoxInfo, [u8; 4])> {
    let mut boxes = Vec::new();
    let mut cursor = start;
    while cursor + 8 <= end {
        let Some((info, name)) = read_mp4_box(data, cursor, end) else {
            break;
        };
        boxes.push((info, name));
        cursor = info.end();
    }
    boxes
}

fn named_child(
    data: &[u8],
    parent: Mp4BoxInfo,
    name: &[u8; 4],
    prefix: usize,
) -> Option<Mp4BoxInfo> {
    child_boxes(
        data,
        parent.start + parent.header_size + prefix,
        parent.end(),
    )
    .into_iter()
    .find_map(|(info, kind)| (kind == *name).then_some(info))
}

fn video_track_path_in_moov(data: &[u8], moov: Mp4BoxInfo) -> Result<Vec<Mp4BoxInfo>, String> {
    for (trak, name) in child_boxes(data, moov.start + moov.header_size, moov.end()) {
        if name != *b"trak" {
            continue;
        }
        let Some(mdia) = named_child(data, trak, b"mdia", 0) else {
            continue;
        };
        let Some(hdlr) = named_child(data, mdia, b"hdlr", 0) else {
            continue;
        };
        let handler_pos = hdlr.start + hdlr.header_size + 8;
        if handler_pos + 4 > hdlr.end() || &data[handler_pos..handler_pos + 4] != b"vide" {
            continue;
        }
        let minf = named_child(data, mdia, b"minf", 0).ok_or("视频轨缺少 minf")?;
        let stbl = named_child(data, minf, b"stbl", 0).ok_or("视频轨缺少 stbl")?;
        let stsd = named_child(data, stbl, b"stsd", 0).ok_or("视频轨缺少 stsd")?;
        let sample_start = stsd.start + stsd.header_size + 8;
        let (sample, _) =
            read_mp4_box(data, sample_start, stsd.end()).ok_or("无法读取视频采样描述")?;
        return Ok(vec![moov, trak, mdia, minf, stbl, stsd, sample]);
    }
    Err("输出文件中没有可注入的主视频轨".into())
}

#[derive(Clone, Copy)]
struct FileBoxInfo {
    start: u64,
    size: u64,
}

impl FileBoxInfo {
    fn end(self) -> u64 {
        self.start + self.size
    }
}

fn read_file_box_header(
    file: &mut fs::File,
    start: u64,
    file_len: u64,
) -> Result<Option<(FileBoxInfo, [u8; 4])>, String> {
    if start >= file_len {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|error| error.to_string())?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)
        .map_err(|error| format!("无法读取 MP4 容器头：{error}"))?;
    let size32 = u32::from_be_bytes(header[..4].try_into().unwrap());
    let name: [u8; 4] = header[4..8].try_into().unwrap();
    let (size, header_size) = if size32 == 1 {
        if start.checked_add(16).map_or(true, |end| end > file_len) {
            return Err("MP4 扩展尺寸头超出文件范围".into());
        }
        let mut extended = [0u8; 8];
        file.read_exact(&mut extended)
            .map_err(|error| format!("无法读取 MP4 扩展尺寸：{error}"))?;
        (u64::from_be_bytes(extended), 16)
    } else if size32 == 0 {
        (file_len.saturating_sub(start), 8)
    } else {
        (u64::from(size32), 8)
    };
    if size < header_size {
        return Err("MP4 容器尺寸小于头部".into());
    }
    let end = start
        .checked_add(size)
        .ok_or_else(|| "MP4 容器尺寸溢出".to_string())?;
    if end > file_len {
        return Err("MP4 容器超出文件范围".into());
    }
    Ok(Some((FileBoxInfo { start, size }, name)))
}

fn locate_mp4_metadata_boxes(path: &Path) -> Result<(FileBoxInfo, FileBoxInfo), String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let file_len = file.metadata().map_err(|error| error.to_string())?.len();
    let mut cursor = 0u64;
    let mut moov = None;
    let mut mdat = None;
    while cursor < file_len {
        let Some((info, name)) = read_file_box_header(&mut file, cursor, file_len)? else {
            break;
        };
        if name == *b"moov" && moov.is_none() {
            moov = Some(info);
        } else if name == *b"mdat" {
            mdat = Some(info);
        }
        cursor = info.end();
    }
    let moov = moov.ok_or_else(|| "输出文件缺少 moov 容器".to_string())?;
    let mdat = mdat.ok_or_else(|| "输出文件缺少 mdat 数据".to_string())?;
    Ok((moov, mdat))
}

fn read_file_region(path: &Path, region: FileBoxInfo) -> Result<Vec<u8>, String> {
    const MAX_MOOV_BYTES: u64 = 512 * 1024 * 1024;
    if region.size > MAX_MOOV_BYTES {
        return Err("moov 容器过大，拒绝分配超出安全上限的内存".into());
    }
    let size = usize::try_from(region.size).map_err(|_| "moov 容器超过当前平台内存寻址范围")?;
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    file.seek(SeekFrom::Start(region.start))
        .map_err(|error| error.to_string())?;
    let mut data = vec![0u8; size];
    file.read_exact(&mut data)
        .map_err(|error| format!("无法读取 moov 容器：{error}"))?;
    Ok(data)
}

fn move_file_range_in_place(
    file: &mut fs::File,
    source_start: u64,
    destination_start: u64,
    length: u64,
) -> Result<(), String> {
    if length == 0 || source_start == destination_start {
        return Ok(());
    }
    const MOVE_BUFFER_BYTES: usize = 1024 * 1024;
    let mut buffer = vec![0u8; MOVE_BUFFER_BYTES];
    if destination_start > source_start {
        // Expand toward the end: copy backwards so unread source bytes are
        // never overwritten by the destination range.
        let mut remaining = length;
        while remaining > 0 {
            let chunk = remaining.min(MOVE_BUFFER_BYTES as u64);
            let source = source_start
                .checked_add(remaining - chunk)
                .ok_or("MP4 尾随容器源位置溢出")?;
            let destination = destination_start
                .checked_add(remaining - chunk)
                .ok_or("MP4 尾随容器目标位置溢出")?;
            file.seek(SeekFrom::Start(source))
                .map_err(|error| error.to_string())?;
            file.read_exact(&mut buffer[..chunk as usize])
                .map_err(|error| error.to_string())?;
            file.seek(SeekFrom::Start(destination))
                .map_err(|error| error.to_string())?;
            file.write_all(&buffer[..chunk as usize])
                .map_err(|error| error.to_string())?;
            remaining -= chunk;
        }
    } else {
        // Contract toward the beginning: copy forwards for the same overlap
        // safety in the opposite direction.
        let mut offset = 0u64;
        while offset < length {
            let chunk = (length - offset).min(MOVE_BUFFER_BYTES as u64);
            let source = source_start
                .checked_add(offset)
                .ok_or("MP4 尾随容器源位置溢出")?;
            let destination = destination_start
                .checked_add(offset)
                .ok_or("MP4 尾随容器目标位置溢出")?;
            file.seek(SeekFrom::Start(source))
                .map_err(|error| error.to_string())?;
            file.read_exact(&mut buffer[..chunk as usize])
                .map_err(|error| error.to_string())?;
            file.seek(SeekFrom::Start(destination))
                .map_err(|error| error.to_string())?;
            file.write_all(&buffer[..chunk as usize])
                .map_err(|error| error.to_string())?;
            offset += chunk;
        }
    }
    Ok(())
}

fn replace_moov_box(path: &Path, original: FileBoxInfo, replacement: &[u8]) -> Result<(), String> {
    let replacement_size = u64::try_from(replacement.len()).map_err(|_| "新的 moov 尺寸溢出")?;
    let file_len = fs::metadata(path).map_err(|error| error.to_string())?.len();
    if original.end() > file_len {
        return Err("原始 moov 超出文件范围".into());
    }
    let new_file_len = file_len
        .checked_sub(original.size)
        .and_then(|size| size.checked_add(replacement_size))
        .ok_or_else(|| "输出文件尺寸溢出".to_string())?;
    let tail_start = original.end();
    let tail_length = file_len.saturating_sub(tail_start);
    let delta = replacement_size as i128 - original.size as i128;

    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    if delta > 0 {
        file.set_len(new_file_len)
            .map_err(|error| error.to_string())?;
        move_file_range_in_place(
            &mut file,
            tail_start,
            tail_start
                .checked_add(delta as u64)
                .ok_or("MP4 尾随容器目标位置溢出")?,
            tail_length,
        )?;
    } else if delta < 0 {
        let destination = tail_start
            .checked_sub((-delta) as u64)
            .ok_or("MP4 尾随容器目标位置下溢")?;
        move_file_range_in_place(&mut file, tail_start, destination, tail_length)?;
    }
    file.seek(SeekFrom::Start(original.start))
        .map_err(|error| error.to_string())?;
    file.write_all(replacement)
        .map_err(|error| error.to_string())?;
    if delta < 0 {
        file.set_len(new_file_len)
            .map_err(|error| error.to_string())?;
    }
    file.sync_all().map_err(|error| error.to_string())?;
    Ok(())
}

fn set_box_size(data: &mut [u8], info: Mp4BoxInfo, delta: usize) -> Result<(), String> {
    let new_size = info.size.checked_add(delta).ok_or("MP4 容器尺寸溢出")?;
    if info.header_size == 16 {
        data[info.start + 8..info.start + 16].copy_from_slice(&(new_size as u64).to_be_bytes());
    } else {
        let size = u32::try_from(new_size).map_err(|_| "MP4 容器超过 32 位尺寸限制")?;
        data[info.start..info.start + 4].copy_from_slice(&size.to_be_bytes());
    }
    Ok(())
}

fn make_box(name: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(payload.len() + 8);
    output.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    output.extend_from_slice(name);
    output.extend_from_slice(payload);
    output
}

fn spherical_v2_boxes() -> Vec<u8> {
    let mut st3d_payload = vec![0, 0, 0, 0];
    st3d_payload.push(0);
    let st3d = make_box(b"st3d", &st3d_payload);

    let mut svhd_payload = vec![0, 0, 0, 0];
    svhd_payload.extend_from_slice(b"VideoSizeComposer\0");
    let svhd = make_box(b"svhd", &svhd_payload);
    let prhd = make_box(b"prhd", &[0; 16]);
    let equi = make_box(b"equi", &[0; 20]);
    let mut proj_payload = prhd;
    proj_payload.extend_from_slice(&equi);
    let proj = make_box(b"proj", &proj_payload);
    let mut sv3d_payload = svhd;
    sv3d_payload.extend_from_slice(&proj);
    let sv3d = make_box(b"sv3d", &sv3d_payload);

    [st3d, sv3d].concat()
}

fn spherical_v1_uuid_box() -> Vec<u8> {
    const UUID: [u8; 16] = [
        0xff, 0xcc, 0x82, 0x63, 0xf8, 0x55, 0x4a, 0x93, 0x88, 0x14, 0x58, 0x7a, 0x02, 0x52, 0x1f,
        0xdd,
    ];
    const XML: &str = r#"<?xml version="1.0"?><rdf:SphericalVideo xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:GSpherical="http://ns.google.com/videos/1.0/spherical/"><GSpherical:Spherical>true</GSpherical:Spherical><GSpherical:Stitched>true</GSpherical:Stitched><GSpherical:StitchingSoftware>VideoSizeComposer</GSpherical:StitchingSoftware><GSpherical:ProjectionType>equirectangular</GSpherical:ProjectionType></rdf:SphericalVideo>"#;
    let mut payload = UUID.to_vec();
    payload.extend_from_slice(XML.as_bytes());
    make_box(b"uuid", &payload)
}

fn inject_spherical_metadata(path: &Path) -> Result<(), String> {
    let (moov_region, mdat_region) = locate_mp4_metadata_boxes(path)?;
    if moov_region.start < mdat_region.start {
        return Err("全景元数据注入要求 moov 位于媒体数据之后".into());
    }
    // Only the moov box is materialized. mdat and any other top-level media
    // boxes remain in place; only a trailing region is moved in bounded chunks.
    let mut data = read_file_region(path, moov_region)?;
    let moov = read_mp4_box(&data, 0, data.len())
        .filter(|(_, name)| name == b"moov")
        .map(|(info, _)| info)
        .ok_or_else(|| "输出文件缺少 moov 容器".to_string())?;
    let path_before = video_track_path_in_moov(&data, moov)?;
    let sample = *path_before.last().unwrap();
    let child_start = sample.start + sample.header_size + 78;
    let has_v2 = child_start <= sample.end()
        && child_boxes(&data, child_start, sample.end())
            .iter()
            .any(|(_, name)| name == b"sv3d");
    if !has_v2 {
        let boxes = spherical_v2_boxes();
        let delta = boxes.len();
        data.splice(sample.end()..sample.end(), boxes);
        for info in path_before.iter().rev() {
            set_box_size(&mut data, *info, delta)?;
        }
    }

    let moov_after = read_mp4_box(&data, 0, data.len())
        .filter(|(_, name)| name == b"moov")
        .map(|(info, _)| info)
        .ok_or_else(|| "输出文件缺少 moov 容器".to_string())?;
    let path_after = video_track_path_in_moov(&data, moov_after)?;
    let moov = path_after[0];
    let trak = path_after[1];
    const UUID: [u8; 16] = [
        0xff, 0xcc, 0x82, 0x63, 0xf8, 0x55, 0x4a, 0x93, 0x88, 0x14, 0x58, 0x7a, 0x02, 0x52, 0x1f,
        0xdd,
    ];
    if !data[trak.start..trak.end()]
        .windows(UUID.len())
        .any(|window| window == UUID)
    {
        let uuid = spherical_v1_uuid_box();
        let delta = uuid.len();
        data.splice(trak.end()..trak.end(), uuid);
        set_box_size(&mut data, trak, delta)?;
        set_box_size(&mut data, moov, delta)?;
    }
    if data.len() as u64 != moov_region.size || data.is_empty() {
        replace_moov_box(path, moov_region, &data)?;
    }
    Ok(())
}

fn verify_spherical_metadata(path: &Path) -> Result<(), String> {
    let output = command_with_hidden_window(resolve_tool("ffprobe"))
        .args(["-v", "error", "-show_streams", "-print_format", "json"])
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("无法复核全景输出".into());
    }
    let json: Value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    detect_panorama_tagged(&json)
        .then_some(())
        .ok_or_else(|| "全景元数据写入后未通过 ffprobe 复核".into())
}

/// ffprobe 在字段缺失时会给出 "unknown"/"unspecified" 这类占位值：它们“存在”但
/// 不代表任何色域，必须当作没读到，否则 `or_else` 回退永远不会触发。
fn valid_color_tag(video: &Value, key: &str) -> Option<String> {
    video[key]
        .as_str()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| {
            !value.is_empty()
                && value != "unknown"
                && value != "unspecified"
                && value != "reserved"
        })
}

fn mentions_bt2020(video: &Value) -> bool {
    ["color_primaries", "color_space"]
        .iter()
        .filter_map(|key| valid_color_tag(video, key))
        .any(|value| value.contains("2020"))
}

/// 帧 side_data 里的 HDR 静态元数据。`-show_streams` 读不到它们，必须解一帧。
#[derive(Debug, Clone, Default)]
struct HdrMetadata {
    mastering_display: String,
    max_cll: u32,
    max_fall: u32,
    peak_luminance: f64,
}

fn probe_hdr_metadata(path: &Path) -> HdrMetadata {
    let output = command_with_hidden_window(resolve_tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            // 只解首帧：母版元数据在 SPS/SEI 中逐帧一致，整片解码对 4K HDR 素材太贵。
            "-read_intervals",
            "%+#1",
            "-show_frames",
            "-show_entries",
            "frame=side_data_list",
            "-print_format",
            "json",
        ])
        .arg(path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
        .unwrap_or(Value::Null);
    parse_hdr_metadata(&output)
}

fn parse_hdr_metadata(json: &Value) -> HdrMetadata {
    let mut meta = HdrMetadata::default();
    let entries = json["frames"]
        .as_array()
        .and_then(|frames| frames.first())
        .and_then(|frame| frame["side_data_list"].as_array())
        .cloned()
        .unwrap_or_default();
    // ffprobe 用 1/50000（色度）与 1/10000 cd/m2（亮度）的有理数表示，
    // 分子正好是 x265 `master-display=` 需要的单位，直接取分子即可。
    let unit = |entry: &Value, key: &str| {
        entry[key]
            .as_str()
            .and_then(|value| value.split('/').next())
            .and_then(|value| value.parse::<u64>().ok())
    };
    for entry in &entries {
        match entry["side_data_type"].as_str().unwrap_or("") {
            "Mastering display metadata" => {
                let values = [
                    "red_x",
                    "red_y",
                    "green_x",
                    "green_y",
                    "blue_x",
                    "blue_y",
                    "white_point_x",
                    "white_point_y",
                    "min_luminance",
                    "max_luminance",
                ]
                .map(|key| unit(entry, key));
                if values.iter().all(|value| value.is_some()) {
                    let [red_x, red_y, green_x, green_y, blue_x, blue_y, white_x, white_y, min_luma, max_luma] =
                        values.map(|value| value.unwrap_or_default());
                    meta.mastering_display = format!(
                        "G({green_x},{green_y})B({blue_x},{blue_y})R({red_x},{red_y})WP({white_x},{white_y})L({max_luma},{min_luma})"
                    );
                }
                meta.peak_luminance = entry["max_luminance"]
                    .as_str()
                    .and_then(rational_to_f64)
                    .unwrap_or(0.0);
            }
            "Content light level metadata" => {
                meta.max_cll = entry["max_content"].as_u64().unwrap_or(0) as u32;
                meta.max_fall = entry["max_average"].as_u64().unwrap_or(0) as u32;
            }
            _ => {}
        }
    }
    meta
}

fn rational_to_f64(value: &str) -> Option<f64> {
    let (numerator, denominator) = value.split_once('/')?;
    let numerator: f64 = numerator.trim().parse().ok()?;
    let denominator: f64 = denominator.trim().parse().ok().filter(|value| *value != 0.0)?;
    Some(numerator / denominator)
}

/// 在 ffprobe 的三态之外补一个“疑似 HDR”态。未标注/错标的 HLG（电视导出、部分相机、
/// HDR 信号只写在容器 colr 里）只凭 color_transfer 会被判成 SDR，然后静默产出
/// 发灰偏暗的片子。这里只负责标记，具体按什么解释交给用户确认。
fn detect_hdr_signal(video: &Value, hdr_mode: &str, meta: &HdrMetadata) -> String {
    if hdr_mode != "sdr" {
        return hdr_mode.to_string();
    }
    if !matches!(
        video["color_transfer"].as_str().unwrap_or(""),
        "" | "unknown" | "unspecified"
    ) {
        // trc 明确写着 bt709 之类：按 SDR 处理，错标交给用户手动覆盖，避免误伤普通素材。
        return "sdr".into();
    }
    let bit_depth = detect_bit_depth(video, video["pix_fmt"].as_str().unwrap_or(""));
    let wide_gamut = mentions_bt2020(video);
    if (meta.peak_luminance >= 300.0 || meta.max_cll > 0) && (wide_gamut || bit_depth >= 10) {
        return "hdr10_suspect".into();
    }
    if wide_gamut && bit_depth >= 10 {
        // 未标注的宽色域 10-bit 素材绝大多数是消费设备录的 HLG。
        return "hlg_suspect".into();
    }
    "sdr".into()
}

/// 把 signalstats 的 YMAX 换算成归一化编码域峰值（1.0 = HLG/PQ 的码值满量程）。
fn coded_peak_ratio(ymax: f64, bit_depth: u32, full_range: bool) -> f64 {
    let steps = if bit_depth >= 12 {
        4096.0
    } else if bit_depth >= 10 {
        1024.0
    } else {
        256.0
    };
    let black = if full_range { 0.0 } else { steps / 16.0 };
    let white = if full_range {
        steps - 1.0
    } else {
        steps * 235.0 / 256.0
    };
    ((ymax - black) / (white - black)).clamp(0.0, 4.0)
}

/// 从 signalstats 的日志输出里取某个统计量的最大值。`metadata=print` 不带 `file=`
/// 时通过 av_log 打到 stderr，避免把 Windows 绝对路径塞进滤镜图（冒号转义会炸）。
fn max_signalstat(output: &[u8], key: &str) -> Option<f64> {
    let text = String::from_utf8_lossy(output);
    let marker = format!("lavfi.signalstats.{key}=");
    text.lines()
        .filter_map(|line| line.split_once(&marker))
        .filter_map(|(_, value)| {
            value
                .trim()
                .split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-')
                .next()
                .and_then(|head| head.parse::<f64>().ok())
        })
        .fold(None, |acc: Option<f64>, value| {
            Some(acc.map_or(value, |acc: f64| acc.max(value)))
        })
}

/// 抽取最多五个关键帧；无法完成抽样时由调用方保守地压缩高光。
fn sample_coded_peak_ratio(path: &Path, bit_depth: u32, full_range: bool, duration: f64, cancel: &AtomicBool) -> Option<f64> {
    if !filter_available("signalstats") {
        return None;
    }
    let positions: &[f64] = if duration.is_finite() && duration > 0.0 {
        &[0.0, 0.25, 0.5, 0.75, 0.95]
    } else {
        return None;
    };
    let mut peak: f64 = 0.0;
    for fraction in positions {
        if cancel.load(Ordering::Relaxed) { return None; }
        let seek = format!("{:.3}", duration * fraction);
        let mut child = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(["-hide_banner", "-loglevel", "info", "-ss", &seek, "-noaccurate_seek", "-skip_frame", "nokey", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-an", "-frames:v", "1", "-vf", "signalstats,metadata=print", "-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn().ok()?;
        let started = Instant::now();
        loop {
            if cancel.load(Ordering::Relaxed) || started.elapsed() >= Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(_) => { let _ = child.kill(); let _ = child.wait(); return None; }
            }
        }
        let output = child.wait_with_output().ok()?;
        if !output.status.success() { return None; }
        let ymax = max_signalstat(&output.stderr, "YMAX")?;
        peak = peak.max(coded_peak_ratio(ymax, bit_depth, full_range));
        if peak >= 0.80 { break; }
    }
    Some(peak)
}

fn detect_hdr_mode(video: &Value) -> String {
    let text = video.to_string().to_ascii_lowercase();
    if text.contains("dovi configuration record")
        || text.contains("dv_profile")
        || matches!(video["codec_tag_string"].as_str(), Some("dvhe" | "dvh1"))
    {
        "dolby_vision".into()
    } else {
        match video["color_transfer"].as_str().unwrap_or("") {
            "arib-std-b67" => "hlg".into(),
            "smpte2084" => "hdr10".into(),
            _ => "sdr".into(),
        }
    }
}

fn detect_bit_depth(video: &Value, pixel_format: &str) -> u32 {
    video["bits_per_raw_sample"]
        .as_str()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| {
            if pixel_format.contains("10") {
                10
            } else if pixel_format.contains("12") {
                12
            } else {
                8
            }
        })
}

fn detect_chroma(pixel_format: &str) -> String {
    if pixel_format.contains("444") {
        "444".into()
    } else if pixel_format.contains("422") {
        "422".into()
    } else {
        "420".into()
    }
}

fn detect_alpha_pixel_format(pixel_format: &str) -> bool {
    let value = pixel_format.to_ascii_lowercase();
    value.starts_with("yuva")
        || value.starts_with("ayuv")
        || value.starts_with("gbrap")
        || value.starts_with("ya")
        || value.contains("rgba")
        || value.contains("argb")
        || value.contains("bgra")
        || value.contains("abgr")
        || value.contains("grayalpha")
}

fn parse_progress(line: &str, duration: f64) -> Option<u8> {
    if duration <= 0.0 {
        return None;
    }
    let time_index = line.find("time=")?;
    let value = line.get(time_index + 5..)?.split_whitespace().next()?;
    let mut parts = value.split(':');
    let hours = parts.next()?.parse::<f64>().ok()?;
    let minutes = parts.next()?.parse::<f64>().ok()?;
    let seconds = parts.next()?.parse::<f64>().ok()?;
    let current = hours * 3600.0 + minutes * 60.0 + seconds;
    Some(((current / duration) * 100.0).clamp(0.0, 99.0) as u8)
}

fn resolve_tool(name: &str) -> OsString {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(parent) = current_exe.parent() {
            let sibling = parent.join(&exe_name);
            if sibling.exists() {
                return sibling.into_os_string();
            }
            let internal = parent.join("_internal").join(&exe_name);
            if internal.exists() {
                return internal.into_os_string();
            }
        }
    }
    OsString::from(name)
}

fn command_exists(name: &str) -> bool {
    command_with_hidden_window(OsString::from(name))
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn command_with_hidden_window(program: OsString) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.contains(' ') {
                format!("\"{arg}\"")
            } else {
                arg.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crf_default_migrates_once_and_preserves_saved_presets() {
        let defaults = default_presets();
        assert_eq!(defaults[0].id, DEFAULT_PRESET_ID);
        let mut old = defaults.into_iter().find(|p| p.id == "h265-source-30").unwrap();
        old.defaults_version = 1;
        old.output_mode = "single_folder".into();
        old.output_dir = "exports".into();
        old.keep_times = false;
        old.hardware = "cpu".into();
        old.resolution_mode = "short_edge".into();
        old.output_container = "mov".into();
        old.lut_enabled = true;
        old.lut_name = "old.cube".into();
        old.group_id = PresetGroup::Hdr;
        let mut custom = preset_with_defaults("mine", "My preset", "h264", "_mine");
        custom.defaults_version = 0;
        custom.output_container = "source".into();
        custom.extra.insert("userMetadata".into(), serde_json::json!(42));
        let mut library = vec![custom, old];
        let mut expected = library.clone();
        for preset in &mut expected { preset.defaults_version = PRESET_DEFAULTS_VERSION; }

        migrate_preset_defaults(&mut library);
        let first = &library[0];
        assert_eq!(first.id, DEFAULT_PRESET_ID);
        assert_eq!((first.codec.as_str(), first.bitrate_mode.as_str(), first.crf), ("h265", "crf", 23));
        assert_eq!(first.resolution_mode, "source");
        assert_eq!(first.output_container, "recommended");
        assert_eq!(first.output_mode, "single_folder");
        assert_eq!(first.output_dir, "exports");
        assert_eq!(first.hardware, "cpu");
        assert!(!first.keep_times && !first.lut_enabled && first.lut_name.is_empty());
        assert_eq!(serde_json::to_value(&library[1..]).unwrap(), serde_json::to_value(&expected).unwrap());

        // Deletion writes only the remaining rows to presets.json.
        let saved = serde_json::to_vec(&library[1..]).unwrap();
        let mut reopened: Vec<Preset> = serde_json::from_slice(&saved).unwrap();
        migrate_preset_defaults(&mut reopened);
        assert_eq!(reopened.len(), 2);
        assert_eq!(reopened[0].id, "mine");
        reopened.clear();
        migrate_preset_defaults(&mut reopened);
        assert!(reopened.is_empty());
    }

    #[test]
    fn ordered_presets_preserve_parameters_and_reject_stale_entries() {
        let source = vec![
            preset_with_defaults("first", "First", "h264", "_1"),
            preset_with_defaults("second", "Second", "av1", "_2"),
        ];
        let entry = |id: &str, group_id| PresetOrderEntry { id: id.into(), group_id };
        let ordered = ordered_presets(source.clone(), vec![
            entry("second", PresetGroup::Editing), entry("first", PresetGroup::Auto)
        ]).unwrap();
        assert_eq!(ordered[0].id, "second");
        assert_eq!(ordered[0].group_id, PresetGroup::Editing);
        assert_eq!(ordered[0].codec, source[1].codec);
        assert_eq!(ordered[1].suffix, source[0].suffix);
        assert!(ordered_presets(source, vec![
            entry("first", PresetGroup::Common), entry("first", PresetGroup::Hdr)
        ]).is_err());
    }

    #[test]
    fn recommended_container_and_lossless_edit_follow_source_rules() {
        let mut item = QueueItem {
            source: "chapter.MKV".into(),
            duration: 9.0,
            edits: Some(MediaEdits { trim_start: 1.0, trim_end: 4.0, ..Default::default() }),
            ..QueueItem::default()
        };
        for codec in ["h265", "h264", "av1"] {
            let mut preset = preset_with_defaults("demo", "", codec, "");
            assert_eq!(output_extension(&item, &preset), "mp4");
            preset.output_container = "source".into();
            assert_eq!(output_extension(&item, &preset), "mkv");
        }
        let mut copy = preset_with_defaults("copy", "", "copy", "");
        copy.output_container = "mov".into();
        copy.hdr_mode = "dolby_vision".into();
        copy.lut_enabled = true;
        copy.bitrate_mode = "target_size".into();
        assert!(!uses_target_size(&copy));
        assert_eq!(output_extension(&item, &copy), "mkv");
        assert!(validate_job(&EncodeJob { item: item.clone(), preset: copy.clone() }).is_ok());
        let args = build_ffmpeg_args_with_sequence(
            &item, &copy, Path::new("out.mkv"), Some(Path::new("stack.ffconcat")),
        ).join(" ");
        assert!(args.contains("-ss 1.000000 -f concat -safe 0 -i stack.ffconcat -t 3.000000"));
        assert!(args.contains("-c copy"));
        assert!(!args.contains("-vf") && !args.contains("-r ") && !args.contains("-b:"));
        item.media_kind = "sequence".into();
        assert!(validate_job(&EncodeJob { item, preset: copy }).is_err());
    }

    #[test]
    fn portable_config_migration_copies_nested_luts_and_rewrites_references() {
        let root = std::env::temp_dir().join(format!("vsc-portable-migrate-{}", Uuid::new_v4()));
        let exe_dir = root.join("app");
        let legacy_dir = root.join("legacy");
        let legacy_lut = legacy_dir.join("luts").join("nested").join("film.cube");
        fs::create_dir_all(legacy_lut.parent().unwrap()).unwrap();
        fs::write(&legacy_lut, "TITLE \"Film\"").unwrap();
        let mut preset = default_presets().into_iter().next().unwrap();
        preset.lut_enabled = true;
        preset.lut_name = legacy_lut.to_string_lossy().to_string();
        write_presets(&legacy_dir.join("presets.json"), &[preset]).unwrap();
        let mut legacy_preferences = AppPreferences::default();
        legacy_preferences.default_output_dir = "legacy-output".into();
        write_preferences(&legacy_dir.join("preferences.json"), &legacy_preferences).unwrap();

        initialize_portable_config(&exe_dir.join("config"), &legacy_dir, &exe_dir).unwrap();

        let copied = exe_dir
            .join("config")
            .join("luts")
            .join("nested")
            .join("film.cube");
        assert!(copied.is_file());
        let migrated = read_presets(&exe_dir.join("config").join("presets.json")).unwrap();
        assert_eq!(migrated.len(), 1);
        assert_eq!(migrated[0].lut_name, "config/luts/nested/film.cube");
        assert_eq!(
            resolve_stored_lut_path(&exe_dir, &migrated[0].lut_name),
            copied
        );
        assert_eq!(
            read_preferences(&exe_dir.join("config").join("preferences.json")).unwrap(),
            Some(legacy_preferences)
        );
        assert!(
            legacy_lut.is_file(),
            "migration must not delete legacy data"
        );
        let staging_leftovers = fs::read_dir(&exe_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".config.vsc-staging-")
            })
            .count();
        assert_eq!(
            staging_leftovers, 0,
            "successful migration must clean staging"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn existing_portable_config_wins_without_overwriting_legacy_data() {
        let root = std::env::temp_dir().join(format!("vsc-portable-existing-{}", Uuid::new_v4()));
        let exe_dir = root.join("app");
        let portable = exe_dir.join("config");
        let legacy_dir = root.join("legacy");
        fs::create_dir_all(&portable).unwrap();
        fs::create_dir_all(&legacy_dir).unwrap();
        let mut portable_preset = default_presets().into_iter().next().unwrap();
        portable_preset.name = "便携版本".into();
        let mut legacy_preset = portable_preset.clone();
        legacy_preset.name = "旧版本".into();
        write_presets(&portable.join("presets.json"), &[portable_preset]).unwrap();
        write_presets(&legacy_dir.join("presets.json"), &[legacy_preset]).unwrap();

        initialize_portable_config(&portable, &legacy_dir, &exe_dir).unwrap();
        let loaded = read_presets(&portable.join("presets.json")).unwrap();
        assert_eq!(loaded[0].name, "便携版本");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_portable_migration_removes_staging_and_can_retry() {
        let root = std::env::temp_dir().join(format!("vsc-portable-failure-{}", Uuid::new_v4()));
        let exe_dir = root.join("app");
        let config = exe_dir.join("config");
        let legacy_dir = root.join("legacy");
        let legacy_lut = legacy_dir.join("luts").join("nested").join("film.cube");
        fs::create_dir_all(legacy_lut.parent().unwrap()).unwrap();
        fs::write(&legacy_lut, "TITLE \"Film\"").unwrap();
        write_presets(&legacy_dir.join("presets.json"), &default_presets()).unwrap();

        let failed = initialize_portable_config_internal(&config, &legacy_dir, &exe_dir, true);
        assert!(failed.is_err());
        assert!(
            !config.exists(),
            "failed migration must not publish final config"
        );
        let staging_leftovers = fs::read_dir(&exe_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".config.vsc-staging-")
            })
            .count();
        assert_eq!(staging_leftovers, 0, "failed migration must clean staging");

        initialize_portable_config(&config, &legacy_dir, &exe_dir).unwrap();
        assert!(
            config.is_dir(),
            "migration should be retryable after failure"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn atomic_replacement_restores_old_config_after_simulated_failure() {
        let root = std::env::temp_dir().join(format!("vsc-atomic-config-{}", Uuid::new_v4()));
        let path = root.join("preferences.json");
        let temporary = root.join(".preferences.json.vsc-tmp-test");
        fs::create_dir_all(&root).unwrap();
        fs::write(&path, "old config").unwrap();
        fs::write(&temporary, "new config").unwrap();

        let result = replace_file_with_backup(&path, &temporary, true);
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old config");
        assert!(!temporary.exists());
        let backups = fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("vsc-backup-"))
            .count();
        assert_eq!(backups, 0, "restored replacement must clean backup");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preference_fallback_is_persisted_then_portable_value_wins() {
        let root =
            std::env::temp_dir().join(format!("vsc-portable-preferences-{}", Uuid::new_v4()));
        let path = root.join("config").join("preferences.json");
        assert_eq!(read_preferences(&path).unwrap(), None);

        let fallback = AppPreferences::default();
        write_preferences(&path, &fallback).unwrap();
        assert_eq!(read_preferences(&path).unwrap(), Some(fallback.clone()));

        let mut portable = fallback;
        portable.default_output_dir = "D:/Portable Output".into();
        portable.default_sequence_fps = 23.976;
        write_preferences(&path, &portable).unwrap();
        assert_eq!(read_preferences(&path).unwrap(), Some(portable));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn lut_storage_is_relative_and_resolves_against_executable_dir() {
        let root = std::env::temp_dir().join(format!("vsc-portable-lut-{}", Uuid::new_v4()));
        let exe_dir = root.join("app");
        let target = exe_dir.join("config").join("luts").join("grade.cube");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "TITLE \"Grade\"").unwrap();

        let stored = normalize_lut_storage_path(&exe_dir, &target);
        assert_eq!(stored, "config/luts/grade.cube");
        assert_eq!(resolve_stored_lut_path(&exe_dir, &stored), target);

        #[cfg(windows)]
        {
            let other_drive = PathBuf::from(r"D:\lut\grade.cube");
            assert_eq!(
                normalize_lut_storage_path(Path::new(r"C:\app"), &other_drive),
                r"D:\lut\grade.cube"
            );
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn relative_lut_filter_resolves_imported_file_for_encoding() {
        let root = std::env::temp_dir().join(format!("vsc-portable-lut-filter-{}", Uuid::new_v4()));
        let exe_dir = root.join("app");
        let lut_path = exe_dir.join("config").join("luts").join("imported.cube");
        fs::create_dir_all(lut_path.parent().unwrap()).unwrap();
        fs::write(&lut_path, "TITLE \"Imported\"").unwrap();
        let stored = normalize_lut_storage_path(&exe_dir, &lut_path);
        let mut preset = preset_with_defaults("lut-relative", "LUT", "h264", "_lut");
        preset.lut_enabled = true;
        preset.lut_name = stored;
        let item = QueueItem {
            id: "lut-item".into(),
            source: "input.mp4".into(),
            file_name: "input.mp4".into(),
            codec: "H264".into(),
            width: 320,
            height: 180,
            fps: "24 fps".into(),
            bitrate: 1_000_000,
            duration: 1.0,
            size_bytes: 100,
            thumbnail: String::new(),
            has_alpha: false,
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 0,
            subtitle_tracks: 0,
            preset_id: preset.id.clone(),
            selected: true,
            output: String::new(),
            status: "就绪".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };
        let filter = video_filter_with_exe_dir(&item, &preset, &exe_dir).unwrap();
        assert!(filter.contains("lut3d=file='"));
        assert!(filter.contains("config/luts/imported.cube"));
        assert!(resolve_stored_lut_path(&exe_dir, &preset.lut_name).is_file());

        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn preserve_times_restores_creation_and_modification_dates() {
        let root = std::env::temp_dir().join(format!("vsc-time-preservation-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source video.mp4");
        let output = root.join("encoded video.mp4");
        fs::write(&source, "source").unwrap();
        fs::write(&output, "output").unwrap();

        let source_created = UNIX_EPOCH + std::time::Duration::from_secs(1_650_000_000);
        let source_modified = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        set_windows_creation_time(&source, source_created).unwrap();
        set_file_mtime(&source, FileTime::from_system_time(source_modified)).unwrap();

        preserve_times(&source, &output).unwrap();

        let source_metadata = fs::metadata(&source).unwrap();
        let output_metadata = fs::metadata(&output).unwrap();
        assert!(system_times_match(
            source_metadata.created().unwrap(),
            output_metadata.created().unwrap()
        ));
        assert!(system_times_match(
            source_metadata.modified().unwrap(),
            output_metadata.modified().unwrap()
        ));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn probe_and_encode_h264_h265_smoke() {
        let root = std::env::temp_dir().join(format!("vsc-smoke-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let sample = root.join("sample.mp4");
        let sample_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000",
                "-t",
                "1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&sample)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(sample_status.success(), "failed to create sample video");

        let original_modified = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        set_file_mtime(&sample, FileTime::from_system_time(original_modified)).unwrap();
        #[cfg(windows)]
        {
            let original_created = UNIX_EPOCH + std::time::Duration::from_secs(1_650_000_000);
            set_windows_creation_time(&sample, original_created).unwrap();
        }

        let item = probe_video(&sample, "h264-source-30").unwrap();
        assert_eq!(item.width, 320);
        assert_eq!(item.height, 180);
        assert!(item.duration > 0.0);
        assert!(item.thumbnail.starts_with("data:image/jpeg;base64,"));

        for codec in ["h264", "h265"] {
            let mut preset = default_presets()
                .into_iter()
                .find(|preset| preset.codec == codec)
                .unwrap();
            preset.hardware = "cpu".into();
            preset.output_mode = "single_folder".into();
            preset.output_dir = root.join(codec).to_string_lossy().to_string();
            let output = build_output_path(&item, &preset);
            fs::create_dir_all(output.parent().unwrap()).unwrap();
            let args = build_ffmpeg_args(&item, &preset, &output);
            let status = command_with_hidden_window(resolve_tool("ffmpeg"))
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "{codec} encode failed");
            assert!(output.exists(), "{codec} output missing");
            assert!(output.metadata().unwrap().len() > 0, "{codec} output empty");
            preserve_times(&sample, &output).unwrap();
            verify_preserved_times(&sample, &output).unwrap();
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_args_cover_reserved_features() {
        let item = QueueItem {
            id: "item".into(),
            source: "input.mp4".into(),
            file_name: "input.mp4".into(),
            codec: "H264".into(),
            width: 3840,
            height: 2160,
            fps: "24 fps".into(),
            bitrate: 40_000_000,
            duration: 10.0,
            size_bytes: 10,
            thumbnail: String::new(),
            has_alpha: false,
            is_panorama: true,
            panorama_tagged: true,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 1,
            subtitle_tracks: 0,
            preset_id: "preset".into(),
            selected: true,
            output: String::new(),
            status: "等待中".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };

        let mut av1 = preset_with_defaults("av1", "AV1", "av1", "_av1");
        av1.resolution_mode = "short_edge".into();
        av1.short_edge = 1080;
        av1.bit_depth = "10".into();
        av1.chroma = "420".into();
        let av1_args = build_ffmpeg_args(&item, &av1, Path::new("out.mp4")).join(" ");
        assert!(av1_args.contains("-progress pipe:2 -nostats"));
        assert!(av1_args.contains("libaom-av1") || av1_args.contains("av1_nvenc"));
        assert!(av1_args.contains("-vf"));
        assert!(av1_args.contains("scale="));
        assert!(av1_args.contains("yuv420p10le"));
        assert!(av1_args.contains("projection=equirectangular"));

        let source_preset = preset_with_defaults("source", "跟随源视频", "h265", "_source");
        assert_eq!(source_preset.bit_depth, "source");
        assert_eq!(source_preset.chroma, "source");
        assert_eq!(source_preset.alpha_background, "checkerboard");
        let mut legacy_json = serde_json::to_value(&source_preset).unwrap();
        legacy_json["bitDepth"] = Value::from(10);
        legacy_json
            .as_object_mut()
            .unwrap()
            .remove("alphaBackground");
        let migrated: Preset = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(migrated.bit_depth, "10");
        assert_eq!(migrated.alpha_background, "checkerboard");
        assert_eq!(pixel_format(&item, &source_preset), "yuv420p");
        let mut ten_bit_422_item = item.clone();
        ten_bit_422_item.bit_depth = 10;
        ten_bit_422_item.chroma = "422".into();
        assert_eq!(
            pixel_format(&ten_bit_422_item, &source_preset),
            "yuv422p10le"
        );
        assert_eq!(video_encoder(&ten_bit_422_item, &source_preset), "libx265");

        let mut hlg = av1.clone();
        hlg.color_space = "rec2020".into();
        hlg.hdr_mode = "hlg".into();
        assert!(validate_preset(&hlg).is_ok());
        let hlg_args = build_ffmpeg_args(&item, &hlg, Path::new("hlg.mp4")).join(" ");
        assert!(hlg_args.contains("arib-std-b67"));
        assert!(hlg_args.contains("zscale="));

        let mut prores = preset_with_defaults("prores", "ProRes", "prores", "_prores");
        prores.chroma = "422".into();
        assert_eq!(output_extension(&item, &prores), "mp4");
        prores.output_container = "mov".into();
        let output = build_output_path(&item, &prores);
        let prores_args = build_ffmpeg_args(&item, &prores, &output).join(" ");
        assert!(output.ends_with("input_prores.mov"));
        assert!(prores_args.contains("prores_ks"));
        assert!(prores_args.contains("-profile:v 1"));
        assert!(prores_args.contains("yuv422p10le"));

        let lut_root = std::env::temp_dir().join(format!("vsc-arg-lut-{}", Uuid::new_v4()));
        fs::create_dir_all(&lut_root).unwrap();
        let lut_path = lut_root.join("Cine Grade, Soft.cube");
        fs::write(&lut_path, "TITLE \"Look\"").unwrap();
        let mut lut = preset_with_defaults("lut", "LUT", "h264", "_lut");
        lut.lut_enabled = true;
        lut.lut_name = lut_path.to_string_lossy().to_string();
        lut.lut_intensity = 35;
        let lut_args = video_filter(&item, &lut).unwrap();
        assert!(lut_args.contains("split=2"));
        assert!(lut_args.contains("blend=all_expr"));
        assert!(lut_args.contains("Cine Grade\\, Soft.cube"));

        let mut dovi_item = item.clone();
        dovi_item.hdr_mode = "dolby_vision".into();
        let mut dovi = preset_with_defaults("dovi", "Dolby Vision 保留", "h265", "_dovi");
        dovi.hdr_mode = "dolby_vision".into();
        dovi.resolution_mode = "source".into();
        let dovi_job = EncodeJob {
            item: dovi_item.clone(),
            preset: dovi.clone(),
        };
        assert!(validate_job(&dovi_job).is_ok());
        let dovi_args = build_ffmpeg_args(&dovi_item, &dovi, Path::new("dovi.mp4")).join(" ");
        assert!(dovi_args.contains("-c:v copy"));
        assert!(dovi_args.contains("-tag:v hvc1"));
        assert!(!dovi_args.contains("-vf"));
        let mut non_dovi_item = dovi_item;
        non_dovi_item.hdr_mode = "hdr10".into();
        assert!(validate_job(&EncodeJob {
            item: non_dovi_item,
            preset: dovi
        })
        .is_err());
        let _ = fs::remove_dir_all(lut_root);
    }

    #[test]
    fn build_args_honor_target_fps() {
        let item = QueueItem {
            id: "fps-item".into(),
            source: "input.mp4".into(),
            file_name: "input.mp4".into(),
            codec: "H264".into(),
            width: 1920,
            height: 1080,
            fps: "29.97 fps".into(),
            bitrate: 20_000_000,
            duration: 10.0,
            size_bytes: 10,
            thumbnail: String::new(),
            has_alpha: false,
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 0,
            subtitle_tracks: 0,
            preset_id: "preset".into(),
            selected: true,
            output: String::new(),
            status: "等待中".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };

        // 默认“保持原帧率”不输出 -r
        let source_preset = preset_with_defaults("fps-source", "保持原帧率", "h264", "_fps");
        assert_eq!(source_preset.fps_mode, "source");
        let args = build_ffmpeg_args(&item, &source_preset, Path::new("out.mp4")).join(" ");
        assert!(!args.contains(" -r "), "source fps must not add -r: {args}");

        // 常见帧率选项写入 -r
        let mut preset = preset_with_defaults("fps-preset", "常见帧率", "h264", "_fps");
        preset.fps_mode = "preset".into();
        preset.fps_value = 25.0;
        assert!(validate_preset(&preset).is_ok());
        let args = build_ffmpeg_args(&item, &preset, Path::new("out.mp4")).join(" ");
        assert!(args.contains("-r 25"), "expected -r 25: {args}");

        // 自定义帧率支持小数，如 29.97
        let mut custom = preset.clone();
        custom.fps_mode = "custom".into();
        custom.fps_value = 29.97;
        let args = build_ffmpeg_args(&item, &custom, Path::new("out.mp4")).join(" ");
        assert!(args.contains("-r 29.970"), "expected -r 29.970: {args}");

        // Alpha 遮罩路径同样应用目标帧率
        let mut alpha_item = item.clone();
        alpha_item.has_alpha = true;
        let alpha_args = build_alpha_ffmpeg_args_with_sequence(
            &alpha_item,
            &custom,
            Path::new("mask.mp4"),
            None,
        )
        .join(" ");
        assert!(alpha_args.contains("-r 29.970"), "alpha path: {alpha_args}");

        // 杜比视界 stream copy 不能改帧率，即使设置了目标帧率也不写 -r
        let mut dovi_item = item.clone();
        dovi_item.hdr_mode = "dolby_vision".into();
        let mut dovi = preset_with_defaults("fps-dovi", "杜比保留", "h265", "_dovi");
        dovi.hdr_mode = "dolby_vision".into();
        dovi.fps_mode = "preset".into();
        dovi.fps_value = 24.0;
        let args = build_ffmpeg_args(&dovi_item, &dovi, Path::new("dovi.mp4")).join(" ");
        assert!(args.contains("-c:v copy"));
        assert!(
            !args.contains(" -r "),
            "dolby vision must not add -r: {args}"
        );

        // 校验：未知帧率模式或非正数目标帧率会被拒绝
        let mut invalid = preset.clone();
        invalid.fps_mode = "telecine".into();
        assert!(validate_preset(&invalid).is_err());
        invalid.fps_mode = "custom".into();
        invalid.fps_value = 0.0;
        assert!(validate_preset(&invalid).is_err());
    }

    #[test]
    fn alpha_detection_and_background_filters_cover_common_formats() {
        for pixel_format in [
            "rgba",
            "argb",
            "bgra64le",
            "abgr",
            "yuva420p",
            "yuva444p10le",
            "gbrap12le",
            "ya8",
            "grayalpha",
        ] {
            assert!(detect_alpha_pixel_format(pixel_format), "{pixel_format}");
        }
        for pixel_format in ["yuv420p", "yuv422p10le", "gbrp", "gray"] {
            assert!(!detect_alpha_pixel_format(pixel_format), "{pixel_format}");
        }

        let mut item = QueueItem {
            id: "alpha-item".into(),
            source: "input.png".into(),
            file_name: "input.png".into(),
            codec: "PNG".into(),
            width: 320,
            height: 180,
            fps: "24 fps".into(),
            bitrate: 1_000_000,
            duration: 1.0,
            size_bytes: 10,
            thumbnail: String::new(),
            has_alpha: true,
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 0,
            subtitle_tracks: 0,
            preset_id: "alpha".into(),
            selected: true,
            output: String::new(),
            status: "就绪".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };
        let mut preset = preset_with_defaults("alpha", "Alpha", "h264", "_alpha");
        for (background, expected) in [("checkerboard", "192"), ("black", "0"), ("white", "255")] {
            preset.alpha_background = background.into();
            let filter = video_filter(&item, &preset).unwrap();
            assert!(filter.contains("format=rgba"));
            assert!(filter.contains("alpha(X,Y)"));
            assert!(filter.contains(expected), "{background}: {filter}");
        }
        item.has_alpha = false;
        assert!(!video_filter(&item, &preset)
            .unwrap_or_default()
            .contains("alpha(X,Y)"));
    }

    #[test]
    fn encode_hlg_hdr10_and_h265_422_outputs() {
        let root = std::env::temp_dir().join(format!("vsc-hdr-matrix-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let sample = root.join("bt709-source.mp4");
        let sample_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=24",
                "-t",
                "0.4",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-colorspace",
                "bt709",
            ])
            .arg(&sample)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            sample_status.success(),
            "failed to create HDR matrix source"
        );
        let item = probe_video(&sample, "hdr-matrix").unwrap();

        for (mode, expected_transfer) in [("hlg", "arib-std-b67"), ("hdr10", "smpte2084")] {
            let mut preset = preset_with_defaults(mode, mode, "h265", &format!("_{mode}"));
            preset.hardware = "cpu".into();
            preset.output_mode = "single_folder".into();
            preset.output_dir = root.join(mode).to_string_lossy().to_string();
            preset.bitrate_mode = "target_mbps".into();
            preset.target_bitrate_mbps = 1.0;
            preset.bit_depth = "10".into();
            preset.chroma = "420".into();
            preset.color_space = "rec2020".into();
            preset.hdr_mode = mode.into();
            fs::create_dir_all(&preset.output_dir).unwrap();
            let output = build_output_path(&item, &preset);
            let encode_output = command_with_hidden_window(resolve_tool("ffmpeg"))
                .args(build_ffmpeg_args(&item, &preset, &output))
                .stdout(Stdio::null())
                .output()
                .unwrap();
            assert!(
                encode_output.status.success(),
                "{mode} encode failed: {}",
                String::from_utf8_lossy(&encode_output.stderr)
            );
            let stream = probe_output_stream(&output);
            assert_eq!(stream["codec_name"], "hevc");
            assert_eq!(stream["pix_fmt"], "yuv420p10le");
            assert_eq!(stream["color_transfer"], expected_transfer);
            assert_eq!(stream["color_primaries"], "bt2020");
        }

        let mut h265_422 = preset_with_defaults("h265-422", "H.265 4:2:2", "h265", "_422");
        h265_422.hardware = "cpu".into();
        h265_422.output_mode = "single_folder".into();
        h265_422.output_dir = root.join("h265-422").to_string_lossy().to_string();
        h265_422.bit_depth = "10".into();
        h265_422.chroma = "422".into();
        fs::create_dir_all(&h265_422.output_dir).unwrap();
        let output_422 = build_output_path(&item, &h265_422);
        let status_422 = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &h265_422, &output_422))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status_422.success(), "H.265 4:2:2 encode failed");
        assert_eq!(probe_output_stream(&output_422)["pix_fmt"], "yuv422p10le");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn lut_helpers_filter_and_deduplicate_paths() {
        let root = std::env::temp_dir().join(format!("vsc-lut-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let first = root.join("Look.cube");
        fs::write(&first, "TITLE \"Look\"").unwrap();

        assert!(is_lut(&first));
        assert!(!is_lut(&root.join("notes.txt")));
        assert_eq!(
            unique_child_path(&root, "Look.cube"),
            root.join("Look-1.cube")
        );
        assert_eq!(unique_child_path(&root, "New.cube"), root.join("New.cube"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn collect_media_files_recurses_includes_audio_and_filters_unsupported() {
        let root = std::env::temp_dir().join(format!("vsc-import-{}", Uuid::new_v4()));
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let a = root.join("A.MP4");
        let b = nested.join("b.mov");
        let audio = nested.join("c.WAV");
        let image = nested.join("frame.png");
        let note = nested.join("note.txt");
        fs::write(&a, "").unwrap();
        fs::write(&b, "").unwrap();
        fs::write(&audio, "").unwrap();
        fs::write(&image, "").unwrap();
        fs::write(&note, "").unwrap();

        let files = collect_media_files(vec![
            root.to_string_lossy().to_string(),
            a.to_string_lossy().to_string(),
        ]);
        assert_eq!(files.len(), 3);
        assert!(files.contains(&a));
        assert!(files.contains(&b));
        assert!(files.contains(&audio));
        assert!(!files.contains(&image));
        assert!(!files.contains(&note));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn alpha_progress_reserves_final_range_and_keeps_main_output_path() {
        let main_phase = EncodePhase::Main {
            reserve_alpha: true,
        };
        assert_eq!(phase_progress(0, &main_phase), 0);
        assert_eq!(phase_progress(99, &main_phase), 89);

        let alpha_phase = EncodePhase::Alpha {
            main_output: "D:/encoded/main.mp4".into(),
            alpha_output: "D:/encoded/main_alpha.mp4".into(),
        };
        let samples = [0, 1, 25, 50, 99];
        let mapped: Vec<u8> = samples
            .iter()
            .map(|value| phase_progress(*value, &alpha_phase))
            .collect();
        assert_eq!(mapped, vec![90, 91, 93, 95, 99]);
        assert!(mapped.windows(2).all(|window| window[0] <= window[1]));
        assert_eq!(phase_status(50, &alpha_phase), "生成 Alpha 遮罩 95%");
        let paths = phase_output_paths(Path::new("D:/encoded/.main.partial.mp4"), &alpha_phase);
        assert_eq!(paths.0, "D:/encoded/main.mp4");
        assert_eq!(paths.1.as_deref(), Some("D:/encoded/main_alpha.mp4"));
    }

    #[test]
    fn sequence_frame_selection_groups_suffix_names_and_encodes() {
        let root = std::env::temp_dir().join(format!("vsc-sequence-{}", Uuid::new_v4()));
        let output_dir = root.join("encoded");
        fs::create_dir_all(&root).unwrap();
        let pattern = root.join("shot_%04d_left.png");
        let create_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x36:rate=3",
                "-frames:v",
                "3",
                "-threads",
                "1",
            ])
            .arg(&pattern)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(create_status.success(), "failed to create sequence frames");

        let selected = root.join("shot_0002_left.png");
        let groups = collect_sequence_groups(vec![selected.to_string_lossy().to_string()]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 3);
        let mut item = probe_sequence(&groups[0], "sequence-preset", 24.0).unwrap();
        assert_eq!(item.media_kind, "sequence");
        assert_eq!(item.sequence_pattern, "shot_%04d_left.png");
        assert_eq!(item.sequence_frame_count, 3);
        assert_eq!(item.file_name, "shot_left [1–3].png");
        assert_eq!(item.fps, "24 fps");
        assert!(
            item.sequence_frames.is_empty(),
            "sequence import must not materialize every frame path"
        );
        let wire_value = serde_json::to_value(&item).unwrap();
        assert!(
            wire_value.get("sequenceFrames").is_none(),
            "frame paths must not cross Tauri IPC"
        );
        hydrate_sequence_frames(&mut item).unwrap();
        assert_eq!(item.sequence_frames.len(), 3);

        let mut preset = preset_with_defaults("sequence-preset", "Sequence", "h264", "_encoded");
        preset.hardware = "cpu".into();
        preset.output_mode = "single_folder".into();
        preset.output_dir = output_dir.to_string_lossy().to_string();
        fs::create_dir_all(&output_dir).unwrap();
        let output = build_output_path(&item, &preset);
        assert!(output.ends_with("shot_left_encoded.mp4"));
        let concat = write_sequence_concat_file(&item, &output).unwrap();
        let args = build_ffmpeg_args_with_sequence(&item, &preset, &output, Some(&concat));
        let encode_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(encode_status.success(), "sequence encode failed");
        assert!(output.exists());
        assert!(output.metadata().unwrap().len() > 0);
        let frame_probe = command_with_hidden_window(resolve_tool("ffprobe"))
            .args([
                "-v",
                "error",
                "-count_frames",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=nb_read_frames",
                "-of",
                "default=nokey=1:noprint_wrappers=1",
            ])
            .arg(&output)
            .output()
            .unwrap();
        assert!(frame_probe.status.success());
        assert_eq!(String::from_utf8_lossy(&frame_probe.stdout).trim(), "3");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unique_output_path_avoids_existing_files() {
        let root = std::env::temp_dir().join(format!("vsc-output-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let base = root.join("clip_h265.mp4");
        let first = root.join("clip_h265-1.mp4");
        fs::write(&base, "base").unwrap();
        fs::write(&first, "first").unwrap();

        assert_eq!(unique_output_path(&base), root.join("clip_h265-2.mp4"));
        assert_eq!(
            unique_output_path(&root.join("new.mp4")),
            root.join("new.mp4")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn output_modes_naming_and_panorama_detection_are_predictable() {
        let root = std::env::temp_dir().join(format!("vsc-output-modes-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let mut item = QueueItem {
            id: "output-item".into(),
            source: root.join("源 视频.mp4").to_string_lossy().to_string(),
            file_name: "源 视频.mp4".into(),
            codec: "H264".into(),
            width: 3840,
            height: 1920,
            fps: "30 fps".into(),
            bitrate: 10_000_000,
            duration: 10.0,
            size_bytes: 10,
            thumbnail: String::new(),
            is_panorama: true,
            panorama_tagged: false,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 1,
            subtitle_tracks: 0,
            preset_id: "preset".into(),
            selected: true,
            output: String::new(),
            status: "就绪".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            has_alpha: false,
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };
        let mut preset = preset_with_defaults("preset", "Preset", "h265", "_压缩");
        preset.prefix = "交付_".into();
        assert_eq!(
            build_output_path(&item, &preset),
            root.join("VideoSizeComposer").join("交付_源 视频_压缩.mp4")
        );
        preset.output_mode = "in_place".into();
        preset.naming_mode = "original".into();
        assert_eq!(build_output_path(&item, &preset), root.join("源 视频.mp4"));
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("统一输出").to_string_lossy().to_string();
        assert_eq!(
            build_output_path(&item, &preset),
            root.join("统一输出").join("源 视频.mp4")
        );

        let panorama_json =
            serde_json::json!({"streams":[{"codec_type":"video","width":4096,"height":2048}]});
        assert!(detect_panorama(&panorama_json));
        let ordinary_ultrawide =
            serde_json::json!({"streams":[{"codec_type":"video","width":2390,"height":1000}]});
        assert!(!detect_panorama(&ordinary_ultrawide));
        let tagged_ultrawide = serde_json::json!({
            "streams":[{"codec_type":"video","width":2390,"height":1000}],
            "format":{"tags":{"projection":"equirectangular"}}
        });
        assert!(detect_panorama(&tagged_ultrawide));
        let dovi_json = serde_json::json!({"codec_tag_string":"dvhe","side_data_list":[{"side_data_type":"DOVI configuration record","dv_profile":8}]});
        assert_eq!(detect_hdr_mode(&dovi_json), "dolby_vision");
        item.is_panorama = false;
        assert!(!item.is_panorama);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prores_space_estimate_uses_target_raster_rate_audio_and_margin() {
        let root = std::env::temp_dir().join(format!("vsc-prores-estimate-{}", Uuid::new_v4()));
        let mut item = QueueItem {
            id: "prores-estimate".into(),
            source: root.join("small.mp4").to_string_lossy().to_string(),
            file_name: "small.mp4".into(),
            codec: "H264".into(),
            width: 3840,
            height: 2160,
            fps: "30 fps".into(),
            bitrate: 2_000_000,
            duration: 120.0,
            size_bytes: 20 * 1024 * 1024,
            thumbnail: String::new(),
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 1,
            subtitle_tracks: 0,
            preset_id: "prores-estimate".into(),
            selected: true,
            output: String::new(),
            status: "等待中".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            has_alpha: false,
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };
        let mut preset = preset_with_defaults("prores-estimate", "ProRes", "prores", "_prores");
        preset.resolution_mode = "source".into();
        preset.fps_mode = "source".into();
        item.external_audio = "external.wav".into();
        let estimate = estimated_output_bytes(&item, &preset);
        assert!(
            estimate > item.size_bytes.saturating_mul(2),
            "4K/120s ProRes estimate should exceed source-size multiplier: {estimate}"
        );
        assert!(
            estimate > 8_000_000_000,
            "2.0 bpp/frame estimate should be conservatively above 8 GB"
        );
    }

    #[test]
    fn prores_mov_and_large_frame_safety_arguments_are_scoped() {
        assert_eq!(
            movflags_for_output("prores", "mov", false),
            Some("+use_metadata_tags")
        );
        assert_eq!(
            movflags_for_output("h265", "mov", false),
            Some("+faststart+use_metadata_tags")
        );
        assert_eq!(
            movflags_for_output("prores", "mp4", false),
            Some("+faststart+use_metadata_tags")
        );

        let mut item = QueueItem {
            id: "large-alpha".into(),
            source: "large.mov".into(),
            file_name: "large.mov".into(),
            codec: "PRORES".into(),
            width: 5760,
            height: 2880,
            fps: "30 fps".into(),
            bitrate: 0,
            duration: 1.0,
            size_bytes: 1,
            thumbnail: String::new(),
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 12,
            chroma: "444".into(),
            color_space: "bt2020".into(),
            color_transfer: "smpte2084".into(),
            hdr_mode: "hdr10".into(),
            audio_tracks: 0,
            subtitle_tracks: 0,
            preset_id: "large-alpha".into(),
            selected: true,
            output: String::new(),
            status: "等待中".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            has_alpha: true,
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };
        let mut preset = preset_with_defaults("large-prores", "ProRes", "prores", "_prores");
        preset.hdr_mode = "hdr10".into();
        preset.color_space = "rec2020".into();
        let mut external_audio_item = item.clone();
        external_audio_item.external_audio = "audio.wav".into();
        external_audio_item.is_panorama = true;
        let external_audio_args =
            build_ffmpeg_args(&external_audio_item, &preset, Path::new("large.mov")).join(" ");
        assert!(external_audio_args.contains("-movflags +use_metadata_tags"));
        assert!(!external_audio_args.contains("+faststart"));
        assert!(external_audio_args.contains("projection=equirectangular"));
        let alpha_args = build_alpha_ffmpeg_args_with_sequence(
            &item,
            &preset,
            Path::new("large_alpha.mov"),
            None,
        )
        .join(" ");
        assert!(alpha_args.contains("-movflags +use_metadata_tags"));
        assert!(!alpha_args.contains("+faststart"));
        assert!(should_limit_frame_threads(&item, &preset));
        let mut args = Vec::new();
        append_frame_memory_safety_args(&mut args, &item, &preset);
        assert!(args.windows(2).any(|pair| pair == ["-filter_threads", "1"]));
        assert!(args.windows(2).any(|pair| pair == ["-threads", "2"]));

        item.width = 3840;
        item.height = 2160;
        item.has_alpha = false;
        item.hdr_mode = "sdr".into();
        preset.hdr_mode = "source".into();
        preset.color_space = "source".into();
        assert!(!should_limit_frame_threads(&item, &preset));

        item.width = 1920;
        item.height = 1080;
        item.has_alpha = false;
        item.hdr_mode = "sdr".into();
        preset.hdr_mode = "source".into();
        preset.color_space = "source".into();
        assert!(!should_limit_frame_threads(&item, &preset));
        let mut normal_args = Vec::new();
        append_frame_memory_safety_args(&mut normal_args, &item, &preset);
        assert!(normal_args.is_empty());
    }

    #[test]
    fn spherical_metadata_is_injected_and_verified_on_real_mp4() {
        let root = std::env::temp_dir().join(format!("vsc-panorama-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let output = root.join("panorama.mp4");
        let status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x320:rate=24",
                "-t",
                "0.25",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+use_metadata_tags",
            ])
            .arg(&output)
            .status()
            .unwrap();
        assert!(status.success());

        inject_spherical_metadata(&output).unwrap();
        verify_spherical_metadata(&output).unwrap();
        let probe = command_with_hidden_window(resolve_tool("ffprobe"))
            .args(["-v", "error", "-show_streams", "-print_format", "json"])
            .arg(&output)
            .output()
            .unwrap();
        let json: Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert!(detect_panorama_tagged(&json));
        assert!(json
            .to_string()
            .to_ascii_lowercase()
            .contains("equirectangular"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn spherical_metadata_injection_reads_only_moov_for_large_sparse_media() {
        let root = std::env::temp_dir().join(format!("vsc-panorama-sparse-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.mp4");
        let status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x320:rate=24",
                "-t",
                "0.25",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+use_metadata_tags",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());

        let generated = fs::read(&source).unwrap();
        let boxes = child_boxes(&generated, 0, generated.len());
        let ftyp = boxes
            .iter()
            .find_map(|(info, name)| {
                (name == b"ftyp").then_some(&generated[info.start..info.end()])
            })
            .expect("test MP4 should contain ftyp");
        let moov = boxes
            .iter()
            .find_map(|(info, name)| {
                (name == b"moov").then_some(&generated[info.start..info.end()])
            })
            .expect("test MP4 should contain moov");

        let target = root.join("large-sparse.mp4");
        let mut file = fs::File::create(&target).unwrap();
        file.write_all(ftyp).unwrap();
        const MEDIA_SIZE: u64 = 512 * 1024 * 1024;
        let mdat_start = file.stream_position().unwrap();
        file.write_all(&((MEDIA_SIZE as u32).to_be_bytes()))
            .unwrap();
        file.write_all(b"mdat").unwrap();
        file.set_len(mdat_start + MEDIA_SIZE).unwrap();
        file.seek(SeekFrom::Start(mdat_start + MEDIA_SIZE)).unwrap();
        file.write_all(moov).unwrap();
        file.write_all(&12u32.to_be_bytes()).unwrap();
        file.write_all(b"free").unwrap();
        file.write_all(&[0; 4]).unwrap();
        file.sync_all().unwrap();
        drop(file);

        inject_spherical_metadata(&target).unwrap();
        let (moov_region, mdat_region) = locate_mp4_metadata_boxes(&target).unwrap();
        assert!(moov_region.start > mdat_region.start);
        let injected_moov = read_file_region(&target, moov_region).unwrap();
        assert!(injected_moov.windows(4).any(|window| window == b"st3d"));
        assert!(injected_moov.windows(4).any(|window| window == b"sv3d"));
        assert!(injected_moov.windows(4).any(|window| window == b"uuid"));
        let mut check = fs::File::open(&target).unwrap();
        let target_len = check.metadata().unwrap().len();
        let (free_region, free_name) =
            read_file_box_header(&mut check, moov_region.end(), target_len)
                .unwrap()
                .expect("tail free box should remain after moov");
        assert_eq!(free_name, *b"free");
        assert_eq!(free_region.size, 12);
        check.seek(SeekFrom::Start(free_region.start + 8)).unwrap();
        let mut free_payload = [0u8; 4];
        check.read_exact(&mut free_payload).unwrap();
        assert_eq!(free_payload, [0; 4]);
        assert_eq!(
            target_len,
            ftyp.len() as u64 + MEDIA_SIZE + injected_moov.len() as u64 + 12
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn temporary_output_is_a_same_folder_partial_with_the_final_extension() {
        let final_output = Path::new("D:/Output/clip compressed.mp4");
        let temporary = temporary_output_path(final_output);
        assert_eq!(temporary.parent(), final_output.parent());
        assert_eq!(temporary.extension(), final_output.extension());
        let name = temporary.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with(".clip compressed.vsc-part-"));
        assert!(name.ends_with(".mp4"));
    }

    #[test]
    fn switching_to_serial_drains_running_jobs_before_starting_next() {
        assert!(can_start_job(1, 4, false, false));
        assert!(!can_start_job(3, 1, false, false));
        assert!(!can_start_job(1, 1, false, false));
        assert!(can_start_job(0, 1, false, false));
        assert!(!can_start_job(1, 4, false, true));
        assert!(!can_start_job(1, 4, true, false));
        assert!(can_start_job(0, 4, false, true));
    }

    #[test]
    fn adaptive_capacity_obeys_resources_and_running_workers() {
        let gib = 1024_u64.pow(3);
        assert_eq!(adaptive_limit_for(16, Some(10 * gib), 0), 4);
        assert_eq!(adaptive_limit_for(8, Some(10 * gib), 0), 2);
        assert_eq!(adaptive_limit_for(16, Some(3 * gib), 2), 2);
        assert_eq!(adaptive_limit_for(16, None, 0), 1);
        assert_eq!(adaptive_limit_for(16, Some(4 * gib), 2), 3);
    }

    #[test]
    fn simultaneous_output_reservations_are_distinct_and_released() {
        let root = std::env::temp_dir();
        let stem = format!("vsc-reserve-{}", Uuid::new_v4());
        let base = root.join(format!("{stem}.mp4"));
        let first = ReservedOutput::new(&base);
        let second = ReservedOutput::new(&base);
        assert_eq!(first.0, base);
        assert_eq!(second.0, root.join(format!("{stem}-1.mp4")));
        drop(first);
        assert_eq!(ReservedOutput::new(&base).0, base);
        drop(second);
    }

    #[test]
    fn cancel_encode_marks_only_the_requested_session() {
        let requested_id = format!("cancel-test-{}", Uuid::new_v4());
        let other_id = format!("cancel-test-{}", Uuid::new_v4());
        let requested = Arc::new(EncodeSession { cancel: Arc::new(AtomicBool::new(false)), adaptive: AtomicBool::new(false) });
        let other = Arc::new(EncodeSession { cancel: Arc::new(AtomicBool::new(false)), adaptive: AtomicBool::new(false) });
        {
            let mut sessions = encode_sessions().lock().unwrap();
            sessions.insert(requested_id.clone(), requested.clone());
            sessions.insert(other_id.clone(), other.clone());
        }

        cancel_encode(requested_id.clone()).unwrap();

        assert!(requested.cancel.load(Ordering::Relaxed));
        assert!(!other.cancel.load(Ordering::Relaxed));
        let mut sessions = encode_sessions().lock().unwrap();
        sessions.remove(&requested_id);
        sessions.remove(&other_id);
    }

    #[test]
    fn probe_paths_reports_when_no_supported_video_exists() {
        let root = std::env::temp_dir().join(format!("vsc-empty-import-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("notes.txt"), "not a video").unwrap();

        let error = probe_paths_impl(vec![root.to_string_lossy().to_string()], "preset".into())
            .unwrap_err();
        assert!(error.contains("没有找到支持的媒体文件"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preflight_checks_source_output_and_cleans_write_probe() {
        let root = std::env::temp_dir().join(format!("vsc-preflight-{}", Uuid::new_v4()));
        let source = root.join("source.mp4");
        let output_dir = root.join("输出 folder");
        fs::create_dir_all(&root).unwrap();
        fs::write(&source, "video placeholder").unwrap();
        let mut preset = preset_with_defaults("preflight", "Preflight", "h264", "_out");
        preset.output_mode = "single_folder".into();
        preset.output_dir = output_dir.to_string_lossy().to_string();
        let item = QueueItem {
            id: "preflight-item".into(),
            source: source.to_string_lossy().to_string(),
            file_name: "source.mp4".into(),
            codec: "H264".into(),
            width: 320,
            height: 180,
            fps: "24 fps".into(),
            bitrate: 1_000_000,
            duration: 1.0,
            size_bytes: 1024,
            thumbnail: String::new(),
            is_panorama: false,
            panorama_tagged: false,
            bit_depth: 8,
            chroma: "420".into(),
            color_space: "bt709".into(),
            color_transfer: "bt709".into(),
            hdr_mode: "sdr".into(),
            audio_tracks: 0,
            subtitle_tracks: 0,
            preset_id: preset.id.clone(),
            selected: true,
            output: String::new(),
            status: "就绪".into(),
            progress: 0,
            media_kind: default_media_kind(),
            sequence_pattern: String::new(),
            sequence_start_number: 0,
            sequence_frame_count: 0,
            sequence_fps: default_sequence_fps(),
            sequence_pixel_aspect: default_pixel_aspect(),
            has_alpha: false,
            sequence_frames: Vec::new(),
            export_alpha_mask: false,
            alpha_output: String::new(),
            external_audio: String::new(),
            audio_edit: None,
            audio_visual: default_audio_visual(),
            ..QueueItem::default()
        };
        preflight_jobs(&[EncodeJob { item, preset }]).unwrap();
        assert!(output_dir.is_dir());
        assert!(fs::read_dir(&output_dir).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".vsc-write-test-")));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn encode_with_lut_strength_and_preserve_modified_time() {
        let root = std::env::temp_dir().join(format!("vsc-lut-encode-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let sample = root.join("sample source.mp4");
        let lut = root.join("Cine Grade Soft.cube");
        fs::write(
            &lut,
            "TITLE \"Identity\"\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n0 0 0\n0 0 1\n0 1 0\n0 1 1\n1 0 0\n1 0 1\n1 1 0\n1 1 1\n",
        )
        .unwrap();

        let sample_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=24",
                "-t",
                "0.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&sample)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(sample_status.success(), "failed to create sample video");

        let source_time = FileTime::from_unix_time(1_700_000_000, 0);
        set_file_mtime(&sample, source_time).unwrap();

        let item = probe_video(&sample, "h264-source-30").unwrap();
        let mut preset = preset_with_defaults("h264-lut", "H.264 LUT", "h264", "_lut");
        preset.hardware = "cpu".into();
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("encoded").to_string_lossy().to_string();
        preset.lut_enabled = true;
        preset.lut_name = lut.to_string_lossy().to_string();
        preset.lut_intensity = 50;
        fs::create_dir_all(&preset.output_dir).unwrap();
        let output = build_output_path(&item, &preset);
        let args = build_ffmpeg_args(&item, &preset, &output);
        assert!(args.iter().any(|arg| arg.contains("blend=all_expr")));

        let status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "lut encode failed");
        preserve_times(&sample, &output).unwrap();
        assert_eq!(
            FileTime::from_last_modification_time(&output.metadata().unwrap()),
            source_time
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn encode_av1_10bit_and_prores_422_outputs() {
        let root = std::env::temp_dir().join(format!("vsc-matrix-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let sample = root.join("matrix-source.mp4");
        let sample_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=24",
                "-t",
                "0.4",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&sample)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(sample_status.success(), "failed to create matrix source");

        let item = probe_video(&sample, "av1-1080-10bit").unwrap();
        let mut av1 = preset_with_defaults("av1", "AV1 10bit", "av1", "_av1");
        av1.hardware = "cpu".into();
        av1.output_mode = "single_folder".into();
        av1.output_dir = root.join("av1").to_string_lossy().to_string();
        av1.bitrate_mode = "target_mbps".into();
        av1.target_bitrate_mbps = 1.0;
        av1.bit_depth = "10".into();
        av1.chroma = "420".into();
        fs::create_dir_all(&av1.output_dir).unwrap();
        let av1_output = build_output_path(&item, &av1);
        let av1_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &av1, &av1_output))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(av1_status.success(), "av1 encode failed");
        let av1_stream = probe_output_stream(&av1_output);
        assert_eq!(av1_stream["codec_name"], "av1");
        assert_eq!(av1_stream["pix_fmt"], "yuv420p10le");

        let mut av1_422 = av1.clone();
        av1_422.id = "av1-422".into();
        av1_422.suffix = "_av1_422".into();
        av1_422.output_dir = root.join("av1-422").to_string_lossy().to_string();
        av1_422.chroma = "422".into();
        fs::create_dir_all(&av1_422.output_dir).unwrap();
        let av1_422_output = build_output_path(&item, &av1_422);
        let av1_422_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &av1_422, &av1_422_output))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(av1_422_status.success(), "av1 4:2:2 encode failed");
        assert_eq!(
            probe_output_stream(&av1_422_output)["pix_fmt"],
            "yuv422p10le"
        );

        let mut prores = preset_with_defaults("prores", "ProRes 422", "prores", "_prores");
        prores.output_container = "mov".into();
        prores.output_mode = "single_folder".into();
        prores.output_dir = root.join("prores").to_string_lossy().to_string();
        prores.chroma = "422".into();
        prores.bit_depth = "10".into();
        fs::create_dir_all(&prores.output_dir).unwrap();
        let prores_output = build_output_path(&item, &prores);
        let prores_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &prores, &prores_output))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(prores_status.success(), "prores encode failed");
        let prores_stream = probe_output_stream(&prores_output);
        assert_eq!(prores_stream["codec_name"], "prores");
        assert_eq!(prores_stream["pix_fmt"], "yuv422p10le");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn audio_probe_generates_video_and_wav_outputs() {
        let root = std::env::temp_dir().join(format!("vsc-audio-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("tone.wav");
        let source_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "0.45",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(source_status.success(), "failed to create audio source");

        let item = probe_video(&source, "audio-preset").unwrap();
        assert_eq!(item.media_kind, "audio");
        assert_eq!((item.width, item.height), (1920, 1080));
        assert_eq!(item.fps, "30 fps");
        assert_eq!(item.audio_tracks, 1);
        assert!(item.duration > 0.3);

        let mut preset = preset_with_defaults("audio-preset", "Audio", "h264", "_video");
        preset.hardware = "cpu".into();
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("video").to_string_lossy().to_string();
        fs::create_dir_all(&preset.output_dir).unwrap();
        let video_output = build_output_path(&item, &preset);
        let timecode_args = build_ffmpeg_args(&item, &preset, &video_output);
        assert!(timecode_args.iter().any(|arg| arg.contains("drawtext")));
        let video_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(timecode_args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(video_status.success(), "audio to video encode failed");
        let streams = probe_stream_types(&video_output);
        assert!(streams.iter().any(|stream| stream["codec_type"] == "video"));
        assert!(streams.iter().any(|stream| stream["codec_type"] == "audio"));
        let mut black = item.clone();
        black.audio_visual = "black".into();
        assert!(build_ffmpeg_args(&black, &preset, Path::new("black.mp4"))
            .windows(2)
            .any(|pair| pair[0] == "-i" && pair[1].contains("color=c=black")));
        let mut white = item.clone();
        white.audio_visual = "white".into();
        assert!(build_ffmpeg_args(&white, &preset, Path::new("white.mp4"))
            .iter()
            .any(|arg| arg.contains("color=c=white")));

        let mut wav_preset = preset.clone();
        wav_preset.id = "wav".into();
        wav_preset.output_container = "wav".into();
        wav_preset.output_dir = root.join("wav").to_string_lossy().to_string();
        fs::create_dir_all(&wav_preset.output_dir).unwrap();
        let mut legacy = serde_json::to_value(&wav_preset).unwrap();
        legacy.as_object_mut().unwrap().remove("wavEncoding");
        let restored: Preset = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.wav_encoding, "pcm16");
        for (encoding, codec) in [
            ("pcm16", "pcm_s16le"),
            ("pcm24", "pcm_s24le"),
            ("float32", "pcm_f32le"),
        ] {
            wav_preset.wav_encoding = encoding.into();
            // Exercise both the audio-only and regular media export paths.
            for media_kind in ["audio", "video"] {
                let mut wav_item = item.clone();
                wav_item.media_kind = media_kind.into();
                let wav_output = build_output_path(&wav_item, &wav_preset);
                let wav_status = command_with_hidden_window(resolve_tool("ffmpeg"))
                    .args(build_ffmpeg_args(&wav_item, &wav_preset, &wav_output))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .unwrap();
                assert!(wav_status.success(), "{media_kind} WAV {encoding} encode failed");
                let wav_streams = probe_stream_types(&wav_output);
                assert_eq!(wav_streams.len(), 1);
                assert_eq!(wav_streams[0]["codec_type"], "audio");
                assert_eq!(wav_streams[0]["codec_name"], codec);
            }
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn alpha_mask_args_encode_real_video_without_audio() {
        let root = std::env::temp_dir().join(format!("vsc-alpha-real-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("alpha.png");
        let source_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red@0.0:s=64x36:r=1",
                "-vf",
                "format=rgba",
                "-frames:v",
                "1",
                "-pix_fmt",
                "rgba",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(source_status.success(), "failed to create alpha PNG");
        let item = probe_video(&source, "alpha-preset").unwrap();
        assert!(item.has_alpha, "PNG source did not preserve Alpha");

        let tga_source = root.join("alpha.tga");
        let tga_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red@0.0:s=64x36:r=1",
                "-vf",
                "format=rgba",
                "-frames:v",
                "1",
                "-pix_fmt",
                "rgba",
            ])
            .arg(&tga_source)
            .status()
            .unwrap();
        assert!(tga_status.success(), "failed to create alpha TGA");
        let tga_item = probe_video(&tga_source, "alpha-tga").unwrap();
        assert!(tga_item.has_alpha, "TGA source did not preserve Alpha");

        let mut preset = preset_with_defaults("alpha-preset", "Alpha", "h264", "_main");
        preset.hardware = "cpu".into();
        preset.output_container = "mp4".into();
        preset.bitrate_mode = "target_mbps".into();
        preset.target_bitrate_mbps = 1.0;
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("encoded").to_string_lossy().to_string();
        fs::create_dir_all(&preset.output_dir).unwrap();
        let main_output = build_output_path(&item, &preset);
        let alpha_output = build_alpha_output_path(&main_output);
        let args = build_alpha_ffmpeg_args_with_sequence(&item, &preset, &alpha_output, None);
        assert!(args.iter().any(|arg| arg.contains("alphaextract")));
        let bitrate_index = args.iter().position(|arg| arg == "-b:v").unwrap();
        assert_eq!(args[bitrate_index + 1], "300000");
        let status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "Alpha mask encode failed");
        let streams = probe_stream_types(&alpha_output);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0]["codec_type"], "video");
        assert_eq!(streams[0]["width"], 64);
        assert_eq!(streams[0]["height"], 36);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prores4444_alpha_source_exports_video_only_matte() {
        let root = std::env::temp_dir().join(format!("vsc-prores-alpha-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("prores4444-alpha.mov");
        let source_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red@0.0:s=64x36:r=2",
                "-t",
                "0.5",
                "-vf",
                "format=yuva444p10le",
                "-c:v",
                "prores_ks",
                "-profile:v",
                "4",
                "-pix_fmt",
                "yuva444p10le",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(
            source_status.success(),
            "failed to create ProRes 4444 Alpha source"
        );

        let item = probe_video(&source, "prores-alpha").unwrap();
        assert_eq!(item.codec, "PRORES");
        assert!(item.has_alpha, "ProRes 4444 source did not preserve Alpha");

        let mut preset = preset_with_defaults("prores-alpha", "Alpha matte", "h264", "_matte");
        preset.hardware = "cpu".into();
        preset.output_container = "mp4".into();
        preset.bitrate_mode = "target_mbps".into();
        preset.target_bitrate_mbps = 1.0;
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("encoded").to_string_lossy().to_string();
        fs::create_dir_all(&preset.output_dir).unwrap();
        let main_output = build_output_path(&item, &preset);
        let alpha_output = build_alpha_output_path(&main_output);
        let args = build_alpha_ffmpeg_args_with_sequence(&item, &preset, &alpha_output, None);
        assert!(args.iter().any(|arg| arg.contains("alphaextract")));
        let bitrate_index = args.iter().position(|arg| arg == "-b:v").unwrap();
        assert_eq!(args[bitrate_index + 1], "300000");
        let matte_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            matte_status.success(),
            "ProRes 4444 Alpha matte encode failed"
        );
        let streams = probe_stream_types(&alpha_output);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0]["codec_type"], "video");
        assert_eq!(streams[0]["width"], 64);
        assert_eq!(streams[0]["height"], 36);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn external_audio_keeps_video_duration_and_adds_track() {
        let root = std::env::temp_dir().join(format!("vsc-external-audio-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let video = root.join("silent.mp4");
        let audio = root.join("short.wav");
        let video_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=96x54:rate=24",
                "-t",
                "0.5",
                "-an",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&video)
            .status()
            .unwrap();
        assert!(video_status.success());
        let audio_status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000",
                "-t",
                "0.1",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&audio)
            .status()
            .unwrap();
        assert!(audio_status.success());
        let mut item = probe_video(&video, "external").unwrap();
        assert_eq!(item.audio_tracks, 0);
        item.external_audio = audio.to_string_lossy().to_string();
        let mut preset = preset_with_defaults("external", "External", "h264", "_audio");
        preset.hardware = "cpu".into();
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("encoded").to_string_lossy().to_string();
        fs::create_dir_all(&preset.output_dir).unwrap();
        let output = build_output_path(&item, &preset);
        let args = build_ffmpeg_args(&item, &preset, &output);
        assert!(args.iter().any(|arg| arg == "1:a:0?"));
        assert!(args.iter().any(|arg| arg == "apad"));
        let status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "external audio encode failed");
        let streams = probe_stream_types(&output);
        assert!(streams.iter().any(|stream| stream["codec_type"] == "video"));
        assert!(streams.iter().any(|stream| stream["codec_type"] == "audio"));
        let _ = fs::remove_dir_all(root);
    }

    fn hlg_item() -> QueueItem {
        QueueItem {
            id: "hlg-item".into(),
            source: "hlg.mp4".into(),
            file_name: "hlg.mp4".into(),
            codec: "HEVC".into(),
            width: 3840,
            height: 2160,
            fps: "50 fps".into(),
            bitrate: 80_000_000,
            duration: 10.0,
            size_bytes: 10_000_000,
            bit_depth: 10,
            chroma: "420".into(),
            color_space: "bt2020".into(),
            color_matrix: "bt2020nc".into(),
            color_transfer: "arib-std-b67".into(),
            color_range: "tv".into(),
            hdr_mode: "hlg".into(),
            hdr_signal: "hlg".into(),
            ..QueueItem::default()
        }
    }

    fn sdr_target_preset() -> Preset {
        let mut preset = preset_with_defaults("sdr", "SDR", "h264", "_sdr");
        preset.color_space = "rec709".into();
        preset.hdr_mode = "sdr".into();
        preset.bit_depth = "8".into();
        preset
    }

    fn color_filter_of(item: &QueueItem, preset: &Preset) -> String {
        color_conversion_filter(item, preset).expect("预期生成色彩滤镜链")
    }

    #[test]
    fn hlg_to_sdr_keeps_display_referred_luma_for_sdr_dynamic_range() {
        // 手机/相机出来的“HLG”峰值常常只到码值 0.6，直映射才贴近原始 SDR。
        let mut item = hlg_item();
        item.coded_peak_ratio = 0.59;
        let filter = color_filter_of(&item, &sdr_target_preset());
        assert!(filter.contains("transferin=arib-std-b67"));
        assert!(filter.contains("primaries=bt709:transfer=bt709:matrix=bt709"));
        assert!(!filter.contains("tonemap"));
        assert!(!filter.contains("gbrpf32le"));
        assert!(filter.contains("rangein=tv"));
    }

    #[test]
    fn hlg_to_sdr_compresses_highlights_only_for_true_hdr() {
        let mut item = hlg_item();
        item.coded_peak_ratio = 1.0;
        assert!(color_filter_of(&item, &sdr_target_preset()).contains("tonemap=hable:desat=0"));

        let mut item = hlg_item();
        item.peak_luminance = 1000.0;
        assert!(color_filter_of(&item, &sdr_target_preset()).contains("tonemap=hable"));

        let mut item = hlg_item();
        item.max_cll = 600;
        assert!(color_filter_of(&item, &sdr_target_preset()).contains("tonemap=hable"));

        // PQ 是显示参考信号，峰值固定远超 SDR，永远需要压缩高光。
        let mut pq = hlg_item();
        pq.color_transfer = "smpte2084".into();
        pq.hdr_mode = "hdr10".into();
        pq.hdr_signal = "hdr10".into();
        assert!(color_filter_of(&pq, &sdr_target_preset()).contains("tonemap=hable"));
    }

    #[test]
    fn tone_map_choice_follows_the_preset_override() {
        let mut item = hlg_item();
        item.coded_peak_ratio = 1.0;
        let mut preset = sdr_target_preset();
        preset.tone_map = "bt2408".into();
        assert!(!color_filter_of(&item, &preset).contains("tonemap"));
        preset.tone_map = "clip".into();
        assert!(color_filter_of(&item, &preset).contains("tonemap=clip:desat=0"));
        preset.tone_map = "tonemap".into();
        assert!(color_filter_of(&item, &preset).contains("tonemap=hable"));
        assert!(validate_preset(&preset).is_ok());
        preset.tone_map = "bt2390".into();
        assert!(validate_preset(&preset).is_err());
    }

    #[test]
    fn placeholder_colour_tags_fall_back_instead_of_claiming_a_gamut() {
        let video: Value = serde_json::json!({
            "color_primaries": "unknown",
            "color_space": "bt2020nc"
        });
        assert_eq!(valid_color_tag(&video, "color_primaries"), None);
        assert_eq!(valid_color_tag(&video, "color_space").unwrap(), "bt2020nc");
        assert!(mentions_bt2020(&video));

        let plain: Value = serde_json::json!({
            "color_primaries": "unspecified",
            "color_space": "unknown"
        });
        assert!(!mentions_bt2020(&plain));
        assert_eq!(valid_color_tag(&plain, "color_space"), None);
    }

    #[test]
    fn unlabelled_hlg_is_flagged_but_stays_sdr_until_confirmed() {
        let video: Value = serde_json::json!({
            "codec_type": "video",
            "pix_fmt": "yuv420p10le",
            "color_primaries": "bt2020",
            "color_space": "bt2020nc",
            "color_transfer": "unknown",
            "color_range": "tv"
        });
        let meta = HdrMetadata::default();
        assert_eq!(detect_hdr_signal(&video, "sdr", &meta), "hlg_suspect");

        let mut labelled = video.clone();
        labelled["color_transfer"] = serde_json::json!("bt709");
        assert_eq!(detect_hdr_signal(&labelled, "sdr", &meta), "sdr");

        let mut bt2020_pq = video.clone();
        bt2020_pq["color_transfer"] = serde_json::json!("unknown");
        let with_mdcv = HdrMetadata {
            mastering_display: "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)"
                .into(),
            max_cll: 0,
            max_fall: 0,
            peak_luminance: 1000.0,
        };
        assert_eq!(detect_hdr_signal(&bt2020_pq, "sdr", &with_mdcv), "hdr10_suspect");
        assert_eq!(detect_hdr_signal(&video, "hlg", &meta), "hlg");

        // 未经用户确认：疑似 HLG 仍按 SDR 处理，绝不擅自重新解释像素。
        let mut item = QueueItem {
            id: "suspect".into(),
            source: "suspect.mp4".into(),
            file_name: "suspect.mp4".into(),
            bit_depth: 10,
            chroma: "420".into(),
            color_space: "bt2020".into(),
            color_matrix: "bt2020nc".into(),
            color_transfer: "unknown".into(),
            hdr_signal: "hlg_suspect".into(),
            duration: 10.0,
            bitrate: 20_000_000,
            size_bytes: 10_000_000,
            ..QueueItem::default()
        };
        let source = source_color(&item);
        assert_eq!(source.hdr_mode, "sdr");
        assert_eq!(source.transfer, "bt709");
        assert!(!source.is_hdr());

        // 用户在检查器里确认之后才按 HLG 解释。
        item.source_color_override = "hlg".into();
        let source = source_color(&item);
        assert_eq!(source.hdr_mode, "hlg");
        assert_eq!(source.transfer, "arib-std-b67");
        assert_eq!(source.primaries, "bt2020");
        assert_eq!(source.matrix, "bt2020nc");
        assert!(color_filter_of(&item, &sdr_target_preset()).contains("transferin=arib-std-b67"));

        // 也可以明确否决掉探测结果。
        item.source_color_override = "sdr".into();
        assert_eq!(source_color(&item).transfer, "bt709");
        assert!(color_conversion_filter(&item, &sdr_target_preset()).is_none());
    }

    #[test]
    fn hdr_static_metadata_is_read_from_frame_side_data() {
        let json: Value = serde_json::json!({
            "frames": [{
                "side_data_list": [
                    {
                        "side_data_type": "Mastering display metadata",
                        "red_x": "34000/50000", "red_y": "16000/50000",
                        "green_x": "13250/50000", "green_y": "34500/50000",
                        "blue_x": "7500/50000", "blue_y": "3000/50000",
                        "white_point_x": "15635/50000", "white_point_y": "16450/50000",
                        "min_luminance": "1/10000", "max_luminance": "10000000/10000"
                    },
                    {
                        "side_data_type": "Content light level metadata",
                        "max_content": 700,
                        "max_average": 200
                    }
                ]
            }]
        });
        let meta = parse_hdr_metadata(&json);
        assert_eq!(
            meta.mastering_display,
            "G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)"
        );
        assert_eq!((meta.max_cll, meta.max_fall), (700, 200));
        assert_eq!(meta.peak_luminance, 1000.0);

        let empty = parse_hdr_metadata(&serde_json::json!({}));
        assert!(empty.mastering_display.is_empty());
        assert_eq!((empty.max_cll, empty.max_fall, empty.peak_luminance), (0, 0, 0.0));
    }

    #[test]
    fn hdr10_tags_reuse_the_source_mastering_metadata() {
        let mut item = hlg_item();
        item.color_transfer = "smpte2084".into();
        item.hdr_mode = "hdr10".into();
        item.hdr_signal = "hdr10".into();
        item.mastering_display =
            "G(9500,39760)B(26904,10520)R(13240,34500)WP(15635,16450)L(10000000,10)".into();
        item.max_cll = 700;
        item.max_fall = 200;
        let mut preset = preset_with_defaults("hdr10", "HDR10", "h265", "_hdr10");
        preset.hdr_mode = "hdr10".into();
        preset.color_space = "rec2020".into();
        let args = build_ffmpeg_args(&item, &preset, Path::new("out.mp4")).join(" ");
        assert!(args.contains("master-display=G(9500,39760)B(26904,10520)R(13240,34500)WP(15635,16450)L(10000000,10)"));
        assert!(args.contains("max-cll=700,200"));
        assert!(!args.contains("max-cll=1000,400"));

        // 源没带元数据时回落到 BT.2020 默认值。
        item.mastering_display = String::new();
        item.max_cll = 0;
        let fallback = build_ffmpeg_args(&item, &preset, Path::new("out.mp4")).join(" ");
        assert!(fallback.contains("master-display=G(13250,34500)"));
        assert!(fallback.contains("max-cll=1000,400"));
    }

    #[test]
    fn colour_labels_follow_the_pixels_after_conversion() {
        let mut item = hlg_item();
        item.coded_peak_ratio = 0.59;
        let args = build_ffmpeg_args(&item, &sdr_target_preset(), Path::new("out.mp4")).join(" ");
        assert!(args.contains("-color_primaries bt709"));
        assert!(args.contains("-color_trc bt709"));
        assert!(args.contains("-colorspace bt709"));

        // 「跟随源文件」保持源标签。
        let follow = preset_with_defaults("follow", "跟随源文件", "h265", "_follow");
        let args = build_ffmpeg_args(&item, &follow, Path::new("out.mp4")).join(" ");
        assert!(args.contains("-color_primaries bt2020"));
        assert!(args.contains("-color_trc arib-std-b67"));
        assert!(args.contains("-colorspace bt2020nc"));

        // 全范围源必须按 pc 解释，否则整体错位一档。
        let mut full = hlg_item();
        full.color_range = "pc".into();
        assert!(color_filter_of(&full, &sdr_target_preset()).contains("rangein=pc"));
        assert!(color_filter_of(&item, &sdr_target_preset()).contains("rangein=tv"));
    }

    #[test]
    fn manual_sdr_override_and_full_range_follow_source() {
        let mut item = hlg_item();
        item.color_range = "pc".into();
        item.source_color_override = "sdr".into();
        let source = source_color(&item);
        assert_eq!((source.primaries, source.transfer, source.matrix, source.range),
            ("bt709", "bt709", "bt709", "pc"));
        let mut follow = preset_with_defaults("follow", "Follow", "h265", "_follow");
        follow.hardware = "cpu".into();
        let args = build_ffmpeg_args(&item, &follow, Path::new("out.mp4")).join(" ");
        assert!(args.contains("-color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range pc"));
        assert!(args.contains("setparams=range=pc:color_primaries=bt709:color_trc=bt709:colorspace=bt709"));
        assert!(color_conversion_filter(&item, &follow).is_none());

        item.source_color_override.clear();
        let args = build_ffmpeg_args(&item, &follow, Path::new("out.mp4")).join(" ");
        assert!(args.contains("-color_trc arib-std-b67"));
        assert!(args.contains("-color_range pc"));
        let args = build_ffmpeg_args(&item, &sdr_target_preset(), Path::new("out.mp4")).join(" ");
        assert!(args.contains("rangein=pc"));
        assert!(args.contains("-color_range tv"));
    }

    #[test]
    fn keeping_an_hdr_source_refuses_lossy_targets() {
        let item = hlg_item();
        let mut follow = preset_with_defaults("follow", "跟随源文件", "h264", "_follow");
        assert!(validate_job(&EncodeJob { item: item.clone(), preset: follow.clone() }).is_err());
        follow.codec = "h265".into();
        assert!(validate_job(&EncodeJob { item: item.clone(), preset: follow.clone() }).is_ok());
        let mut rec709 = follow.clone();
        rec709.color_space = "rec709".into();
        assert!(validate_job(&EncodeJob { item: item.clone(), preset: rec709 }).is_err());
        let mut eight_bit = follow.clone();
        eight_bit.bit_depth = "8".into();
        assert!(validate_job(&EncodeJob { item: item.clone(), preset: eight_bit }).is_err());
        // 用户确认过只是 SDR 的素材不受这条限制。
        let mut denied = item.clone();
        denied.source_color_override = "sdr".into();
        let h264 = preset_with_defaults("follow", "跟随源文件", "h264", "_follow");
        assert!(validate_job(&EncodeJob { item: denied, preset: h264 }).is_ok());
    }

    #[test]
    fn coded_peak_ratio_normalises_coded_range_and_depth() {
        assert_eq!(coded_peak_ratio(940.0, 10, false), 1.0);
        assert!((coded_peak_ratio(616.0, 10, false) - 0.629).abs() < 0.01);
        assert_eq!(coded_peak_ratio(235.0, 8, false), 1.0);
        assert_eq!(coded_peak_ratio(1023.0, 10, true), 1.0);
        assert_eq!(coded_peak_ratio(64.0, 10, false), 0.0);
        assert_eq!(coded_peak_ratio(0.0, 10, false), 0.0);
        assert_eq!(coded_peak_ratio(3760.0, 12, false), 1.0);
        assert_eq!(coded_peak_ratio(9999.0, 10, false), 4.0);
    }

    fn encode_clip(args: &[&str], output: &Path) {
        let status = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(args)
            .arg(output)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "ffmpeg 生成素材失败：{}", output.display());
    }

    fn mean_luma(path: &Path) -> f64 {
        let output = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(["-hide_banner", "-loglevel", "info", "-i"])
            .arg(path)
            .args(["-vf", "signalstats,metadata=print", "-f", "null", "-"])
            .output()
            .unwrap();
        assert!(output.status.success(), "signalstats 失败：{}", path.display());
        let values: Vec<f64> = String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter_map(|line| line.split_once("lavfi.signalstats.YAVG="))
            .filter_map(|(_, value)| value.trim().parse::<f64>().ok())
            .collect();
        assert!(!values.is_empty(), "没有采到 YAVG：{}", path.display());
        values.iter().sum::<f64>() / values.len() as f64
    }

    #[test]
    fn auto_tone_map_keeps_hlg_sdr_luma_close_to_the_sdr_master() {
        let root = std::env::temp_dir().join(format!("vsc-hlg-sdr-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let master = root.join("sdr-master.mp4");
        encode_clip(
            &[
                "-f", "lavfi", "-i", "testsrc2=size=128x72:rate=24", "-t", "0.5",
                "-c:v", "libx265", "-preset", "ultrafast", "-crf", "18",
                "-pix_fmt", "yuv420p",
                "-color_primaries", "bt709", "-color_trc", "bt709",
                "-colorspace", "bt709", "-color_range", "tv",
            ],
            &master,
        );
        // 同一批帧套上 HLG OETF，等价于相机直出的“未打峰值”HLG 素材。
        let hlg = root.join("sdr-referred-hlg.mp4");
        encode_clip(
            &[
                "-i", &master.to_string_lossy(),
                "-vf",
                "zscale=primariesin=bt709:transferin=bt709:matrixin=bt709:rangein=tv:primaries=bt2020:transfer=arib-std-b67:matrix=bt2020nc:range=tv,format=yuv420p10le",
                "-c:v", "libx265", "-preset", "ultrafast", "-crf", "18",
                "-color_primaries", "bt2020", "-color_trc", "arib-std-b67",
                "-colorspace", "bt2020nc", "-color_range", "tv",
            ],
            &hlg,
        );

        let item = probe_video(&hlg, "hlg-sdr").unwrap();
        assert_eq!(item.hdr_mode, "hlg");
        assert_eq!(item.hdr_signal, "hlg");
        assert_eq!(item.color_range, "tv");
        assert_eq!(item.bit_depth, 10);
        let cancel = AtomicBool::new(false);
        let sampled = sample_coded_peak_ratio(&hlg, item.bit_depth, false, item.duration, &cancel)
            .expect("HLG 关键帧抽样应成功");
        assert!(sampled > 0.0 && sampled < 1.1, "抽样峰值异常：{sampled}");
        cancel.store(true, Ordering::Relaxed);
        assert!(sample_coded_peak_ratio(&hlg, item.bit_depth, false, item.duration, &cancel).is_none());

        let mut preset = sdr_target_preset();
        preset.hardware = "cpu".into();
        preset.output_mode = "single_folder".into();
        preset.output_dir = root.join("out").to_string_lossy().to_string();
        preset.bitrate_mode = "target_mbps".into();
        preset.target_bitrate_mbps = 8.0;
        fs::create_dir_all(&preset.output_dir).unwrap();
        let output = build_output_path(&item, &preset);
        let encoded = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &preset, &output))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(
            encoded.status.success(),
            "HLG→SDR 编码失败：{}",
            String::from_utf8_lossy(&encoded.stderr)
        );

        // 直映射贴着 SDR 母版（实测 7%）；老链条会整体压暗约 37%。
        let master_luma = mean_luma(&master);
        let converted_luma = mean_luma(&output);
        let drift = ((converted_luma - master_luma) / master_luma).abs();
        assert!(
            drift < 0.12,
            "HLG→SDR 亮度偏移过大：母版 {master_luma:.1}，输出 {converted_luma:.1}"
        );
        assert!(probe_output_stream(&output)["color_transfer"] == "bt709");

        // 同一条素材手动改成 tonemap，必须走软膝链条（亮度明显更低）。
        let mut forced = preset.clone();
        forced.tone_map = "tonemap".into();
        let forced_output = root.join("forced-tonemap.mp4");
        let encoded = command_with_hidden_window(resolve_tool("ffmpeg"))
            .args(build_ffmpeg_args(&item, &forced, &forced_output))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        assert!(encoded.status.success(), "强制 tonemap 链条编码失败");
        let forced_luma = mean_luma(&forced_output);
        assert!(
            forced_luma < converted_luma * 0.85,
            "tonemap 链条应比直映射更暗：{forced_luma:.1} vs {converted_luma:.1}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn probe_flags_unlabelled_wide_gamut_clips_as_suspect_hlg() {
        let root = std::env::temp_dir().join(format!("vsc-hlg-suspect-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let clip = root.join("unlabelled.mp4");
        encode_clip(
            &[
                "-f", "lavfi", "-i", "testsrc2=size=128x72:rate=24", "-t", "0.3",
                "-c:v", "libx265", "-preset", "ultrafast", "-crf", "20",
                "-pix_fmt", "yuv420p10le",
                "-color_primaries", "bt2020", "-colorspace", "bt2020nc",
                "-color_trc", "unspecified",
            ],
            &clip,
        );
        let item = probe_video(&clip, "hlg-suspect").unwrap();
        assert_eq!(item.hdr_mode, "sdr", "未标注的素材不能直接当 HDR 编");
        assert_eq!(item.hdr_signal, "hlg_suspect");
        // 这条素材的 VUI 只写了矩阵、没写三原色，宽色域判定必须靠矩阵兜底。
        assert!(
            item.color_space.contains("2020"),
            "色域判定异常：{}",
            item.color_space
        );
        assert_eq!(item.color_matrix, "bt2020nc");
        let _ = fs::remove_dir_all(root);
    }

    fn probe_output_stream(path: &Path) -> Value {
        let output = command_with_hidden_window(resolve_tool("ffprobe"))
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name,pix_fmt,color_transfer,color_space,color_primaries",
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "ffprobe output stream failed");
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        json["streams"][0].clone()
    }

    fn probe_stream_types(path: &Path) -> Vec<Value> {
        let output = command_with_hidden_window(resolve_tool("ffprobe"))
            .args(["-v", "error", "-show_streams", "-print_format", "json"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "ffprobe stream probe failed");
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        json["streams"].as_array().cloned().unwrap_or_default()
    }
}
