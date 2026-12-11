/**
 * The lines that an edit changes, on the map: one colour per variant, so
 * that the variants of a line can be seen together. The variant being
 * edited is drawn wider and on top; removed service is grey.
 */

import { setEditLayer } from "../../state/mapEdit";
import { isObj } from "./model";

export const VARIANT_COLORS = ["#d9480f", "#1971c2", "#2f9e44", "#9c36b5", "#c2255c", "#0c8599", "#e67700"];
const REMOVED = "#9aa0a6";

export function variantColor(index: number): string {
  return VARIANT_COLORS[index % VARIANT_COLORS.length];
}

type Coordinates = [number, number][];

function linesOf(map: unknown, color: string, active: boolean) {
  const features = isObj(map) && Array.isArray(map.features) ? (map.features as unknown[]) : [];
  const lines: { coordinates: Coordinates; color: string; width: number }[] = [];
  for (const feature of features) {
    if (!isObj(feature) || !isObj(feature.geometry) || !isObj(feature.properties)) continue;
    const props = feature.properties;
    if (props.kind !== "line" || feature.geometry.type !== "LineString") continue;
    const coordinates = (feature.geometry.coordinates as number[][]).map((point) => [point[0], point[1]] as [number, number]);
    if (coordinates.length < 2) continue;
    if (props.status === "removed") {
      if (active) lines.push({ coordinates, color: REMOVED, width: 2 });
    } else lines.push({ coordinates, color, width: active ? (props.status === "added" ? 5 : 4) : 2.5 });
  }
  // Removed service first, so that new lines are on top.
  return lines.sort((a, b) => Number(b.color === REMOVED) - Number(a.color === REMOVED));
}

/** Shows the map of each variant; the active one last, so it is on top. Returns the ids of the layers set. */
export function showVariantMaps(scope: string, maps: { key: string; map: unknown; color: string; active: boolean }[], previous: string[]): string[] {
  const ids: string[] = [];
  for (const entry of [...maps].sort((a, b) => Number(a.active) - Number(b.active))) {
    const id = `${scope}:map:${entry.key}`;
    // Layers are drawn in the order they were first set; set again so that the order follows.
    setEditLayer(id, null);
    setEditLayer(id, { color: "fixed", points: [], lines: linesOf(entry.map, entry.color, entry.active) });
    ids.push(id);
  }
  for (const id of previous) if (!ids.includes(id)) setEditLayer(id, null);
  return ids;
}

export function clearMaps(ids: string[]): void {
  for (const id of ids) setEditLayer(id, null);
}
