import { invoke } from "@tauri-apps/api/core";
import editorDemoFrame from "../assets/editor-demo-frame.jpg";
import { defaultTheme, normalizeTheme } from "./theme";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import type { AppPreferences, EncodeJob, EncodeProgress, Insta360SdkStatus, PlatformInfo, Preset, PresetGroupId, QueueItem, ToolStatus } from "./types";

export const isTauriRuntime = "__TAURI_INTERNALS__" in window;
const browserPresetsKey = "videosize-composer.presets.v3";
const preferencesKey = "videosize-composer.preferences.v1";

export const defaultPreferences: AppPreferences = {
  theme: defaultTheme,
  defaultHardware: "auto",
  defaultOutputMode: "subfolder",
  defaultOutputDir: "",
  keepTimesByDefault: true,
  confirmBeforeClear: true,
  autoOpenDetails: true,
  defaultSequenceFps: 30,
  insta360SdkPath: ""
};

export async function getPlatformInfo(): Promise<PlatformInfo> {
  if (!isTauriRuntime) return { os: "windows", accelerators: ["auto", "cuda", "cpu"] };
  return invoke("get_platform_info");
}

export async function getToolStatus(): Promise<ToolStatus> {
  if (!isTauriRuntime) {
    return {
      ffmpeg: "FFmpeg 6.1.1 / bundled",
      ffprobe: "FFprobe 6.1.1 / bundled",
      encoders: ["libx264", "libx265", "h264_nvenc", "hevc_nvenc", "prores_ks", "libaom-av1"],
      ok: true
    };
  }
  return invoke("get_tool_status");
}

export async function detectInsta360Sdk(configuredPath: string): Promise<Insta360SdkStatus> {
  if (!isTauriRuntime) return { state: "missing", path: null, message: "浏览器演示无法扫描 SDK，请在桌面程序中检测。" };
  return invoke("detect_insta360_sdk", { configuredPath });
}

export async function setupInsta360Sdk(configuredPath: string, downloadUrl?: string): Promise<Insta360SdkStatus> {
  if (!isTauriRuntime) return { state: "missing", path: null, message: "浏览器演示无法扫描或下载 SDK，请在桌面程序中使用此功能。" };
  return invoke("setup_insta360_sdk", { configuredPath, downloadUrl: downloadUrl || null });
}

export function onInsta360SdkProgress(handler: (message: string) => void) {
  if (!isTauriRuntime) return Promise.resolve(() => undefined);
  return listen<string>("insta360-sdk-progress", (event) => handler(event.payload));
}

export async function openInsta360SdkDownload(): Promise<void> {
  if (!isTauriRuntime) { window.open("https://www.insta360.com/sdk/record", "_blank", "noopener,noreferrer"); return; }
  await invoke("open_insta360_sdk_download");
}

export async function loadPresets(): Promise<Preset[]> {
  if (!isTauriRuntime) {
    const stored = localStorage.getItem(browserPresetsKey);
    try {
      if (stored) return (JSON.parse(stored) as Partial<Preset>[]).map(normalizePreset);
      const v2 = localStorage.getItem("videosize-composer.presets.v2");
      const legacy = v2 ?? localStorage.getItem("videosize-composer.presets.v1");
      const defaults = demoPresets();
      const items = legacy ? (JSON.parse(legacy) as Partial<Preset>[]).map((entry) => {
        if (v2 !== null || entry.id === "h265-crf-23") return normalizePreset(entry);
        const builtIn = defaults.some((preset) => preset.id === entry.id && preset.codec === entry.codec)
          || (entry.id === "prores-422-hq" && entry.codec === "prores");
        const oldDefault = entry.outputContainer === "source" || (entry.codec === "prores" && entry.outputContainer === "mov");
        return normalizePreset(builtIn && oldDefault ? { ...entry, outputContainer: "recommended" } : entry);
      }) : defaults;
      if (items.length && !items.some((item) => item.id === "h265-crf-23")) {
        items.unshift(defaultCrfPreset(items.find((item) => item.id === "h265-source-30")));
      }
      localStorage.setItem(browserPresetsKey, JSON.stringify(items));
      return items;
    } catch {
      return demoPresets();
    }
  }
  const presets = await invoke<Preset[]>("load_presets");
  return presets.map(normalizePreset);
}

export async function savePreset(preset: Preset): Promise<Preset[]> {
  if (!isTauriRuntime) {
    const items = await loadPresets();
    const next = upsertPreset(items, normalizePreset(preset));
    localStorage.setItem(browserPresetsKey, JSON.stringify(next));
    return next;
  }
  const presets = await invoke<Preset[]>("save_preset", { preset: normalizePreset(preset) });
  return presets.map(normalizePreset);
}

export function presetGroup(preset: Preset): PresetGroupId {
  if (preset.groupId) return preset.groupId;
  if (preset.codec === "prores" || preset.codec === "copy") return "editing";
  return ["hlg", "hdr10", "dolby_vision"].includes(preset.hdrMode) ? "hdr" : "common";
}

export async function reorderPresets(presets: Preset[]): Promise<Preset[]> {
  const order = presets.map(({ id, groupId }) => ({ id, groupId: groupId ?? ("" as const) }));
  if (isTauriRuntime) return (await invoke<Preset[]>("reorder_presets", { order })).map(normalizePreset);
  const current = new Map((await loadPresets()).map((preset) => [preset.id, preset]));
  if (current.size !== order.length || new Set(order.map(({ id }) => id)).size !== order.length
      || order.some(({ id }) => !current.has(id))) {
    throw new Error("预设库已更改，请刷新后重新排序");
  }
  const next = order.map(({ id, groupId }) => normalizePreset({ ...current.get(id), groupId }));
  localStorage.setItem(browserPresetsKey, JSON.stringify(next));
  return next;
}

export async function deletePreset(id: string): Promise<Preset[]> {
  if (!isTauriRuntime) {
    const next = (await loadPresets()).filter((item) => item.id !== id);
    localStorage.setItem(browserPresetsKey, JSON.stringify(next));
    return next;
  }
  const presets = await invoke<Preset[]>("delete_preset", { id });
  return presets.map(normalizePreset);
}

export async function pickVideoFiles(): Promise<string[]> {
  if (!isTauriRuntime) return [];
  const result = await open({
    multiple: true,
    directory: false,
    filters: [{ name: "视频与音频媒体", extensions: ["insv", "mp4", "mov", "mkv", "mxf", "avi", "webm", "m4v", "mts", "m2ts", "3gp", "3g2", "mpeg", "mpg", "ts", "wmv", "flv", "ogv", "wav", "mp3", "flac", "aac", "m4a", "ogg", "opus", "wma", "aif", "aiff", "ac3", "eac3"] }]
  });
  if (!result) return [];
  return Array.isArray(result) ? result : [result];
}

export async function pickSequenceFrame(): Promise<string[]> {
  if (!isTauriRuntime) return [];
  const result = await open({
    multiple: false,
    directory: false,
    filters: [{
      name: "序列帧",
      extensions: ["png", "jpg", "jpeg", "tif", "tiff", "bmp", "webp", "exr", "dpx", "tga"]
    }]
  });
  if (!result) return [];
  return Array.isArray(result) ? result : [result];
}

/** Import audio files or pick a single soundtrack for a queue item. */
export async function pickAudioFiles(multiple = true): Promise<string[]> {
  if (!isTauriRuntime) return [];
  const result = await open({
    multiple,
    directory: false,
    filters: [{ name: "音频文件", extensions: ["wav", "mp3", "flac", "aac", "m4a", "ogg", "opus", "wma", "aif", "aiff", "ac3", "eac3"] }]
  });
  if (!result) return [];
  return Array.isArray(result) ? result : [result];
}

export async function pickSequenceFolder(): Promise<string[]> {
  if (!isTauriRuntime) return [];
  const result = await open({ multiple: false, directory: true });
  return result && !Array.isArray(result) ? [result] : [];
}

export async function pickFolder(): Promise<string[]> {
  if (!isTauriRuntime) return [];
  const result = await open({ multiple: false, directory: true });
  return result && !Array.isArray(result) ? [result] : [];
}

export async function pickOutputFolder(): Promise<string> {
  if (!isTauriRuntime) return "";
  const result = await open({ multiple: false, directory: true });
  return result && !Array.isArray(result) ? result : "";
}

export async function pickLutFiles(): Promise<string[]> {
  if (!isTauriRuntime) return [];
  const result = await open({
    multiple: true,
    directory: false,
    filters: [{ name: "LUT", extensions: ["cube", "3dl", "lut"] }]
  });
  if (!result) return [];
  const paths = Array.isArray(result) ? result : [result];
  return invoke("import_lut_files", { paths });
}

export async function probePaths(paths: string[], presetId: string): Promise<QueueItem[]> {
  if (!isTauriRuntime) return demoQueue(presetId);
  return invoke("probe_paths", { paths, presetId });
}

interface ImportPlan {
  paths: string[];
  cached: QueueItem[];
}

export async function prepareMediaImport(paths: string[], presetId: string, existing: string[]): Promise<ImportPlan> {
  if (!isTauriRuntime) {
    const cached = demoQueue(presetId).filter((item) => !existing.includes(item.source));
    return { paths: cached.map((item) => item.source), cached };
  }
  return invoke("prepare_media_import", { paths, presetId, existing });
}

export function probeMediaFile(source: string, presetId: string): Promise<QueueItem> {
  return invoke("probe_media_file", { source, presetId });
}

// Keep preview decoding bounded across successive imports. Queues can already
// be edited or encoded while their thumbnails arrive.
const thumbnailTasks: Array<() => Promise<void>> = [];
let activeThumbnails = 0;

export function scheduleMediaThumbnail(item: QueueItem, wanted: () => boolean, accept: (image: string) => void) {
  if (!isTauriRuntime || item.mediaKind === "audio" || item.thumbnail) return;
  thumbnailTasks.push(async () => {
    if (!wanted()) return;
    const image = await invoke<string>("load_media_thumbnail", { source: item.source, duration: item.duration });
    if (image && wanted()) accept(image);
  });
  if (activeThumbnails >= 2) return;
  activeThumbnails++;
  void (async () => {
    try {
      while (thumbnailTasks.length) {
        // A thumbnail is optional. A decode/IPC failure leaves the media usable.
        await thumbnailTasks.shift()!().catch(() => {});
      }
    } finally {
      activeThumbnails--;
    }
  })();
}

export async function probeSequencePaths(paths: string[], presetId: string, defaultFps: number): Promise<QueueItem[]> {
  if (!isTauriRuntime) return [];
  return invoke("probe_sequence_paths", { paths, presetId, defaultFps });
}

// Keep the stack's original rows, thumbnail data URLs and UI drafts out of IPC.
function mediaPayload({ members, customPreset, thumbnail, ...item }: QueueItem) {
  return item;
}

export interface CrfSample {
  bytes: number;
  samples: number;
  seconds: number;
  encoder: string;
}

function encodePayload({ item, preset }: EncodeJob) {
  return { item: mediaPayload(item), preset: normalizePreset(preset) };
}

export async function estimateCrfBatch(jobs: EncodeJob[]): Promise<(number | null)[]> {
  if (!isTauriRuntime) {
    // The standalone UI demo has no Rust media engine or actual input files.
    return jobs.map(({ item, preset }) => Math.round(item.sizeBytes * .4 * 2 ** ((23 - preset.crf) / 6)));
  }
  return invoke("estimate_crf_batch", { jobs: jobs.map(encodePayload) });
}

export function sampleCrf(job: EncodeJob, requestId: string): Promise<CrfSample> {
  return invoke("sample_crf", { job: encodePayload(job), requestId });
}

export function cancelCrfSample(requestId: string): Promise<void> {
  return invoke("cancel_crf_sample", { requestId });
}

export async function startEncode(jobs: EncodeJob[], adaptive: boolean, sessionId: string): Promise<string> {
  if (!isTauriRuntime) return sessionId;
  // The UI validates the active mode first. Restore defaults for any unfinished
  // inactive-mode inputs so NaN is never serialized as null into Rust numeric fields.
  return invoke("start_encode", { jobs: jobs.map(encodePayload), adaptive, sessionId });
}

/** Render a real frame with the same editing filters used for encoding. */
export async function previewMediaEdit(item: QueueItem, preset: Preset, atSeconds: number, compareOriginal = false, beforeSeconds: number | null = null, requestId?: number, quick = false): Promise<string> {
  if (!isTauriRuntime) throw new Error("本地媒体静帧预览请在桌面版中使用。");
  return invoke("preview_media_edit", { item: mediaPayload(item), preset: normalizePreset(preset), atSeconds, compareOriginal, beforeSeconds, requestId, quick });
}

export interface MediaPreviewFrame {
  seconds: number;
  src: string;
}

export async function previewMediaWindow(item: QueueItem, preset: Preset, atSeconds: number, requestId: number): Promise<MediaPreviewFrame[]> {
  if (!isTauriRuntime) return [];
  return invoke("preview_media_window", { item: mediaPayload(item), preset: normalizePreset(preset), atSeconds, requestId, compareOriginal: false });
}

export async function cancelMediaPreview(requestId: number): Promise<void> {
  if (isTauriRuntime) await invoke("cancel_media_preview", { requestId });
}

export async function setAdaptiveConcurrency(sessionId: string, enabled: boolean): Promise<void> {
  if (!isTauriRuntime) return;
  return invoke("set_adaptive_concurrency", { sessionId, enabled });
}

export async function cancelEncode(sessionId: string): Promise<void> {
  if (!isTauriRuntime) return;
  return invoke("cancel_encode", { sessionId });
}

/** Reveal a media file (or its containing folder) in the native file manager. */
export async function revealPath(path: string): Promise<void> {
  if (!path || !isTauriRuntime) return;
  await invoke("reveal_path", { path });
}

export function onEncodeProgress(handler: (payload: EncodeProgress) => void) {
  if (!isTauriRuntime) return Promise.resolve(() => undefined);
  return listen<EncodeProgress>("encode-progress", (event) => handler(event.payload));
}

export async function onNativeDrop(handler: (paths: string[]) => void): Promise<() => void> {
  if (!isTauriRuntime) return () => undefined;
  const { getCurrentWebview } = await import("@tauri-apps/api/webview");
  return getCurrentWebview().onDragDropEvent((event: { payload: { type: string; paths?: string[] } }) => {
    if (event.payload.type === "drop" && event.payload.paths?.length) handler(event.payload.paths);
  });
}

export function normalizePreset(preset: Partial<Preset>): Preset {
  const bitDepth = preset.bitDepth === "source" ? "source" : Number(preset.bitDepth ?? 0);
  const isLegacyProResDefault = preset.id === "prores-422-hq";
  const newH265 = !preset.id && !preset.bitrateMode && (preset.codec ?? "h265") === "h265";
  return {
    id: preset.id ?? crypto.randomUUID(),
    groupId: preset.groupId === "common" || preset.groupId === "hdr" || preset.groupId === "editing" ? preset.groupId : "",
    name: isLegacyProResDefault ? "ProRes 422 LT" : preset.name ?? (newH265 ? "H.265 CRF 23" : "H.265 10bit HDR"),
    codec: preset.codec ?? "h265",
    resolutionMode: preset.resolutionMode ?? "source",
    shortEdge: preset.shortEdge ?? 1080,
    scalePercent: preset.scalePercent ?? 50,
    customWidth: preset.customWidth ?? 1920,
    customHeight: preset.customHeight ?? 1080,
    fpsMode: preset.fpsMode === "preset" || preset.fpsMode === "custom" ? preset.fpsMode : "source",
    fpsValue: Number.isFinite(preset.fpsValue) && (preset.fpsValue as number) > 0 ? (preset.fpsValue as number) : 30,
    bitrateMode: preset.bitrateMode === "crf" || preset.bitrateMode === "target_size" || preset.bitrateMode === "target_mbps"
      ? preset.bitrateMode : newH265 ? "crf" : "source_multiplier",
    crf: Number.isInteger(preset.crf) && (preset.crf as number) >= 5 && (preset.crf as number) <= 50 ? preset.crf as number : 23,
    targetSizeMb: Number.isFinite(preset.targetSizeMb) && (preset.targetSizeMb as number) >= 0.000001 && (preset.targetSizeMb as number) <= Number.MAX_SAFE_INTEGER / 1_000_000
      ? preset.targetSizeMb as number : 99,
    bitrateMultiplier: preset.bitrateMultiplier ?? 0.3,
    targetBitrateMbps: preset.targetBitrateMbps ?? 20,
    hardware: preset.hardware ?? "auto",
    outputMode: preset.outputMode ?? "subfolder",
    outputDir: preset.outputDir ?? "",
    outputContainer: preset.outputContainer ?? "recommended",
    wavEncoding: preset.wavEncoding === "pcm24" || preset.wavEncoding === "float32" ? preset.wavEncoding : "pcm16",
    namingMode: preset.namingMode ?? "suffix_prefix",
    prefix: preset.prefix ?? "",
    suffix: isLegacyProResDefault && preset.suffix === "_prores422" ? "_prores422lt" : preset.suffix ?? "_compressed",
    keepTimes: preset.keepTimes ?? true,
    keepPanorama: preset.keepPanorama ?? true,
    panorama: {
      stabilization: preset.panorama?.stabilization === "off" || preset.panorama?.stabilization === "direction_lock" ? preset.panorama.stabilization : "flowstate",
      stitching: preset.panorama?.stitching === "dynamicstitch" || preset.panorama?.stitching === "aistitch" ? preset.panorama.stitching : "optflow",
      stitchFusion: preset.panorama?.stitchFusion ?? true,
      denoise: preset.panorama?.denoise ?? false
    },
    alphaBackground: preset.alphaBackground === "black" || preset.alphaBackground === "white" ? preset.alphaBackground : "checkerboard",
    colorSpace: preset.colorSpace ?? "source",
    hdrMode: preset.hdrMode ?? "source",
    toneMap: preset.toneMap === "bt2408" || preset.toneMap === "tonemap" || preset.toneMap === "clip" ? preset.toneMap : "auto",
    bitDepth: bitDepth === 8 || bitDepth === 10 ? bitDepth : "source",
    chroma: preset.chroma === "420" || preset.chroma === "422" ? preset.chroma : "source",
    lutEnabled: preset.lutEnabled ?? false,
    lutName: preset.lutName ?? "",
    lutIntensity: preset.lutIntensity ?? 80,
    cpuFallback: preset.cpuFallback ?? true
  };
}

/** Keep unfinished compression inputs editable; validate them before save or encode. */
export function patchPreset(preset: Preset, patch: Partial<Preset>): Preset {
  const next = { ...preset, ...patch };
  return { ...normalizePreset(next), crf: next.crf, targetSizeMb: next.targetSizeMb };
}

function normalizePreferences(preferences: Partial<AppPreferences>): AppPreferences {
  const defaultSequenceFps = Number(preferences.defaultSequenceFps);
  return {
    theme: normalizeTheme(preferences.theme),
    defaultHardware: preferences.defaultHardware === "cuda" || preferences.defaultHardware === "metal" || preferences.defaultHardware === "cpu"
      ? preferences.defaultHardware
      : "auto",
    defaultOutputMode: preferences.defaultOutputMode === "single_folder" || preferences.defaultOutputMode === "in_place"
      ? preferences.defaultOutputMode
      : "subfolder",
    defaultOutputDir: typeof preferences.defaultOutputDir === "string" ? preferences.defaultOutputDir : "",
    insta360SdkPath: typeof preferences.insta360SdkPath === "string" ? preferences.insta360SdkPath : "",
    keepTimesByDefault: preferences.keepTimesByDefault ?? defaultPreferences.keepTimesByDefault,
    confirmBeforeClear: preferences.confirmBeforeClear ?? defaultPreferences.confirmBeforeClear,
    autoOpenDetails: preferences.autoOpenDetails ?? defaultPreferences.autoOpenDetails,
    defaultSequenceFps: Number.isFinite(defaultSequenceFps) && defaultSequenceFps > 0
      ? defaultSequenceFps
      : defaultPreferences.defaultSequenceFps
  };
}

function readLegacyPreferences(): AppPreferences {
  try {
    return normalizePreferences(JSON.parse(localStorage.getItem(preferencesKey) ?? "{}"));
  } catch {
    return defaultPreferences;
  }
}

export async function loadPreferences(): Promise<AppPreferences> {
  if (isTauriRuntime) {
    const portable = await invoke<AppPreferences | null>("load_preferences");
    if (portable) return normalizePreferences(portable);
    const fallback = readLegacyPreferences();
    await invoke("save_preferences", { preferences: fallback });
    return fallback;
  }
  return readLegacyPreferences();
}

export async function savePreferences(preferences: AppPreferences): Promise<void> {
  const normalized = normalizePreferences(preferences);
  if (isTauriRuntime) {
    await invoke("save_preferences", { preferences: normalized });
    return;
  }
  localStorage.setItem(preferencesKey, JSON.stringify(normalized));
}

function defaultCrfPreset(previous?: Preset): Preset {
  return normalizePreset({
    id: "h265-crf-23", name: "H.265 CRF 23", codec: "h265",
    bitrateMode: "crf", crf: 23, suffix: "_h265_crf23",
    outputMode: previous?.outputMode, outputDir: previous?.outputDir,
    keepTimes: previous?.keepTimes, hardware: previous?.hardware, cpuFallback: previous?.cpuFallback
  });
}

function demoPresets(): Preset[] {
  return [
    defaultCrfPreset(),
    normalizePreset({
      id: "h265-source-30",
      name: "H.265 10bit（保留 HDR）",
      codec: "h265",
      hardware: "cuda",
      outputDir: "D:/Output",
      suffix: "_h265_10bit",
      lutEnabled: true,
      lutName: "CineLook Soft.cube"
    }),
    normalizePreset({
      id: "h264-source-30",
      name: "H.264 高画质",
      codec: "h264",
      hardware: "cuda",
      outputDir: "D:/Output",
      suffix: "_h264_high",
      bitDepth: 8
    }),
    normalizePreset({
      id: "av1-1080-10bit",
      name: "AV1 1080p 10bit",
      codec: "av1",
      resolutionMode: "short_edge",
      shortEdge: 1080,
      bitrateMode: "target_mbps",
      targetBitrateMbps: 8,
      suffix: "_av1_1080p"
    }),
    normalizePreset({
      id: "prores-422-lt",
      name: "ProRes 422 LT",
      codec: "prores",
      chroma: "422",
      bitrateMode: "source_multiplier",
      bitrateMultiplier: 1,
      suffix: "_prores422lt"
    }),
    normalizePreset({ id: "h265-hlg-10bit", name: "H.265 HLG 10bit", codec: "h265", colorSpace: "rec2020", hdrMode: "hlg", hardware: "cpu", suffix: "_hlg" }),
    normalizePreset({ id: "h265-hdr10-10bit", name: "H.265 HDR10 10bit", codec: "h265", colorSpace: "rec2020", hdrMode: "hdr10", hardware: "cpu", suffix: "_hdr10" }),
    normalizePreset({ id: "dolby-vision-preserve", name: "Dolby Vision 保留导出", codec: "h265", hdrMode: "dolby_vision", resolutionMode: "source", suffix: "_dovi" })
  ];
}

function demoQueue(presetId: string): QueueItem[] {
  const rows: Array<Pick<QueueItem, "fileName" | "codec" | "width" | "height" | "fps" | "bitrate" | "duration" | "sizeBytes" | "isPanorama" | "progress" | "status">> = [
    { fileName: "Mountains_01.mov", codec: "HEVC 10-bit", width: 3840, height: 2160, fps: "29.97 fps", bitrate: 148000000, duration: 138, sizeBytes: 1288490188, isPanorama: false, progress: 62, status: "正在编码" },
    { fileName: "Waterfall_02.mp4", codec: "H.264 8-bit", width: 3840, height: 2160, fps: "59.94 fps", bitrate: 84000000, duration: 494, sizeBytes: 268435456, isPanorama: false, progress: 0, status: "排队中" },
    { fileName: "City_Night_03.mov", codec: "ProRes 422 HQ", width: 4096, height: 2160, fps: "23.98 fps", bitrate: 310000000, duration: 92, sizeBytes: 2630667468, isPanorama: true, progress: 0, status: "排队中" },
    { fileName: "Event_Interview_01.mov", codec: "H.264 10-bit", width: 1920, height: 1080, fps: "25 fps", bitrate: 58000000, duration: 311, sizeBytes: 134217728, isPanorama: false, progress: 15, status: "正在编码" },
    { fileName: "Product_Demo_01.mov", codec: "ProRes 422 HQ", width: 3840, height: 2160, fps: "29.97 fps", bitrate: 220000000, duration: 118, sizeBytes: 1932735283, isPanorama: false, progress: 0, status: "等待中" },
    { fileName: "Event_Stage_02.mp4", codec: "AV1 Main", width: 1920, height: 1080, fps: "50 fps", bitrate: 30000000, duration: 183, sizeBytes: 220200960, isPanorama: false, progress: 0, status: "等待中" }
  ];

  return rows.map((row, index) => ({
    id: `demo-${index}`,
    thumbnail: index === 0 ? editorDemoFrame : undefined,
    source: `D:/Media/${row.fileName}`,
    selected: true,
    presetId,
    output: `D:/Output/${row.fileName.replace(/\.[^.]+$/, "_encoded.mp4")}`,
    bitDepth: row.codec.includes("10") ? 10 : 8,
    chroma: row.codec.includes("ProRes") ? "422" : "420",
    colorSpace: index === 0 ? "bt2020" : "bt709",
    colorTransfer: index === 0 ? "arib-std-b67" : "bt709",
    hdrMode: index === 0 ? "hlg" : "sdr",
    hdrSignal: index === 0 ? "hlg" : "sdr",
    colorRange: "tv",
    peakLuminance: index === 0 ? 1000 : 0,
    audioTracks: index === 1 ? 1 : index === 2 ? 0 : 1,
    subtitleTracks: index === 1 ? 1 : 0,
    panoramaTagged: row.isPanorama && index === 2,
    mediaKind: index === 1 ? "audio" : "video",
    sequencePattern: "",
    sequenceStartNumber: 0,
    sequenceFrameCount: 0,
    sequenceFps: 30,
    sequencePixelAspect: 1,
    hasAlpha: index === 0,
    exportAlphaMask: index === 0,
    alphaOutput: index === 0 ? `D:/Output/${row.fileName.replace(/\.[^.]+$/, "_alpha.mp4")}` : "",
    externalAudio: index === 2 ? "D:/Media/ambient.wav" : "",
    audioVisual: "timecode",
    ...row
  }));
}

function upsertPreset(items: Preset[], preset: Preset): Preset[] {
  const existing = items.find((item) => item.id === preset.id);
  if (!existing) return [...items, preset];
  const previous = presetGroup(existing);
  const groupId: Preset["groupId"] = existing.groupId || (previous === presetGroup({ ...preset, groupId: "" }) ? "" : previous);
  return items.map((item) => item.id === preset.id ? { ...preset, groupId } : item);
}
