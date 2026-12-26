import { useEffect, useRef, useState, type MouseEvent, type PointerEvent } from "react";
import { createPortal } from "react-dom";
import { ChevronRight, MoreHorizontal } from "lucide-react";
import { codecLabels, presetSummary } from "./OutputSettings";
import { presetGroup, reorderPresets } from "./tauri";
import type { Preset, PresetGroupId } from "./types";
import "./preset-list.css";

const groups = [
  { id: "common", label: "日常压缩" },
  { id: "hdr", label: "HDR 与色彩" },
  { id: "editing", label: "后期编辑" }
] as const;
const collapseKey = "vsc.collapsedPresetGroups";

interface Destination {
  group: PresetGroupId;
  anchor?: string;
  after?: boolean;
  automatic?: boolean;
}

function step(items: Preset[], preset: Preset, direction: number, crossGroup = false): Destination | undefined {
  const group = presetGroup(preset);
  if (crossGroup) {
    const adjacent = groups[groups.findIndex((entry) => entry.id === group) + direction];
    return adjacent && { group: adjacent.id };
  }
  const peers = items.filter((item) => presetGroup(item) === group);
  const target = peers[peers.findIndex((item) => item.id === preset.id) + direction];
  return target && { group, anchor: target.id, after: direction > 0 };
}

// Work against the complete library, even when dragging between search results.
// Unmoved presets retain their own explicit/automatic classification.
function movedPresets(items: Preset[], preset: Preset, dest: Destination) {
  if (dest.anchor === preset.id) return items;
  const previous = presetGroup(preset);
  if (dest.automatic && previous === dest.group) {
    return items.map((item) => item.id === preset.id ? { ...item, groupId: "" as const } : item);
  }
  const groupId = dest.automatic ? "" : previous === dest.group ? preset.groupId : dest.group;
  const result = groups.flatMap(({ id }) => {
    const peers = items.filter((item) => item.id !== preset.id && presetGroup(item) === id);
    if (id !== dest.group) return peers;
    const anchor = peers.findIndex((item) => item.id === dest.anchor);
    const index = anchor < 0 ? peers.length : anchor + Number(!!dest.after);
    peers.splice(index, 0, { ...preset, groupId });
    return peers;
  });
  const before = items.filter((item) => presetGroup(item) === previous);
  const after = result.filter((item) => presetGroup(item) === previous);
  return previous === dest.group && groupId === preset.groupId && before.every((item, i) => item.id === after[i]?.id) ? items : result;
}

export function usePresetOrder(
  presets: Preset[], setPresets: (items: Preset[]) => void,
  notify: (message: string) => void, fail: (message: string) => void
) {
  const [saving, setSaving] = useState(false);
  const [closed, setClosed] = useState<PresetGroupId[]>(() => {
    try {
      const value = JSON.parse(localStorage.getItem(collapseKey) ?? "[]");
      return Array.isArray(value) ? value : [];
    } catch { return []; }
  });
  function collapse(group: PresetGroupId, hide: boolean) {
    const next = hide ? [...closed, group] : closed.filter((id) => id !== group);
    setClosed(next);
    try { localStorage.setItem(collapseKey, JSON.stringify(next)); } catch { /* In-memory only. */ }
  }
  async function move(preset: Preset, dest?: Destination) {
    if (saving || !dest) return;
    const next = movedPresets(presets, preset, dest);
    if (next === presets) return;
    setSaving(true);
    try {
      const saved = await reorderPresets(next);
      setPresets(saved);
      if (closed.includes(dest.group)) collapse(dest.group, false);
      const label = groups.find(({ id }) => id === dest.group)!.label;
      notify(dest.automatic ? `已恢复自动分组 · ${label}` : `预设位置已保存 · ${label}`);
      requestAnimationFrame(() => {
        const row = Array.from(document.querySelectorAll<HTMLElement>("[data-guide-preset]"))
          .find((element) => element.dataset.guidePreset === preset.id);
        row?.querySelector<HTMLButtonElement>(".preset-apply")?.focus({ preventScroll: true });
        row?.scrollIntoView({ block: "nearest" });
      });
    } catch (error) {
      fail(`保存预设位置失败：${String(error)}`);
    } finally { setSaving(false); }
  }
  return { saving, closed, collapse, move };
}

type Order = ReturnType<typeof usePresetOrder>;

export function PresetMoveMenu({ preset, presets, order, close }: {
  preset: Preset; presets: Preset[]; order: Order; close: () => void;
}) {
  function move(destination?: Destination) {
    close();
    void order.move(preset, destination);
  }
  return <>
    <div className="preset-step-actions">
      {[-1, 1].map((direction) => {
        const dest = step(presets, preset, direction);
        return <button key={direction} role="menuitem" disabled={order.saving || !dest}
          onClick={() => move(dest)}>{direction < 0 ? "上移" : "下移"}</button>;
      })}
    </div>
    {groups.filter(({ id }) => id !== presetGroup(preset)).map(({ id, label }) =>
      <button key={id} role="menuitem" disabled={order.saving} onClick={() => move({ group: id })}>移至「{label}」</button>
    )}
    {preset.groupId && <button role="menuitem" disabled={order.saving}
      onClick={() => move({ group: presetGroup({ ...preset, groupId: "" }), automatic: true })}>恢复自动分组</button>}
  </>;
}

interface Press {
  preset: Preset;
  pointer: number;
  x: number;
  y: number;
  dragging: boolean;
}

function dropAt(list: HTMLElement, x: number, y: number): Destination | undefined {
  const bounds = list.getBoundingClientRect();
  if (x < bounds.left || x > bounds.right || y < bounds.top || y > bounds.bottom) return;
  const sections = Array.from(list.querySelectorAll<HTMLElement>("[data-preset-group]"));
  const section = sections.find((entry) => y <= entry.getBoundingClientRect().bottom + 6) ?? sections[sections.length - 1];
  if (!section) return;
  const group = section.dataset.presetGroup as PresetGroupId;
  if (y <= section.querySelector("h3")!.getBoundingClientRect().bottom) return { group };
  const rows = Array.from(section.querySelectorAll<HTMLElement>("[data-guide-preset]"));
  const row = rows.find((item) => y <= item.getBoundingClientRect().bottom + 1) ?? rows[rows.length - 1];
  if (!row) return { group };
  const rect = row.getBoundingClientRect();
  return { group, anchor: row.dataset.guidePreset, after: y > rect.top + rect.height / 2 };
}

export function PresetList({ items, active, menu, choose, openMenu, order, searching }: {
  items: Preset[]; active: string; menu?: string;
  choose: (id: string) => void;
  openMenu: (id: string, event: MouseEvent<HTMLElement>) => void;
  order: Order; searching: boolean;
}) {
  const list = useRef<HTMLDivElement>(null);
  const press = useRef<Press>();
  const suppressClick = useRef(false);
  const [drag, setDrag] = useState<{ preset: Preset; x: number; y: number; dest?: Destination }>();

  function cancel() {
    if (press.current?.dragging) suppressClick.current = true;
    press.current = undefined;
    setDrag(undefined);
  }

  useEffect(() => {
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") cancel(); };
    window.addEventListener("keydown", escape);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("keydown", escape);
      window.removeEventListener("blur", cancel);
    };
  }, []);

  useEffect(() => {
    if (!drag || !list.current) return;
    const element = list.current;
    const { top, bottom } = element.getBoundingClientRect();
    const delta = drag.y < top + 26 ? -8 : drag.y > bottom - 26 ? 8 : 0;
    if (!delta || !drag.dest) return;
    const timer = window.setInterval(() => {
      element.scrollTop += delta;
      setDrag((old) => old && { ...old, dest: dropAt(element, old.x, old.y) });
    }, 24);
    return () => window.clearInterval(timer);
  }, [drag?.x, drag?.y, !!drag?.dest]);

  function begin(event: PointerEvent<HTMLButtonElement>, preset: Preset) {
    if (order.saving || !event.isPrimary || event.button !== 0) return;
    suppressClick.current = false;
    event.currentTarget.setPointerCapture(event.pointerId);
    press.current = { preset, pointer: event.pointerId, x: event.clientX, y: event.clientY, dragging: false };
  }
  function move(event: PointerEvent<HTMLDivElement>) {
    const current = press.current;
    if (!current || current.pointer !== event.pointerId) return;
    const { clientX: x, clientY: y } = event;
    if (!current.dragging && Math.hypot(x - current.x, y - current.y) < 6) return;
    current.dragging = true;
    setDrag({ preset: current.preset, x, y, dest: dropAt(event.currentTarget, x, y) });
  }
  function finish(event: PointerEvent<HTMLDivElement>) {
    const current = press.current;
    if (!current || current.pointer !== event.pointerId) return;
    cancel();
    if (current.dragging) void order.move(current.preset, dropAt(event.currentTarget, event.clientX, event.clientY));
  }

  return <div ref={list} className={`preset-list${drag ? " is-sorting" : ""}`} aria-busy={order.saving}
    onPointerMove={move} onPointerUp={finish} onPointerCancel={cancel} onLostPointerCapture={cancel}>
    {groups.map(({ id, label }) => {
      const matches = items.filter((item) => presetGroup(item) === id);
      if (!matches.length && !drag && (searching || !items.length)) return null;
      const closed = order.closed.includes(id);
      const target = drag?.dest && drag.dest.group === id && !drag.dest.anchor;
      return <section className="preset-group" data-preset-group={id} key={id} aria-label={label}>
        <h3><button className={`preset-group-toggle${target ? " is-drop-target" : ""}`}
          aria-expanded={!closed} onClick={() => order.collapse(id, !closed)}>
          <ChevronRight size={13} aria-hidden="true" />{label}<small>{target ? "移到组尾" : matches.length}</small>
        </button></h3>
        {!closed && matches.map((preset) => {
          const marker = drag?.dest && drag.dest.anchor === preset.id && drag.preset.id !== preset.id
            ? drag.dest.after ? "after" : "before" : undefined;
          return <div key={preset.id} data-guide-preset={preset.id} data-insert={marker}
            className={`preset-item${preset.id === active ? " is-active" : ""}${drag?.preset.id === preset.id ? " is-dragging" : ""}`}
            onContextMenu={(event) => openMenu(preset.id, event)}>
            <button className="preset-apply" aria-pressed={preset.id === active}
              title={`${preset.name}\n${codecLabels[preset.codec]} · ${presetSummary(preset)}\n拖动排序或跨组移动 · Alt + ↑/↓ 排序，加 Shift 切换分组`}
              aria-keyshortcuts="Alt+ArrowUp Alt+ArrowDown Alt+Shift+ArrowUp Alt+Shift+ArrowDown"
              onPointerDown={(event) => begin(event, preset)}
              onKeyDown={(event) => {
                if (!event.altKey || !["ArrowUp", "ArrowDown"].includes(event.key)) return;
                event.preventDefault();
                void order.move(preset, step(items, preset, event.key === "ArrowUp" ? -1 : 1, event.shiftKey));
              }}
              onClick={(event) => { if (!suppressClick.current || !event.detail) choose(preset.id); }}>
              <span className="preset-copy"><strong>{preset.name}</strong><small>{presetSummary(preset)}</small></span>
            </button>
            <button className="preset-more icon-only" aria-label={`操作预设 ${preset.name}`} title="预设操作" aria-haspopup="menu"
              aria-expanded={menu === preset.id} onClick={(event) => openMenu(preset.id, event)}><MoreHorizontal size={15} /></button>
          </div>;
        })}
      </section>;
    })}
    {!items.length && <span className="no-presets">没有匹配的预设，可点击“新建”创建。</span>}
    {drag && createPortal(<div className="preset-drag-preview" aria-hidden="true"
      style={{ left: Math.min(window.innerWidth - 188, drag.x + 12), top: Math.min(window.innerHeight - 38, drag.y + 12) }}>
      {drag.preset.name}
    </div>, document.body)}
  </div>;
}
