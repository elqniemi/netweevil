/** The map side of drawing transit lines: layers, and dragging, picking and removing stops. */

import type { ExpressionSpecification, GeoJSONSource, Map as MapLibreMap, MapLayerMouseEvent, MapMouseEvent, MapTouchEvent, PointLike } from "maplibre-gl";
import { PALETTE, type Feature } from "../geo/features";
import { lineView } from "../state/lineView";

const SOURCE = "transit-lines";
const NEW_STOP = "transit-line-stop";
const BASE_STOP = "transit-line-base-stop";

export function addLineLayers(map: MapLibreMap, dark: boolean): void {
  const casing = dark ? "#0c1217" : "#ffffff";
  const text = dark ? "#e6edf2" : PALETTE.ink;
  if (!map.getSource(SOURCE)) map.addSource(SOURCE, { type: "geojson", data: { type: "FeatureCollection", features: [] } });
  if (map.getLayer(NEW_STOP)) return;
  const active: ExpressionSpecification = ["==", ["get", "active"], 1];
  const used: ExpressionSpecification = ["==", ["get", "used"], 1];
  map.addLayer({ id: "transit-line-casing", type: "line", source: SOURCE, filter: ["==", ["get", "kind"], "line"], layout: { "line-cap": "round", "line-join": "round" }, paint: { "line-color": casing, "line-width": ["case", active, 8, 5], "line-opacity": 0.9 } });
  map.addLayer({ id: "transit-line", type: "line", source: SOURCE, filter: ["==", ["get", "kind"], "line"], layout: { "line-cap": "round", "line-join": "round" }, paint: { "line-color": ["get", "color"], "line-width": ["case", active, 5, 3], "line-opacity": ["case", active, 1, 0.7] } });
  map.addLayer({
    id: BASE_STOP,
    type: "circle",
    source: SOURCE,
    filter: ["==", ["get", "kind"], "base"],
    paint: {
      "circle-radius": ["interpolate", ["linear"], ["zoom"], 10, ["case", used, 6, 2], 14, ["case", used, 6, 4.5]],
      "circle-color": ["case", used, PALETTE.green, casing],
      "circle-stroke-color": PALETTE.grey,
      "circle-stroke-width": 1.2,
      "circle-opacity": 0.95,
    },
  });
  map.addLayer({ id: NEW_STOP, type: "circle", source: SOURCE, filter: ["==", ["get", "kind"], "new"], paint: { "circle-radius": 7, "circle-color": ["case", used, PALETTE.green, PALETTE.violet], "circle-stroke-color": casing, "circle-stroke-width": 2 } });
  map.addLayer({
    id: "transit-line-sequence",
    type: "symbol",
    source: SOURCE,
    filter: ["all", ["has", "sequence"], ["!=", ["get", "sequence"], ""]],
    layout: { "text-field": ["get", "sequence"], "text-size": 10, "text-font": ["Noto Sans Bold"], "text-offset": [0, -1.4], "text-allow-overlap": true },
    paint: { "text-color": text, "text-halo-color": casing, "text-halo-width": 1.5 },
  });
  map.addLayer({
    id: "transit-line-stop-name",
    type: "symbol",
    source: SOURCE,
    filter: ["any", ["==", ["get", "kind"], "new"], ["all", ["==", ["get", "kind"], "base"], used]],
    minzoom: 12,
    layout: { "text-field": ["get", "name"], "text-size": 10.5, "text-font": ["Noto Sans Regular"], "text-offset": [0, 1.1], "text-anchor": "top", "text-optional": true },
    paint: { "text-color": text, "text-halo-color": casing, "text-halo-width": 1.2 },
  });
}

export function syncLineLayers(map: MapLibreMap): void {
  const view = lineView();
  const features: Feature[] = [];
  const push = (geometry: Feature["geometry"], properties: Record<string, unknown>) => features.push({ type: "Feature", id: features.length, geometry, properties });
  for (const line of view?.lines ?? []) {
    if (line.coordinates.length > 1) push({ type: "LineString", coordinates: line.coordinates }, { kind: "line", color: line.color, active: line.active ? 1 : 0 });
  }
  for (const stop of view?.stops ?? []) {
    push({ type: "Point", coordinates: [stop.lon, stop.lat] }, { kind: stop.isNew ? "new" : "base", stop_id: stop.stopId, name: stop.name, used: stop.sequence ? 1 : 0, sequence: stop.sequence });
  }
  (map.getSource(SOURCE) as GeoJSONSource | undefined)?.setData({ type: "FeatureCollection", features } as unknown as Parameters<GeoJSONSource["setData"]>[0]);
}

function stopAt(map: MapLibreMap, point: PointLike): { stopId: string; isNew: boolean } | null {
  if (!lineView()) return null;
  const layers = [NEW_STOP, BASE_STOP].filter((id) => map.getLayer(id));
  const properties = layers.length ? map.queryRenderedFeatures(point, { layers })[0]?.properties : undefined;
  return typeof properties?.stop_id === "string" ? { stopId: properties.stop_id, isNew: properties.kind === "new" } : null;
}

/** The cursor over a stop of a line, when there is one there. */
export function lineCursor(map: MapLibreMap, point: PointLike): string | null {
  if (dragging) return "grabbing";
  const stop = stopAt(map, point);
  return stop ? (stop.isNew ? "grab" : "pointer") : null;
}

let dragging: string | null = null;
let dragEnded = -Infinity;

/** Takes a click on a stop, and the one that ends a drag. */
export function lineClick(map: MapLibreMap, event: MapMouseEvent): boolean {
  if (performance.now() - dragEnded < 250) return true;
  const stop = stopAt(map, event.point);
  if (!stop) return false;
  lineView()?.pick(stop.stopId);
  return true;
}

/** Dragging a new stop, and removing a stop with a right click. */
export function attachLineHandlers(map: MapLibreMap): void {
  let moved = false;
  const start = (event: MapLayerMouseEvent | (MapTouchEvent & { features?: { properties: Record<string, unknown> | null }[] })) => {
    const stopId = event.features?.[0]?.properties?.stop_id;
    if (typeof stopId !== "string" || !lineView()) return;
    // The right button removes the stop.
    if ("button" in event.originalEvent && event.originalEvent.button !== 0) return;
    event.preventDefault();
    dragging = stopId;
    moved = false;
    map.dragPan.disable();
  };
  const drag = (event: MapMouseEvent | MapTouchEvent) => {
    if (!dragging) return;
    moved = true;
    lineView()?.move(dragging, event.lngLat.lng, event.lngLat.lat);
  };
  const end = () => {
    if (!dragging) return;
    dragging = null;
    map.dragPan.enable();
    if (moved) dragEnded = performance.now();
  };
  map.on("mousedown", NEW_STOP, start);
  map.on("touchstart", NEW_STOP, start);
  map.on("mousemove", drag);
  map.on("touchmove", drag);
  map.on("mouseup", end);
  map.on("touchend", end);
  map.on("mouseout", end);
  map.on("contextmenu", (event) => {
    const stop = stopAt(map, event.point);
    if (!stop) return;
    event.preventDefault();
    lineView()?.remove(stop.stopId);
  });
}
