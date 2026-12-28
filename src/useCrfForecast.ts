import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { outputKey } from "./AssociationGuides";
import { compressionError } from "./OutputSettings";
import { isPanoramaMedia } from "./MediaEditor";
import { cancelCrfSample, estimateCrfBatch, isTauriRuntime, sampleCrf, type CrfSample } from "./tauri";
import type { EncodeJob, Preset, QueueItem } from "./types";

interface Forecast {
  bytes: number | null;
  pending?: boolean;
  sample?: CrfSample;
  warning?: string;
}

function crfKey({ item, preset }: EncodeJob) {
  // Progress, selection and thumbnails change without invalidating an estimate.
  // A new import gets a fresh id even when it has the same source path.
  return outputKey(preset) + JSON.stringify([
    item.id, item.source, item.sizeBytes, item.duration, item.bitrate, item.width, item.height,
    item.fps, item.sequenceFps, item.sequencePixelAspect, item.edits, item.segments, item.audioVisual,
    item.audioTracks, item.audioEdit, item.externalAudio, item.exportAlphaMask, item.isPanorama, item.sourceColorOverride
  ]);
}

function applies(preset?: Preset): preset is Preset {
  return preset?.bitrateMode === "crf" && !compressionError(preset)
    && !["prores", "copy"].includes(preset.codec) && preset.hdrMode !== "dolby_vision"
    && !["wav", "mp3", "m4a"].includes(preset.outputContainer);
}

function canSample(item: QueueItem) {
  return item.mediaKind === "video" && !isPanoramaMedia(item) && !item.segments?.length
    && !item.exportAlphaMask && !item.externalAudio && item.duration > 0;
}

export function useCrfForecast(
  jobs: { item: QueueItem; preset?: Preset }[], blocked: boolean, notify: (text: string) => void
) {
  const entries = useMemo(() => {
    const current = new Map<string, { job: EncodeJob; key: string }>();
    for (const { item, preset } of jobs) {
      if (!applies(preset)) continue;
      const job = { item, preset };
      current.set(item.id, { job, key: crfKey(job) });
    }
    return current;
  }, [jobs]);
  const [values, setValues] = useState(new Map<string, Forecast>());
  const [progress, setProgress] = useState("");
  const running = useRef<{ id: string; keys: string[] }>();
  const pending = useRef(new Set<string>());
  const liveKeys = useRef(new Set<string>());
  const selected = [...entries.values()].filter(({ job }) => job.item.selected);
  const eligible = selected.filter(({ job }) => canSample(job.item));
  const sampled = selected.filter(({ key }) => values.get(key)?.sample).length;
  const unavailable = selected.some(({ key }) => values.get(key)?.bytes === null && !values.get(key)?.pending);

  // Debounce the CRF slider. Send only changed jobs, with no image payloads.
  // A late metadata result cannot overwrite a sample or a newer set of edits.
  useEffect(() => {
    const current = new Set([...entries.values()].map(({ key }) => key));
    liveKeys.current = current;
    setValues(previous => {
      if ([...previous.keys()].every(key => current.has(key))) return previous;
      return new Map([...previous].filter(([key]) => current.has(key)));
    });
    const missing = [...entries.values()].filter(({ key }) => !values.has(key) && !pending.current.has(key));
    if (!missing.length) return;
    let obsolete = false;
    const timer = window.setTimeout(async () => {
      for (let i = 0; i < missing.length && !obsolete; i += 100) {
        const batch = missing.slice(i, i + 100);
        batch.forEach(({ key }) => pending.current.add(key));
        let sizes: (number | null)[] = [];
        try {
          sizes = await estimateCrfBatch(batch.map(({ job }) => job)) ?? [];
        } catch (error) {
          console.warn("CRF 快速估算失败", error);
        } finally {
          batch.forEach(({ key }) => pending.current.delete(key));
        }
        const valid = liveKeys.current;
        setValues(previous => {
          const next = new Map(previous);
          batch.forEach(({ key }, index) => {
            if (!valid.has(key) || next.get(key)?.sample) return;
            const bytes = sizes[index] ?? null;
            next.set(key, { bytes, warning: next.get(key)?.warning || (bytes === null ? "当前参数无法快估，请检查视频信息和输出设置。" : undefined) });
          });
          return next;
        });
      }
    }, 65);
    return () => { obsolete = true; window.clearTimeout(timer); };
  }, [entries]);

  const stop = useCallback(() => {
    const request = running.current;
    if (!request) return;
    running.current = undefined;
    setProgress("");
    void cancelCrfSample(request.id).catch(() => {});
  }, []);

  useLayoutEffect(() => {
    const run = running.current;
    if (run && (blocked || run.keys.length !== eligible.length ||
        eligible.some(({ key }, index) => run.keys[index] !== key))) stop();
  });
  useEffect(() => stop, [stop]);

  async function sample() {
    if (blocked || !eligible.length || running.current) return;
    const run = { id: "", keys: eligible.map(({ key }) => key) };
    running.current = run;
    let failures = 0;
    let warning = "";
    for (const [index, { job, key }] of eligible.entries()) {
      run.id = crypto.randomUUID();
      setProgress(`${index + 1}/${eligible.length}`);
      try {
        const result = await sampleCrf(job, run.id);
        if (running.current !== run) return;
        setValues(previous => new Map(previous).set(key, { bytes: result.bytes, sample: result }));
      } catch (error) {
        if (running.current !== run) return;
        failures++;
        warning = String(error);
        const reason = warning;
        setValues(previous => new Map(previous).set(key, {
          ...(previous.get(key) ?? { bytes: null, pending: true }), warning: reason
        }));
      }
    }
    running.current = undefined;
    setProgress("");
    if (failures) notify(`${failures} 项未能完成抽样，保留原估算。${warning}`);
  }

  return {
    count: selected.length, sampled, unavailable, progress, stop, sample,
    available: isTauriRuntime && !blocked ? eligible.length : 0,
    get(item: QueueItem): Forecast | undefined {
      const entry = entries.get(item.id);
      return entry && (values.get(entry.key) ?? { bytes: null, pending: true });
    }
  };
}
