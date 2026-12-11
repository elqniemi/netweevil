/**
 * What form editors show and edit on the map: the positions of table rows
 * (depots, jobs, demand points), polygons being drawn (cost zones), and the
 * one editor that currently receives map clicks.
 *
 * It is kept apart from the store because none of it is state of its own:
 * the positions live in the documents the editors edit.
 */

import { useSyncExternalStore } from "react";

export interface EditPoint {
  lon: number;
  lat: number;
  label?: string;
}

export interface EditLayer {
  color: string;
  points: EditPoint[];
  /** Polygons as GeoJSON rings (outer first). */
  polygons?: [number, number][][][];
  /** Lines to look at, such as the routes of a comparison; the last is on top. */
  lines?: { coordinates: [number, number][]; color: string; width: number }[];
  /** Called while a point is dragged. */
  move?: (index: number, lon: number, lat: number) => void;
}

export interface ClickTarget {
  /** Who receives clicks; the same id clears it again. */
  id: string;
  /** The instruction shown over the map: "Click the map to add a job." */
  instruction: string;
  click: (lon: number, lat: number) => void;
  /** Called when the user ends placing. */
  done?: () => void;
}

const layers = new Map<string, EditLayer>();
let target: ClickTarget | null = null;
let version = 0;
const listeners = new Set<() => void>();

function changed(): void {
  version++;
  for (const listener of listeners) listener();
}

export function setEditLayer(id: string, layer: EditLayer | null): void {
  if (layer) layers.set(id, layer);
  else if (!layers.delete(id)) return;
  changed();
}

export function editLayers(): [string, EditLayer][] {
  return [...layers.entries()];
}

export function setClickTarget(next: ClickTarget | null): void {
  if (target === next) return;
  target = next;
  changed();
}

/** Stops placing when `id` is the one placing. */
export function releaseClickTarget(id: string): void {
  if (target?.id === id) setClickTarget(null);
}

export function clickTarget(): ClickTarget | null {
  return target;
}

export function moveEditPoint(layerId: string, index: number, lon: number, lat: number): void {
  layers.get(layerId)?.move?.(index, lon, lat);
}

export function subscribeMapEdit(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Re-renders when layers or the click target change. */
export function useMapEdit(): number {
  return useSyncExternalStore(
    subscribeMapEdit,
    () => version,
    () => version,
  );
}
