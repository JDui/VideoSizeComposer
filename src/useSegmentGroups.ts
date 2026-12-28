import { invoke } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { isTauriRuntime } from "./tauri";
import type { MediaSegment, QueueItem } from "./types";
import "./segment-groups.css";

function eligible(item: QueueItem) {
  return item.mediaKind === "video" && !/\.insv$/i.test(item.source) && item.duration > 0
    && !item.edits && !item.audioEdit && !item.externalAudio && !item.exportAlphaMask;
}

function settingsKey(item: QueueItem) {
  return JSON.stringify([item.presetId, item.customPreset, item.isPanorama, item.sourceColorOverride || "auto"]);
}

// A stack is a view over the original imports. Do not transfer a merged file's
// output path or progress to any of its constituent clips.
function expand(item: QueueItem): QueueItem[] {
  if (!item.members?.length) return [item];
  const settings = settingsKey(item);
  return item.members.map((member) => ({
    ...member,
    thumbnail: member.id === item.id ? item.thumbnail ?? member.thumbnail : member.thumbnail,
    selected: item.selected,
    presetId: item.presetId,
    customPreset: item.customPreset,
    isPanorama: item.isPanorama,
    sourceColorOverride: item.sourceColorOverride,
    ...(settingsKey(member) === settings ? {} : { status: "就绪", progress: 0, output: "", alphaOutput: "" })
  }));
}

type GroupEdit = Pick<QueueItem, "edits" | "audioEdit" | "externalAudio" | "exportAlphaMask"> & { segments: MediaSegment[] };

function stack(members: QueueItem[], segments: MediaSegment[], saved?: GroupEdit): QueueItem {
  return {
    ...members[0],
    ...saved,
    members,
    segments,
    duration: segments.reduce((total, part) => total + (part.trimEnd || part.duration) - part.trimStart, 0),
    sizeBytes: segments.reduce((total, part) => total + part.sizeBytes, 0),
    status: "就绪", progress: 0, output: "", alphaOutput: ""
  };
}

// Re-evaluate compatibility locally, so selection and preset changes never
// trigger decoding. Preserve complete existing stacks when extending a chain.
function combine(queue: QueueItem[], groups: MediaSegment[][], saved: Map<string, GroupEdit>, restoreOnly = false) {
  const clips = new Map<string, { owner: QueueItem; clip: QueueItem; key: string }>();
  for (const owner of queue) {
    if (!eligible(owner)) continue;
    const key = settingsKey(owner);
    for (const clip of expand(owner)) clips.set(clip.source, { owner, clip, key });
  }
  const replacements = new Map<QueueItem, QueueItem>();
  for (const group of groups) {
    for (let start = 0; start < group.length;) {
      const first = clips.get(group[start].source);
      if (!first) { start++; continue; }
      const members: QueueItem[] = [];
      const owners = new Set<QueueItem>();
      let end = start;
      while (end < group.length) {
        const next = clips.get(group[end].source);
        if (!next || next.key !== first.key || next.clip.selected !== first.clip.selected) break;
        owners.add(next.owner);
        members.push(next.clip);
        end++;
      }
      const parts = group.slice(start, end);
      start = end;
      if (owners.size < 2 || [...owners].some((row) => replacements.has(row))) continue;
      if ([...owners].reduce((count, row) => count + (row.members?.length || 1), 0) !== members.length) continue;
      // A detected overlap is removed from the previous clip only if its
      // successor is actually included in this output.
      if (end < group.length) parts[parts.length - 1] = { ...parts[parts.length - 1], trimEnd: 0 };
      const edit = saved.get(JSON.stringify(members.map((member) => member.id)));
      if (restoreOnly && !edit) continue;
      const merged = stack(members, parts, edit);
      for (const owner of owners) replacements.set(owner, merged);
    }
  }
  if (!replacements.size) return queue;
  return [...new Set(queue.map((row) => replacements.get(row) ?? row))];
}

type Analysis = { key: string; groups: MediaSegment[][]; error?: string };

export function useSegmentGroups(
  queue: QueueItem[], setQueue: Dispatch<SetStateAction<QueueItem[]>>,
  paused: boolean, notify: (message: string) => void, fail: (message: string) => void
) {
  const [enabled, setEnabled] = useState(false);
  const [analysis, setAnalysis] = useState<Analysis>();
  const originalOrder = useRef(new Map<string, number>());
  const savedEdits = useRef(new Map<string, GroupEdit>());
  const announced = useRef("");
  const pending = useRef<{ key: string; result: Promise<Analysis> }>();
  const candidates = useMemo(() => enabled && !paused ? queue.filter(eligible).flatMap(expand) : [], [enabled, paused, queue]);
  // id changes on reimport. Sorting also keeps the key stable when the rows
  // collapse into chronological order or receive late thumbnails.
  const key = JSON.stringify(candidates.map((item) => item.id).sort());
  const scanning = candidates.length > 1 && analysis?.key !== key;

  function forgetScan() {
    if (pending.current && pending.current.key !== analysis?.key) {
      void invoke("cancel_segment_detection").catch(() => {});
    }
    pending.current = undefined;
  }

  useEffect(() => {
    if (!scanning) return;
    let stale = false;
    const timer = window.setTimeout(() => {
      // Opening source information pauses grouping. Reuse the same in-flight
      // decode on resume if the actual set of imports did not change.
      if (pending.current?.key !== key) {
        const items = candidates.map(({ thumbnail, customPreset, members, segments, ...item }) => item);
        const result = invoke<MediaSegment[][]>("detect_segments", { items }).then(
          (groups) => ({ key, groups }),
          (error) => ({ key, groups: [], error: String(error) })
        );
        pending.current = { key, result };
      }
      void pending.current.result.then((result) => {
        if (!stale) setAnalysis(result);
      });
    }, 80);
    return () => {
      stale = true;
      window.clearTimeout(timer);
    };
  }, [key, scanning]);

  useLayoutEffect(() => {
    if (!queue.length) {
      originalOrder.current.clear();
      savedEdits.current.clear();
      forgetScan();
    }
    if (!enabled || paused) return;
    const order = originalOrder.current;
    for (const item of queue) {
      for (const member of item.members ?? [item]) {
        if (!order.has(member.id)) order.set(member.id, order.size);
      }
    }
    if (!analysis || analysis.key !== key) return;
    const next = combine(queue, analysis.groups, savedEdits.current);
    if (next !== queue) {
      setQueue((current) => current === queue ? next : current);
      notify(`已合并为 ${next.filter((item) => item.members?.length).length} 组连续素材，关闭开关可拆分`);
    } else if (announced.current !== key) {
      if (analysis.error) fail(`无法识别视频分段：${analysis.error}`);
      else if (!queue.some((item) => item.members?.length)) {
        notify(analysis.groups.length ? "连续分段的选择或输出设置不同，已保留独立素材" : "未发现可合并的连续分段");
      }
    }
    announced.current = key;
  }, [enabled, paused, queue, analysis, key, setQueue, notify, fail]);

  function toggle() {
    if (paused) return;
    if (!isTauriRuntime) {
      notify("请在桌面版中使用首尾帧识别与合并");
      return;
    }
    announced.current = "";
    setAnalysis(undefined);
    forgetScan();
    if (!enabled) {
      originalOrder.current = new Map(queue.map((item, index) => [item.id, index]));
      const saved = savedEdits.current;
      if (saved.size) setQueue(combine(queue, [...saved.values()].map((edit) => edit.segments), saved, true));
      if (queue.filter(eligible).length < 2) notify("已开启，导入至少两个未编辑的视频后将自动识别连续分段");
    } else {
      // A trim on the joined timeline cannot be copied to every source.
      // Remember it by original import IDs, never by reusable file names.
      const saved = savedEdits.current;
      let edited = false;
      for (const item of queue) {
        if (!item.members?.length || !item.segments?.length) continue;
        const ids = JSON.stringify(item.members.map((member) => member.id));
        if (item.edits || item.audioEdit || item.externalAudio || item.exportAlphaMask) {
          const { edits, audioEdit, externalAudio, exportAlphaMask, segments } = item;
          saved.set(ids, { edits, audioEdit, externalAudio, exportAlphaMask, segments });
          edited = true;
        } else saved.delete(ids);
      }
      const order = originalOrder.current;
      setQueue(queue.flatMap(expand).sort((a, b) => (order.get(a.id) ?? Infinity) - (order.get(b.id) ?? Infinity)));
      if (edited) notify("已拆分。整组编辑已暂存，重新开启并合并同组素材时恢复");
    }
    setEnabled(!enabled);
  }

  return { enabled, toggle, scanning };
}
