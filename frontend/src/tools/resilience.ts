// Bottlenecks: routes with alternatives, the bridges and tunnels on them
// with a status, and what closing each one costs. The functions here are
// plain data in, plain data out; the panel and the map call them.

import type { Feature, FeatureCollection } from "../geo/features";

type Obj = Record<string, unknown>;

function isObj(value: unknown): value is Obj {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

export interface BottleneckPoint {
  id: string;
  lon: number;
  lat: number;
}

export interface BottleneckForm {
  analysisId: string;
  maxRoutes: number;
  candidates: string;
  snapMaxDistanceM: number;
  timePerHalvingS?: number;
  minScore?: number;
  defaultScore?: number;
  /** Score entries of the form: `[{structure_id, score}, …]`. */
  scores?: unknown;
  /** Whether the closures and scores that the API keeps apply. */
  current: boolean;
}

/** Body of `POST /v1/resilience/bottlenecks` for the placed routes. */
export function bottleneckBody(form: BottleneckForm, pairs: { id: string; origin: BottleneckPoint; destination: BottleneckPoint }[], profileId: string | null): Obj {
  const request: Obj = {
    analysis_id: form.analysisId,
    pairs: pairs.map((pair) => ({ id: pair.id, origin: pair.origin, destination: pair.destination })),
    snap: { max_distance_m: form.snapMaxDistanceM },
    alternatives: { max_routes: form.maxRoutes },
    candidates: form.candidates,
  };
  const scores = Array.isArray(form.scores) ? form.scores : [];
  if (scores.length || form.timePerHalvingS !== undefined || form.minScore !== undefined || form.defaultScore !== undefined) {
    const certainty: Obj = { scores };
    if (form.defaultScore !== undefined) certainty.default_score = form.defaultScore;
    if (form.timePerHalvingS !== undefined) certainty.time_per_halving_s = form.timePerHalvingS;
    if (form.minScore !== undefined) certainty.min_score = form.minScore;
    request.certainty = certainty;
  }
  const body: Obj = { request };
  if (profileId) body.profile_id = profileId;
  if (!form.current) body.current = false;
  return body;
}

/** The `result` of a response of the sweep, with or without the `{service, result}` envelope. */
export function bottleneckResult(data: unknown): Obj | null {
  if (!isObj(data)) return null;
  const result = isObj(data.result) ? data.result : data;
  return Array.isArray(result.rows) && Array.isArray(result.pairs) ? result : null;
}

export interface BottleneckTableRow {
  pairId: string;
  structureId: string;
  label: string;
  kind: string;
  outcome: string;
  /** `null` when closing the structure leaves no route. */
  extraTimeS: number | null;
  extraDistanceM: number | null;
  lengthM: number;
  certainty: number | null;
  lowestScore: number | null;
}

/** Name of a structure for a table: its name, its road number, or its id. */
export function structureLabel(row: Obj): string {
  const name = typeof row.name === "string" ? row.name : "";
  const ref = typeof row.ref === "string" ? row.ref : "";
  if (name && ref) return `${name} (${ref})`;
  return name || ref || String(row.structure_id ?? row.id ?? "");
}

/**
 * The rows of a sweep for the table: structures that leave no route first,
 * then by extra time, longest first. Rows that change nothing are left out.
 */
export function bottleneckTable(data: unknown, limit = 200): BottleneckTableRow[] {
  const result = bottleneckResult(data);
  if (!result) return [];
  const rows = (result.rows as unknown[]).filter(isObj).filter((row) => row.outcome !== "unaffected").map((row) => ({
    pairId: String(row.pair_id ?? ""),
    structureId: String(row.structure_id ?? ""),
    label: structureLabel(row),
    kind: String(row.kind ?? ""),
    outcome: String(row.outcome ?? ""),
    extraTimeS: row.outcome === "no_route" ? null : isNumber(row.extra_time_s) ? row.extra_time_s : 0,
    extraDistanceM: isNumber(row.extra_distance_m) ? row.extra_distance_m : null,
    lengthM: isNumber(row.length_m) ? row.length_m : 0,
    certainty: isNumber(row.certainty) ? row.certainty : null,
    lowestScore: isNumber(row.lowest_score) ? row.lowest_score : null,
  }));
  rows.sort((a, b) => {
    if ((a.extraTimeS === null) !== (b.extraTimeS === null)) return a.extraTimeS === null ? -1 : 1;
    return (b.extraTimeS ?? 0) - (a.extraTimeS ?? 0) || a.structureId.localeCompare(b.structureId) || a.pairId.localeCompare(b.pairId);
  });
  return rows.slice(0, limit);
}

export interface RoutePoint {
  pairId: string;
  rank: number;
  role: string;
  travelTimeS: number;
  distanceM: number;
  certainty: number | null;
  lowestScore: number | null;
  weakest: string | null;
}

/** The routes of every pair: what the time and certainty view lists. */
export function routePoints(data: unknown): RoutePoint[] {
  const result = bottleneckResult(data);
  if (!result) return [];
  const out: RoutePoint[] = [];
  for (const pair of (result.pairs as unknown[]).filter(isObj)) {
    for (const route of (Array.isArray(pair.routes) ? pair.routes : []).filter(isObj)) {
      const weakest = isObj(route.weakest_section) ? route.weakest_section : null;
      out.push({
        pairId: String(pair.pair_id ?? ""),
        rank: isNumber(route.rank) ? route.rank : 0,
        role: String(route.role ?? ""),
        travelTimeS: isNumber(route.travel_time_s) ? route.travel_time_s : 0,
        distanceM: isNumber(route.distance_m) ? route.distance_m : 0,
        certainty: isNumber(route.certainty) ? route.certainty : null,
        lowestScore: isNumber(route.lowest_score) ? route.lowest_score : null,
        weakest: weakest ? String(weakest.structure_id ?? weakest.name ?? `way ${weakest.way_id}`) : null,
      });
    }
  }
  return out;
}

/** Body of `POST /v1/resilience/closures` that closes or reopens one structure. */
export function closureChange(structureId: string, close: boolean): Obj {
  return close ? { close: { structure_ids: [structureId] } } : { reopen: { structure_ids: [structureId] } };
}

/** The structure ids of the current closure set of the API. */
export function closedStructureIds(state: unknown): string[] {
  if (!isObj(state) || !isObj(state.closures)) return [];
  const ids = state.closures.structure_ids;
  return Array.isArray(ids) ? ids.filter((id): id is string => typeof id === "string") : [];
}

/**
 * Map features of a sweep: each route as a line and each structure as its
 * lines, with the largest extra time of its rows. `_kind` is
 * `resilience_routes` or `resilience_structures`.
 */
export function resilienceFeatures(data: unknown): FeatureCollection {
  const result = bottleneckResult(data);
  const features: Feature[] = [];
  if (!result) return { type: "FeatureCollection", features };
  const push = (geometry: Feature["geometry"], properties: Obj) => features.push({ type: "Feature", id: features.length, geometry, properties });
  (result.pairs as unknown[]).filter(isObj).forEach((pair, pairIndex) => {
    (Array.isArray(pair.routes) ? pair.routes : []).filter(isObj).forEach((route, routeIndex) => {
      const geometry = route.geometry;
      if (!Array.isArray(geometry) || geometry.length < 2) return;
      const properties: Obj = { _kind: "resilience_routes", _path: `$.result.pairs[${pairIndex}].routes[${routeIndex}]`, _index: routeIndex, pair_id: pair.pair_id };
      for (const key of ["rank", "role", "travel_time_s", "distance_m", "extra_time_s", "shared_share", "certainty", "lowest_score", "structure_count"]) {
        if (route[key] !== undefined) properties[key] = route[key];
      }
      push({ type: "LineString", coordinates: geometry as number[][] }, properties);
    });
  });
  // The worst outcome of each structure over the pairs.
  const worst = new Map<string, { extra: number | null; outcome: string }>();
  for (const row of (result.rows as unknown[]).filter(isObj)) {
    const id = String(row.structure_id ?? "");
    const known = worst.get(id);
    const extra = row.outcome === "no_route" ? null : isNumber(row.extra_time_s) ? row.extra_time_s : 0;
    if (!known || (known.extra !== null && (extra === null || extra > known.extra))) worst.set(id, { extra, outcome: String(row.outcome ?? "") });
  }
  (Array.isArray(result.structures) ? result.structures : []).filter(isObj).forEach((structure, index) => {
    const id = String(structure.id ?? "");
    const lines = Array.isArray(structure.lines) ? (structure.lines as number[][][]).filter((line) => Array.isArray(line) && line.length >= 2) : [];
    const properties: Obj = { _kind: "resilience_structures", _path: `$.result.structures[${index}]`, _index: index, structure_id: id, label: structureLabel(structure) };
    for (const key of ["kind", "status", "name", "ref", "length_m", "road_class", "max_weight_t", "max_height_m", "score"]) {
      if (structure[key] !== undefined) properties[key] = structure[key];
    }
    const outcome = worst.get(id);
    if (outcome) {
      properties.outcome = outcome.outcome;
      if (outcome.extra !== null) properties.extra_time_s = outcome.extra;
    }
    if (lines.length) push({ type: "MultiLineString", coordinates: lines }, properties);
    else if (isNumber(structure.lon) && isNumber(structure.lat)) push({ type: "Point", coordinates: [structure.lon, structure.lat] }, properties);
  });
  return { type: "FeatureCollection", features };
}

export interface ResiliencePalette {
  open: string;
  closed: string;
  blocked: string;
  route: string;
  alternative: string;
  /** Colour at `t` from 0 (low) to 1 (high). */
  ramp: (t: number) => string;
}

export interface ResilienceStyle {
  color: string;
  width: number;
  opacity: number;
  radius: number;
  sort: number;
}

/**
 * Style of one feature of [`resilienceFeatures`]. Structures are coloured by
 * status, or by score when `colorBy` is `score` and the feature has one
 * (a low score is the high end of the ramp).
 */
export function resilienceStyle(properties: Obj, palette: ResiliencePalette, colorBy: string, maxExtraS: number): ResilienceStyle {
  if (properties._kind === "resilience_routes") {
    const best = properties.rank === 0;
    return { color: best ? palette.route : palette.alternative, width: best ? 4.5 : 3, opacity: best ? 0.9 : 0.55, radius: 5, sort: best ? 1 : 0 };
  }
  const status = String(properties.status ?? "open");
  let color = status === "closed" ? palette.closed : status === "open" ? palette.open : palette.blocked;
  if (colorBy === "score" && status === "open" && isNumber(properties.score)) color = palette.ramp(Math.max(0, Math.min(1, (1 - properties.score) / 0.5)));
  if (colorBy === "extra_time" && status === "open" && isNumber(properties.extra_time_s) && maxExtraS > 0) color = palette.ramp(Math.max(0, Math.min(1, properties.extra_time_s / maxExtraS)));
  const noRoute = properties.outcome === "no_route";
  return { color: noRoute && status === "open" ? palette.blocked : color, width: status === "closed" ? 9 : 7, opacity: 0.95, radius: status === "closed" ? 8 : 6, sort: status === "closed" ? 3 : 2 };
}
