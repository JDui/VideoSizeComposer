import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { cancelMediaPreview, previewMediaEdit, previewMediaWindow, type MediaPreviewFrame } from "./tauri";
import type { MediaEdits, Preset, QueueItem } from "./types";

type Target = { settings: string; time: number; before: number | null };
type Still = { settings: string; time: number; src: string };
type Batch = { settings: string; exact?: Target; frames: MediaPreviewFrame[] };
type Hit = { batch: Batch; index: number };
type Options = Target & {
  enabled: boolean; dragging: boolean; item: QueueItem; edits: MediaEdits; preset: Preset;
};

let lastRequest = 0;
const requestId = () => lastRequest = Math.max(Date.now(), lastRequest + 1);
const micros = (seconds: number) => Math.round(seconds * 1_000_000);
const same = (a: Target | undefined, b: Target) =>
  a?.settings === b.settings && a.time === b.time && a.before === b.before;

// Resolve an exclusive out point to its predecessor, a forward seek to the next
// presentation timestamp. Never interpolate across a VFR gap or two batches.
function locate(frames: MediaPreviewFrame[], target: Target) {
  const at = micros(target.before ?? target.time);
  if (at < micros(frames[0].seconds) || at > micros(frames[frames.length - 1].seconds)) return -1;
  const index = frames.findIndex((frame) => micros(frame.seconds) >= at);
  return target.before === null ? index : index - 1;
}

class PreviewCache {
  private batches = new Set<Batch>();
  private decoded = new Map<MediaPreviewFrame, Promise<HTMLImageElement>>();
  private warmId = 0;

  find(target: Target, windowOnly = false): Hit | undefined {
    let result: Hit | undefined;
    for (const batch of this.batches) {
      if (batch.settings !== target.settings) continue;
      if (batch.exact) {
        if (!windowOnly && same(batch.exact, target)) return { batch, index: 0 };
        continue;
      }
      const index = locate(batch.frames, target);
      if (index >= 0) result = { batch, index };
    }
    return result;
  }

  touch(batch: Batch) {
    this.batches.delete(batch);
    this.batches.add(batch);
  }

  add(batch: Batch) {
    this.touch(batch);
    let count = 0, bytes = 0;
    for (const entry of [...this.batches].reverse()) {
      count += entry.frames.length;
      for (const frame of entry.frames) bytes += frame.src.length;
      if (entry !== batch && (count > 180 || bytes > 24 * 1024 * 1024)) this.batches.delete(entry);
    }
  }

  // Retain decoded images separately. A full 960 × 540 image can cost 2 MiB.
  decode(frame: MediaPreviewFrame) {
    let pending = this.decoded.get(frame);
    if (!pending) {
      const image = new Image();
      image.src = frame.src;
      pending = image.decode().then(() => image).catch((error) => {
        this.decoded.delete(frame);
        throw error;
      });
    }
    this.decoded.delete(frame);
    this.decoded.set(frame, pending);
    if (this.decoded.size > 18) this.decoded.delete(this.decoded.keys().next().value!);
    return pending;
  }

  async warm({ batch, index }: Hit, direction: number) {
    const id = ++this.warmId;
    this.touch(batch);
    // Decode the displayed image first, then alternate ahead and behind it.
    for (let i = 0; i <= 14 && this.warmId === id; i++) {
      const offset = (i % 2 ? 1 : -1) * Math.ceil(i / 2) * direction;
      const frame = batch.frames[index + offset];
      if (frame) await this.decode(frame).catch(() => undefined);
    }
  }

  stopWarming() { this.warmId++; }
}

export function useMediaPreview({ enabled, dragging, item, edits, preset, settings, time, before }: Options) {
  const cache = useMemo(() => new PreviewCache(), []);
  const active = useRef<Target>();
  const held = useRef<Still>();
  const rough = useRef<Still>();
  const scrub = useRef<{ sent: number; id?: number }>({ sent: -Infinity });
  const pending = useRef<{ settings: string; center: number }>();
  const previous = useRef<{ time: number; changed: number; dragging: boolean }>();
  const [failure, setFailure] = useState<{ target: Target; message: string }>();
  const [retry, setRetry] = useState(0);
  const [, redraw] = useState(0);
  const target = { settings, time, before };
  // Read on render, not in an effect. A warm step never renders the loading UI.
  const hit = enabled ? cache.find(target) : undefined;
  const frame = hit?.batch.frames[hit.index];
  const approximate = !frame && rough.current?.settings === settings && (dragging || rough.current.time === time);
  const preview = frame ? { settings, time: frame.seconds, src: frame.src } : approximate ? rough.current : held.current;
  useLayoutEffect(() => {
    active.current = enabled ? { settings, time, before } : undefined;
    if (hit && frame) {
      rough.current = undefined;
      scrub.current.id = undefined;
      held.current = { settings, time: frame.seconds, src: frame.src };
      cache.touch(hit.batch);
    }
  }, [enabled, settings, time, before, frame]);

  // The timeline stores its drag in a ref. Force one render after its pointer
  // handler releases capture, even if the cursor stayed at the very same time.
  useLayoutEffect(() => {
    if (!dragging) return;
    const settle = () => {
      scrub.current.id = undefined;
      redraw((n) => n + 1);
    };
    window.addEventListener("pointerup", settle);
    window.addEventListener("pointercancel", settle);
    return () => {
      window.removeEventListener("pointerup", settle);
      window.removeEventListener("pointercancel", settle);
    };
  }, [dragging]);

  useEffect(() => () => {
    active.current = undefined;
    pending.current = undefined;
    scrub.current.id = undefined;
    cache.stopWarming();
    void cancelMediaPreview(requestId()).catch(() => undefined);
  }, [cache]);

  useEffect(() => {
    if (!enabled) return;
    if (failure && !same(failure.target, target)) setFailure(undefined);
    const now = performance.now();
    const direction = previous.current && time < previous.current.time ? -1 : 1;
    const moving = previous.current && now - previous.current.changed < 65;
    const released = !dragging && previous.current?.dragging;
    previous.current = { time, changed: now, dragging };
    const canWarm = item.mediaKind === "video" && !/\.insv$/i.test(item.source);
    const neighborhood = cache.find(target, true);
    if (neighborhood) void cache.warm(neighborhood, direction);
    const nearPending = pending.current?.settings === settings && Math.abs(pending.current.center - time) < 0.22;
    let stale = false;
    let quickTimer: number | undefined;
    let preciseTimer: number | undefined;
    let windowTimer: number | undefined;
    if (!hit && canWarm && dragging && moving) {
      // One in-flight keyframe at most. It is only a transient monitor image,
      // never an entry in the frame-accurate cache.
      quickTimer = window.setTimeout(async () => {
        if (stale || scrub.current.id || cache.find(target)) return;
        const id = requestId();
        scrub.current = { sent: performance.now(), id };
        try {
          const src = await previewMediaEdit({ ...item, edits }, preset, time, false, null, id, true);
          if (scrub.current.id !== id) return;
          const image = new Image();
          image.src = src;
          await image.decode();
          const current = active.current;
          if (scrub.current.id !== id || current?.settings !== settings || cache.find(current)) return;
          // Never flash a distant keyframe after a fast sweep or a reversal.
          if (Math.abs(current.time - time) > Math.max(0.35, item.duration * 0.08)) return;
          rough.current = { settings, time: current.time, src };
          redraw((n) => n + 1);
        } catch {
          // A superseded quick seek should never obscure the exact preview.
        } finally {
          if (scrub.current.id === id) scrub.current.id = undefined;
        }
      }, Math.max(0, 110 - (now - scrub.current.sent)));
    }
    if (!hit) {
      // A stationary click or a cold open starts immediately. Coalesce repeated
      // input and let an already-running nearby window satisfy short steps.
      const delay = released ? 0 : dragging ? 120 : nearPending ? 60 : moving ? 28 : 0;
      preciseTimer = window.setTimeout(async () => {
        if (stale || cache.find(target)) return;
        scrub.current.id = undefined;
        try {
          const src = await previewMediaEdit({ ...item, edits }, preset, time, false, before, requestId());
          if (stale || !same(active.current, target) || cache.find(target)) return;
          const image = { seconds: time, src };
          await cache.decode(image);
          if (stale || !same(active.current, target) || cache.find(target)) return;
          cache.add({ settings, exact: target, frames: [image] });
          redraw((n) => n + 1);
        } catch (error) {
          if (!stale && same(active.current, target)) setFailure({ target, message: String(error) });
        }
      }, delay);
    }

    let center = time;
    let extend = !neighborhood;
    if (neighborhood) {
      const { batch: { frames }, index } = neighborhood;
      const remaining = direction > 0 ? frames.length - index - 1 : index;
      const last = frames[frames.length - 1].seconds;
      const offset = Math.min(0.24, (last - frames[0].seconds) / 2);
      center = Math.min(item.duration - 0.000001, Math.max(0, time + direction * offset));
      const atEnd = direction > 0 && item.duration - last <= last - frames[frames.length - 2].seconds + 0.000002;
      extend = !atEnd && remaining <= 5 && center !== time && !cache.find({ settings, time: center, before: null }, true);
    }
    const alreadyQueued = pending.current?.settings === settings && Math.abs(pending.current.center - center) < 0.18;
    if (canWarm && extend && !nearPending && !alreadyQueued && !(dragging && neighborhood)) {
      windowTimer = window.setTimeout(async () => {
        const job = { settings, center };
        pending.current = job;
        try {
          const frames = await previewMediaWindow({ ...item, edits }, preset, center, requestId());
          if (pending.current !== job || active.current?.settings !== settings || frames.length < 2) return;
          const first = locate(frames, active.current);
          if (first >= 0 && !cache.find(active.current)) await cache.decode(frames[first]);
          if (pending.current !== job || active.current?.settings !== settings) return;
          const oldHit = cache.find(active.current);
          const batch = { settings, frames };
          cache.add(batch);
          const index = locate(frames, active.current);
          if (index < 0) return;
          void cache.warm({ batch, index }, direction);
          if (!oldHit) redraw((n) => n + 1);
        } catch {
          // Background decoding is optional. The foreground still handles
          // unsupported sources, VFR end points, precise errors and retries.
        } finally {
          if (pending.current === job) pending.current = undefined;
        }
      }, neighborhood ? 0 : dragging ? 125 : 55);
    }
    return () => {
      stale = true;
      window.clearTimeout(quickTimer);
      window.clearTimeout(preciseTimer);
      window.clearTimeout(windowTimer);
    };
  }, [cache, settings, time, before, enabled, dragging, retry]);

  return {
    preview, approximate, currentFrame: Boolean(frame),
    previewError: enabled && !frame && failure && same(failure.target, target) ? failure.message : "",
    retryPreview: () => { setFailure(undefined); setRetry((n) => n + 1); }
  };
}
