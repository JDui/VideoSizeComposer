import type { Preset, QueueItem } from "./types";

/** Mirror Rust output_extension. Without media, "source" previews the original suffix. */
export function outputExtension(preset: Preset, item?: QueueItem): string {
  const { codec, outputContainer } = preset;
  const source = item?.source.match(/\.([^./\\]+)$/)?.[1].toLowerCase();
  if (codec === "copy") return source || (item ? "mp4" : "source");
  if (outputContainer === "recommended") {
    if (["h265", "h264", "av1"].includes(codec)) return "mp4";
  } else if (outputContainer !== "source") {
    return outputContainer;
  }
  if (!item) return "source";
  if (!source || source === "insv" || item.mediaKind === "sequence" || item.mediaKind === "audio") {
    return codec === "prores" ? "mov" : "mp4";
  }
  return source;
}
