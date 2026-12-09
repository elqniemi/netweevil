// Styling of network explorer edges: one attribute drives the colour, and a
// legend describes the encoding. Categorical attributes use the ordinal
// palette; numeric ones use a sequential or diverging ramp over the range the
// API reported for the view.

import type { NetworkEdgesMeta } from "../api/types";
import { PALETTE, divergingRamp, heatRamp, ordinalColor, ramp, type FeatureCollection } from "./features";
import { getMapTone } from "./tone";

export interface LegendEntry {
  label: string;
  color: string;
}

export interface NetworkLegend {
  title: string;
  entries: LegendEntry[];
  /** Continuous ramp: the entries are sampled stops with min/max labels. */
  continuous: boolean;
}

const ROAD_CLASS_ORDER = ["motorway", "trunk", "primary", "secondary", "tertiary", "residential", "service", "track", "path", "ferry", "unknown"];
/** [light basemap, dark basemap]. Major roads are the warm, strong hues in both. */
const ROAD_CLASS_HUES: Record<string, [string, string]> = {
  motorway: ["#8B1A2B", "#FF8A98"],
  trunk: ["#C8102E", "#EB5A6C"],
  primary: ["#E8632B", "#F08A4B"],
  secondary: ["#B8860B", "#D9A21B"],
  tertiary: ["#7A9A2E", "#A6C44A"],
  residential: ["#1F5FBF", "#6FA8F5"],
  service: ["#6B7A87", "#93A0AB"],
  track: ["#8C6D3F", "#B89466"],
  path: ["#0E8A6A", "#2FBF9B"],
  ferry: ["#7B3FB8", "#B48CF0"],
  unknown: ["#A3ACB4", "#6B7885"],
};

/** Road class colours for the current basemap tone. */
export function roadClassColors(): Record<string, string> {
  const index = getMapTone() === "dark" ? 1 : 0;
  return Object.fromEntries(Object.entries(ROAD_CLASS_HUES).map(([key, pair]) => [key, pair[index]]));
}

const NUMERIC_KEYS = new Set(["speed_kph", "travel_time_s", "cost_per_km", "max_speed_kph", "grade_pct", "length_m", "delta_speed_kph", "delta_travel_time_s", "delta_cost", "time_ratio", "elevation_m"]);
const DIVERGING_KEYS = new Set(["delta_speed_kph", "delta_travel_time_s", "delta_cost", "grade_pct"]);

function fmt(v: number): string {
  if (Math.abs(v) >= 100) return v.toFixed(0);
  if (Math.abs(v) >= 10) return v.toFixed(1);
  return v.toFixed(2);
}

/**
 * Assigns `_color`, `_width`, `_opacity`, `_offset` to network edges and
 * returns the legend. `key` is the property to encode; `meta.ranges` gives the
 * numeric extent for the view.
 */
export function styleNetworkFeatures(collection: FeatureCollection, key: string, meta: NetworkEdgesMeta | null, options: { onlyAllowed: boolean; lineScale: number; lineOpacity: number }): NetworkLegend {
  const features = options.onlyAllowed ? collection.features.filter((f) => f.properties.allowed === true) : collection.features;
  collection.features = features;
  const numeric = NUMERIC_KEYS.has(key);
  const range = meta?.ranges[key] ?? null;
  let min = range ? range[0] : 0;
  let max = range ? range[1] : 1;
  const diverging = DIVERGING_KEYS.has(key) || key === "time_ratio";
  if (diverging) {
    // Centre the scale on "no change" so colour sign is meaningful.
    const centre = key === "time_ratio" ? 1 : 0;
    const extent = Math.max(Math.abs(min - centre), Math.abs(max - centre), key === "time_ratio" ? 0.05 : 1e-6);
    min = centre - extent;
    max = centre + extent;
  }
  const span = max - min || 1;
  const categories = new Map<string, string>();
  const roadColors = roadClassColors();
  const colorOf = (value: unknown): string => {
    if (numeric) {
      if (typeof value !== "number" || !Number.isFinite(value)) return PALETTE.neutral;
      const t = (value - min) / span;
      if (diverging) return divergingRamp(t);
      if (key === "cost_per_km" || key === "travel_time_s") return heatRamp(t);
      return ramp(0.15 + 0.85 * t);
    }
    const label = categoryLabel(key, value);
    if (key === "road_class") return roadColors[label] ?? roadColors.unknown;
    if (key === "allowed") return label === "allowed" ? PALETTE.green : PALETTE.neutral;
    if (key === "allowed_diff") return { both: PALETTE.grey, only_a: PALETTE.crimson, only_b: PALETTE.blue, neither: PALETTE.neutral }[label] ?? PALETTE.grey;
    if (key === "direction") return label === "one-way" ? PALETTE.ochre : PALETTE.blue;
    if (key === "temporal") return label === "yes" ? PALETTE.violet : PALETTE.neutral;
    if (!categories.has(label)) categories.set(label, ordinalColor(categories.size));
    return categories.get(label)!;
  };
  for (const f of features) {
    const p = f.properties;
    const value = key === "access" ? accessLabel(p) : key === "direction" ? directionLabel(p) : p[key];
    const color = colorOf(value);
    const dimmed = p.allowed === false && key !== "allowed" && key !== "allowed_diff";
    p._color = color;
    p._width = (dimmed ? 1 : 2.2) * options.lineScale;
    p._opacity = (dimmed ? 0.35 : 0.92) * options.lineOpacity;
    p._radius = 0;
    p._dash = dimmed ? 1 : 0;
    p._fill = 0;
    p._sort = dimmed ? -1 : 0;
    // Two-way ways yield two edges; draw each on its own side so both stay visible.
    p._offset = p.oneway === true || typeof p.direction !== "number" ? 0 : p.direction * 1.4 * options.lineScale;
    p._legend = key === "access" || key === "direction" ? value : numeric ? undefined : categoryLabel(key, value);
  }
  if (numeric) {
    const stops = [0, 0.25, 0.5, 0.75, 1].map((t) => ({ label: fmt(min + t * span), color: colorOf(min + t * span) }));
    return { title: legendTitle(key, meta), entries: stops, continuous: true };
  }
  let entries: LegendEntry[];
  if (key === "road_class") entries = ROAD_CLASS_ORDER.filter((c) => features.some((f) => f.properties.road_class === c)).map((c) => ({ label: c, color: roadColors[c] }));
  else if (key === "allowed") entries = [{ label: "allowed", color: PALETTE.green }, { label: "excluded", color: PALETTE.neutral }];
  else if (key === "allowed_diff") entries = [{ label: `only ${meta?.profile_id ?? "A"}`, color: PALETTE.crimson }, { label: `only ${meta?.compare_profile_id ?? "B"}`, color: PALETTE.blue }, { label: "both", color: PALETTE.grey }, { label: "neither", color: PALETTE.neutral }];
  else if (key === "direction") entries = [{ label: "one-way", color: PALETTE.ochre }, { label: "two-way", color: PALETTE.blue }];
  else if (key === "temporal") entries = [{ label: "yes", color: PALETTE.violet }, { label: "no", color: PALETTE.neutral }];
  else entries = Array.from(categories.entries()).map(([label, color]) => ({ label, color }));
  return { title: legendTitle(key, meta), entries, continuous: false };
}

function categoryLabel(key: string, value: unknown): string {
  if (key === "allowed") return value === true ? "allowed" : "excluded";
  if (key === "temporal") return value === true ? "yes" : "no";
  if (value === null || value === undefined || value === "") return "unknown";
  return String(value);
}

/** Source access flags per travel mode, in legend order. */
export const ACCESS_MODES: [string, string][] = [
  ["access_car", "car"],
  ["access_taxi", "taxi"],
  ["access_bus", "bus"],
  ["access_hgv", "hgv"],
  ["access_motorcycle", "motorcycle"],
  ["access_moped", "moped"],
  ["access_bicycle", "bike"],
  ["access_foot", "foot"],
];

/**
 * Which modes the source allows. Motor vehicles are summarised as "motor"
 * when every motorized mode agrees, so common roads keep short labels; APIs
 * without the newer flags report only car, bike and foot.
 */
export function accessLabel(p: Record<string, unknown>): string {
  const motorized = ACCESS_MODES.slice(0, 6).filter(([key]) => key in p);
  const allMotor = motorized.length === 6 && motorized.every(([key]) => p[key] === true);
  const parts: string[] = [];
  if (allMotor) parts.push("motor");
  for (const [key, label] of ACCESS_MODES) {
    if (allMotor && motorized.some(([k]) => k === key)) continue;
    if (p[key] === true) parts.push(label);
  }
  return parts.length ? parts.join("+") : "none";
}

function directionLabel(p: Record<string, unknown>): string {
  return p.oneway === true ? "one-way" : "two-way";
}

function legendTitle(key: string, meta: NetworkEdgesMeta | null): string {
  const a = meta?.profile_id ?? "profile";
  const b = meta?.compare_profile_id ?? "B";
  const titles: Record<string, string> = {
    speed_kph: `Speed under ${a} (km/h)`,
    travel_time_s: `Travel time under ${a} (s)`,
    cost_per_km: `Cost per km under ${a}`,
    allowed: `Allowed by ${a}`,
    max_speed_kph: "Posted speed limit (km/h)",
    grade_pct: "Gradient (%)",
    elevation_m: "Elevation (source metres)",
    elevation_known: "Source elevation available",
    structure: "Structure",
    pedestrian_kind: "Pedestrian connection type",
    level: "Source level",
    indoor_location: "Indoor / outdoor",
    delta_speed_kph: `Speed ${b} − ${a} (km/h)`,
    delta_travel_time_s: `Time ${b} − ${a} (s)`,
    delta_cost: `Cost ${b} − ${a}`,
    time_ratio: `Time ratio ${b} / ${a}`,
    allowed_diff: `Allowed by ${a} vs ${b}`,
    road_class: "Road class",
    highway: "Highway tag",
    surface: "Surface",
    smoothness: "Smoothness",
    access: "Source access",
    direction: "Direction",
    component: "Connected component",
    temporal: "Opening hours",
  };
  return titles[key] ?? key;
}
