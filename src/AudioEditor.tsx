import { useState } from "react";
import { AudioLines, FileAudio, FolderOpen, Volume2, VolumeX, X } from "lucide-react";
import type { AudioEdit, Preset, QueueItem } from "./types";
import { Modal } from "./Modal";
import { pickAudioFiles } from "./tauri";
import { outputExtension } from "./outputFormat";
import "./audio-editor.css";

function settings(item: QueueItem): AudioEdit {
  return item.audioEdit ?? {
    mode: item.externalAudio ? "replace" : "original", sourceVolume: 100, externalVolume: 100
  };
}

export function audioSummary(item: QueueItem) {
  const { mode, sourceVolume, externalVolume } = settings(item);
  switch (mode) {
    case "mute": return "已移除原声";
    case "replace": return item.audioTracks ? "已替换音频" : "已添加音频";
    case "mix": return `混音 · 原声 ${sourceVolume}% · 外接 ${externalVolume}%`;
    default: return item.audioTracks ? "保留原声" : "无音轨";
  }
}

export function AudioButton({ item, disabled, onOpen }: {
  item: QueueItem; disabled: boolean; onOpen: () => void;
}) {
  const { mode } = settings(item);
  const Icon = mode === "mix" ? AudioLines : mode === "mute" ? VolumeX : Volume2;
  return <button type="button" className="audio-action" data-active={mode !== "original"}
    title={["音频设置", audioSummary(item), item.externalAudio].filter(Boolean).join(" · ")}
    aria-label={`音频设置 · ${item.fileName} · ${audioSummary(item)}`}
    disabled={disabled} onClick={event => { event.stopPropagation(); onOpen(); }}>
    <Icon size={12} />
    {mode === "original" ? (item.audioTracks ? "音频设置" : "添加音频")
      : mode === "mix" ? "已混音" : mode === "mute" ? "已静音" : "外接音频"}
  </button>;
}

function Gain({ label, value, change }: { label: string; value: number; change: (value: number) => void }) {
  return <div className="gain-row">
    <span>{label}</span>
    <input type="range" aria-label={label} min={0} max={200} value={value}
      aria-valuetext={`${value}%`} onChange={e => change(Number(e.target.value))} />
    <label><input type="number" aria-label={`${label}百分比`} min={0} max={200} value={value}
      onFocus={e => e.currentTarget.select()}
      onChange={e => change(Math.max(0, Math.min(200, Math.round(Number(e.target.value)))))} />%</label>
  </div>;
}

export function AudioEditor({ item, preset, onClose, onApply }: {
  item: QueueItem; preset: Preset; onClose: () => void;
  onApply: (changes: Pick<QueueItem, "audioEdit" | "externalAudio">) => void;
}) {
  const [edit, setEdit] = useState(() => settings(item));
  const [path, setPath] = useState(item.externalAudio);
  const [error, setError] = useState("");
  const { mode } = edit;
  const audioOnly = ["mp3", "wav", "m4a"].includes(outputExtension(preset, item));
  const external = mode === "replace" || mode === "mix";
  const choices = [
    { id: "original", label: item.audioTracks ? "保留原声" : "无音轨", icon: Volume2 },
    { id: "replace", label: item.audioTracks ? "替换音频" : "添加音频", icon: FileAudio },
    { id: "mute", label: "移除原声", icon: VolumeX },
    { id: "mix", label: "保留原声混音", icon: AudioLines }
  ] as const;

  async function browse() {
    try {
      const [file] = await pickAudioFiles(false);
      if (file) { setPath(file); setError(""); }
    } catch (err) { setError(String(err)); }
  }

  const invalid = external && !path || mode === "mix" && !item.audioTracks
    || audioOnly && (mode === "mute" || (!item.audioTracks && mode === "original"));
  function apply() {
    if (!invalid) onApply({ audioEdit: mode === "original" ? undefined : edit, externalAudio: external ? path : "" });
  }
  return <Modal title="音频设置" onClose={onClose} footer={<>
    <button className="secondary-button" onClick={onClose}>取消</button>
    <button className="primary-button" disabled={invalid} onClick={apply}>应用修改</button>
  </>}>
    <div className="audio-editor">
      <div className="audio-source"><strong title={item.source}>{item.fileName}</strong>
        <small>{item.audioTracks ? `${item.audioTracks} 条原声音轨` : "无原声"}</small>
      </div>
      <div className="audio-modes" role="group" aria-label="音频处理方式">
        {choices.map(({ id, label, icon: Icon }) => {
          if (!item.audioTracks && (id === "mute" || id === "mix")) return null;
          return <button type="button" key={id} aria-pressed={mode === id} data-initial-focus={mode === id ? "" : undefined}
            disabled={audioOnly && id === "mute"} onClick={() => { setEdit({ ...edit, mode: id }); setError(""); }}>
            <Icon size={16} />{label}
          </button>;
        })}
      </div>
      {external && <div className="soundtrack">
        <span>外接音频</span>
        <div className="audio-file">
          <button className="audio-browse" onClick={browse} title={path || "选择音频文件"}>
            <FolderOpen size={16} /><span>{path ? path.split(/[\\/]/).pop() : "选择音频文件"}</span>
            {path && <b>更换</b>}
          </button>
          {path && <button className="icon-only" title="清除外接音频" aria-label="清除外接音频" onClick={() => setPath("")}><X size={15} /></button>}
        </div>
        {error && <span className="field-error" role="alert">{error}</span>}
      </div>}
      {mode === "mix" && <div className="audio-gains">
        <Gain label="原声音量" value={edit.sourceVolume} change={sourceVolume => setEdit({ ...edit, sourceVolume })} />
        <Gain label="外接音量" value={edit.externalVolume} change={externalVolume => setEdit({ ...edit, externalVolume })} />
        <button className="quiet-action" onClick={() => setEdit({ ...edit, sourceVolume: 100, externalVolume: 100 })}>重置音量</button>
      </div>}
      <div className="audio-tip" aria-live="polite">
        {mode === "mute" ? (audioOnly ? "仅音频输出需要一条音轨。" : "导出时移除全部音轨，原文件不变。")
          : mode === "original" ? (item.audioTracks ? (audioOnly ? "导出原声的第一条音轨。" : "保留素材原有音轨。") : audioOnly ? "请添加音频后再导出。" : "导出无声视频。")
          : mode === "mix" ? "原声和外接音频各取第一条音轨，混合为一条。外接音频从片段起点播放，超长截断，提前结束后只保留原声。"
          : "使用外接音频的第一条音轨，从片段起点播放，超长截断，不足补静音。"}
        {preset.codec === "copy" && <strong>无损编辑将直接复制视频流，画面不重新编码。</strong>}
      </div>
    </div>
  </Modal>;
}
