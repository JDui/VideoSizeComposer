import { useEffect, useMemo, useRef, useState } from "react";
import type { QueueItem } from "./types";

// Durations from ffprobe are rounded to microseconds. Keep the exact rate and
// restart the calculation at each join, so a frame on the seam seeks the next
// clip while an exclusive out point there still previews the preceding clip.
function createTimeline(item: QueueItem) {
  const duration = Math.max(0, item.duration || 0);
  const rate = item.frameRate || item.fps;
  const [numerator, denominator] = rate.split("/").map(parseFloat);
  const sourceRate = item.mediaKind === "sequence" ? item.sequenceFps : numerator / (denominator ?? 1);
  const hasFrames = item.mediaKind !== "audio" && Number.isFinite(sourceRate) && sourceRate > 0;
  const fps = hasFrames ? sourceRate : 30;
  const nominal = Math.max(1, Math.round(fps));
  const tolerance = 0.00000051;
  const lengths = item.segments?.length
    ? item.segments.map(part => (part.trimEnd || part.duration) - part.trimStart)
    : [duration];
  let count = 0, offset = 0;
  const spans = lengths.map(length => {
    const first = count, start = offset;
    count += item.mediaKind === "sequence" && item.sequenceFrameCount > 0 ? item.sequenceFrameCount
      : length > 0 ? Math.max(1, Math.ceil((length - tolerance) * fps)) : 0;
    offset += length;
    return { start, first, end: offset, limit: count };
  });
  const frameTime = (index: number) => {
    if (index <= 0) return 0;
    const span = spans.find(part => index < part.limit);
    return span ? span.start + (index - span.first) / fps : duration;
  };
  const frameAt = (time: number, round: "floor" | "ceil" | "round" = "floor") => {
    if (time <= 0 || !Number.isFinite(time)) return 0;
    const span = spans.find(part => time < part.end);
    if (!span) return count;
    const adjustment = round === "floor" ? tolerance : round === "ceil" ? -tolerance : 0;
    const index = span.first + Math[round]((time - span.start + adjustment) * fps);
    return Math.min(index, round === "floor" ? span.limit - 1 : span.limit);
  };
  // Non-drop timecode is a frame address. Using the nominal rate for the
  // fields and the source rate for seeking keeps fractional rates reversible.
  const timecode = (index: number) => {
    const seconds = Math.floor(index / nominal);
    return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60, index % nominal]
      .map(value => String(value).padStart(2, "0")).join(":");
  };
  return { duration, hasFrames, count, nominal, frameAt, frameTime, timecode };
}

type Timeline = ReturnType<typeof createTimeline>;
export function useEditorTimeline(item: QueueItem) {
  return useMemo(() => createTimeline(item), [item]);
}

function parsePosition(text: string, frames: boolean, timeline: Timeline): number | string {
  const { nominal, count, duration, frameTime } = timeline;
  const code = /^(\d+):([0-5]\d):([0-5]\d):(\d{2,})$/.exec(text);
  if (code) {
    const [, h, m, s, f] = code.map(Number);
    if (f >= nominal) return `时间码的帧位应在 0–${nominal - 1} 之间。`;
    const index = ((h * 60 + m) * 60 + s) * nominal + f;
    return index < count ? frameTime(index) : "时间码超出素材范围。";
  }
  if (frames) {
    if (/^\d+$/.test(text) && Number(text) < count) return frameTime(Number(text));
    return `请输入 0–${count - 1} 之间的整数帧号。`;
  }
  if (!/^(?:\d+(?:\.\d*)?|\.\d+)$/.test(text)) return "请输入 HH:MM:SS:FF 时间码或非负秒数。";
  return Number(text) <= duration ? Number(text) : "跳转时间不能超过素材总时长。";
}

export function PlayheadInput({ timeline, index, frames, onSeek, onError }: {
  timeline: Timeline;
  index: number;
  frames: boolean;
  onSeek: (seconds: number) => void;
  onError: (message: string) => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState<string>();
  const [invalid, setInvalid] = useState(false);
  const editing = draft !== undefined;
  const display = frames ? String(index) : timeline.timecode(index);
  const begin = () => { setDraft(display); setInvalid(false); onError(""); };
  useEffect(() => { if (editing) input.current?.select(); }, [editing]);
  const finish = (blur: boolean) => {
    if (draft === undefined) return;
    const result = parsePosition(draft.trim(), frames, timeline);
    if (typeof result === "string") {
      onError(result);
      if (!blur) { setInvalid(true); input.current?.select(); return; }
    } else {
      if (draft.trim() !== display) onSeek(result);
      onError("");
    }
    setDraft(undefined);
    setInvalid(false);
  };
  return <input ref={input} type="text" className="media-editor-current-time"
    aria-label={frames ? "当前播放头帧号" : "当前播放头时间码"}
    title={frames ? "双击输入帧号，按 Enter 跳转" : "双击输入时间码（HH:MM:SS:FF）或秒数，按 Enter 跳转"}
    spellCheck={false} autoComplete="off" disabled={!timeline.count} readOnly={!editing}
    aria-invalid={invalid} value={draft ?? display} onDoubleClick={begin} onBlur={() => finish(true)}
    onChange={event => { setDraft(event.target.value); setInvalid(false); onError(""); }}
    onKeyDown={event => {
      if (event.nativeEvent.isComposing) return;
      if (event.key === "Enter") {
        event.preventDefault();
        if (editing) finish(false); else begin();
      } else if (editing && event.key === "Escape") {
        event.preventDefault(); event.stopPropagation();
        setDraft(undefined); setInvalid(false); onError("");
      }
    }} />;
}

export function TrimInput({ part, value, frames, timeline, onChange }: {
  part: "start" | "end";
  value: number;
  frames: boolean;
  timeline: Timeline;
  onChange: (part: "start" | "end", seconds: number) => void;
}) {
  const [text, setText] = useState<string>();
  const end = part === "end";
  const unit = frames ? "帧" : "秒";
  const label = end ? "出点" : "入点";
  const maximum = frames ? timeline.count - (end ? 0 : 1) : timeline.duration;
  const shown = !Number.isFinite(value) || (end && !value) ? ""
    : frames ? timeline.frameAt(value, "ceil") : Number(value.toFixed(6));
  return <label className="media-editor-boundary">{label}<input type="number"
    aria-label={`${label}（${unit}${end ? "，留空至结尾" : ""}）`}
    title={frames ? (end ? "出点帧不计入片段，留空至结尾" : "首帧为 0") : undefined}
    min={frames && end ? 1 : 0} max={maximum} step={frames ? 1 : 0.001}
    value={text ?? shown} placeholder={end ? String(Number(maximum.toFixed(6))) : undefined}
    disabled={timeline.duration <= 0} aria-invalid={!Number.isFinite(value)}
    onBlur={() => setText(undefined)}
    onChange={event => {
      const { value: raw, valueAsNumber: n, validity } = event.currentTarget;
      setText(raw);
      if (!raw && !validity.badInput && end) onChange(part, 0);
      else if (!Number.isFinite(n) || n < 0 || (end && n === 0) || n > maximum ||
          (frames && !Number.isSafeInteger(n))) onChange(part, NaN);
      else onChange(part, frames ? timeline.frameTime(n) : n);
    }} /><small>{unit}</small></label>;
}
