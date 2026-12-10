/**
 * The transit lines being drawn, as the map shows them. The GTFS editor
 * puts its view here and the map calls it back; like `mapEdit.ts`, this
 * holds nothing of its own, the lines live in the scenario document.
 */

import { useSyncExternalStore } from "react";
import type { LonLat } from "../geo/transitLines";

export interface LineViewStop {
  stopId: string;
  name: string;
  lon: number;
  lat: number;
  /** New stops can be dragged; stops of the base timetable cannot. */
  isNew: boolean;
  /** Places in the active line, such as "2" or "1, 5"; empty when it does not call here. */
  sequence: string;
}

export interface LineView {
  lines: { coordinates: LonLat[]; color: string; active: boolean }[];
  stops: LineViewStop[];
  /** Layers of the form editors with this prefix show the same stops and are left out. */
  replaces: string;
  pick: (stopId: string) => void;
  move: (stopId: string, lon: number, lat: number) => void;
  remove: (stopId: string) => void;
}

let view: LineView | null = null;
let version = 0;
const listeners = new Set<() => void>();

export function setLineView(next: LineView | null): void {
  if (view === next) return;
  view = next;
  version++;
  for (const listener of listeners) listener();
}

export function lineView(): LineView | null {
  return view;
}

/** Re-renders when the view changes. */
export function useLineView(): number {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => version,
    () => version,
  );
}
