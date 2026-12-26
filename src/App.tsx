import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import packageMetadata from "../package.json";
import appIcon from "../assets/app-icon.png";
import { applyTheme } from "./theme";
import { ThemeSettings } from "./ThemeSettings";
import { useImportRows } from "./useImportRows";
import { useCrfForecast } from "./useCrfForecast";
import { AssociationGuides, sameOutputSettings } from "./AssociationGuides";
import { useSegmentGroups } from "./useSegmentGroups";
import { PresetList, PresetMoveMenu, usePresetOrder } from "./PresetList";
import { Insta360Settings } from "./Insta360Settings";
import { MediaEditor, mediaEditSummary, constrainMediaEdits, isPanoramaMedia, trimOnlyEdits } from "./MediaEditor";
import {
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Clock3,
  Cpu,
  Edit3,
  FilePlus2,
  Film,
  Folder,
  FolderOpen,
  HelpCircle,
  Images,
  LoaderCircle,
  PanelLeftClose,
  PanelLeftOpen,
  Play,
  Plus,
  Save,
  ScanLine,
  Search,
  Settings,
  ShieldCheck,
  SlidersHorizontal,
  Square,
  Trash2,
  X,
  Zap
} from "lucide-react";
import {
  cancelEncode,
  defaultPreferences,
  deletePreset as removePreset,
  getPlatformInfo,
  getToolStatus,
  isTauriRuntime,
  loadPresets,
  normalizePreset,
  patchPreset,
  onEncodeProgress,
  onNativeDrop,
  pickFolder,
  pickAudioFiles,
  pickLutFiles,
  pickOutputFolder,
  pickSequenceFolder,
  pickSequenceFrame,
  pickVideoFiles,
  prepareMediaImport,
  probeMediaFile,
  probePaths,
  probeSequencePaths,
  scheduleMediaThumbnail,
  revealPath,
  savePreset,
  savePreferences,
  setAdaptiveConcurrency,
  startEncode
} from "./tauri";
import type { AppPreferences, EncodeJob, Hardware, MediaEdits, PlatformInfo, Preset, QueueItem, SourceColorChoice, ToolStatus } from "./types";
import { codecLabels, compressionError, compressionSummary, OutputSettings, presetSummary } from "./OutputSettings";
import { outputExtension } from "./outputFormat";

const defaultPlatform: PlatformInfo = { os: "unknown", accelerators: ["auto", "cpu"] };
const defaultToolStatus: ToolStatus = { ffmpeg: "检测中", ffprobe: "检测中", encoders: [], ok: false };

const packageVersion = typeof packageMetadata.version === "string" && packageMetadata.version.trim()
  ? packageMetadata.version
  : "unknown";
const displayVersion = typeof packageMetadata.displayVersion === "string" && packageMetadata.displayVersion.trim()
  ? packageMetadata.displayVersion
  : deriveDisplayVersion(packageVersion);
const functionVersion = deriveFunctionVersion(displayVersion);

type ContextMenuState = {
  kind: "preset" | "media";
  id: string;
  left: number;
  top: number;
};

/** 折叠面板状态：记忆在 localStorage，重启应用后仍保持上次展开的分组。 */
function useToggleState(key: string, initial: boolean) {
  const [open, setOpen] = useState(() => {
    try {
      const stored = localStorage.getItem(key);
      return stored === null ? initial : stored === "1";
    } catch {
      return initial;
    }
  });
  const toggle = () => {
    setOpen((current) => {
      const next = !current;
      try {
        localStorage.setItem(key, next ? "1" : "0");
      } catch {
        /* 存储不可用时仅切换内存状态 */
      }
      return next;
    });
  };
  const set = (value: boolean) => {
    setOpen(value);
    try {
      localStorage.setItem(key, value ? "1" : "0");
    } catch {
      /* 存储不可用时仅更新内存状态 */
    }
  };
  return [open, toggle, set] as const;
}

export default function App({ initialPreferences, preferencesError }: {
  initialPreferences: AppPreferences;
  preferencesError: string;
}) {
  const [platform, setPlatform] = useState<PlatformInfo>(defaultPlatform);
  const [toolStatus, setToolStatus] = useState<ToolStatus>(defaultToolStatus);
  const [presets, setPresets] = useState<Preset[]>([]);
  const [activePresetId, setActivePresetId] = useState("");
  const [outputPreset, setOutputPreset] = useState<Preset>();
  const [queue, setQueue] = useState<QueueItem[]>([]);
  const { rows, beginImportRows, dropImportRows, endImportRows, pendingSelection, pendingPresets, changeSelection } = useImportRows(queue, setQueue);
  const [filter, setFilter] = useState("");
  const [presetFilter, setPresetFilter] = useState("");
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [mediaInfoItemId, setMediaInfoItemId] = useState("");
  const [mediaEditorItemId, setMediaEditorItemId] = useState("");
  const [presetRailCollapsed, togglePresetRail] = useToggleState("vsc.presetRailCollapsed", false);
  const [presetListOpen, togglePresetList] = useToggleState("vsc.presetListOpen", true);
  const [presetEditorOpen, setPresetEditorOpen] = useState(false);
  const [presetDraft, setPresetDraft] = useState<Preset>();
  const [overwrite, setOverwrite] = useState<{ target: Preset; draft: Preset }>();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [sdkSetupBusy, setSdkSetupBusy] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);
  const [addMenuOpen, setAddMenuOpen] = useState(false);
  const addMenuRef = useRef<HTMLDivElement>(null);
  const addMenuOpener = useRef<HTMLButtonElement | null>(null);
  const [settingsMessage, setSettingsMessage] = useState("");
  const [sequenceImportOpen, setSequenceImportOpen] = useState(false);
  const [sequenceDraft, setSequenceDraft] = useState<QueueItem>();
  const [contextMenu, setContextMenu] = useState<ContextMenuState>();
  const contextMenuRef = useRef<HTMLDivElement>(null);
  const contextMenuOpener = useRef<HTMLElement | null>(null);
  const [preferences, setPreferences] = useState(initialPreferences);
  const [preferencesDraft, setPreferencesDraft] = useState(initialPreferences);
  useEffect(() => {
    if (!addMenuOpen) return;
    addMenuRef.current?.querySelector<HTMLButtonElement>(".add-media-menu button")?.focus();
    const dismissOutside = (event: Event) => {
      if (event.target !== addMenuOpener.current && !addMenuRef.current?.contains(event.target as Node)) setAddMenuOpen(false);
    };
    document.addEventListener("pointerdown", dismissOutside);
    document.addEventListener("focusin", dismissOutside);
    return () => {
      document.removeEventListener("pointerdown", dismissOutside);
      document.removeEventListener("focusin", dismissOutside);
    };
  }, [addMenuOpen]);

  function toggleAddMenu(event: React.MouseEvent<HTMLButtonElement>) {
    addMenuOpener.current = event.currentTarget;
    setAddMenuOpen((open) => !open);
  }

  function closeAddMenu() {
    setAddMenuOpen(false);
    addMenuOpener.current?.focus({ preventScroll: true });
  }
  useLayoutEffect(() => {
    applyTheme(settingsOpen ? preferencesDraft.theme : preferences.theme);
  }, [settingsOpen, preferencesDraft.theme, preferences.theme]);
  // Hidden WebViews can suspend animation frames. Reveal immediately after
  // applying the CSS variables, before the device/tool probes start.
  useLayoutEffect(() => {
    if (isTauriRuntime) void getCurrentWindow().show();
  }, []);
  const [adaptiveConcurrency, setAdaptiveConcurrencyState] = useState(false);
  const adaptiveConcurrencyRef = useRef(false);
  const activeSessionRef = useRef("");
  const adaptiveUpdateRef = useRef<Promise<void>>(Promise.resolve());
  const [encodingIds, setEncodingIds] = useState<string[]>([]);
  const [isImporting, setIsImporting] = useState(false);
  const [importDescription, setImportDescription] = useState("");
  const [starting, setStarting] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [activeJobIds, setActiveJobIds] = useState<string[]>([]);
  const [encodeStartedAt, setEncodeStartedAt] = useState<number | null>(null);
  const [clockNow, setClockNow] = useState(Date.now());
  const [marquee, setMarquee] = useState<{ left: number; top: number; width: number; height: number } | null>(null);
  const [lastError, setLastError] = useState(preferencesError);
  const [notice, setNotice] = useState("");
  const presetOrder = usePresetOrder(presets, setPresets, setNotice, setLastError);
  const [log, setLog] = useState<string[]>(["FFmpeg 环境检测中…", "等待添加媒体"]);
  const simulationTimer = useRef<number | null>(null);
  const importInProgress = useRef(false);
  const queueRef = useRef(queue);
  queueRef.current = queue;
  const thumbnailGeneration = useRef(0);
  const cancelTimer = useRef<number>();
  const cancellingRef = useRef(false);
  const runningIds = useRef(new Set<string>());
  const queueBodyRef = useRef<HTMLDivElement>(null);
  const detailsControlRef = useRef<HTMLDivElement>(null);
  const detailsButtonRef = useRef<HTMLButtonElement>(null);
  const selectionAnchor = useRef("");
  const suppressRowClick = useRef(false);
  const marqueeStart = useRef<{
    x: number;
    y: number;
    clientX: number;
    clientY: number;
    pointerId: number;
    additive: boolean;
    initialSelected: Set<string>;
    dragging: boolean;
  } | null>(null);

  const activePreset = outputPreset;
  const selectedItems = useMemo(() => queue.filter((item) => item.selected), [queue]);
  const visibleItems = useMemo(() => {
    const query = filter.trim().toLowerCase();
    return query ? rows.filter((row) => row.fileName.toLowerCase().includes(query)
      || ("members" in row && row.members?.some((part) => part.fileName.toLowerCase().includes(query)))) : rows;
  }, [filter, rows]);
  const selectedCount = rows === queue ? selectedItems.length : rows.reduce((sum, row) => sum + Number(row.selected), 0);
  const pendingCount = rows.length - queue.length;
  const selectedPending = selectedCount > selectedItems.length;
  const isEncoding = encodingIds.length > 0;
  const merge = useSegmentGroups(queue, setQueue,
    isImporting || isEncoding || !!mediaEditorItemId || !!mediaInfoItemId,
    setNotice, setLastError);
  const mixedPresets = selectedItems.some((item) => !sameOutputSettings(presetForItem(item, presets, activePreset), activePreset));
  // Equal settings can come from unrelated presets. An overwrite must have a
  // single, still-existing source, even after switching between custom rows.
  const baseId = activePresetId || activePreset?.basePresetId;
  const basePreset = baseId && !mixedPresets && selectedItems.every((item) =>
    (item.customPreset ? item.customPreset.basePresetId : item.presetId) === baseId)
    ? presets.find((preset) => preset.id === baseId) : undefined;
  const overwriteTarget = activePresetId ? undefined : basePreset;
  const losslessOnly = selectedItems.length > 0 && selectedItems.every((item) => presetForItem(item, presets, activePreset)?.codec === "copy");
  // Identical output settings can belong to different saved or custom presets.
  // Inspecting a selection does not apply its settings to any other row.
  const inspectedPreset = selectedItems[0] && presetForItem(selectedItems[0], presets, activePreset);
  useLayoutEffect(() => {
    if (!inspectedPreset || inspectedPreset === activePreset ||
        !selectedItems.every((item) => sameOutputSettings(presetForItem(item, presets, activePreset), inspectedPreset))) return;
    setOutputPreset(inspectedPreset);
    setActivePresetId(selectedItems[0].customPreset ? "" : inspectedPreset.id);
  }, [inspectedPreset, selectedItems, presets, activePreset]);
  const totalSourceSize = selectedItems.reduce((sum, item) => sum + item.sizeBytes, 0);
  const forecastJobs = useMemo(() => queue.map(item => ({
    item, preset: presetForItem(item, presets, activePreset)
  })), [queue, presets, activePreset]);
  const crfForecast = useCrfForecast(forecastJobs, isEncoding || isImporting || merge.scanning || !toolStatus.ok, setNotice);
  const forecastMethod = !crfForecast.count ? "根据当前预设估算"
    : crfForecast.sampled === 0 ? "CRF 参数快估"
    : crfForecast.sampled === selectedCount ? "CRF 抽样预测"
    : `已抽样 ${crfForecast.sampled} / ${selectedCount} 项`;
  const totalEstimatedSize = selectedItems.reduce<number | null>(
    (sum, item) => {
      const estimate = estimateOutputBytes(item, presetForItem(item, presets, activePreset), crfForecast.get(item)?.bytes);
      return sum === null || estimate === null ? null : sum + estimate;
    },
    0
  );
  const hasCompressionErrors = selectedItems.some((item) => {
    const preset = presetForItem(item, presets, activePreset);
    return preset && Boolean(compressionError(preset));
  });
  const totalEstimateLabel = hasCompressionErrors ? "检查压缩设置" : crfForecast.unavailable ? "暂无法估算" : formatEstimatedBytes(totalEstimatedSize, !!crfForecast.count);
  const savings = totalSourceSize > 0 && totalEstimatedSize !== null ? Math.round((1 - totalEstimatedSize / totalSourceSize) * 100) : 0;
  const activeIds = useMemo(() => new Set(activeJobIds), [activeJobIds]);
  const batch = isEncoding ? queue.filter((item) => activeIds.has(item.id)) : queue;
  const completedCount = batch.filter((item) => item.status.includes("完成")).length;
  const failedCount = batch.filter((item) => item.status.includes("失败")).length;
  let activeDuration = 0;
  let processed = 0;
  for (const item of isEncoding ? batch : []) {
    const duration = editedDuration(item) || 1;
    activeDuration += duration;
    processed += duration * (item.status.includes("失败") ? 100 : item.progress);
  }
  const progressRatio = activeDuration > 0 ? processed / activeDuration : 0;
  const overallProgress = Math.min(isEncoding ? 99 : 100, Math.floor(progressRatio));
  const remainingTimeLabel = stopping ? "正在取消…" : isEncoding && encodeStartedAt
    ? estimateRemainingTime(progressRatio, clockNow - encodeStartedAt)
    : "计算中…";

  useEffect(() => {
    let cancelled = false;
    getPlatformInfo().then(setPlatform);
    getToolStatus().then((status) => {
      setToolStatus(status);
      setLog(status.ok ? ["FFmpeg 与 ffprobe 已就绪", "等待添加媒体"] : ["编码工具检测失败"]);
    });
    (async () => {
      try {
        const items = await loadPresets();
        if (cancelled) return;
        const normalized = items.map(normalizePreset);
        const preferred = normalized.find((preset) => preset.id === "h265-crf-23") ?? normalized[0];
        const initial = preferred ?? normalizePreset({
          id: crypto.randomUUID(),
          name: "未保存的输出设置",
          codec: "h265", bitrateMode: "crf", crf: 23, suffix: "_h265_crf23",
          hardware: initialPreferences.defaultHardware,
          outputMode: initialPreferences.defaultOutputMode,
          outputDir: initialPreferences.defaultOutputDir,
          keepTimes: initialPreferences.keepTimesByDefault
        });
        setPresets(normalized);
        setActivePresetId(preferred?.id ?? "");
        setOutputPreset(initial);
        if (!isTauriRuntime) {
          const demo = await probePaths(["demo"], initial.id);
          if (!cancelled) setQueue(demo.map((item) => ({ ...item, selected: true, status: "就绪", progress: 0 })));
        }
      } catch (error) {
        if (!cancelled) {
          const message = error instanceof Error ? error.message : String(error);
          setLastError(message);
          setLog((lines) => [`便携配置加载失败：${message}`, ...lines].slice(0, 120));
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let active = true;
    const registration = onEncodeProgress((payload) => {
      if (!active || payload.sessionId !== activeSessionRef.current || !runningIds.current.has(payload.itemId)) return;
      const terminal = payload.ok === true || payload.ok === false;
      if (cancellingRef.current && !terminal) return;
      setQueue((items) =>
        items.map((item) => {
          if (item.id !== payload.itemId) return item;
          return {
            ...item,
            progress: terminal ? payload.progress : Math.max(item.progress, payload.progress),
            status: payload.status,
            output: payload.output ?? item.output,
            alphaOutput: payload.ok === false
              && !payload.status.includes("时间恢复失败")
              && (payload.status.includes("失败") || payload.status.includes("取消"))
              ? ""
              : payload.alphaOutput ?? item.alphaOutput
          };
        })
      );
      if (payload.message) setLog((lines) => [payload.message!, ...lines].slice(0, 120));
      if (payload.ok === false && payload.message) setLastError(payload.message);
      if (terminal) {
        runningIds.current.delete(payload.itemId);
        setEncodingIds((ids) => ids.filter((id) => id !== payload.itemId));
        // A very short copy can finish before startEncode resolves. In that
        // case React may batch the entire run without an isEncoding change.
        if (!runningIds.current.size) resetSession();
      }
    });
    return () => {
      active = false;
      void registration.then((dispose) => dispose());
      window.clearTimeout(cancelTimer.current);
    };
  }, []);

  const nativeDropHandler = useRef(addPaths);
  nativeDropHandler.current = addPaths;
  useEffect(() => {
    let active = true;
    const registration = onNativeDrop((paths) => {
      if (active) void nativeDropHandler.current(paths);
    });
    return () => {
      active = false;
      void registration.then((dispose) => dispose());
    };
  }, []);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(""), 2200);
    return () => window.clearTimeout(timer);
  }, [notice]);

  function resetSession() {
    window.clearTimeout(cancelTimer.current);
    setEncodeStartedAt(null);
    setStarting(false);
    setStopping(false);
    cancellingRef.current = false;
    activeSessionRef.current = "";
  }

  useEffect(() => {
    if (!isEncoding) resetSession();
  }, [isEncoding]);

  useEffect(() => {
    if (!isEncoding) return;
    const timer = window.setInterval(() => setClockNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [isEncoding]);

  useEffect(() => {
    if (!contextMenu) return;
    contextMenuRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({ preventScroll: true });
    const closeOnPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null;
      if (!target?.closest(".context-menu")) setContextMenu(undefined);
    };
    const closeOnKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setContextMenu(undefined);
        contextMenuOpener.current?.focus({ preventScroll: true });
      }
    };
    const closeOnViewportChange = () => setContextMenu(undefined);
    window.addEventListener("pointerdown", closeOnPointerDown);
    window.addEventListener("keydown", closeOnKeyDown);
    window.addEventListener("resize", closeOnViewportChange);
    window.addEventListener("scroll", closeOnViewportChange, true);
    return () => {
      window.removeEventListener("pointerdown", closeOnPointerDown);
      window.removeEventListener("keydown", closeOnKeyDown);
      window.removeEventListener("resize", closeOnViewportChange);
      window.removeEventListener("scroll", closeOnViewportChange, true);
    };
  }, [contextMenu]);

  useEffect(() => {
    if (!detailsOpen) return;
    const closeOnPointerDown = (event: PointerEvent) => {
      if (!detailsControlRef.current?.contains(event.target as Node)) setDetailsOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setDetailsOpen(false);
      detailsButtonRef.current?.focus();
    };
    const closeOnFocusOutside = (event: FocusEvent) => {
      if (!detailsControlRef.current?.contains(event.target as Node)) setDetailsOpen(false);
    };
    window.addEventListener("pointerdown", closeOnPointerDown);
    window.addEventListener("keydown", closeOnEscape);
    window.addEventListener("focusin", closeOnFocusOutside);
    return () => {
      window.removeEventListener("pointerdown", closeOnPointerDown);
      window.removeEventListener("keydown", closeOnEscape);
      window.removeEventListener("focusin", closeOnFocusOutside);
    };
  }, [detailsOpen]);

  useEffect(() => () => {
    if (simulationTimer.current !== null) window.clearInterval(simulationTimer.current);
  }, []);

  async function addPaths(paths: string[]) {
    await importVideos(async () => paths);
  }

  async function importVideos(getPaths: () => Promise<string[]>) {
    if (importInProgress.current || !activePreset) return;
    const presetId = activePreset.id;
    importInProgress.current = true;
    try {
      const paths = await getPaths();
      if (!paths.length) return;
      setIsImporting(true);
      setImportDescription("正在查找媒体文件");
      setLastError("");
      const plan = await prepareMediaImport(paths, presetId,
        queueRef.current.flatMap((item) => item.segments?.map((part) => part.source) ?? [item.source]));
      if (!plan.paths.length) {
        setNotice("所选媒体已在队列中");
        return;
      }
      const sourceOrder = new Set(plan.paths);
      const cachedSources = new Set(plan.cached.map((item) => item.source));
      const missing = plan.paths.filter((source) => !cachedSources.has(source));
      beginImportRows(missing.length ? plan.paths : []);
      for (const source of missing) {
        pendingPresets.current.set(source, { presetId, customPreset: activePresetId ? undefined : activePreset });
      }
      const generation = thumbnailGeneration.current;
      let imported = 0;
      const errors: string[] = [];
      let additions: QueueItem[] = [];
      let failures: string[] = [];
      let thumbnails = new Map<string, string>();
      let timer: number | undefined;
      const flush = () => {
        window.clearTimeout(timer);
        timer = undefined;
        if (failures.length) {
          dropImportRows(failures);
          failures = [];
        }
        const ready: QueueItem[] = additions.map((item) => ({
          ...item,
          ...(pendingPresets.current.get(item.source) ?? { customPreset: activePresetId ? undefined : activePreset }),
          selected: pendingSelection.current.get(item.source) ?? true,
          status: "就绪"
        }));
        const images = thumbnails;
        additions = [];
        thumbnails = new Map();
        if (!ready.length && !images.size) return;
        setQueue((current) => {
          const withThumbnail = (item: QueueItem) => images.has(item.id) ? { ...item, thumbnail: images.get(item.id) } : item;
          const rows = images.size ? current.map((item) => item.members?.some((part) => images.has(part.id))
            ? { ...withThumbnail(item), members: item.members.map(withThumbnail) }
            : withThumbnail(item)) : current;
          if (!ready.length) return rows;
          const incoming = new Map(ready.map((item) => [item.source, images.has(item.id) ? { ...item, thumbnail: images.get(item.id) } : item]));
          const previous = rows.filter((item) => {
            if (!sourceOrder.has(item.source)) return true;
            incoming.set(item.source, item);
            return false;
          });
          for (const source of plan.paths) {
            const item = incoming.get(source);
            if (item) previous.push(item);
          }
          return previous;
        });
      };
      const scheduleFlush = () => { timer ??= window.setTimeout(flush, 32); };
      const publish = (items: QueueItem[]) => {
        if (!items.length) return;
        const first = imported === 0;
        imported += items.length;
        additions.push(...items);
        if (first) flush();
        else scheduleFlush();
        for (const item of items) {
          scheduleMediaThumbnail(item, () => generation === thumbnailGeneration.current, (thumbnail) => {
            thumbnails.set(item.id, thumbnail);
            scheduleFlush();
          });
        }
      };
      publish(plan.cached);
      if (missing.length) {
        const first = missing[0].split(/[\\/]/).pop();
        setImportDescription(`正在读取 ${first} 等 ${missing.length} 个媒体的信息`);
        let next = 0;
        async function probeNext() {
          while (next < missing.length) {
            const source = missing[next++];
            try {
              publish([await probeMediaFile(source, presetId)]);
            } catch (error) {
              errors.push(`${source}：${String(error)}`);
              failures.push(source);
              scheduleFlush();
            }
          }
        }
        await Promise.all(Array.from({ length: Math.min(4, missing.length) }, probeNext));
      }
      flush();
      if (errors.length) setLastError(`${errors.length} 个媒体读取失败\n${errors.slice(0, 3).join("\n")}`);
      setLog((lines) => [`已导入 ${imported} 个媒体${errors.length ? `，失败 ${errors.length} 个` : ""}`, ...errors, ...lines].slice(0, 120));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      setLog((lines) => [`导入失败：${message}`, ...lines].slice(0, 120));
    } finally {
      endImportRows();
      importInProgress.current = false;
      setIsImporting(false);
    }
  }

  async function importSequence(getPaths: () => Promise<string[]>) {
    if (importInProgress.current || !activePreset) return;
    importInProgress.current = true;
    setIsImporting(true);
    setImportDescription("正在识别序列帧");
    setSequenceImportOpen(false);
    try {
      const paths = await getPaths();
      if (!paths.length) return;
      setLastError("");
      const items = await probeSequencePaths(paths, activePreset.id, preferences.defaultSequenceFps);
      setQueue((existing) => mergeQueue(existing, items.map((item) => ({
        ...item,
        customPreset: activePresetId ? undefined : activePreset,
        selected: true,
        status: "就绪",
        output: previewOutput(item, activePreset)
      })), platform.os === "windows"));
      setLog((lines) => [`已导入 ${items.length} 个序列帧媒体`, ...lines].slice(0, 120));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      setLog((lines) => [`序列导入失败：${message}`, ...lines].slice(0, 120));
    } finally {
      importInProgress.current = false;
      setIsImporting(false);
    }
  }

  function saveSequenceDraft() {
    if (!sequenceDraft) return;
    const fps = Number.isFinite(sequenceDraft.sequenceFps) ? Math.max(0.001, sequenceDraft.sequenceFps) : preferences.defaultSequenceFps;
    const next = {
      ...sequenceDraft,
      width: Math.max(2, Math.round(sequenceDraft.width)),
      height: Math.max(2, Math.round(sequenceDraft.height)),
      sequenceFps: fps,
      sequencePixelAspect: Math.max(0.001, sequenceDraft.sequencePixelAspect),
      fps: `${Number(fps.toFixed(3))} fps`,
      duration: sequenceDraft.sequenceFrameCount / fps,
      output: activePreset ? previewOutput(sequenceDraft, activePreset) : sequenceDraft.output
    };
    setQueue((items) => items.map((item) => item.id === next.id ? next : item));
    setSequenceDraft(undefined);
    setNotice("序列设置已更新");
  }

  function updateActivePreset(patch: Partial<Preset>) {
    if (!activePreset) return;
    const next = { ...patchPreset(activePreset, { ...patch, id: crypto.randomUUID() }), basePresetId: basePreset?.id };
    if (pendingCount) {
      for (const row of rows) {
        if ("pending" in row && row.selected) pendingPresets.current.set(row.source, { presetId: next.id, customPreset: next });
      }
    }
    setOutputPreset(next);
    setActivePresetId("");
    setQueue((items) => items.map((item) => item.selected && !isItemEncoding(item)
      ? { ...item, presetId: next.id, customPreset: next, output: previewOutput(item, next), progress: 0, status: "就绪", alphaOutput: "" }
      : item));
  }

  function choosePreset(id: string) {
    const next = presets.find((preset) => preset.id === id);
    if (!next) return;
    if (pendingCount) {
      for (const row of rows) {
        if ("pending" in row && row.selected) pendingPresets.current.set(row.source, { presetId: id, customPreset: undefined });
      }
    }
    setActivePresetId(id);
    setOutputPreset({ ...next });
    setQueue((items) =>
      items.map((item) =>
        item.selected && !isItemEncoding(item)
          ? { ...item, presetId: id, customPreset: undefined, output: previewOutput(item, next), progress: 0, status: "就绪", alphaOutput: "" }
          : item
      )
    );
  }

  function createPreset() {
    const next = patchPreset(activePreset ?? normalizePreset({}), {
      id: crypto.randomUUID(),
      groupId: "",
      name: "新预设",
      codec: activePreset?.codec ?? "h265",
      hardware: activePreset?.hardware ?? preferences.defaultHardware,
      outputMode: activePreset?.outputMode ?? preferences.defaultOutputMode,
      outputDir: activePreset?.outputDir ?? preferences.defaultOutputDir,
      keepTimes: activePreset?.keepTimes ?? preferences.keepTimesByDefault
    });
    setPresetDraft(next);
    setPresetEditorOpen(true);
  }

  function editPreset(preset: Preset) {
    setPresetDraft({ ...preset });
    setPresetEditorOpen(true);
  }

  async function writeLibraryPreset(preset: Preset, replacingDraft?: Preset) {
    const saved = await savePreset(normalizePreset(preset));
    const updated = saved.find((entry) => entry.id === preset.id);
    if (!updated) throw new Error("未找到保存后的预设");
    setPresets(saved);
    if (replacingDraft || updated.id === activePresetId) {
      setActivePresetId(updated.id);
      setOutputPreset(updated);
    }
    if (replacingDraft) {
      for (const row of rows) {
        if ("pending" in row && row.selected && pendingPresets.current.get(row.source)?.customPreset?.id === replacingDraft.id) {
          pendingPresets.current.set(row.source, { presetId: updated.id });
        }
      }
    }
    setQueue((items) => items.map((item) => {
      const linked = !item.customPreset && item.presetId === updated.id;
      const editing = replacingDraft && item.selected && item.customPreset?.id === replacingDraft.id;
      if ((!linked && !editing) || isItemEncoding(item)) return item;
      return { ...item, presetId: updated.id, customPreset: undefined,
        output: previewOutput(item, updated), progress: 0, status: "就绪", alphaOutput: "" };
    }));
  }

  async function persistPresetDraft() {
    if (!presetDraft) return;
    await writeLibraryPreset({ ...presetDraft, name: presetDraft.name.trim() });
    setPresetEditorOpen(false);
    setNotice("预设已保存");
  }

  async function overwriteOriginal() {
    if (!overwrite) return;
    const { draft, target } = overwrite;
    if (draft.id !== activePreset?.id || draft.basePresetId !== target.id || overwriteTarget?.id !== target.id) {
      throw new Error("当前设置已变化，请重新选择要覆盖的预设。");
    }
    // The ordinary save operation also creates new presets. Do not let a
    // deleted source turn an overwrite into a silent re-creation.
    const original = (await loadPresets()).find((entry) => entry.id === target.id);
    if (!original) throw new Error("原预设已删除，请将当前设置另存为新预设。");
    if (original.name !== target.name) throw new Error("原预设已重命名，请重新选择后再覆盖。");
    await writeLibraryPreset({ ...draft, id: original.id, name: original.name, groupId: original.groupId }, draft);
    setOverwrite(undefined);
    setNotice(`已覆盖预设“${original.name}”`);
  }

  async function deleteSavedPreset(preset: Preset) {
    if (!window.confirm(`删除预设“${preset.name}”？此操作不会影响当前输出设置。`)) return;
    const saved = await removePreset(preset.id);
    setPresets(saved.map(normalizePreset));
    for (const [source, pending] of pendingPresets.current) {
      if (pending.presetId === preset.id && !pending.customPreset) {
        pendingPresets.current.set(source, { ...pending, customPreset: preset });
      }
    }
    // A deleted preset must not fall through to another row's active settings.
    setQueue((items) => items.map((item) => item.presetId === preset.id && !item.customPreset
      ? { ...item, customPreset: preset } : item));
    if (activePresetId === preset.id) setActivePresetId("");
    setNotice("预设已删除");
  }

  function openContextMenu(kind: ContextMenuState["kind"], id: string, event: React.MouseEvent<HTMLElement>) {
    event.preventDefault();
    event.stopPropagation();
    contextMenuOpener.current = event.currentTarget.matches(".preset-item")
      ? event.currentTarget.querySelector<HTMLElement>(".preset-apply")
      : event.currentTarget;
    if (kind === "media") {
      const item = queue.find((entry) => entry.id === id);
      if (item && !item.selected) {
        changeSelection((source) => source === item.source);
        selectionAnchor.current = item.source;
      }
    }
    const anchor = event.currentTarget.getBoundingClientRect();
    const keyboardClick = event.type === "click" && event.detail === 0;
    const clientX = keyboardClick ? anchor.right : event.clientX;
    const clientY = keyboardClick ? anchor.bottom : event.clientY;
    const width = 208;
    const height = kind === "preset" ? 304 : 184;
    setContextMenu({
      kind,
      id,
      left: Math.min(Math.max(8, clientX), Math.max(8, window.innerWidth - width - 8)),
      top: Math.min(Math.max(8, clientY), Math.max(8, window.innerHeight - height - 8))
    });
  }

  function copyPreset(preset: Preset) {
    setContextMenu(undefined);
    setPresetDraft(normalizePreset({ ...preset, id: crypto.randomUUID(), name: `${preset.name} 副本` }));
    setPresetEditorOpen(true);
    setNotice("已创建预设副本，请保存");
  }

  function isItemEncoding(item: QueueItem) {
    return (isEncoding && activeIds.has(item.id)) || item.status.includes("编码") || item.status.includes("排队");
  }

  function resetQueueItem(item: QueueItem) {
    if (isItemEncoding(item)) return;
    const preset = presetForItem(item, presets, activePreset);
    setQueue((items) => items.map((entry) => entry.id === item.id
      ? { ...entry, status: "就绪", progress: 0, output: preset ? previewOutput(entry, preset) : entry.output }
      : entry));
    setContextMenu(undefined);
    setNotice("已重置媒体状态");
  }

  function deleteQueueItem(item: QueueItem) {
    if (isItemEncoding(item)) return;
    dropImportRows([item.source]);
    setQueue((items) => items.filter((entry) => entry.id !== item.id));
    setActiveJobIds((ids) => ids.filter((id) => id !== item.id));
    setMediaInfoItemId((id) => id === item.id ? "" : id);
    setContextMenu(undefined);
    setNotice(`已删除 ${item.fileName}`);
  }

  function openMediaInfo(item: QueueItem) {
    setMediaInfoItemId(item.id);
    setContextMenu(undefined);
  }

  function openMediaEditor(item: QueueItem) {
    if (isItemEncoding(item)) {
      setNotice("请等待此素材编码结束后再编辑");
      return;
    }
    setContextMenu(undefined);
    setDetailsOpen(false);
    setMediaEditorItemId(item.id);
  }

  function applyMediaEdits(itemId: string, edits: MediaEdits) {
    setQueue((items) => items.map((item) => {
      if (item.id !== itemId || isItemEncoding(item)) return item;
      const preset = presetForItem(item, presets, activePreset);
      const changes = constrainMediaEdits(item, edits);
      const edited = changes.trimStart || changes.trimEnd || changes.crop || changes.canvasWidth || changes.lutEnabled !== null;
      const next = { ...item, edits: edited ? changes : undefined, progress: 0, status: "就绪", alphaOutput: "" };
      return { ...next, output: preset ? previewOutput(next, preset) : "" };
    }));
    setMediaEditorItemId("");
    setNotice("素材编辑已应用");
  }

  function togglePanorama(itemId: string) {
    setQueue((items) => items.map((item) => {
      if (item.id !== itemId || /\.insv$/i.test(item.source) || isItemEncoding(item)) return item;
      const next = { ...item, isPanorama: !item.isPanorama };
      if (next.edits) next.edits = constrainMediaEdits(next, next.edits);
      const preset = presetForItem(next, presets, activePreset);
      return { ...next, output: preset ? previewOutput(next, preset) : "" };
    }));
  }

  /** 未标注 / 错标的 HLG、PQ 素材由用户确认后手动指定解释方式，随任务一起交给后端。 */
  function setSourceColorOverride(itemId: string, choice: SourceColorChoice) {
    setQueue((items) => items.map((item) => item.id === itemId
      ? { ...item, sourceColorOverride: choice }
      : item));
  }

  async function revealItemPath(path: string) {
    if (!path) return;
    try {
      await revealPath(path);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      setNotice("无法打开文件夹");
    }
  }

  async function chooseExternalAudio(itemId: string) {
    const paths = await pickAudioFiles();
    const audio = paths[0];
    if (!audio) return;
    setQueue((items) => items.map((item) => item.id === itemId
      ? { ...item, externalAudio: audio, status: item.status.includes("编码") ? item.status : "就绪", progress: 0 }
      : item));
    setNotice("已添加外接音频");
  }

  function clearExternalAudio(itemId: string) {
    setQueue((items) => items.map((item) => item.id === itemId ? { ...item, externalAudio: "" } : item));
  }

  function toggleAlphaMask(itemId: string, enabled: boolean) {
    setQueue((items) => items.map((item) => item.id === itemId && item.hasAlpha && item.mediaKind !== "audio"
      ? { ...item, exportAlphaMask: enabled, alphaOutput: enabled ? item.alphaOutput : "" }
      : item));
  }

  function updateAudioVisual(itemId: string, audioVisual: QueueItem["audioVisual"]) {
    setQueue((items) => items.map((item) => item.id === itemId && item.mediaKind === "audio"
      ? { ...item, audioVisual }
      : item));
  }

  async function chooseOutputFolder() {
    const folder = await pickOutputFolder();
    if (folder) updateActivePreset({ outputDir: folder, outputMode: "single_folder" });
  }

  async function chooseLut() {
    const paths = await pickLutFiles();
    if (paths[0]) {
      updateActivePreset({ lutEnabled: true, lutName: paths[0] });
      setNotice("LUT 已加入当前预设");
    }
  }

  async function choosePresetLut() {
    const paths = await pickLutFiles();
    if (paths[0]) setPresetDraft((draft) => draft ? patchPreset(draft, { lutEnabled: true, lutName: paths[0] }) : draft);
  }

  async function choosePresetOutputFolder() {
    const folder = await pickOutputFolder();
    if (folder) setPresetDraft((draft) => draft ? patchPreset(draft, { outputDir: folder, outputMode: "single_folder" }) : draft);
  }

  async function chooseDefaultOutputFolder() {
    const folder = await pickOutputFolder();
    if (folder) setPreferencesDraft((draft) => ({ ...draft, defaultOutputDir: folder, defaultOutputMode: "single_folder" }));
  }

  async function commitPreferences() {
    const next = {
      ...preferencesDraft,
      defaultSequenceFps: Number.isFinite(preferencesDraft.defaultSequenceFps) && preferencesDraft.defaultSequenceFps > 0
        ? preferencesDraft.defaultSequenceFps
        : defaultPreferences.defaultSequenceFps
    };
    try {
      await savePreferences(next);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      setSettingsMessage(`保存失败：${message}`);
      return;
    }
    setPreferences(next);
    getToolStatus().then(setToolStatus).catch(() => {});
    setPreferencesDraft(next);
    setSettingsOpen(false);
    setNotice("应用设置已保存");
  }

  function applyPreferenceDefaults() {
    updateActivePreset({
      hardware: preferencesDraft.defaultHardware,
      outputMode: preferencesDraft.defaultOutputMode,
      outputDir: preferencesDraft.defaultOutputDir,
      keepTimes: preferencesDraft.keepTimesByDefault
    });
    setSettingsMessage("默认设置已应用到当前任务");
  }

  function clearQueue() {
    if (isEncoding) return;
    if (preferences.confirmBeforeClear && !window.confirm("清空当前媒体列表？")) return;
    thumbnailGeneration.current++;
    setQueue([]);
    setMediaInfoItemId("");
    setMediaEditorItemId("");
  }

  async function encodeSelected() {
    if (importInProgress.current || activeSessionRef.current || merge.scanning) return;
    const jobs: EncodeJob[] = selectedItems
      .map((item) => {
        const preset = presetForItem(item, presets, activePreset);
        return { item: preset?.codec === "copy" ? copySource(item) : item, preset };
      })
      .filter((job): job is EncodeJob => Boolean(job.preset));
    if (!jobs.length || !toolStatus.ok) return;
    const invalidJob = jobs.find((job) => compressionError(job.preset));
    if (invalidJob) {
      setNotice(compressionError(invalidJob.preset));
      return;
    }

    crfForecast.stop();
    if (preferences.autoOpenDetails) setDetailsOpen(true);
    setLastError("");
    const session = crypto.randomUUID();
    const ids = jobs.map((job) => job.item.id);
    const pending = new Set(ids);
    window.clearTimeout(cancelTimer.current);
    cancellingRef.current = false;
    activeSessionRef.current = session;
    runningIds.current = new Set(ids);
    setStarting(true);
    setStopping(false);
    setEncodingIds(ids);
    setActiveJobIds(ids);
    setEncodeStartedAt(null);
    setQueue((items) =>
      items.map((item) => (pending.has(item.id)
        ? { ...item, status: "排队中", progress: 0, output: "", alphaOutput: "" }
        : item))
    );
    try {
      // Start serially so a switch changed during preflight cannot launch stale parallel work.
      await startEncode(jobs, false, session);
      if (activeSessionRef.current !== session) return;
      setStarting(false);
      const startedAt = Date.now();
      setEncodeStartedAt(startedAt);
      setClockNow(startedAt);
      if (adaptiveConcurrencyRef.current) syncAdaptiveConcurrency(session);
      setLog((lines) => [`编码会话已启动 · ${session}`, ...lines].slice(0, 120));
      if (!isTauriRuntime) simulateEncode(ids, session);
    } catch (error) {
      if (activeSessionRef.current !== session) return;
      runningIds.current.clear();
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      setEncodingIds([]);
      setActiveJobIds([]);
      resetSession();
      const failedIds = new Set(jobs.map((job) => job.item.id));
      setQueue((items) => items.map((item) => (failedIds.has(item.id) ? { ...item, status: "失败" } : item)));
    }
  }

  function simulateEncode(ids: string[], session: string) {
    const progressById = new Map(ids.map((id) => [id, 0]));
    simulationTimer.current = window.setInterval(() => {
      if (activeSessionRef.current !== session) return;
      const running = ids.filter((id) => (progressById.get(id) ?? 0) > 0 && (progressById.get(id) ?? 0) < 100);
      const limit = adaptiveConcurrencyRef.current ? Math.max(1, Math.min(4, Math.floor((navigator.hardwareConcurrency || 1) / 4))) : 1;
      const selected = [...running];
      for (const id of ids) {
        if (selected.length >= limit) break;
        if (progressById.get(id) === 0) selected.push(id);
      }
      selected.forEach((id) => progressById.set(id, Math.min(100, (progressById.get(id) ?? 0) + 8)));
      setQueue((items) =>
        items.map((item) =>
          selected.includes(item.id)
            ? {
                ...item,
                progress: progressById.get(item.id) ?? 0,
                status: (progressById.get(item.id) ?? 0) >= 100
                  ? activePreset?.keepTimes ? "完成 · 已保留原始时间" : "完成"
                  : `编码中 ${progressById.get(item.id)}%`,
                alphaOutput: (progressById.get(item.id) ?? 0) >= 100 && item.exportAlphaMask && item.hasAlpha
                  ? previewAlphaOutput(item.output || previewOutput(item, activePreset ?? normalizePreset({})))
                  : item.alphaOutput
              }
            : item
        )
      );
      setEncodingIds(ids.filter((id) => (progressById.get(id) ?? 0) < 100));
      if (ids.every((id) => progressById.get(id) === 100)) {
        if (simulationTimer.current !== null) window.clearInterval(simulationTimer.current);
        simulationTimer.current = null;
        setEncodingIds([]);
        setLog((lines) => [`全部 ${ids.length} 个视频处理完成`, ...lines].slice(0, 120));
      }
    }, 260);
  }

  function syncAdaptiveConcurrency(session: string) {
    // Serialize updates so rapid clicks cannot leave the backend in an older state.
    adaptiveUpdateRef.current = adaptiveUpdateRef.current.then(async () => {
      if (activeSessionRef.current !== session) return;
      await setAdaptiveConcurrency(session, adaptiveConcurrencyRef.current);
    }).catch((error) => {
      setLog((lines) => [`并发设置更新：${String(error)}`, ...lines].slice(0, 120));
    });
  }

  function toggleAdaptiveConcurrency() {
    const enabled = !adaptiveConcurrencyRef.current;
    adaptiveConcurrencyRef.current = enabled;
    setAdaptiveConcurrencyState(enabled);
    if (!starting && activeSessionRef.current) syncAdaptiveConcurrency(activeSessionRef.current);
  }

  async function cancelCurrentEncoding() {
    const session = activeSessionRef.current;
    if (!isEncoding || !session || starting || cancellingRef.current) return;
    if (!isTauriRuntime) {
      if (simulationTimer.current !== null) window.clearInterval(simulationTimer.current);
      simulationTimer.current = null;
      setQueue((items) => items.map((item) => encodingIds.includes(item.id) ? { ...item, status: "已取消", progress: 0 } : item));
      setEncodingIds([]);
      setLog((lines) => ["编码任务已取消", ...lines].slice(0, 120));
      return;
    }
    const pending = new Set(runningIds.current);
    cancellingRef.current = true;
    setStopping(true);
    setQueue((items) => items.map((item) => pending.has(item.id) ? { ...item, status: "正在取消" } : item));
    try {
      await cancelEncode(session);
      if (activeSessionRef.current !== session || !runningIds.current.size) return;
      setLog((lines) => ["正在取消编码任务…", ...lines].slice(0, 120));
      cancelTimer.current = window.setTimeout(() => {
        if (activeSessionRef.current !== session || !cancellingRef.current) return;
        const waiting = new Set(runningIds.current);
        runningIds.current.clear();
        setQueue((items) => items.map((item) => waiting.has(item.id) ? { ...item, status: "已取消", progress: 0 } : item));
        setEncodingIds([]);
      }, 45000);
    } catch (error) {
      if (activeSessionRef.current !== session || !runningIds.current.size) return;
      cancellingRef.current = false;
      setStopping(false);
      setQueue((items) => items.map((item) => pending.has(item.id) && item.status === "正在取消"
        ? { ...item, status: item.progress > 0 ? "编码中" : "排队中" } : item));
      setLastError(error instanceof Error ? error.message : String(error));
    }
  }

  function updateItemSelection(source: string, selected: boolean, shiftKey: boolean) {
    const visibleSources = visibleItems.map((row) => row.source);
    const anchorIndex = visibleSources.indexOf(selectionAnchor.current);
    const itemIndex = visibleSources.indexOf(source);
    if (shiftKey && anchorIndex >= 0 && itemIndex >= 0) {
      const first = Math.min(anchorIndex, itemIndex);
      const last = Math.max(anchorIndex, itemIndex);
      const range = new Set(visibleSources.slice(first, last + 1));
      changeSelection((path, previous) => range.has(path) ? selected : previous);
    } else {
      changeSelection((path, previous) => path === source ? selected : previous);
    }
    selectionAnchor.current = source;
  }

  function handleRowClick(event: React.MouseEvent<HTMLElement>, source: string, selected: boolean) {
    if (suppressRowClick.current) return;
    if ((event.target as HTMLElement).closest("button, input, label, a")) return;
    if (event.shiftKey) {
      updateItemSelection(source, true, true);
    } else if (event.ctrlKey || event.metaKey) {
      updateItemSelection(source, !selected, false);
    } else {
      changeSelection((path) => path === source);
      selectionAnchor.current = source;
    }
  }

  function beginMarquee(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || (event.target as HTMLElement).closest("button, input, label, a")) return;
    const body = queueBodyRef.current;
    if (!body) return;
    const bounds = body.getBoundingClientRect();
    marqueeStart.current = {
      x: event.clientX - bounds.left + body.scrollLeft,
      y: event.clientY - bounds.top + body.scrollTop,
      clientX: event.clientX,
      clientY: event.clientY,
      pointerId: event.pointerId,
      additive: event.ctrlKey || event.metaKey,
      initialSelected: new Set(rows.filter((row) => row.selected).map((row) => row.source)),
      dragging: false
    };
  }

  function moveMarquee(event: React.PointerEvent<HTMLDivElement>) {
    const start = marqueeStart.current;
    const body = queueBodyRef.current;
    if (!start || !body || start.pointerId !== event.pointerId) return;
    if (!start.dragging && Math.hypot(event.clientX - start.clientX, event.clientY - start.clientY) < 5) return;
    if (!start.dragging) body.setPointerCapture(event.pointerId);
    start.dragging = true;
    event.preventDefault();
    const bounds = body.getBoundingClientRect();
    const currentX = event.clientX - bounds.left + body.scrollLeft;
    const currentY = event.clientY - bounds.top + body.scrollTop;
    const clientRect = {
      left: Math.min(start.clientX, event.clientX),
      right: Math.max(start.clientX, event.clientX),
      top: Math.min(start.clientY, event.clientY),
      bottom: Math.max(start.clientY, event.clientY)
    };
    const hits = new Set(
      Array.from(body.querySelectorAll<HTMLElement>("[data-source]"))
        .filter((row) => intersects(clientRect, row.getBoundingClientRect()))
        .map((row) => row.dataset.source!)
    );
    const visible = new Set(visibleItems.map((row) => row.source));
    changeSelection((source, previous) => visible.has(source)
      ? hits.has(source) || (start.additive && start.initialSelected.has(source))
      : previous);
    setMarquee({
      left: Math.min(start.x, currentX),
      top: Math.min(start.y, currentY),
      width: Math.abs(currentX - start.x),
      height: Math.abs(currentY - start.y)
    });
  }

  function endMarquee(event: React.PointerEvent<HTMLDivElement>) {
    const start = marqueeStart.current;
    const body = queueBodyRef.current;
    if (!start || start.pointerId !== event.pointerId) return;
    if (body?.hasPointerCapture(event.pointerId)) body.releasePointerCapture(event.pointerId);
    if (start.dragging) {
      suppressRowClick.current = true;
      window.setTimeout(() => { suppressRowClick.current = false; }, 0);
    }
    marqueeStart.current = null;
    setMarquee(null);
  }

  const hardwareSummary = mixedPresets ? "多种输出设置" : activePreset?.codec === "copy" ? "无损复制" : hardwareLabel(activePreset?.hardware ?? "auto", platform);
  const filteredPresets = presets.filter((preset) =>
    `${preset.name} ${codecLabels[preset.codec]} ${presetSummary(preset)}`.toLowerCase().includes(presetFilter.trim().toLowerCase())
  );

  return (
    <main className="composer-shell" onDragOver={(event) => event.preventDefault()} onDrop={handleBrowserDrop(addPaths)}>
      {adaptiveConcurrency && <div className="adaptive-edge" aria-hidden="true" />}
      <header className="titlebar">
        <div className="brand-lockup">
          <img className="brand-mark" src={appIcon} alt="" aria-hidden="true" />
          <strong>VideoSize Composer <span className="brand-version">{functionVersion}</span></strong>
        </div>
        <div className="titlebar-actions">
          <button className={`adaptive-toggle ${adaptiveConcurrency ? "is-on" : ""}`} role="switch" aria-checked={adaptiveConcurrency} aria-label="自适应并发" title={adaptiveConcurrency ? "自适应并发已开启，按硬件资源调度" : "自适应并发已关闭，任务依次执行"} onClick={toggleAdaptiveConcurrency}><span>自适应并发</span><span className="adaptive-toggle-track" aria-hidden="true"><span /></span></button>
          <button className="text-icon-button" onClick={() => { setPreferencesDraft(preferences); setSettingsMessage(""); setSettingsOpen(true); }}><Settings size={17} />设置</button>
          <button className="text-icon-button" onClick={() => setHelpOpen(true)}><HelpCircle size={17} />帮助</button>
        </div>
      </header>

      <section className={`workspace-grid ${presetRailCollapsed ? "preset-rail-is-collapsed" : ""}`}>
        <aside className={`preset-rail ${presetRailCollapsed ? "is-collapsed" : ""}`}>
          <div className="rail-heading">
            {!presetRailCollapsed && <><h2>预设</h2><button className="quiet-action" onClick={createPreset}><Plus size={16} />新建</button></>}
            <button className="icon-only rail-collapse" aria-label={presetRailCollapsed ? "展开预设抽屉" : "折叠预设抽屉"} title={presetRailCollapsed ? "展开预设抽屉" : "折叠预设抽屉"} aria-expanded={!presetRailCollapsed} onClick={togglePresetRail}>{presetRailCollapsed ? <PanelLeftOpen size={17} /> : <PanelLeftClose size={17} />}</button>
          </div>
          {!presetRailCollapsed && <>
            <SearchField value={presetFilter} onChange={setPresetFilter} placeholder="搜索我的预设" />

            <button className="preset-section-title" aria-expanded={presetListOpen} onClick={togglePresetList}><span>我的预设 <small>{filteredPresets.length}</small></span><ChevronDown size={15} className={presetListOpen ? "rotated" : ""} /></button>
            {presetListOpen && <PresetList items={filteredPresets} active={activePresetId} order={presetOrder}
              menu={contextMenu?.kind === "preset" ? contextMenu.id : undefined} searching={!!presetFilter.trim()}
              choose={choosePreset} openMenu={(id, event) => openContextMenu("preset", id, event)} />}

          </>}
        </aside>

        <section className="main-workbench">
          <section className={`forecast-panel ${isEncoding ? "is-encoding" : ""}`} aria-label="压缩结果预测">
            <div className="forecast-size">
              <span className="forecast-selection">预计效果<small>选中 {selectedCount} 个文件</small></span>
              <div><strong>{selectedPending ? "读取中" : formatBytes(totalSourceSize)}</strong><span className="forecast-arrow">→</span><strong className="accent">{selectedPending ? "待估算" : totalEstimateLabel}</strong></div>
              {crfForecast.available > 0 && !hasCompressionErrors && <button
                className="forecast-sample" type="button"
                title={crfForecast.progress ? "停止抽样，保留已完成的预测" : `将对 ${crfForecast.available} 个普通视频的保留区间分段试压，不写入输出文件。实际体积取决于完整画面内容。`}
                onClick={crfForecast.progress ? crfForecast.stop : crfForecast.sample}>
                {crfForecast.progress ? <><LoaderCircle size={14} className="loading-spinner" />停止 {crfForecast.progress}</>
                  : <><ScanLine size={15} />{crfForecast.sampled === crfForecast.available ? "重新抽样" : "抽样预测"}</>}
              </button>}
              <span className="forecast-note">{selectedPending ? "正在读取所选媒体的信息" : hasCompressionErrors ? "请填写有效的压缩设置"
                : crfForecast.unavailable ? "部分素材缺少有效估值" : totalEstimatedSize === null ? "正在估算体积" : <>预计{savings < 0 ? "增加" : "减少"} {Math.abs(savings)}%<small>{forecastMethod}</small></>}</span>
            </div>
            {isEncoding && <div className="forecast-metric encode-forecast"><Clock3 size={17} /><span><strong>{remainingTimeLabel}</strong><small>预计剩余时间</small></span></div>}
          </section>

          <section className="queue-panel">
            <header className="queue-toolbar">
              <div className="queue-actions">
                <div className="add-media-control" ref={addMenuRef} onKeyDown={(event) => { if (event.key === "Escape" && addMenuOpen) { event.stopPropagation(); closeAddMenu(); } }}>
                  <button className="secondary-button" disabled={isImporting} aria-expanded={addMenuOpen} aria-controls={addMenuOpen ? "add-media-choices" : undefined} onClick={toggleAddMenu}>{isImporting ? <LoaderCircle className="loading-spinner" size={17} /> : <Plus size={17} />}{isImporting ? "载入中…" : "添加媒体"}<ChevronDown size={14} /></button>
                  {addMenuOpen && <div id="add-media-choices" className="add-media-menu" role="group" aria-label="选择媒体类型">
                    <button onClick={() => { closeAddMenu(); importVideos(pickVideoFiles); }}><Film size={17} /><span><strong>视频文件</strong><small>选择一个或多个视频媒体</small></span></button>
                    <button onClick={() => { closeAddMenu(); importVideos(pickAudioFiles); }}><Zap size={17} /><span><strong>音频文件</strong><small>WAV、MP3、FLAC、AAC、M4A 等</small></span></button>
                    <button onClick={() => { closeAddMenu(); setSequenceImportOpen(true); }}><Images size={17} /><span><strong>序列帧媒体</strong><small>选择文件夹或序列中的一帧</small></span></button>
                  </div>}
                </div>
                <button className="icon-only" aria-label="添加文件夹" title="添加文件夹" disabled={isImporting} onClick={() => importVideos(pickFolder)}><Folder size={17} /></button>
                <button className="quiet-action danger" disabled={!queue.length || isImporting || isEncoding} onClick={clearQueue}><Trash2 size={16} />清空列表</button>
              </div>
              <SearchField value={filter} onChange={setFilter} placeholder="搜索文件" compact />
              <div className="queue-summary">共 {rows.length} 个文件 · {pendingCount ? `${pendingCount} 个待读取` : formatBytes(queue.reduce((sum, item) => sum + item.sizeBytes, 0))}</div>
            </header>

            <div className="queue-head" aria-hidden="true"><span /><span>文件名</span><span>源文件信息</span><span>预计输出</span><span>状态</span><span /></div>
            <div
              className={`queue-body ${marquee ? "is-marquee-selecting" : ""}`}
              ref={queueBodyRef}
              aria-busy={isImporting || merge.scanning}
              onPointerDown={beginMarquee}
              onPointerMove={moveMarquee}
              onPointerUp={endMarquee}
              onPointerCancel={endMarquee}
            >
              {marquee && <span className="selection-marquee" style={marquee} aria-hidden="true" />}
              {visibleItems.length ? visibleItems.map((item, index) => {
                const checkbox = <label className="row-check" title="按住 Shift 可连续选择" onClick={(event) => event.stopPropagation()}>
                  <input type="checkbox" aria-label={`选择 ${item.fileName}`} checked={item.selected} onChange={(event) => updateItemSelection(item.source, event.target.checked, (event.nativeEvent as MouseEvent).shiftKey)} />
                  <span><Check size={12} /></span><em>{index + 1}</em>
                </label>;
                if ("pending" in item) {
                  return <article key={item.source} data-source={item.source} data-pending="true"
                    className={`media-row ${item.selected ? "is-selected" : ""}`} onClick={(event) => handleRowClick(event, item.source, item.selected)}>
                    {checkbox}
                    <div className="media-identity"><span className="video-thumb-fallback"><FilePlus2 size={19} /></span><span className="media-copy"><strong title={item.source}>{item.fileName}</strong><small>{shortPath(item.source)}</small></span></div>
                    <div className="source-spec"><span>等待读取</span></div><div className="output-spec"><span>待估算</span></div>
                  </article>;
                }
                const itemPreset = presetForItem(item, presets, activePreset);
                const presetName = presetNameForItem(item, presets, activePreset, activePresetId);
                const lossless = itemPreset?.codec === "copy";
                const editSummary = mediaEditSummary(lossless ? copySource(item) : item);
                const forecast = crfForecast.get(item);
                const predicted = estimateOutputBytes(item, itemPreset, forecast?.bytes);
                const estimateHint = forecast?.warning || (forecast?.sample
                  ? `${forecast.sample.encoder} · 抽样 ${forecast.sample.samples} 段，共 ${forecast.sample.seconds.toFixed(1)} 秒。成片大小可能随内容变化。`
                  : forecast ? "根据源素材、输出画幅、帧率和 CRF 快速估算。普通视频可在上方抽样预测。" : undefined);
                const outputPath = item.output || (itemPreset ? previewOutput(item, itemPreset) : "");
                return (
                  <article
                    className={`media-row ${item.selected ? "is-selected" : ""} ${item.segments?.length ? "is-stacked" : ""}`}
                    key={item.source}
                    data-guide-row={item.id}
                    data-guide-source={item.customPreset ? undefined : item.presetId}
                    data-guide-output={sameOutputSettings(itemPreset, activePreset) ? "true" : undefined}
                    data-source={item.source}
                    data-item-id={item.id}
                    tabIndex={0}
                    title={lossless ? "双击或按 Enter 截取片段，保留原音视频流" : isPanoramaMedia(item) ? "全景禁止裁切；双击编辑片段与 LUT，也可按 Enter 打开" : "双击编辑画幅、裁切、片段与 LUT；也可按 Enter 打开"}
                    onClick={(event) => handleRowClick(event, item.source, item.selected)}
                    onDoubleClick={(event) => {
                      if ((event.target as HTMLElement).closest("button, input, select, label, a")) return;
                      openMediaEditor(item);
                    }}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" && event.target === event.currentTarget) {
                        event.preventDefault();
                        openMediaEditor(item);
                      }
                    }}
                    onContextMenu={(event) => openContextMenu("media", item.id, event)}
                  >
                    {checkbox}
                    <div className="media-identity">{item.thumbnail ? <img src={item.thumbnail} alt={`${item.fileName} 媒体缩略图`} draggable={false} /> : <span className="video-thumb-fallback">{item.mediaKind === "sequence" ? <Images size={19} /> : item.mediaKind === "audio" ? <Zap size={19} /> : <Film size={19} />}</span>}<span className="media-copy"><strong title={item.fileName}>{item.fileName}</strong><small>{item.segments?.length ? <button className="stack-count" title="查看合并顺序和接缝" onClick={(event) => { event.stopPropagation(); openMediaInfo(item); }}>{item.segments.length} 段合并</button> : null}{item.mediaKind === "sequence" ? `${item.sequenceFrameCount} 帧 · ${formatDuration(item.duration)}` : item.mediaKind === "audio" ? `音频 · ${formatDuration(item.duration)}` : formatDuration(item.duration)}</small>{presetName && <span className="media-preset" title={`使用预设：${presetName}`}>预设：{presetName}</span>}<button className="path-link source-path" title={item.source} onClick={(event) => { event.stopPropagation(); revealItemPath(item.source); }}>{shortPath(item.source)}</button>{item.mediaKind === "sequence" && <button className="sequence-settings-button" onClick={(event) => { event.stopPropagation(); setSequenceDraft({ ...item }); }}><SlidersHorizontal size={12} />序列设置</button>}{!lossless && item.mediaKind === "audio" && <label className="row-inline-control" title="音频素材输出视频时使用的画面模式" onClick={(event) => event.stopPropagation()}><span>画面</span><select value={item.audioVisual} onChange={(event) => updateAudioVisual(item.id, event.target.value as QueueItem["audioVisual"])}><option value="timecode">时间码</option><option value="black">纯黑</option><option value="white">纯白</option></select></label>}{!lossless && item.mediaKind !== "audio" && item.audioTracks === 0 && <button className="audio-attach-control" title={item.externalAudio || "添加外接音频"} onClick={(event) => { event.stopPropagation(); chooseExternalAudio(item.id); }}>{item.externalAudio ? `已添加音频 · ${shortPath(item.externalAudio)}` : "无音轨 · 添加音频"}</button>}{!lossless && item.externalAudio && item.mediaKind !== "audio" && <button className="audio-clear-control" aria-label="清除外接音频" title="清除外接音频" onClick={(event) => { event.stopPropagation(); clearExternalAudio(item.id); }}><X size={11} /></button>}</span></div>
                    <div className="source-spec"><span>{item.width}×{item.height} · {item.fps}{item.mediaKind === "sequence" && item.sequencePixelAspect !== 1 ? ` · 像素 ${item.sequencePixelAspect.toFixed(2)}x` : ""}</span><span>{item.codec} · {item.mediaKind === "audio" ? "纯音频" : `${item.bitDepth || 8}-bit · 4:2:${item.chroma.slice(-1)}`} · {formatBytes(item.sizeBytes)}</span><span className="media-badges">{item.hasAlpha && <em>Alpha</em>}{!lossless && item.exportAlphaMask && <em>Alpha 遮罩已启用</em>}{item.mediaKind === "audio" && <em>音频素材</em>}{item.mediaKind === "sequence" && <em>序列帧</em>}{item.hdrMode !== "sdr" && <em>{hdrLabel(item.hdrMode)}</em>}{isSuspectHdr(item) && <em className="suspect" title="源没有写色彩元数据，但宽色域 + 10-bit 提示它可能是 HLG / HDR。打开源信息确认后再按 HDR 编码。">HDR（未标注）</em>}{item.panoramaTagged && <em>自动识别</em>}{item.audioTracks > 1 && <em>{item.audioTracks} 音轨</em>}{item.subtitleTracks > 0 && <em>{item.subtitleTracks} 字幕</em>}{item.mediaKind !== "audio" && <button className={`panorama-toggle ${item.isPanorama ? "is-on" : ""}`} disabled={lossless || /\.insv$/i.test(item.source)} title={lossless ? "无损编辑保留源画面" : /\.insv$/i.test(item.source) ? "INSV 原片必须先进行全景拼接" : "点击切换全景状态"} onClick={(event) => { event.stopPropagation(); togglePanorama(item.id); }}>{item.isPanorama ? "全景视频" : "非全景视频"}</button>}</span>{!lossless && item.hasAlpha && item.mediaKind !== "audio" && <label className="alpha-mask-control" title="从源 Alpha 通道生成独立黑白视频" onClick={(event) => event.stopPropagation()}><input type="checkbox" checked={item.exportAlphaMask} onChange={(event) => toggleAlphaMask(item.id, event.target.checked)} /><span>单独导出 Alpha 遮罩</span></label>}</div>
                    <div className="output-spec" title={estimateHint}>
                      <strong>{itemPreset && compressionError(itemPreset) ? "检查压缩设置" : forecast?.bytes === null && !forecast.pending ? "暂无法估算" : formatEstimatedBytes(predicted, !!forecast)}</strong>
                      <span>{itemPreset ? outputFormatLabel(itemPreset) : "未选择预设"}</span><span>{targetResolution(item, itemPreset)}</span>
                      {itemPreset && ["crf", "target_size"].includes(itemPreset.bitrateMode) && compressionSummary(itemPreset) && <span>{compressionSummary(itemPreset)}{forecast?.sample ? " · 已抽样" : forecast ? " · 快估" : ""}</span>}
                      {editSummary && <span className="item-edit-summary" title={editSummary}>{editSummary}</span>}
                    </div>
                    <StatusCell item={item} outputPath={outputPath} onRevealPath={revealItemPath} />
                    <button className="row-disclosure" aria-label={`查看 ${item.fileName} 详情`} onClick={(event) => { event.stopPropagation(); openMediaInfo(item); }}><ChevronRight size={19} /></button>
                  </article>
                );
              }) : (
                rows.length ? <div className="empty-state"><Search size={28} /><strong>没有匹配的文件</strong><button className="secondary-button" onClick={() => { setFilter(""); document.getElementById("queue-search")?.focus(); }}>清除搜索</button></div> :
                <div className="empty-state"><FilePlus2 size={28} /><strong>添加媒体开始压缩</strong><span>支持视频、音频文件与序列帧媒体</span><button className="secondary-button" disabled={isImporting} aria-expanded={addMenuOpen} aria-controls={addMenuOpen ? "add-media-choices" : undefined} onClick={toggleAddMenu}>选择媒体</button></div>
              )}
            </div>
            {isImporting && !rows.length && <div className="import-loading" role="status" aria-live="polite"><LoaderCircle className="loading-spinner" size={28} /><strong>正在载入媒体</strong><span>{importDescription}</span></div>}
            <footer className="queue-footer">
              <label className="select-all" title="支持 Shift 连选、Ctrl/Cmd 多选和拖拽框选"><input type="checkbox" checked={rows.length > 0 && selectedCount === rows.length} onChange={(event) => { const selected = event.target.checked; changeSelection(() => selected); }} />已选择 {selectedCount} / {rows.length} 个文件</label>
              <button type="button" className={`adaptive-toggle merge-toggle ${merge.enabled ? "is-on" : ""}`}
                role="switch" aria-label="合并零散相关素材" aria-checked={merge.enabled}
                disabled={isEncoding || isImporting} onClick={merge.toggle}
                title={merge.scanning ? "正在比对首尾帧，点击可取消" : "按拍摄顺序和首尾帧识别连续视频。关闭可还原为独立素材。"}>
                {merge.scanning && <LoaderCircle className="loading-spinner" size={14} />}
                <span aria-live="polite">{merge.scanning ? "正在比对首尾帧" : "合并零散相关素材"}</span>
                <span className="adaptive-toggle-track" aria-hidden="true"><span /></span>
              </button>
              <div><span>总大小：{selectedPending ? "读取中" : formatBytes(totalSourceSize)}</span><strong>预计输出：{selectedPending ? "待估算" : totalEstimateLabel}{!selectedPending && totalEstimatedSize !== null && !hasCompressionErrors && savings !== 0 && ` (${savings > 0 ? "-" : "+"}${Math.abs(savings)}%)`}</strong></div>
            </footer>
          </section>

        </section>

        <aside className="settings-panel" aria-label="当前任务输出设置">
          <div className="settings-heading" data-guide-settings="true">
            <span><h2>输出设置</h2><small>{mixedPresets ? "多种设置 · 更改将应用到所选媒体" : selectedCount ? "用于当前选中的媒体" : "用于新添加的媒体"}</small></span>
            <div className="output-preset-actions">
              {activePreset && overwriteTarget && <button className="quiet-action" aria-haspopup="dialog"
                title={`用当前输出设置覆盖“${overwriteTarget.name}”`}
                onClick={() => setOverwrite({ target: overwriteTarget, draft: activePreset })}>
                <Save size={14} />覆盖原预设
              </button>}
              <button className="quiet-action" onClick={createPreset}>
                {overwriteTarget ? "另存为新预设" : <><Plus size={15} />存为预设</>}
              </button>
            </div>
          </div>
          <div className="current-preset">
            <Setting label="应用预设"><select value={activePresetId} onChange={(event) => choosePreset(event.target.value)}>{!activePresetId && <option value="">{overwriteTarget ? `自定义 · 基于“${overwriteTarget.name}”` : "自定义设置"}</option>}{presets.map((preset) => <option key={preset.id} value={preset.id}>{preset.name}</option>)}</select></Setting>
            {activePreset && <small className="current-output-summary" title={presetSummary(activePreset)}>{presetSummary(activePreset)}</small>}
          </div>
          {activePreset && <OutputSettings preset={activePreset} platform={platform} onChange={updateActivePreset} onChooseLut={chooseLut} onChooseOutput={chooseOutputFolder} />}
          <div className="settings-footer">
            <button className="folder-summary" title={outputDirectory(activePreset)} onClick={chooseOutputFolder}><span><small>输出位置</small><strong>{shortPath(outputDirectory(activePreset))}</strong></span><FolderOpen size={17} /></button>
            <div className="space-check"><ShieldCheck size={14} /><span>{activePreset?.keepTimes ? "保留原始时间 · " : ""}自动检查空间与重名</span></div>
          </div>
        </aside>
        <AssociationGuides />
      </section>

      <footer className="action-bar">
        <div className="action-summary">
          {isEncoding ? <div className="overall-progress" aria-label={`总进度 ${overallProgress}%`}>
            <span><strong>总进度 {overallProgress}%</strong><small>预计剩余 {remainingTimeLabel}</small></span>
            <span className="overall-progress-track"><span style={{ width: `${overallProgress}%` }} /></span>
          </div> : <><span>{selectedCount} 个文件</span><span>{selectedPending ? "读取中" : formatBytes(totalSourceSize)} → <strong>{selectedPending ? "待估算" : totalEstimateLabel}</strong></span></>}
          <span className="hardware-pill"><Zap size={14} />{hardwareSummary}</span>
        </div>
        <div className="details-control" ref={detailsControlRef}>
          <button className="review-button" ref={detailsButtonRef} aria-haspopup="dialog" aria-expanded={detailsOpen} aria-controls={detailsOpen ? "task-details" : undefined} onClick={() => setDetailsOpen((open) => !open)}>查看详情<ChevronDown size={16} /></button>
          {detailsOpen && <section id="task-details" className="details-popover" role="dialog" aria-modal="false" aria-labelledby="task-details-title">
            <header><h2 id="task-details-title">{isEncoding ? "正在处理" : completedCount ? "最近一次任务" : "任务详情"}</h2><button className="icon-only" aria-label="关闭任务详情" onClick={() => { setDetailsOpen(false); detailsButtonRef.current?.focus(); }}><X size={16} /></button></header>
            <div className="details-counts" aria-live="polite"><span>完成 <strong>{completedCount}</strong></span><span>失败 <strong>{failedCount}</strong></span><span>总计 <strong>{isEncoding ? activeIds.size : rows.length}</strong></span></div>
            {lastError && <p className="details-error">{lastError}</p>}
            <h3>运行日志</h3>
            <ul className="details-log" aria-label="运行日志">{log.map((line, index) => <li key={`${index}-${line}`}>{line}</li>)}</ul>
          </section>}
        </div>
        {isEncoding && <button className="cancel-button" disabled={starting || stopping} onClick={cancelCurrentEncoding}><Square size={15} />{starting ? "正在预检" : stopping ? "正在取消" : "取消任务"}</button>}
        <button className="encode-button" disabled={isImporting || merge.scanning || isEncoding || !selectedItems.length || !toolStatus.ok} onClick={encodeSelected}><Play size={20} />{losslessOnly ? isEncoding ? "正在导出" : "无损导出" : isEncoding ? "正在压缩" : completedCount ? "再次压缩" : "开始压缩"}</button>
      </footer>

      {overwrite && <OverwritePresetDialog target={overwrite.target} draft={overwrite.draft}
        onClose={() => setOverwrite(undefined)} onConfirm={overwriteOriginal} />}

      {presetEditorOpen && presetDraft && <PresetEditor
        draft={presetDraft}
        platform={platform}
        onChange={(patch) => setPresetDraft((draft) => draft ? patchPreset(draft, patch) : draft)}
        onChooseLut={choosePresetLut}
        onChooseOutput={choosePresetOutputFolder}
        onClose={() => setPresetEditorOpen(false)}
        onSave={persistPresetDraft}
      />}

      {contextMenu && (
        <div
          className="context-menu"
          ref={contextMenuRef}
          role="menu"
          aria-label={contextMenu.kind === "preset" ? "预设操作" : "媒体操作"}
          style={{ left: contextMenu.left, top: contextMenu.top }}
          onPointerDown={(event) => event.stopPropagation()}
          onClick={() => contextMenuOpener.current?.focus({ preventScroll: true })}
          onKeyDown={(event) => {
            if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
            const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
            const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
            const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 :
              (index + (event.key === "ArrowDown" ? 1 : buttons.length - 1)) % buttons.length;
            event.preventDefault();
            buttons[next]?.focus();
          }}
          onBlur={(event) => { if (!event.currentTarget.contains(event.relatedTarget)) setContextMenu(undefined); }}
          onContextMenu={(event) => event.preventDefault()}
        >
          {contextMenu.kind === "preset" ? (() => {
            const preset = presets.find((entry) => entry.id === contextMenu.id);
            if (!preset) return null;
            return <>
              <button role="menuitem" onClick={() => { choosePreset(preset.id); setContextMenu(undefined); }}>应用</button>
              <button role="menuitem" onClick={() => { editPreset(preset); setContextMenu(undefined); }}>编辑</button>
              <button role="menuitem" onClick={() => copyPreset(preset)}>复制</button>
              <PresetMoveMenu preset={preset} presets={presets} order={presetOrder} close={() => setContextMenu(undefined)} />
              <button role="menuitem" className="danger" onClick={() => { setContextMenu(undefined); deleteSavedPreset(preset); }}>删除</button>
            </>;
          })() : (() => {
            const item = queue.find((entry) => entry.id === contextMenu.id);
            if (!item) return null;
            const disabled = isItemEncoding(item);
            return <>
              <button role="menuitem" disabled={disabled} onClick={() => openMediaEditor(item)}>编辑素材</button>
              <button role="menuitem" onClick={() => openMediaInfo(item)}>查看源信息</button>
              <button role="menuitem" disabled={disabled} onClick={() => resetQueueItem(item)}>重置状态</button>
              <button role="menuitem" className="danger" disabled={disabled} onClick={() => deleteQueueItem(item)}>删除</button>
            </>;
          })()}
        </div>
      )}

      {settingsOpen && <Modal title="应用设置" onClose={() => setSettingsOpen(false)} footer={<><span className="modal-feedback" role="status">{settingsMessage}</span><button className="secondary-button" disabled={sdkSetupBusy} onClick={() => setPreferencesDraft(defaultPreferences)}>恢复默认</button><button className="primary-button" disabled={sdkSetupBusy} onClick={commitPreferences}>保存设置</button></>}>
        <ThemeSettings colors={preferencesDraft.theme} onChange={(theme) => setPreferencesDraft((draft) => ({ ...draft, theme }))} />
        <div className="modal-grid two-columns">
          <Setting label="默认输出策略"><select value={preferencesDraft.defaultOutputMode} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, defaultOutputMode: event.target.value as Preset["outputMode"] }))}><option value="subfolder">原位子文件夹</option><option value="in_place">原位导出</option><option value="single_folder">全部到同一目录</option></select></Setting>
          <Setting label="序列帧默认帧率"><input type="number" min={0.001} step={0.001} value={preferencesDraft.defaultSequenceFps} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, defaultSequenceFps: Number(event.target.value) }))} /></Setting>
        </div>
        {preferencesDraft.defaultOutputMode === "single_folder" && <button className="secondary-button full" onClick={chooseDefaultOutputFolder}><FolderOpen size={15} />{preferencesDraft.defaultOutputDir ? shortPath(preferencesDraft.defaultOutputDir) : "选择默认输出目录"}</button>}
        <div className="modal-section hardware-settings-section">
          <h3>硬件与性能</h3>
          <Setting label="默认编码设备"><select value={preferencesDraft.defaultHardware} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, defaultHardware: event.target.value as Hardware }))}>{platform.accelerators.map((hardware) => <option key={hardware} value={hardware}>{hardware === "auto" ? "自动选择" : hardware.toUpperCase()}</option>)}</select></Setting>
          <label className="hardware-toggle-row settings-hardware-toggle"><span>启用硬件加速</span><input type="checkbox" checked={preferencesDraft.defaultHardware !== "cpu"} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, defaultHardware: event.target.checked ? (platform.accelerators.includes("cuda") ? "cuda" : platform.accelerators.includes("metal") ? "metal" : "auto") : "cpu" }))} /><span className={`switch-visual ${preferencesDraft.defaultHardware !== "cpu" ? "on" : ""}`}><span /></span></label>
          <div className="hardware-device-list"><span className="field-note">可用设备</span>{platform.accelerators.filter((item) => item !== "auto").map((accelerator) => <button className={`hardware-row ${preferencesDraft.defaultHardware === accelerator ? "selected" : ""}`} key={accelerator} onClick={() => setPreferencesDraft((draft) => ({ ...draft, defaultHardware: accelerator }))}><span className={`status-dot ${accelerator === "cpu" ? "blue" : ""}`} /><strong>{accelerator === "cuda" ? "CUDA" : accelerator === "metal" ? "Metal" : "CPU"}</strong><small>{accelerator === "cuda" ? "NVIDIA GPU" : accelerator === "metal" ? "Apple GPU" : "自动回退"}</small></button>)}</div>
          <div className="environment-card"><strong>编码环境</strong><span>{toolStatus.ok ? "FFmpeg 与 FFprobe 可用" : "编码工具不可用"}</span><small>{toolStatus.ffmpeg}</small><small>{toolStatus.ffprobe}</small><small>{toolStatus.encoders.length ? `可用编码器：${toolStatus.encoders.join("、")}` : "未检测到硬件编码器"}</small></div>
        </div>
        <Insta360Settings path={preferencesDraft.insta360SdkPath} onChange={(insta360SdkPath) => setPreferencesDraft((draft) => ({ ...draft, insta360SdkPath }))} onBusyChange={setSdkSetupBusy} />
        <div className="preference-list">
          <label className="inline-check"><input type="checkbox" checked={preferencesDraft.keepTimesByDefault} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, keepTimesByDefault: event.target.checked }))} /><span>新任务默认保留创建日期与修改时间</span></label>
          <label className="inline-check"><input type="checkbox" checked={preferencesDraft.confirmBeforeClear} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, confirmBeforeClear: event.target.checked }))} /><span>清空媒体列表前要求确认</span></label>
          <label className="inline-check"><input type="checkbox" checked={preferencesDraft.autoOpenDetails} onChange={(event) => setPreferencesDraft((draft) => ({ ...draft, autoOpenDetails: event.target.checked }))} /><span>开始编码时自动展开任务详情</span></label>
        </div>
        <div className="version-card" aria-label={`软件版本 ${displayVersion}`}><span><strong>软件版本</strong><small>功能版本 {functionVersion}</small></span><code>{displayVersion}</code></div>
        <button className="secondary-button full" onClick={applyPreferenceDefaults}>将这些默认值应用到当前任务</button>
      </Modal>}

      {mediaInfoItemId && (() => {
        const item = queue.find((entry) => entry.id === mediaInfoItemId);
        if (!item) return null;
        const itemPreset = presetForItem(item, presets, activePreset);
        return <MediaInfoModal item={itemPreset?.codec === "copy" ? copySource(item) : item} lossless={itemPreset?.codec === "copy"} presetName={presetNameForItem(item, presets, activePreset, activePresetId)} outputPath={item.output || (itemPreset ? previewOutput(item, itemPreset) : "")} onClose={() => setMediaInfoItemId("")} onTogglePanorama={() => togglePanorama(item.id)} onSourceColorChange={(choice) => setSourceColorOverride(item.id, choice)} onRevealSource={() => revealItemPath(item.source)} onRevealOutput={(path) => revealItemPath(path)} />;
      })()}

      {helpOpen && <Modal title="使用帮助" onClose={() => setHelpOpen(false)} footer={<button className="primary-button" onClick={() => setHelpOpen(false)}>知道了</button>}>
        <div className="help-steps">
          <div><span>1</span><p><strong>添加媒体</strong><small>可选择视频、导入文件夹，或把文件直接拖入队列。</small></p></div>
          <div><span>2</span><p><strong>设置当前任务</strong><small>右侧连线标出设置相同的素材。直接调整参数只影响勾选项。修改已有预设后可另存，也可二次确认后覆盖原预设。</small></p></div>
          <div><span>3</span><p><strong>管理我的预设</strong><small>拖动预设调整顺序或移入其他分组。也可以按 Alt + ↑/↓ 排序，同时按住 Shift 跨组移动。</small></p></div>
          <div><span>4</span><p><strong>合并连续分段</strong><small>打开列表底部的合并开关，选择状态和输出设置相同的连续原片会堆叠。点击段数查看顺序，关闭开关可拆分。</small></p></div>
          <div><span>5</span><p><strong>定位和截取</strong><small>双击素材进入编辑器。双击当前时间码输入跳转位置。可切换时间或帧数，首帧为 0，出点帧不计入片段。</small></p></div>
          <div><span>6</span><p><strong>无损编辑与导出</strong><small>选择“无损编辑”直接复制音视频流，实际入点受关键帧影响。导出时检查空间，重名自动编号。</small></p></div>
        </div>
        <div className="help-note"><ShieldCheck size={17} /><span>选择“原视频参数”时，会针对队列中的每个视频分别继承其色深和色度采样。</span></div>
      </Modal>}

      {sequenceImportOpen && <Modal title="添加序列帧媒体" onClose={() => setSequenceImportOpen(false)} footer={<button className="secondary-button" onClick={() => setSequenceImportOpen(false)}>取消</button>}>
        <div className="sequence-source-options">
          <button onClick={() => importSequence(pickSequenceFrame)}><Images size={25} /><span><strong>选择序列中的一帧</strong><small>自动识别同文件夹内、命名规则相同的全部帧</small></span><ChevronRight size={18} /></button>
          <button onClick={() => importSequence(pickSequenceFolder)}><FolderOpen size={25} /><span><strong>选择文件夹</strong><small>扫描文件夹并载入其中识别到的全部序列</small></span><ChevronRight size={18} /></button>
        </div>
      </Modal>}

      {sequenceDraft && <Modal title="序列设置" onClose={() => setSequenceDraft(undefined)} footer={<><button className="secondary-button" onClick={() => setSequenceDraft(undefined)}>取消</button><button className="primary-button" onClick={saveSequenceDraft}>应用</button></>}>
        <div className="sequence-summary"><Images size={22} /><span><strong>{sequenceDraft.fileName}</strong><small>{sequenceDraft.sequencePattern} · {sequenceDraft.sequenceFrameCount} 帧</small></span></div>
        <div className="modal-grid two-columns">
          <Setting label="帧率"><input type="number" min={0.001} step={0.001} value={sequenceDraft.sequenceFps} onChange={(event) => setSequenceDraft((draft) => draft ? { ...draft, sequenceFps: Number(event.target.value) } : draft)} /></Setting>
          <Setting label="像素尺寸（宽幅放大率）"><input type="number" min={0.001} step={0.01} value={sequenceDraft.sequencePixelAspect} onChange={(event) => setSequenceDraft((draft) => draft ? { ...draft, sequencePixelAspect: Number(event.target.value) } : draft)} /></Setting>
        </div>
        <div className="modal-section"><h3>分辨率</h3><div className="dimension-grid modal-dimensions"><Setting label="宽"><input type="number" min={2} value={sequenceDraft.width} onChange={(event) => setSequenceDraft((draft) => draft ? { ...draft, width: Number(event.target.value) } : draft)} /></Setting><span>×</span><Setting label="高"><input type="number" min={2} value={sequenceDraft.height} onChange={(event) => setSequenceDraft((draft) => draft ? { ...draft, height: Number(event.target.value) } : draft)} /></Setting></div></div>
      </Modal>}

      {mediaEditorItemId && (() => {
        const item = queue.find((entry) => entry.id === mediaEditorItemId);
        const preset = item ? presetForItem(item, presets, activePreset) : undefined;
        return item && preset ? <MediaEditor key={item.id} item={item} preset={preset}
          onApply={(edits) => applyMediaEdits(item.id, edits)} onClose={() => setMediaEditorItemId("")} /> : null;
      })()}

      {notice && <div className="toast" role="status">{notice}</div>}
      {lastError && !detailsOpen && <button className="error-banner" onClick={() => setDetailsOpen(true)}><CircleAlert size={17} />{lastError}</button>}
    </main>
  );
}

function Modal({ title, children, footer, onClose }: { title: string; children: React.ReactNode; footer: React.ReactNode; onClose: () => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    dialog.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
    return () => dialog.close();
  }, []);
  return <dialog ref={ref} className="modal-card app-dialog" aria-label={title}
    onCancel={(event) => { event.preventDefault(); onClose(); }}
    onClick={(event) => {
      if (event.target !== event.currentTarget) return;
      const rect = event.currentTarget.getBoundingClientRect();
      if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) onClose();
    }}>
      <header><h2>{title}</h2><button className="icon-only" aria-label="关闭" onClick={onClose}><X size={18} /></button></header>
      <div className="modal-body">{children}</div>
      <footer>{footer}</footer>
  </dialog>;
}

function OverwritePresetDialog({ target, draft, onClose, onConfirm }: {
  target: Preset;
  draft: Preset;
  onClose: () => void;
  onConfirm: () => Promise<void>;
}) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const validation = compressionError(draft);
  async function confirm() {
    if (saving || validation) return;
    setSaving(true);
    setError("");
    try { await onConfirm(); }
    catch (reason) { setError(reason instanceof Error ? reason.message : String(reason)); }
    finally { setSaving(false); }
  }
  return <Modal title="覆盖原预设" onClose={() => { if (!saving) onClose(); }} footer={<>
    <button className="secondary-button" data-initial-focus disabled={saving} onClick={onClose}>取消</button>
    <button className="primary-button" disabled={saving || Boolean(validation)} onClick={confirm}>{saving ? "正在保存…" : "确认覆盖"}</button>
  </>}>
    <div className="preset-overwrite">
      <p>确认用当前输出设置覆盖“<strong>{target.name}</strong>”？</p>
      <small>名称、分组和列表位置保持不变。仍关联此预设的素材将同步更新，已开始的批次不受影响。</small>
      {(validation || error) && <p className="field-error" role="alert">{validation || error}</p>}
    </div>
  </Modal>;
}

function PresetEditor({ draft, platform, onChange, onChooseLut, onChooseOutput, onClose, onSave }: {
  draft: Preset;
  platform: PlatformInfo;
  onChange: (patch: Partial<Preset>) => void;
  onChooseLut: () => void;
  onChooseOutput: () => void;
  onClose: () => void;
  onSave: () => Promise<void>;
}) {
  const [saveError, setSaveError] = useState("");
  const [saving, setSaving] = useState(false);
  const validation = !draft.name.trim() ? "请输入预设名称" : compressionError(draft);
  async function save() {
    setSaving(true);
    setSaveError("");
    try { await onSave(); }
    catch (error) { setSaveError(`保存失败：${error instanceof Error ? error.message : String(error)}`); }
    finally { setSaving(false); }
  }
  return <Modal title="编辑我的预设" onClose={onClose} footer={<><span className="modal-feedback" role="status">{validation || saveError}</span><button className="secondary-button" onClick={onClose}>取消</button><button className="primary-button" disabled={Boolean(validation) || saving} onClick={save}>保存预设</button></>}>
    <div className="preset-editor-intro"><Edit3 size={18} /><span><strong>独立预设编辑器</strong><small>此处修改预设库，不会直接改变右侧当前任务的输出设置。</small></span></div>
    <Setting label="预设名称"><input data-initial-focus value={draft.name} onChange={(event) => onChange({ name: event.target.value })} /></Setting>
    <OutputSettings preset={draft} platform={platform} onChange={onChange} onChooseLut={onChooseLut} onChooseOutput={onChooseOutput} />
  </Modal>;
}

function SearchField({ value, onChange, placeholder, compact = false }: { value: string; onChange: (value: string) => void; placeholder: string; compact?: boolean }) {
  return <label className={`search-field ${compact ? "compact" : ""}`}><Search size={15} /><input id={compact ? "queue-search" : undefined} aria-label={placeholder} value={value} onChange={(event) => onChange(event.target.value)} placeholder={placeholder} /></label>;
}

function MediaInfoModal({ item, lossless, presetName, outputPath, onClose, onTogglePanorama, onSourceColorChange, onRevealSource, onRevealOutput }: {
  item: QueueItem;
  lossless: boolean;
  presetName: string;
  outputPath: string;
  onClose: () => void;
  onTogglePanorama: () => void;
  onSourceColorChange: (choice: SourceColorChoice) => void;
  onRevealSource: () => void;
  onRevealOutput: (path: string) => void;
}) {
  const mediaType = /\.insv$/i.test(item.source) ? "INSV 全景原片（待拼接）" : item.mediaKind === "sequence" ? "序列帧媒体" : item.mediaKind === "audio" ? "音频文件" : "视频文件";
  const color = [item.colorSpace || "未知", item.colorTransfer || "未知"].join(" · ");
  const tracks = `${item.audioTracks} 条音轨 · ${item.subtitleTracks} 条字幕`;
  return <Modal title={`源信息 · ${item.fileName}`} onClose={onClose} footer={<button className="primary-button" onClick={onClose}>关闭</button>}>
    <div className="media-info-hero">
      {item.thumbnail ? <img src={item.thumbnail} alt={`${item.fileName} 缩略图`} /> : <span className="video-thumb-fallback">{item.mediaKind === "sequence" ? <Images size={26} /> : item.mediaKind === "audio" ? <Zap size={26} /> : <Film size={26} />}</span>}
      <div><strong>{item.fileName}</strong><small>{mediaType} · {item.status} · 进度 {item.progress}%</small><button className="path-link info-path" title={item.source} onClick={onRevealSource}>{item.source}</button></div>
    </div>
    {item.segments?.length && <div className="media-info-section">
      <h3>合并顺序 · {item.segments.length} 段</h3>
      <ol className="segment-list">{item.segments.map((part) => {
        const end = part.trimEnd || part.duration;
        const overlap = part.duration - end;
        return <li key={part.source}>
          <button className="path-link" title={part.source} onClick={() => onRevealOutput(part.source)}>{part.source.split(/[\\/]/).pop()}</button>
          <span>{formatDuration(end - part.trimStart)}{overlap > 0 && ` · 去重 ${Number(overlap.toFixed(3))} 秒`}</span>
        </li>;
      })}</ol>
    </div>}
    <div className="media-info-grid">
      <InfoField label="文件名" value={item.fileName} />
      <InfoField label="媒体类型" value={mediaType} />
      <InfoField label={/\.insv$/i.test(item.source) ? "预期拼接尺寸" : "分辨率"} value={`${item.width} × ${item.height}`} />
      <InfoField label="帧率" value={item.fps} />
      <InfoField label="时长" value={formatDuration(item.duration)} />
      <InfoField label="文件体积" value={formatBytes(item.sizeBytes)} />
      <InfoField label="码率" value={item.bitrate > 0 ? `${(item.bitrate / 1_000_000).toFixed(2)} Mbps` : "未知"} />
      <InfoField label="视频编码" value={item.codec || "未知"} />
      <InfoField label="位深" value={item.mediaKind === "audio" ? "不适用" : `${item.bitDepth || 8}-bit`} />
      <InfoField label="色度采样" value={item.mediaKind === "audio" ? "不适用" : `4:2:${item.chroma.slice(-1)}`} />
      <InfoField label="色彩空间 / 传递" value={color} />
      <InfoField label="HDR" value={hdrLabel(item.hdrMode)} />
      <InfoField label="HDR 探测" value={hdrSignalLabel(item.hdrSignal)} />
      <InfoField label="量化范围" value={item.mediaKind === "audio" ? "不适用" : item.colorRange === "pc" ? "pc（全范围）" : item.colorRange === "tv" ? "tv（有限范围）" : "未标注，按 tv 处理"} />
      <InfoField label="母版峰值" value={item.peakLuminance && item.peakLuminance > 0 ? `${Math.round(item.peakLuminance)} cd/m²` : "未携带 MDCV"} />
      <InfoField label="MaxCLL / MaxFALL" value={item.maxCll && item.maxCll > 0 ? `${item.maxCll} / ${item.maxFall ?? 0} cd/m²` : "未携带"} />
      <InfoField label="编码域峰值" value={item.mediaKind === "audio" ? "不适用" : "编码时可能抽样，不在此显示"} />
      <InfoField label="Alpha 通道" value={item.hasAlpha ? "有" : "无"} />
      <InfoField label="音轨 / 字幕" value={tracks} />
      <InfoField label="全景状态" value={item.isPanorama ? "全景视频" : "非全景视频"} />
      <InfoField label="自动识别" value={item.panoramaTagged ? "已识别全景元数据" : "未检测到标准全景标记"} />
      <InfoField label="当前状态" value={`${item.status} · ${item.progress}%`} />
      <InfoField label="预设" value={presetName || "未设置预设"} />
      <InfoField label="音频画面" value={!lossless && item.mediaKind === "audio" ? audioVisualLabel(item.audioVisual) : "不适用"} />
      <InfoField label="外接音频" value={item.externalAudio || "未添加"} />
      <InfoField label="Alpha 遮罩" value={item.hasAlpha ? (item.exportAlphaMask ? "已启用独立导出" : "未启用") : "无 Alpha 通道"} />
    </div>
    {item.mediaKind === "video" && <div className="media-info-section"><h3>源色彩解释</h3>
      <div className="info-color-choice">
        <span>按什么色彩解释源像素</span>
        <select disabled={lossless} value={item.sourceColorOverride || "auto"} onChange={(event) => onSourceColorChange(event.target.value as SourceColorChoice)}>
          <option value="auto">自动（{hdrSignalLabel(item.hdrSignal)}）</option>
          <option value="sdr">按 {SOURCE_COLOR_LABELS.sdr}</option>
          <option value="hlg">按 {SOURCE_COLOR_LABELS.hlg}</option>
          <option value="hdr10">按 {SOURCE_COLOR_LABELS.hdr10}</option>
        </select>
        <small>{lossless ? "无损编辑保留源色彩" : sourceColorHint(item)}</small>
      </div>
    </div>}
    <div className="media-info-section"><h3>全景与输出</h3>{item.mediaKind !== "audio" && <div className="media-info-actions"><button className={`panorama-toggle info-panorama-toggle ${item.isPanorama ? "is-on" : ""}`} disabled={lossless || /\.insv$/i.test(item.source)} onClick={onTogglePanorama}>{item.isPanorama ? "全景视频" : "非全景视频"}</button><small>{lossless ? "无损编辑保留源画面" : item.panoramaTagged ? "状态来自自动识别，也可以手动切换" : "可手动切换全景标记"}</small></div>}<button className="path-link info-output-path" title={outputPath || "未设置输出路径"} disabled={!outputPath} onClick={() => outputPath && onRevealOutput(outputPath)}>{outputPath || "未设置输出路径"}</button>{item.alphaOutput && <button className="path-link info-output-path alpha-output-path" title={item.alphaOutput} onClick={() => onRevealOutput(item.alphaOutput)}>Alpha 输出：{item.alphaOutput}</button>}</div>
    {item.mediaKind === "sequence" && <div className="media-info-section"><h3>序列信息</h3><div className="media-info-grid compact"><InfoField label="序列模式" value={item.sequencePattern || "未知"} /><InfoField label="起始帧号" value={String(item.sequenceStartNumber)} /><InfoField label="帧数" value={String(item.sequenceFrameCount)} /><InfoField label="序列帧率" value={`${item.sequenceFps} fps`} /><InfoField label="像素宽幅" value={`${item.sequencePixelAspect}x`} /></div></div>}
  </Modal>;
}

function InfoField({ label, value }: { label: string; value: string }) {
  return <div className="info-field"><small>{label}</small><strong title={value}>{value}</strong></div>;
}

function Setting({ label, children }: { label: string; children: React.ReactNode }) {
  return <label className="setting-field"><span>{label}</span>{children}</label>;
}

function StatusCell({ item, outputPath, onRevealPath }: { item: QueueItem; outputPath: string; onRevealPath: (path: string) => void }) {
  const cancelling = item.status === "正在取消";
  const failed = item.status.includes("失败");
  const complete = item.status.includes("完成");
  const cancelled = !cancelling && item.status.includes("取消");
  const active = !cancelling && (item.status.includes("拼接") || item.status.includes("复制") || item.status.includes("编码") || item.status.includes("排队") || item.status.includes("Alpha"));
  const timePreserved = item.status.includes("原始时间");
  const stateClass = failed ? "failed" : complete ? "complete" : cancelled ? "cancelled" : cancelling ? "cancelling" : active ? "active" : "ready";
  return <div className={`status-cell ${stateClass}`}>
    <strong>{failed ? "失败" : complete ? "已完成" : cancelled ? "已取消" : cancelling ? "正在取消" : active ? item.progress > 0 && !item.status.includes("%") ? `${item.status} ${item.progress}%` : item.status : "就绪"}</strong>
    {complete ? <small>{timePreserved ? "创建与修改时间已保留" : "输出已生成"}</small> : cancelled ? <small>未生成输出文件</small> : cancelling ? <small>正在终止进程…</small> : active ? <span className="row-progress"><span style={{ width: `${item.progress}%` }} /></span> : <small>等待开始</small>}
    {outputPath && <button className="path-link status-output-path" title={outputPath} onClick={(event) => { event.stopPropagation(); onRevealPath(outputPath); }}>{shortPath(outputPath)}</button>}
  </div>;
}

function estimateRemainingTime(progress: number, elapsedMs: number) {
  if (progress <= 0 || elapsedMs < 1000) return "计算中…";
  const remainingSeconds = Math.max(0, Math.round((elapsedMs / 1000) * (100 - progress) / progress));
  if (remainingSeconds < 60) return `约 ${Math.max(1, remainingSeconds)} 秒`;
  const minutes = Math.floor(remainingSeconds / 60);
  const seconds = remainingSeconds % 60;
  if (minutes < 60) return `约 ${minutes} 分 ${seconds} 秒`;
  const hours = Math.floor(minutes / 60);
  return `约 ${hours} 小时 ${minutes % 60} 分`;
}

function intersects(a: { left: number; right: number; top: number; bottom: number }, b: { left: number; right: number; top: number; bottom: number }) {
  return a.left <= b.right && a.right >= b.left && a.top <= b.bottom && a.bottom >= b.top;
}

function copySource(item: QueueItem): QueueItem {
  return { ...item, edits: item.edits && trimOnlyEdits(item.edits), externalAudio: "", exportAlphaMask: false, sourceColorOverride: "auto" };
}

function presetForItem(item: QueueItem, presets: Preset[], fallback?: Preset) {
  if (item.customPreset) return item.customPreset;
  if (fallback && item.presetId === fallback.id) return fallback;
  return presets.find((preset) => preset.id === item.presetId) ?? fallback;
}

function presetNameForItem(item: QueueItem, presets: Preset[], fallback?: Preset, activePresetId = "") {
  if (item.customPreset) return "自定义设置";
  const preset = presetForItem(item, presets, fallback);
  if (!preset) return "";
  if (preset === fallback && preset.id !== activePresetId) {
    const saved = presets.find((entry) => entry.id === preset.id);
    return saved ? `${saved.name}（已调整）` : "自定义设置";
  }
  return preset.name;
}

function estimateOutputBytes(item: QueueItem, preset?: Preset, crfBytes?: number | null): number | null {
  const duration = editedDuration(item);
  if (!preset) return 0;
  if (!duration) return preset.bitrateMode === "crf" && preset.codec !== "copy" ? null : 0;
  const durationRatio = item.duration > 0 ? duration / item.duration : 1;
  if (preset.codec === "copy") {
    const bytes = item.segments?.length ? item.segments.reduce((sum, part) =>
      sum + part.sizeBytes * ((part.trimEnd || part.duration) - part.trimStart) / Math.max(0.001, part.duration), 0
    ) : item.sizeBytes;
    return bytes * durationRatio;
  }
  const outputContainer = outputExtension(preset, item);
  if (outputContainer === "wav") {
    const bytesPerSample = preset.wavEncoding === "float32" ? 4 : preset.wavEncoding === "pcm24" ? 3 : 2;
    // Approximate using 48 kHz stereo; actual sample rate/channels follow the source.
    return Math.max(44_100, Math.round(duration * 48_000 * 2 * bytesPerSample));
  }
  if (outputContainer === "mp3" || outputContainer === "m4a") {
    return Math.max(1_024, Math.round(duration * 320_000 / 8 * 1.025));
  }
  if (preset.hdrMode === "dolby_vision") return item.sizeBytes * durationRatio;
  if (preset.codec === "prores") {
    const value = Math.max(item.sizeBytes * durationRatio, duration * 100_000_000 / 8);
    return item.exportAlphaMask && item.hasAlpha ? value * 1.3 : value;
  }
  if (compressionError(preset)) return null;
  if (preset.bitrateMode === "crf") return crfBytes ?? null;
  if (preset.bitrateMode === "target_size") {
    const mainBytes = preset.targetSizeMb * 1_000_000;
    // The target applies to the main file; a separately encoded Alpha matte needs its own budget.
    return item.exportAlphaMask && item.hasAlpha ? mainBytes * 1.3 : mainBytes;
  }
  const outputAudioTracks = item.externalAudio || item.mediaKind === "audio" ? 1 : Math.max(0, item.audioTracks);
  const audioBitrate = outputAudioTracks * 320_000;
  if (preset.bitrateMode === "source_multiplier" && item.sizeBytes > 0) {
    const videoShare = item.sizeBytes * durationRatio * preset.bitrateMultiplier;
    const audioOverhead = duration * audioBitrate / 8;
    const value = Math.max(1_000_000, (videoShare + audioOverhead) * 1.025);
    return item.exportAlphaMask && item.hasAlpha ? value * 1.3 : value;
  }
  const videoBitrate = preset.bitrateMode === "source_multiplier" && item.bitrate > 0
    ? item.bitrate * preset.bitrateMultiplier
    : preset.targetBitrateMbps * 1_000_000;
  const value = Math.max(1_000_000, (videoBitrate + audioBitrate) * duration / 8 * 1.025);
  return item.exportAlphaMask && item.hasAlpha ? value * 1.3 : value;
}

function formatEstimatedBytes(size: number | null, approximate = false) {
  if (size === null) return "估算中…";
  return approximate ? `约 ${formatBytes(size)}` : formatBytes(size);
}

function targetResolution(item: QueueItem, preset?: Preset) {
  if (preset?.codec === "copy") return item.mediaKind === "audio" ? "仅音频" : `${item.width}×${item.height}`;
  if (preset && ["mp3", "m4a", "wav"].includes(preset.outputContainer)) return "仅音频";
  const width = item.edits?.canvasWidth || item.edits?.crop?.width || item.width;
  const height = item.edits?.canvasHeight || item.edits?.crop?.height || item.height;
  if (!preset || preset.resolutionMode === "source") return `${width}×${height}`;
  if (preset.resolutionMode === "scale_percent") return `原尺寸 ${preset.scalePercent}%`;
  if (preset.resolutionMode === "custom") return `${preset.customWidth}×${preset.customHeight}`;
  return `短边 ${preset.shortEdge}p`;
}

function editedDuration(item?: QueueItem) {
  if (!item) return 0;
  const start = item.edits?.trimStart ?? 0;
  const end = item.edits?.trimEnd || item.duration;
  return Math.max(0, Math.min(item.duration, end) - start);
}

function outputFormatLabel(preset: Preset) {
  if (preset.codec === "copy") return codecLabels.copy;
  if (preset.outputContainer === "mp3") return "MP3 · 320 kbps";
  if (preset.outputContainer === "m4a") return "M4A · AAC 320 kbps";
  if (preset.outputContainer === "wav") return `WAV · ${preset.wavEncoding === "float32" ? "32-bit Float" : preset.wavEncoding === "pcm24" ? "24-bit PCM" : "16-bit PCM"}`;
  return codecLabels[preset.codec];
}

function outputDirectory(preset?: Preset) {
  if (!preset) return "未设置";
  if (preset.outputMode === "single_folder") return preset.outputDir || "选择输出目录";
  if (preset.outputMode === "in_place") return "原文件所在位置";
  return "原位置 / VideoSizeComposer";
}

function hardwareLabel(hardware: Hardware, platform: PlatformInfo) {
  if (hardware === "auto") return platform.accelerators.includes("cuda") ? "CUDA 自动" : platform.accelerators.includes("metal") ? "Metal 自动" : "CPU 自动";
  return hardware.toUpperCase();
}

function hdrLabel(mode: QueueItem["hdrMode"]) {
  if (mode === "dolby_vision") return "Dolby Vision";
  if (mode === "hdr10") return "HDR10";
  if (mode === "hlg") return "HLG";
  return "SDR";
}

function hdrSignalLabel(signal?: QueueItem["hdrSignal"]) {
  switch (signal) {
    case "hlg": return "HLG / BT.2100";
    case "hdr10": return "HDR10 / PQ";
    case "dolby_vision": return "Dolby Vision";
    case "hlg_suspect": return "疑似 HLG（未标注）";
    case "hdr10_suspect": return "疑似 HDR10（未标注）";
    case "sdr": return "SDR";
    default: return "未探测";
  }
}

function isSuspectHdr(item: QueueItem) {
  return item.hdrSignal === "hlg_suspect" || item.hdrSignal === "hdr10_suspect";
}

const SOURCE_COLOR_LABELS: Record<SourceColorChoice, string> = {
  auto: "自动",
  sdr: "SDR / Rec.709",
  hlg: "HLG / BT.2100",
  hdr10: "HDR10 / PQ"
};

function sourceColorHint(item: QueueItem) {
  if (item.sourceColorOverride && item.sourceColorOverride !== "auto") {
    return `已手动指定按 ${SOURCE_COLOR_LABELS[item.sourceColorOverride]} 解释，编码链以该设置为准。`;
  }
  if (isSuspectHdr(item)) {
    return "源没写传递函数，但宽色域 + 10-bit 提示它可能是 HDR；为避免误判，目前仍按 SDR 编码（不改像素）。确认是手机 / 相机的 HLG 素材时选「按 HLG」。";
  }
  if (item.hdrMode !== "sdr") {
    return `源已标注 ${hdrLabel(item.hdrMode)}，编码链按标注解释；怀疑标签写错时可以手动改写。`;
  }
  return "源按 SDR 处理。若这是丢了标签的 HLG / PQ 素材，手动指定后才会按 BT.2100 转换。";
}

function audioVisualLabel(visual: QueueItem["audioVisual"]) {
  if (visual === "black") return "纯黑画面";
  if (visual === "white") return "纯白画面";
  return "居中时间码";
}

function deriveDisplayVersion(version: string) {
  const [year, feature, patch] = version.split(".");
  return /^\d{4}$/.test(year ?? "") && /^\d+$/.test(feature ?? "") && /^\d+$/.test(patch ?? "")
    ? `${year}v${feature}-${patch}`
    : "unknown";
}

function deriveFunctionVersion(version: string) {
  const match = /^(\d{4})v(\d+)-\d+$/.exec(version.trim());
  return match ? `${match[1]}v${match[2]}` : "unknown";
}

function previewOutput(item: QueueItem, preset: Preset) {
  const slash = Math.max(item.source.lastIndexOf("/"), item.source.lastIndexOf("\\"));
  const directory = slash >= 0 ? item.source.slice(0, slash) : ".";
  const fileName = slash >= 0 ? item.source.slice(slash + 1) : item.source;
  const dot = fileName.lastIndexOf(".");
  const hasExtension = dot > 0 && dot < fileName.length - 1;
  const rawStem = hasExtension ? fileName.slice(0, dot) : fileName;
  const stem = item.mediaKind === "sequence"
    ? sequenceBaseName(rawStem)
    : rawStem;
  const name = preset.namingMode === "original" ? stem : `${preset.prefix}${stem}${preset.suffix}`;
  const extension = `.${outputExtension(preset, item)}`;
  const outputDirectory = preset.outputMode === "single_folder" && preset.outputDir
    ? preset.outputDir
    : preset.outputMode === "in_place"
      ? directory
      : `${directory}/VideoSizeComposer`;
  return `${outputDirectory}/${name}${extension}`;
}

function previewAlphaOutput(output: string) {
  if (!output) return "";
  const slash = Math.max(output.lastIndexOf("/"), output.lastIndexOf("\\"));
  const directory = slash >= 0 ? output.slice(0, slash + 1) : "";
  const fileName = slash >= 0 ? output.slice(slash + 1) : output;
  const dot = fileName.lastIndexOf(".");
  return `${directory}${dot > 0 ? `${fileName.slice(0, dot)}_alpha${fileName.slice(dot)}` : `${fileName}_alpha`}`;
}

function sequenceBaseName(stem: string) {
  // Mirrors Rust split_sequence_stem: keep the last contiguous digit run,
  // so frame_001 -> frame, shot2_frame001 -> shot2_frame, 001_left -> left.
  const match = stem.match(/^(.*?)(\d+)([^\d]*)$/);
  if (!match) return stem;
  const prefix = match[1].replace(/[_\-. ]+$/, "");
  const suffix = match[3].replace(/^[_\-. ]+/, "");
  if (prefix && suffix) return `${prefix}_${suffix}`;
  return prefix || suffix || "sequence";
}

function mergeQueue(existing: QueueItem[], incoming: QueueItem[], caseInsensitive: boolean) {
  const key = (source: string) => caseInsensitive ? source.toLowerCase() : source;
  const known = new Set(existing.map((item) => key(item.source)));
  return [...existing, ...incoming.filter((item) => {
    const source = key(item.source);
    if (known.has(source)) return false;
    known.add(source);
    return true;
  })];
}

function formatBytes(size: number) {
  if (!Number.isFinite(size) || size <= 0) return "0 B";
  if (size >= 1_000_000_000) return `${(size / 1_000_000_000).toFixed(1)} GB`;
  if (size >= 1_000_000) return `${Math.round(size / 1_000_000)} MB`;
  if (size >= 1_000) return `${Math.round(size / 1_000)} KB`;
  return `${Math.round(size)} B`;
}

function formatDuration(seconds: number) {
  if (!seconds) return "00:00";
  const total = Math.max(0, Math.round(seconds));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  return hours ? `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}` : `${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

function shortPath(value: string) {
  if (value.length <= 25) return value;
  return `…${value.slice(-24)}`;
}

function handleBrowserDrop(addPaths: (paths: string[]) => void) {
  return (event: React.DragEvent) => {
    event.preventDefault();
    const paths = Array.from(event.dataTransfer.files).map((file) => (file as File & { path?: string }).path ?? file.name);
    addPaths(paths);
  };
}
