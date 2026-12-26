import { memo, useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import { outputExtension } from "./outputFormat";
import type { Preset } from "./types";
import "./association-guides.css";

type Point = { x: number; y: number };
type Guide = { key: string; presetId?: string; start: Point; end: Point; lane: number; emphasis: "quiet" | "current" | "focused" };

// Compare the inspector's active options, not the preset's identity, the
// source's attributes, or the values stashed in currently disabled controls.
function outputSettings(p: Preset) {
  const container = outputExtension(p);
  const file = {
    container,
    outputMode: p.outputMode,
    outputDir: p.outputMode === "single_folder" ? p.outputDir : undefined,
    prefix: p.namingMode === "suffix_prefix" ? p.prefix : "",
    suffix: p.namingMode === "suffix_prefix" ? p.suffix : "",
    keepTimes: p.keepTimes
  };
  if (p.codec === "copy") return { ...file, codec: p.codec };
  if (["m4a", "wav", "mp3"].includes(container)) {
    return { ...file, wavEncoding: container === "wav" ? p.wavEncoding : undefined };
  }

  const { stabilization, stitching, stitchFusion, denoise } = p.panorama;
  const video = {
    ...file, codec: p.codec, hdrMode: p.hdrMode, keepPanorama: p.keepPanorama,
    panorama: [stabilization, stitching, stitchFusion, denoise]
  };
  if (p.hdrMode === "dolby_vision") return video;
  const prores = p.codec === "prores";
  const hardware = prores || p.hdrMode === "hlg" || p.hdrMode === "hdr10" ||
    p.chroma === "422" || (p.codec === "h264" && p.bitDepth === 10) ? "cpu" : p.hardware;
  return {
    ...video,
    resolution: p.resolutionMode === "custom" ? [p.resolutionMode, p.customWidth, p.customHeight]
      : p.resolutionMode === "short_edge" ? [p.resolutionMode, p.shortEdge]
      : p.resolutionMode === "scale_percent" ? [p.resolutionMode, p.scalePercent] : "source",
    fps: p.fpsMode === "source" ? "source" : p.fpsValue,
    quality: prores ? undefined : [p.bitrateMode, p.bitrateMode === "crf" ? p.crf
      : p.bitrateMode === "target_size" ? p.targetSizeMb
      : p.bitrateMode === "target_mbps" ? p.targetBitrateMbps : p.bitrateMultiplier],
    hardware, cpuFallback: hardware === "cpu" ? undefined : p.cpuFallback,
    colorSpace: p.hdrMode === "source" ? p.colorSpace : undefined,
    toneMap: p.hdrMode === "sdr" ? p.toneMap : undefined,
    bitDepth: prores ? 10 : p.bitDepth, chroma: prores ? "422" : p.chroma,
    alphaBackground: p.alphaBackground,
    lut: p.lutEnabled && p.lutIntensity > 0 ? [p.lutName, p.lutIntensity] : undefined
  };
}

// Editing replaces a preset object. Progress events only replace queue rows,
// so even large queues can reuse the same keys throughout an encode.
const outputKeys = new WeakMap<Preset, string>();
export function outputKey(preset: Preset) {
  let key = outputKeys.get(preset);
  if (!key) {
    key = JSON.stringify(outputSettings(preset));
    outputKeys.set(preset, key);
  }
  return key;
}

export function sameOutputSettings(a?: Preset, b?: Preset) {
  return !!a && !!b && (a === b || outputKey(a) === outputKey(b));
}

// A preset keeps the same offsets across filtering, scrolling and renaming.
// Unbound custom settings keep the unmodified theme accent.
function presetTint(id?: string): CSSProperties | undefined {
  if (!id) return;
  let seed = 0;
  for (let i = 0; i < id.length; i++) seed = Math.imul(seed, 31) + id.charCodeAt(i);
  const tone = Math.imul(seed, 0x9e3779b1);
  return {
    "--guide-hue": ((tone >>> 16) / 65535 - 0.5) * 56,
    "--guide-saturation": ((tone & 65535) / 65535 - 0.5) * 20
  } as CSSProperties;
}

// Both ports stay inside the visible part of their row. A sliver that cannot
// accommodate a complete port shouldn't leave a stray dot on the header.
function visibleY(box: DOMRect, clip: DOMRect, origin: DOMRect) {
  const top = Math.max(box.top, clip.top);
  const bottom = Math.min(box.bottom, clip.bottom);
  if (bottom - top < 9 || !box.width) return;
  return (top + bottom) / 2 - origin.top;
}

// Give each preset one shared vertical run through the narrow gutter. The
// horizontal tangents keep the bends out of the scrollbars and row controls.
function route({ start, end, lane }: Guide) {
  const rail = start.x + (end.x - start.x) * lane;
  const bend = Math.sign(end.y - start.y) * Math.min(Math.abs(end.y - start.y) / 2, 26);
  return `M ${start.x} ${start.y} Q ${rail} ${start.y} ${rail} ${start.y + bend} V ${end.y - bend} Q ${rail} ${end.y} ${end.x} ${end.y}`;
}

function measureGuides(workspace: HTMLElement, queue: HTMLElement, rows: HTMLCollectionOf<HTMLElement>) {
  const origin = workspace.getBoundingClientRect();
  const clip = queue.getBoundingClientRect();
  const list = workspace.querySelector(".preset-list");
  const presets = new Map<string, Point>();
  if (list) {
    const bounds = list.getBoundingClientRect();
    for (const preset of list.querySelectorAll<HTMLElement>("[data-guide-preset]")) {
      const y = visibleY(preset.getBoundingClientRect(), bounds, origin);
      if (y !== undefined) presets.set(preset.dataset.guidePreset!, { x: bounds.right - origin.left + 1, y });
    }
  }
  const heading = workspace.querySelector("[data-guide-settings] h2")?.getBoundingClientRect();
  const focus = workspace.querySelector(":focus-visible")?.closest<HTMLElement>("[data-guide-row], [data-guide-preset]")
    ?? workspace.querySelector<HTMLElement>("[data-guide-row]:hover, [data-guide-preset]:hover");
  const inputs: Guide[] = [];
  const outputs: Guide[] = [];

  // The queue is in visual order. Scrolling a large import only requires
  // locating the first visible row and measuring the following viewport.
  let lo = 0, hi = rows.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (rows[mid].getBoundingClientRect().bottom <= clip.top) lo = mid + 1;
    else hi = mid;
  }
  for (let i = lo; i < rows.length; i++) {
    const row = rows[i];
    const box = row.getBoundingClientRect();
    if (box.top >= clip.bottom) break;
    const y = visibleY(box, clip, origin);
    if (y === undefined) continue;
    const { guideRow, guideSource, guideOutput } = row.dataset;
    const current = guideOutput === "true";
    const focused = focus === row || (guideSource && focus?.dataset.guidePreset === guideSource);
    const emphasis = focused ? "focused" : current ? "current" : "quiet";
    const start = guideSource && presets.get(guideSource);
    const left = clip.left - origin.left - 1;
    if (guideSource && start && left - start.x > 8) {
      inputs.push({ key: `preset:${guideRow}:${guideSource}`, presetId: guideSource, start, end: { x: left, y }, lane: 0.5, emphasis });
    }
    if (current && heading?.width && heading.left - clip.right > 13) {
      const end = { x: heading.left - origin.left - 6, y: heading.top + heading.height / 2 - origin.top };
      outputs.push({ key: `output:${guideRow}`, presetId: guideSource, start: { x: clip.right - origin.left + 1, y }, end, lane: 0.45, emphasis });
    }
  }

  // Equivalent presets share the inspector port but keep separate colored
  // routes, including when the left rail is filtered or collapsed.
  for (const side of [inputs, outputs]) {
    const ids = [...new Set(side.map(edge => edge.presetId))];
    if (ids.length < 2) continue;
    for (const edge of side) edge.lane = 0.28 + 0.44 * ids.indexOf(edge.presetId) / (ids.length - 1);
  }
  return [...inputs, ...outputs].sort((a, b) => Number(a.emphasis === "focused") - Number(b.emphasis === "focused"));
}

export const AssociationGuides = memo(function AssociationGuides() {
  const layer = useRef<SVGSVGElement>(null);
  const [edges, setEdges] = useState<Guide[]>([]);
  useLayoutEffect(() => {
    const workspace = layer.current?.parentElement;
    const queue = workspace?.querySelector<HTMLElement>(".queue-body");
    if (!workspace || !queue) return;

    let frame = 0;
    // This live collection also includes pending imports, which have no ports.
    const rows = queue.getElementsByTagName("article");
    function schedule() {
      if (!frame) frame = requestAnimationFrame(draw);
    }
    const draw = () => {
      frame = 0;
      const next = measureGuides(workspace, queue, rows);
      setEdges(previous => JSON.stringify(previous) === JSON.stringify(next) ? previous : next);
    };
    const sizes = new ResizeObserver(schedule);
    sizes.observe(workspace);
    sizes.observe(queue);
    for (const row of rows) sizes.observe(row);
    workspace.querySelectorAll(".preset-rail, [data-guide-settings]").forEach(node => sizes.observe(node));
    const changes = new MutationObserver(records => {
      let changed = false;
      for (const record of records) {
        if (record.target === queue) {
          for (const node of record.removedNodes) if (node instanceof HTMLElement) sizes.unobserve(node);
          for (const node of record.addedNodes) if (node instanceof HTMLElement && node.matches("article")) sizes.observe(node);
        } else if (record.type === "childList" && queue.contains(record.target)) {
          // Nested progress and log updates only matter if they resize a row.
          continue;
        }
        changed = true;
      }
      if (changed) schedule();
    });
    changes.observe(queue, { childList: true, subtree: true, attributes: true, attributeFilter: ["data-guide-row", "data-guide-source", "data-guide-output"] });
    const rail = workspace.querySelector(".preset-rail");
    if (rail) changes.observe(rail, { childList: true, subtree: true, attributes: true, attributeFilter: ["data-guide-preset"] });
    const events = ["scroll", "pointerover", "pointerout", "focusin", "focusout", "animationend", "animationcancel"];
    events.forEach(type => workspace.addEventListener(type, schedule, true));
    draw();
    return () => {
      cancelAnimationFrame(frame);
      sizes.disconnect();
      changes.disconnect();
      events.forEach(type => workspace.removeEventListener(type, schedule, true));
    };
  }, []);

  return <svg ref={layer} className="association-guides" aria-hidden="true" focusable="false">
    {edges.map(edge => <g key={edge.key} data-emphasis={edge.emphasis} data-preset-id={edge.presetId} style={presetTint(edge.presetId)}>
      <path d={route(edge)} />
      <circle cx={edge.start.x} cy={edge.start.y} r={3} />
      <circle cx={edge.end.x} cy={edge.end.y} r={3} />
    </g>)}
  </svg>;
});
