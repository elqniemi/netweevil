// Generic conversion of any API result into styled GeoJSON for the map.
//
// The API's JSON results carry geometry in a few recurring shapes: coordinate
// arrays under `geometry`, GeoJSON geometry objects, `lon`/`lat` pairs, and
// snapped/requested coordinate pairs. Instead of writing one converter per
// endpoint, this module walks the result once, emits a feature for every
// shape it recognises, and tags it with `_kind` (the enclosing key) so the
// style step can colour it.

import { DEFAULT_MAP_STYLE, type MapStyle } from "../state/store";
import { transitTimeContext, type TransitTimeContext } from "../api/time";
import { getMapTone } from "./tone";
import { resilienceStyle } from "../tools/resilience";

export type Position = number[];

export interface Geometry {
  type: "Point" | "LineString" | "Polygon" | "MultiPoint" | "MultiLineString" | "MultiPolygon";
  coordinates: unknown;
}

export interface Feature {
  type: "Feature";
  id?: number;
  geometry: Geometry;
  properties: Record<string, unknown>;
}

export interface FeatureCollection {
  type: "FeatureCollection";
  features: Feature[];
  metadata?: unknown;
}

export const EMPTY_COLLECTION: FeatureCollection = { type: "FeatureCollection", features: [] };

// --- Colour ---
//
// Map data colours follow the basemap tone (see ./tone). Each categorical
// hue has a light-basemap and a dark-basemap step. Both sets were checked
// with a colour-vision-deficiency validator (adjacent-pair OKLab distance
// under protan, deutan and tritan simulation, and 3:1 contrast against the
// basemap); the order below is the order that passed, so keep it.

const HUES = {
  crimson: ["#C8102E", "#EB5A6C"],
  blue: ["#1F5FBF", "#4C8DE6"],
  green: ["#0E8A6A", "#12A583"],
  ochre: ["#B8860B", "#C08E14"],
  violet: ["#7B3FB8", "#9F74E6"],
  pink: ["#E87BA4", "#DD6F9B"],
  /** Neutral marks: points without a category, walking legs. */
  ink: ["#16232E", "#E7ECF0"],
  /** Failed or secondary marks. */
  grey: ["#6B7A87", "#93A0AB"],
  /** No data, excluded, outside the range. */
  neutral: ["#C9D0D6", "#4A5560"],
} as const;

type Hue = keyof typeof HUES;

function hue(name: Hue): string {
  return HUES[name][getMapTone() === "dark" ? 1 : 0];
}

/** The categorical palette for the current basemap tone. Read it when styling, not at module load. */
export const PALETTE = {
  get crimson() { return hue("crimson"); },
  get blue() { return hue("blue"); },
  get green() { return hue("green"); },
  get ochre() { return hue("ochre"); },
  get violet() { return hue("violet"); },
  get pink() { return hue("pink"); },
  get ink() { return hue("ink"); },
  get grey() { return hue("grey"); },
  get neutral() { return hue("neutral"); },
};

const ORDINAL_HUES: Hue[] = ["crimson", "blue", "green", "ochre", "violet", "pink"];

/** The n-th categorical colour (routes, legs, fleets, categories). Wraps after six. */
export function ordinalColor(index: number): string {
  return hue(ORDINAL_HUES[((index % ORDINAL_HUES.length) + ORDINAL_HUES.length) % ORDINAL_HUES.length]);
}

const SLOT_HUES: Record<string, Hue> = {
  origin: "crimson",
  destination: "blue",
  origins: "crimson",
  destinations: "blue",
  points: "violet",
  waypoints: "ochre",
  od: "crimson",
  zones: "green",
  stops: "blue",
  probe: "ochre",
  traffic_ways: "crimson",
  depots: "ink",
  jobs: "violet",
  demand: "blue",
  candidates: "ochre",
  indoor_origin: "crimson",
  indoor_destination: "blue",
};

/** Colour of an input slot's markers and of its swatch in the panel. */
export function slotColor(slotId: string): string {
  return hue(SLOT_HUES[slotId] ?? "violet");
}

/** Text colour on a marker or swatch filled with a categorical colour. */
export function markerInk(): string {
  return getMapTone() === "dark" ? "#10171D" : "#FFFFFF";
}

/** Outline that separates a line or point from the basemap. */
export function casingColor(): string {
  return getMapTone() === "dark" ? "#10171D" : "#FFFFFF";
}

/** Label text and its halo on the map. */
export function labelColors(): { text: string; halo: string } {
  return getMapTone() === "dark" ? { text: "#E7ECF0", halo: "#10171D" } : { text: "#16232E", halo: "#FFFFFF" };
}

const GEOMETRY_TYPES = new Set(["Point", "LineString", "Polygon", "MultiPoint", "MultiLineString", "MultiPolygon"]);

function isNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isPosition(value: unknown): value is Position {
  return Array.isArray(value) && value.length >= 2 && value.length <= 3 && isNumber(value[0]) && isNumber(value[1]);
}

function isPositionArray(value: unknown): value is Position[] {
  return Array.isArray(value) && value.length > 0 && value.every(isPosition);
}

function isGeometryObject(value: unknown): value is Geometry {
  return (
    typeof value === "object" &&
    value !== null &&
    GEOMETRY_TYPES.has((value as Geometry).type) &&
    "coordinates" in (value as Geometry)
  );
}

function isScalar(value: unknown): boolean {
  return value === null || ["string", "number", "boolean"].includes(typeof value);
}

function scalarProps(obj: Record<string, unknown>): Record<string, unknown> {
  const props: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(obj)) {
    if (isScalar(value)) props[key] = value;
    else if (Array.isArray(value) && value.length > 0 && value.length <= 8 && value.every((v) => typeof v === "string")) {
      props[key] = value.join(", ");
    } else if (key === "components" && typeof value === "object" && value !== null) {
      for (const [k, v] of Object.entries(value as Record<string, unknown>)) if (isScalar(v)) props[`component.${k}`] = v;
    } else if (key === "source_attributes" && typeof value === "object" && value !== null) {
      for (const [k, v] of Object.entries(value as Record<string, unknown>)) if (isScalar(v)) props[`source.${k}`] = v;
    }
  }
  return props;
}

// Transit instructions reference geometry already present in result.legs.
const SKIP_KEYS = new Set(["node_path", "edge_path", "bbox", "topology_bounds", "directions"]);

/**
 * Extracts every recognisable geometry from an API response. Results are
 * tagged with `_kind` (nearest enclosing array/object key), `_path`, and
 * `_index` for styling and for linking back to the results table.
 */
export function extractFeatures(root: unknown): FeatureCollection {
  const features: Feature[] = [];
  const seen = new WeakSet<object>();
  let counter = 0;

  function push(geometry: Geometry, props: Record<string, unknown>) {
    features.push({ type: "Feature", id: counter++, geometry, properties: props });
  }

  function walk(value: unknown, key: string, path: string, kind: string, index: number | null, depth: number, inherited?: TransitTimeContext) {
    if (depth > 14 || value === null || typeof value !== "object") return;
    if (seen.has(value as object)) return;
    seen.add(value as object);
    const context = transitTimeContext(value) ?? inherited;

    if (Array.isArray(value)) {
      // Coordinate arrays under known keys are handled by their parent object.
      for (let i = 0; i < value.length; i++) walk(value[i], key, `${path}[${i}]`, key, i, depth + 1, context);
      return;
    }

    const obj = value as Record<string, unknown>;
    if (isGeometryObject(obj)) return; // consumed by the parent
    if (obj.type === "Feature" && isGeometryObject(obj.geometry)) {
      const props = { ...(typeof obj.properties === "object" && obj.properties ? (obj.properties as Record<string, unknown>) : {}) };
      push(obj.geometry, { ...context, ...scalarProps(props), _kind: kind, _path: path, _index: index });
      return;
    }
    if (obj.type === "FeatureCollection" && Array.isArray(obj.features)) {
      walk(obj.features, "features", `${path}.features`, kind === "root" ? "features" : kind, null, depth + 1, context);
      return;
    }

    const base = { ...context, ...scalarProps(obj), _kind: kind, _path: path, _index: index };
    let emitted = false;

    // 1. GeoJSON geometry object or coordinate array under `geometry`.
    const geometry = obj.geometry;
    if (isGeometryObject(geometry)) {
      push(geometry, base);
      emitted = true;
    } else if (isPositionArray(geometry)) {
      const coords = geometry.map((p) => p.slice());
      push(coords.length === 1 ? { type: "Point", coordinates: coords[0] } : { type: "LineString", coordinates: coords }, base);
      emitted = true;
    }

    // 2. Polygon rings (simulation zones, endpoint distributions).
    if (isPositionArray(obj.polygon)) {
      const ring = obj.polygon.map((p) => p.slice());
      const first = ring[0];
      const last = ring[ring.length - 1];
      if (first[0] !== last[0] || first[1] !== last[1]) ring.push(first);
      push({ type: "Polygon", coordinates: [ring] }, { ...base, _kind: "zones" });
      emitted = true;
    }
    if (Array.isArray(obj.bbox) && obj.bbox.length === 4 && obj.bbox.every(isNumber) && key === "bbox") {
      // handled by the parent (endpoint distribution)
    }

    // 3. Point-like objects.
    if (isNumber(obj.lon) && isNumber(obj.lat) && !emitted) {
      const elevation = obj.z_m ?? obj.z ?? obj.elevation_m;
      push({ type: "Point", coordinates: isNumber(elevation) ? [obj.lon, obj.lat, elevation] : [obj.lon, obj.lat] }, base);
      emitted = true;
    }
    if (isNumber(obj.snapped_lon) && isNumber(obj.snapped_lat)) {
      push({ type: "Point", coordinates: [obj.snapped_lon, obj.snapped_lat] }, { ...base, _kind: "snapped" });
      if (isNumber(obj.requested_lon) && isNumber(obj.requested_lat)) {
        push(
          {
            type: "LineString",
            coordinates: [
              [obj.requested_lon, obj.requested_lat],
              [obj.snapped_lon, obj.snapped_lat],
            ],
          },
          { ...base, _kind: "snap_link" },
        );
      }
      emitted = true;
    }
    if (isPosition(obj.location) && key !== "root") {
      push({ type: "Point", coordinates: obj.location.slice() }, base);
      emitted = true;
    }
    if (isPosition(obj.origin) && isPosition(obj.destination)) {
      push(
        {
          type: "LineString",
          coordinates: [
            obj.origin.slice(),
            obj.destination.slice(),
          ],
        },
        { ...base, _kind: "od_pairs" },
      );
      emitted = true;
    }

    // Recurse into children (skipping arrays we consumed above).
    for (const [childKey, child] of Object.entries(obj)) {
      if (SKIP_KEYS.has(childKey)) continue;
      if (childKey === "geometry" || childKey === "polygon" || childKey === "location") continue;
      if (child === null || typeof child !== "object") continue;
      walk(child, childKey, `${path}.${childKey}`, Array.isArray(child) ? childKey : kind === "root" ? childKey : kind, null, depth + 1, context);
    }
  }

  walk(root, "root", "$", "root", null, 0);
  return { type: "FeatureCollection", features };
}

// --- Styling ---

export interface StyleContext {
  tool: string;
  /** Colour index of this response (route or profile), for per-run hues. */
  runIndex?: number;
  /** How many responses ran together; above one, each gets a distinct hue. */
  runCount?: number;
  /** User styling of polygons, network and route lines. */
  mapStyle?: MapStyle;
}

// Sequential ramps. `t` is emphasis from 0 to 1: on a light basemap the
// ramp runs light to dark, on a dark basemap dark to bright, so the high end
// always stands out from the map. Stops are interpolated in OKLab, which
// keeps the lightness steps even.

type Rgb = [number, number, number];

function hexToRgb(hex: string): Rgb {
  const n = parseInt(hex.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function rgbToHex(rgb: Rgb): string {
  return `#${rgb.map((c) => Math.max(0, Math.min(255, Math.round(c))).toString(16).padStart(2, "0")).join("")}`;
}

function toLinear(c: number): number {
  const v = c / 255;
  return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
}

function fromLinear(v: number): number {
  return 255 * (v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055);
}

function rgbToOklab([r, g, b]: Rgb): Rgb {
  const lr = toLinear(r), lg = toLinear(g), lb = toLinear(b);
  const l = Math.cbrt(0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb);
  const m = Math.cbrt(0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb);
  const s = Math.cbrt(0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb);
  return [0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s, 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s, 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s];
}

function oklabToRgb([L, a, b]: Rgb): Rgb {
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [fromLinear(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s), fromLinear(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s), fromLinear(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s)];
}

/** Colour at `t` (0..1) along evenly spaced stops, interpolated in OKLab. */
export function interpolateStops(stops: readonly string[], t: number): string {
  const u = Math.max(0, Math.min(1, Number.isFinite(t) ? t : 0)) * (stops.length - 1);
  const i = Math.min(stops.length - 2, Math.floor(u));
  const k = u - i;
  const a = rgbToOklab(hexToRgb(stops[i]));
  const b = rgbToOklab(hexToRgb(stops[i + 1]));
  return rgbToHex(oklabToRgb([a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k]));
}

/** [light basemap, dark basemap]; each list runs from low to high emphasis. */
const RAMPS = {
  blue: [
    ["#d6e6f7", "#8fb8e8", "#4a88d0", "#1f5fbf", "#0b2f6f"],
    ["#173a6b", "#2460ae", "#3f86de", "#7db3f2", "#cfe4ff"],
  ],
  heat: [
    ["#ffe9a8", "#f9b44d", "#e8632b", "#b3261e", "#6b0f1a"],
    ["#5c1420", "#a8281f", "#e0622c", "#f5ae4a", "#ffeeb5"],
  ],
  green: [
    ["#d9f0e3", "#8fd0b3", "#3fa582", "#0e7a5c", "#064a34"],
    ["#0b4a37", "#128061", "#2fae88", "#7fd6b5", "#d5f5e6"],
  ],
  grey: [
    ["#e3e7eb", "#aeb8c1", "#7a8792", "#4a5762", "#2b3640"],
    ["#3a4651", "#5f6d79", "#8b99a5", "#bcc7d0", "#eef2f5"],
  ],
} as const;

function sequential(name: keyof typeof RAMPS, t: number): string {
  return interpolateStops(RAMPS[name][getMapTone() === "dark" ? 1 : 0], t);
}

/** Single-hue blue ramp; the default for magnitudes. */
export function ramp(t: number): string {
  return sequential("blue", t);
}

/** Warm ramp for load, cost and score magnitudes. */
export function heatRamp(t: number): string {
  return sequential("heat", t);
}

/** Sequential green ramp. */
export function greenRamp(t: number): string {
  return sequential("green", t);
}

/** Sequential grey ramp. */
export function greyRamp(t: number): string {
  return sequential("grey", t);
}

/** Diverging ramp: blue below the midpoint, a neutral grey at it, crimson above. */
export function divergingRamp(t: number): string {
  const dark = getMapTone() === "dark";
  return interpolateStops(dark ? ["#5b9bf0", "#3f6fb3", "#4a5560", "#b34a5a", "#f0647a"] : ["#1f5fbf", "#8fb0de", "#e6e9ec", "#e39aa6", "#c8102e"], t);
}

/** Colour of a reach band at position t (0 = nearest threshold, 1 = farthest) under a palette. */
export function bandColor(style: MapStyle, t: number): string {
  switch (style.polygonPalette) {
    case "heat":
      return heatRamp(0.15 + 0.85 * t);
    case "green":
      return greenRamp(0.3 + 0.7 * (1 - t));
    case "grey":
      return greyRamp(0.25 + 0.7 * (1 - t));
    case "single":
      return style.polygonColor;
    default:
      return ramp(0.25 + 0.7 * (1 - t));
  }
}

const TRANSIT_MODE_HUES: Record<string, Hue> = {
  bus: "green",
  rail: "crimson",
  tram: "ochre",
  subway: "blue",
  ferry: "violet",
  coach: "green",
  cable_car: "pink",
  gondola: "pink",
  funicular: "pink",
};

function transitModeColor(mode: unknown, fallback: string): string {
  const name = TRANSIT_MODE_HUES[String(mode ?? "")];
  return name ? hue(name) : fallback;
}

/** Colour of the n-th placed route (markers and result lines agree). */
export function routeColor(index: number): string {
  return ordinalColor(index);
}

/**
 * Adds `_color`, `_width`, `_opacity`, `_radius`, `_dash`, `_fill` and `_sort`
 * to every feature so the map layers can be fully data-driven.
 */
export function styleFeatures(collection: FeatureCollection, ctx: StyleContext): FeatureCollection {
  const features = collection.features;
  // Pre-compute ranges for sequential encodings.
  const range = (key: string, filter?: (f: Feature) => boolean) => {
    let min = Infinity;
    let max = -Infinity;
    for (const f of features) {
      if (filter && !filter(f)) continue;
      const v = f.properties[key];
      if (isNumber(v)) {
        if (v < min) min = v;
        if (v > max) max = v;
      }
    }
    return { min, max, span: max - min || 1 };
  };
  const timeRange = range("total_travel_time_s");
  const scoreRange = range("normalized_score");
  const arrivalRange = range("travel_time_s", (f) => f.geometry.type === "Point");
  const thresholdLimits = Array.from(
    new Set(features.map((f) => f.properties.threshold_limit).filter(isNumber) as number[]),
  ).sort((a, b) => a - b);
  const extraTimeRange = range("extra_time_s", (f) => f.properties._kind === "resilience_structures");
  const occupancyRange = range("congestion_level");
  const loadRange = range("congestion_share");
  const multi = (ctx.runCount ?? 1) > 1;
  const runHue = routeColor(ctx.runIndex ?? 0);
  const style = ctx.mapStyle ?? DEFAULT_MAP_STYLE;

  for (const f of features) {
    const p = f.properties;
    const kind = String(p._kind ?? "");
    const geomType = f.geometry.type;
    let color = PALETTE.violet;
    let width = 3;
    let opacity = 0.9;
    let radius = 5;
    let dash = 0;
    let fill = 0.18;
    let sort = 0;

    if (kind === "alternatives") {
      color = multi ? runHue : PALETTE.blue;
      width = 4;
      opacity = multi ? 0.45 : 0.75;
      sort = -1;
    } else if (kind === "off_network_connection") {
      color = PALETTE.ochre;
      width = 2;
      dash = 1;
    } else if (kind === "snap_link") {
      color = PALETTE.grey;
      width = 1.5;
      dash = 1;
    } else if (kind === "snapped" || kind === "candidates") {
      color = PALETTE.green;
      radius = 6;
    } else if (kind === "maneuvers") {
      color = PALETTE.violet;
      radius = 4;
    } else if (kind === "pairs" || kind === "od_pairs") {
      const ok = p.status === undefined || p.status === "succeeded";
      color = ok ? PALETTE.crimson : PALETTE.grey;
      width = 2.5;
      dash = ok ? 0 : 1;
      if (isNumber(p.total_travel_time_s) && ctx.tool === "od" && features.length > 12) {
        color = ramp((p.total_travel_time_s - timeRange.min) / timeRange.span);
      }
    } else if (kind === "cells") {
      const ok = p.status === undefined || p.status === "succeeded";
      color = ok && isNumber(p.total_travel_time_s) ? ramp((p.total_travel_time_s - timeRange.min) / timeRange.span) : PALETTE.grey;
      width = 2;
      opacity = 0.8;
    } else if (kind === "edges" && isNumber(p.normalized_score)) {
      const t = (p.normalized_score - scoreRange.min) / scoreRange.span;
      color = heatRamp(t);
      width = 1 + 5 * t;
      sort = Math.round(t * 100);
    } else if (kind === "edges" && (isNumber(p.congestion_level) || isNumber(p.congestion_share))) {
      const value = isNumber(p.congestion_level)
        ? (p.congestion_level - occupancyRange.min) / occupancyRange.span
        : ((p.congestion_share as number) - loadRange.min) / loadRange.span;
      color = heatRamp(value);
      width = 1.5 + 4 * value;
    } else if (kind === "legs" && (ctx.tool === "transit_route" || ctx.tool === "transit_directions" || p.leg_type !== undefined)) {
      const legType = String(p.leg_type ?? "transit");
      if (legType === "transit") {
        color = transitModeColor(p.mode, PALETTE.crimson);
        width = 5;
      } else {
        color = PALETTE.ink;
        width = 2.5;
        dash = 1;
      }
    } else if (kind === "legs" && ctx.tool === "trip") {
      // Light to dark along the visit order, so the direction of travel reads.
      const count = isNumber(p._leg_count) ? p._leg_count : 1;
      const t = count > 1 && isNumber(p._index) ? p._index / (count - 1) : 1;
      color = ramp(0.35 + 0.65 * t);
      width = 5;
      sort = 1;
    } else if (kind === "trip_stops") {
      color = p._late === 1 ? PALETTE.crimson : PALETTE.ink;
      radius = 9;
      opacity = 1;
    } else if (kind === "plan_routes") {
      // One hue for each vehicle route; the table carries the identity when the hues repeat.
      color = ordinalColor(isNumber(p._part) ? p._part : 0);
      width = 4;
      dash = p._straight === 1 ? 1 : 0;
      sort = 1;
    } else if (kind === "plan_stops" || kind === "plan_points") {
      color = ordinalColor(isNumber(p._part) ? p._part : 0);
      radius = 4.5;
      opacity = 1;
    } else if (kind === "plan_depots") {
      color = PALETTE.ink;
      radius = 7;
      opacity = 1;
    } else if (kind === "plan_unassigned") {
      color = PALETTE.grey;
      radius = 5;
      opacity = 1;
    } else if (kind === "siting_sites") {
      color = ordinalColor(isNumber(p._part) ? p._part : 0);
      // Wider than the marker of the candidate, so the chosen site shows as a ring around it.
      radius = 13;
      opacity = 1;
    } else if (kind === "siting_lines") {
      // Heavier demand draws a wider line; the hue is that of the site.
      const share = isNumber(p._share) ? p._share : 0;
      color = isNumber(p._part) && p._part >= 0 ? ordinalColor(p._part) : PALETTE.grey;
      width = 0.8 + 2.2 * Math.sqrt(share);
      opacity = 0.55;
      sort = -1;
    } else if (kind === "heights") {
      color = p.height_m === null ? PALETTE.grey : PALETTE.ochre;
      radius = 5;
    } else if (kind === "height_line") {
      color = PALETTE.ochre;
      width = 2.5;
      dash = 1;
    } else if (kind === "legs") {
      color = multi ? runHue : ordinalColor(isNumber(p._index) ? p._index : 0);
      width = 5;
    } else if (kind === "stop_segments") {
      color = transitModeColor(p.mode, PALETTE.blue);
      width = 2;
      opacity = 0.7;
    } else if (kind === "stops") {
      if (isNumber(p.travel_time_s) && arrivalRange.span > 0) {
        color = ramp(1 - (p.travel_time_s - arrivalRange.min) / arrivalRange.span);
        radius = 4;
      } else {
        color = transitModeColor(p.mode, PALETTE.ink);
        radius = 4;
      }
    } else if (kind === "features" || p.threshold_limit !== undefined) {
      const idx = thresholdLimits.indexOf(p.threshold_limit as number);
      const t = thresholdLimits.length > 1 ? idx / (thresholdLimits.length - 1) : 0.5;
      const isPolygon = geomType === "Polygon" || geomType === "MultiPolygon";
      color = bandColor(style, t);
      width = isPolygon ? style.polygonOutline : style.networkWidth;
      // With a single colour, farther bands fade so nearer ones stay readable.
      fill = style.polygonPalette === "single" ? style.polygonOpacity * (1 - 0.5 * t) : style.polygonOpacity;
      opacity = isPolygon ? 0.9 : style.polygonPalette === "single" ? 0.9 - 0.5 * t : 0.9;
      sort = -idx;
    } else if (kind === "zones") {
      color = PALETTE.green;
      fill = 0.12;
      width = 1.5;
      dash = 1;
    } else if (kind === "origins") {
      color = PALETTE.crimson;
      radius = 5;
    } else if (kind === "destinations") {
      color = PALETTE.blue;
      radius = 5;
    } else if (kind === "resilience_routes" || kind === "resilience_structures") {
      // Bottlenecks: routes, and structures by status, score or extra time.
      const palette = { open: PALETTE.green, closed: PALETTE.crimson, blocked: PALETTE.ochre, route: PALETTE.blue, alternative: PALETTE.violet, ramp: heatRamp };
      const chosen = resilienceStyle(p, palette, String(p._color_by ?? "status"), Number.isFinite(extraTimeRange.max) ? extraTimeRange.max : 0);
      color = chosen.color;
      width = chosen.width;
      opacity = chosen.opacity;
      radius = chosen.radius;
      sort = chosen.sort;
    } else if (geomType === "LineString" || geomType === "MultiLineString") {
      // Main route lines (route, directions, waypoint legs, scenario routes).
      color = multi ? runHue : PALETTE.crimson;
      width = 5;
      sort = 1;
      if (p.route_rank !== undefined && p.route_rank !== 0 && p.route_rank !== null) {
        color = multi ? runHue : PALETTE.blue;
        width = 4;
        opacity = multi ? 0.45 : 0.75;
        sort = -1;
      }
      if (p.scenario_id && ctx.tool === "scenario_batch") {
        color = PALETTE.ochre;
      }
    } else if (geomType === "Point") {
      color = PALETTE.ink;
      radius = 4;
    }

    // User overrides: bands keep their own controls; everything else scales.
    const isBand = kind === "features" || p.threshold_limit !== undefined;
    const isLine = geomType === "LineString" || geomType === "MultiLineString";
    if (!isBand && isLine) {
      width *= style.lineScale;
      opacity *= style.lineOpacity;
      if (style.lineColor && kind !== "snap_link" && kind !== "off_network_connection" && kind !== "resilience_structures") color = style.lineColor;
    } else if (geomType === "Point") {
      radius *= style.pointScale;
      if (style.pointColor) color = style.pointColor;
    } else if (!isBand) {
      opacity *= style.lineOpacity;
      if (style.lineColor) color = style.lineColor;
    }

    p._color = color;
    p._width = width;
    p._opacity = opacity;
    p._radius = radius;
    p._dash = dash;
    p._fill = fill;
    p._sort = sort;
  }
  return collection;
}

export function featureBounds(collection: FeatureCollection): [number, number, number, number] | null {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  const visit = (coords: unknown) => {
    if (isPosition(coords)) {
      if (coords[0] < minX) minX = coords[0];
      if (coords[0] > maxX) maxX = coords[0];
      if (coords[1] < minY) minY = coords[1];
      if (coords[1] > maxY) maxY = coords[1];
    } else if (Array.isArray(coords)) {
      for (const c of coords) visit(c);
    }
  };
  for (const f of collection.features) visit(f.geometry.coordinates);
  if (!Number.isFinite(minX)) return null;
  return [minX, minY, maxX, maxY];
}

/** Public-facing copy of the collection without the styling keys. */
export function cleanFeatures(collection: FeatureCollection): FeatureCollection {
  return {
    type: "FeatureCollection",
    features: collection.features.map((f) => {
      const properties: Record<string, unknown> = {};
      for (const [k, v] of Object.entries(f.properties)) if (!k.startsWith("_")) properties[k] = v;
      return { type: "Feature", geometry: f.geometry, properties };
    }),
  };
}
