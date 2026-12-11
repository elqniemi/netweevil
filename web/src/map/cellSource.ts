/**
 * Gives the reference source its features. MapLibre copies every feature of
 * `setData` to its worker on the page's thread, 0.7 s for 39,000 hexagons.
 * When the cells of a layer differ a little from the ones the source has,
 * as after a brush stroke, only those are sent.
 */

import type { GeoJSONSource } from "maplibre-gl";
import type { Feature, FeatureCollection } from "../geo/features";

/** The properties the layers of the reference source draw with. */
const DRAWN = ["_color", "_fill", "_width"] as const;

export interface CellsDiff {
  remove: string[];
  add: Feature[];
}

/** The cells that were removed, and those that are new or drawn differently. Null when the features are not cells. */
export function cellsDiff(before: FeatureCollection, after: FeatureCollection): CellsDiff | null {
  const left = new Map<string, Feature>();
  for (const feature of before.features) {
    if (typeof feature.properties.cell !== "string") return null;
    left.set(feature.properties.cell, feature);
  }
  const add: Feature[] = [];
  for (const feature of after.features) {
    const cell = feature.properties.cell;
    if (typeof cell !== "string") return null;
    const old = left.get(cell);
    left.delete(cell);
    if (!old || DRAWN.some((name) => old.properties[name] !== feature.properties[name])) add.push(feature);
  }
  return { remove: [...left.keys()], add };
}

/** What each source holds; a new style makes new sources. */
const held = new WeakMap<GeoJSONSource, FeatureCollection>();
const EMPTY: FeatureCollection = { type: "FeatureCollection", features: [] };

/** A diff names features by their id. */
const withId = (feature: Feature) => ({ ...feature, id: feature.properties.cell });

export function setCells(source: GeoJSONSource | undefined, data: FeatureCollection | null): void {
  if (!source) return;
  const next = data ?? EMPTY;
  const before = held.get(source);
  if (before === next) return;
  held.set(source, next);
  const diff = before?.features.length ? cellsDiff(before, next) : null;
  if (diff && diff.add.length + diff.remove.length < next.features.length / 2) {
    if (diff.add.length || diff.remove.length) source.updateData({ remove: diff.remove, add: diff.add.map(withId) } as unknown as Parameters<GeoJSONSource["updateData"]>[0]);
    return;
  }
  const cells = next.features.every((feature) => typeof feature.properties.cell === "string");
  source.setData((cells ? { ...next, features: next.features.map(withId) } : next) as unknown as Parameters<GeoJSONSource["setData"]>[0]);
}
