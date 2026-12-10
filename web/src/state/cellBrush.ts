/**
 * The paint tool of the cell layers panel, between the panel and the map.
 *
 * The panel sets a brush while Paint is on; the map (`map/cellBrush.ts`)
 * then turns drags into strokes and hands each finished one back. It is
 * kept apart from the store so that turning Paint on and drawing do not
 * redraw the cells on the map.
 */

import { useSyncExternalStore } from "react";
import type { LonLat } from "../geo/cells";

export type PaintMode = "brush" | "area";

export interface CellBrush {
  mode: PaintMode;
  /** One finished stroke. `moved` is false for a click. */
  stroke: (points: LonLat[], moved: boolean) => void;
}

let brush: CellBrush | null = null;
const listeners = new Set<() => void>();

export function cellBrush(): CellBrush | null {
  return brush;
}

/** Null turns painting off; a stroke that is being drawn is dropped. */
export function setCellBrush(next: CellBrush | null): void {
  if (brush === next) return;
  brush = next;
  for (const listener of listeners) listener();
}

export function subscribeCellBrush(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The brush, for components: re-renders when painting is turned on or off. */
export function useCellBrush(): CellBrush | null {
  return useSyncExternalStore(subscribeCellBrush, cellBrush, cellBrush);
}
