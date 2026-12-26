import { useMemo, useRef, useState, type Dispatch, type SetStateAction } from "react";
import type { QueueItem } from "./types";

type PendingRow = Pick<QueueItem, "source" | "fileName" | "selected"> & { pending: true };

export function useImportRows(queue: QueueItem[], setQueue: Dispatch<SetStateAction<QueueItem[]>>) {
  const [plan, setPlan] = useState(new Map<string, PendingRow>());
  const pendingSelection = useRef(new Map<string, boolean>());
  const pendingPresets = useRef(new Map<string, Pick<QueueItem, "presetId" | "customPreset">>());

  function beginImportRows(paths: string[]) {
    pendingSelection.current.clear();
    pendingPresets.current.clear();
    if (!paths.length) return;
    setPlan(new Map(paths.map((source) => {
      const fileName = source.slice(Math.max(source.lastIndexOf("/"), source.lastIndexOf("\\")) + 1);
      return [source, { source, fileName, selected: true, pending: true }];
    })));
  }

  function dropImportRows(sources: string[]) {
    setPlan((current) => {
      if (!current.size) return current;
      const next = new Map(current);
      for (const source of sources) next.delete(source);
      return next;
    });
  }

  function endImportRows() {
    pendingSelection.current.clear();
    pendingPresets.current.clear();
    setPlan((current) => current.size ? new Map() : current);
  }

  const rows = useMemo<(QueueItem | PendingRow)[]>(() => {
    if (!plan.size) return queue;
    const ready = new Map(queue.map((item) => [item.source, item]));
    const ordered: (QueueItem | PendingRow)[] = queue.filter((item) => !plan.has(item.source));
    for (const [source, pending] of plan) ordered.push(ready.get(source) ?? pending);
    return ordered;
  }, [queue, plan]);

  function changeSelection(select: (source: string, previous: boolean) => boolean) {
    if (plan.size) {
      const next = new Map(plan);
      for (const [source, row] of plan) {
        const selected = select(source, row.selected);
        if (selected !== row.selected) {
          next.set(source, { ...row, selected });
          pendingSelection.current.set(source, selected);
        }
      }
      setPlan(next);
    }
    setQueue((items) => items.map((item) => {
      const selected = select(item.source, item.selected);
      return selected === item.selected ? item : { ...item, selected };
    }));
  }

  return { rows, beginImportRows, dropImportRows, endImportRows, pendingSelection, pendingPresets, changeSelection };
}
