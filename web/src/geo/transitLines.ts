/**
 * Drawing transit lines of a timetable scenario: the edits a click, a drag
 * or a button makes to the document, and the way between two stops.
 *
 * A stop of a line can carry the way from the stop before it (`path`, with
 * both stops as its ends). A path is in use while its ends are at the two
 * stops. Moving, inserting or removing a stop therefore needs no bookkeeping:
 * `settlePaths` finds the parts of the lines that no path fits any more.
 */

import type { GtfsScenario, ScenarioLine, ScenarioLineStop, ScenarioService } from "../api/types";
import { distanceMetres } from "./cells";

export type LonLat = [number, number];

export interface Place {
  lon: number;
  lat: number;
  name?: string;
}

/** Where a stop is: a new stop of the scenario or one of its base timetable. */
export type PlaceOf = (stopId: string) => Place | null;

/** Vehicles that run on streets: a new line of these follows them unless told otherwise. */
export const STREET_MODES: readonly string[] = ["bus", "coach", "trolleybus"];

/** How far in degrees an end of a path may be from its stop, as in the engine. */
const END_TOLERANCE_DEG = 1e-5;

const round6 = (value: number) => Math.round(value * 1e6) / 1e6;

export function newService(): ScenarioService {
  return { days: [true, true, true, true, true, false, false], windows: [{ start: "06:00", end: "22:00", headway_min: 15 }], departures: [] };
}

/** An empty bus line with an id no other line has. */
export function newLine(lines: ScenarioLine[]): ScenarioLine {
  const taken = new Set(lines.map((line) => line.line_id));
  let number = lines.length + 1;
  while (taken.has(`L${number}`)) number++;
  return { line_id: `L${number}`, short_name: String(number), long_name: "", mode: "bus", color: null, headsign: null, stops: [], average_speed_kph: 30, default_dwell_s: 20, bidirectional: true, services: [newService()] };
}

/** A stop id that no stop of the scenario or of the base timetable has. */
export function nextStopId(scenario: GtfsScenario, placeOf: PlaceOf): string {
  const taken = new Set(scenario.stops.map((stop) => stop.stop_id));
  let number = scenario.stops.length + 1;
  while (taken.has(`new_${number}`) || placeOf(`new_${number}`)) number++;
  return `new_${number}`;
}

const withLine = (scenario: GtfsScenario, index: number, change: (line: ScenarioLine) => ScenarioLine): GtfsScenario => ({
  ...scenario,
  lines: scenario.lines.map((line, at) => (at === index ? change(line) : line)),
});

/** Drops the new stop `stopId` once no line calls at it. */
function dropUnused(scenario: GtfsScenario, stopId: string): GtfsScenario {
  const used = scenario.lines.some((line) => line.stops.some((stop) => stop.stop_id === stopId));
  return used ? scenario : { ...scenario, stops: scenario.stops.filter((stop) => stop.stop_id !== stopId) };
}

/**
 * Puts a stop into a line at a position. Nothing changes when the line
 * already calls there just before or after: a line cannot list a stop twice
 * in a row.
 */
export function insertStop(scenario: GtfsScenario, index: number, position: number, stopId: string): GtfsScenario {
  const line = scenario.lines[index];
  if (!line) return scenario;
  const at = Math.max(0, Math.min(position, line.stops.length));
  if (line.stops[at - 1]?.stop_id === stopId || line.stops[at]?.stop_id === stopId) return scenario;
  const entry: ScenarioLineStop = { stop_id: stopId, travel_s: null, dwell_s: null };
  return withLine(scenario, index, (old) => ({ ...old, stops: [...old.stops.slice(0, at), entry, ...old.stops.slice(at).map(dropTravel(0))] }));
}

/** The running time given for a stop was from the stop before it: it goes when another one takes that place. */
const dropTravel =
  (position: number) =>
  (stop: ScenarioLineStop, at: number): ScenarioLineStop =>
    at === position && stop.travel_s != null ? { ...stop, travel_s: null } : stop;

/** A new stop at a place, put into a line. */
export function insertNewStop(scenario: GtfsScenario, index: number, position: number, lon: number, lat: number, placeOf: PlaceOf): GtfsScenario {
  const line = scenario.lines[index];
  if (!line) return scenario;
  const stop_id = nextStopId(scenario, placeOf);
  const names = new Set(scenario.stops.map((stop) => stop.name));
  let number = line.stops.length + 1;
  while (names.has(`${line.short_name || line.line_id} ${number}`)) number++;
  const stop = { stop_id, name: `${line.short_name || line.line_id} ${number}`, lon: round6(lon), lat: round6(lat) };
  return insertStop({ ...scenario, stops: [...scenario.stops, stop] }, index, position, stop_id);
}

export function moveStop(scenario: GtfsScenario, stopId: string, lon: number, lat: number): GtfsScenario {
  return { ...scenario, stops: scenario.stops.map((stop) => (stop.stop_id === stopId ? { ...stop, lon: round6(lon), lat: round6(lat) } : stop)) };
}

export function renameStop(scenario: GtfsScenario, stopId: string, name: string): GtfsScenario {
  return { ...scenario, stops: scenario.stops.map((stop) => (stop.stop_id === stopId ? { ...stop, name } : stop)) };
}

/** Takes one call out of a line; a new stop no line uses any more leaves the document. */
export function removeStopAt(scenario: GtfsScenario, index: number, position: number): GtfsScenario {
  const removed = scenario.lines[index]?.stops[position];
  if (!removed) return scenario;
  const cut = withLine(scenario, index, (line) => {
    const stops = line.stops.map(dropTravel(position + 1)).filter((_, at) => at !== position);
    // Around a removed stop the same stop can be left twice in a row.
    if (position > 0 && stops[position]?.stop_id === stops[position - 1]?.stop_id) stops.splice(position, 1);
    return { ...line, stops };
  });
  return dropUnused(cut, removed.stop_id);
}

/** Swaps a stop with the one before (-1) or after (+1) it. */
export function shiftStop(scenario: GtfsScenario, index: number, position: number, delta: -1 | 1): GtfsScenario {
  const stops = scenario.lines[index]?.stops.slice();
  const target = position + delta;
  if (!stops || target < 0 || target >= stops.length) return scenario;
  [stops[position], stops[target]] = [stops[target], stops[position]];
  if (stops.some((stop, at) => at > 0 && stop.stop_id === stops[at - 1].stop_id)) return scenario;
  return withLine(scenario, index, (line) => ({ ...line, stops }));
}

export function removeLine(scenario: GtfsScenario, index: number): GtfsScenario {
  const gone = scenario.lines[index]?.stops ?? [];
  return gone.reduce<GtfsScenario>((rest, stop) => dropUnused(rest, stop.stop_id), { ...scenario, lines: scenario.lines.filter((_, at) => at !== index) });
}

/** Makes every part of a line straight. */
export function clearPaths(scenario: GtfsScenario, index: number): GtfsScenario {
  return withLine(scenario, index, (line) => ({ ...line, stops: line.stops.map(withoutPath) }));
}

function withoutPath(stop: ScenarioLineStop): ScenarioLineStop {
  if (!("path" in stop)) return stop;
  const { path: _, ...rest } = stop;
  return rest;
}

const near = (a: LonLat, b: LonLat) => Math.abs(a[0] - b[0]) <= END_TOLERANCE_DEG && Math.abs(a[1] - b[1]) <= END_TOLERANCE_DEG;

/** Whether a path joins two places. */
export function pathFits(path: LonLat[] | null | undefined, from: Place, to: Place): path is LonLat[] {
  return Array.isArray(path) && path.length >= 2 && near(path[0], [from.lon, from.lat]) && near(path[path.length - 1], [to.lon, to.lat]);
}

/** The path from stop to stop of a street route: the stops themselves are its ends. */
export function pathAlong(from: Place, geometry: number[][], to: Place): LonLat[] {
  const points: LonLat[] = [];
  for (const [lon, lat] of [[from.lon, from.lat], ...geometry, [to.lon, to.lat]]) {
    const point: LonLat = [round6(lon), round6(lat)];
    const last = points[points.length - 1];
    if (!last || last[0] !== point[0] || last[1] !== point[1]) points.push(point);
  }
  // Two stops at one place: a path has at least two points.
  return points.length > 1 ? points : [points[0], points[0]];
}

export interface PathRequest {
  key: string;
  from: Place;
  to: Place;
}

export const pathKey = (from: Place, to: Place, profile: string) => `${profile}|${from.lon},${from.lat}|${to.lon},${to.lat}`;

/**
 * Gives the lines that follow the streets the paths that are known by now,
 * and lists the ones to ask for. `known` has `null` where no street route
 * exists: that part stays straight. The same document comes back when
 * nothing changes.
 */
export function settlePaths(scenario: GtfsScenario, follows: (line: ScenarioLine) => boolean, placeOf: PlaceOf, known: ReadonlyMap<string, LonLat[] | null>, profile: string): { scenario: GtfsScenario; missing: PathRequest[] } {
  const missing = new Map<string, PathRequest>();
  let changed = false;
  const lines = scenario.lines.map((line) => {
    if (!follows(line)) return line;
    let touched = false;
    const stops = line.stops.map((stop, at) => {
      if (at === 0) {
        if (!stop.path) return stop;
        touched = true;
        return withoutPath(stop);
      }
      const from = placeOf(line.stops[at - 1].stop_id);
      const to = placeOf(stop.stop_id);
      if (!from || !to || pathFits(stop.path, from, to)) return stop;
      const key = pathKey(from, to, profile);
      const path = known.get(key);
      if (path === undefined) {
        missing.set(key, { key, from, to });
        return stop;
      }
      if (path === null && !stop.path) return stop;
      touched = true;
      return path ? { ...stop, path } : withoutPath(stop);
    });
    if (!touched) return line;
    changed = true;
    return { ...line, stops };
  });
  return { scenario: changed ? { ...scenario, lines } : scenario, missing: [...missing.values()] };
}

/** The way of a line as it is drawn: paths where they fit, straight elsewhere. */
export function lineCoordinates(line: ScenarioLine, placeOf: PlaceOf): LonLat[] {
  const out: LonLat[] = [];
  let before: Place | null = null;
  for (const stop of line.stops) {
    const here = placeOf(stop.stop_id);
    if (!here) continue;
    if (before && pathFits(stop.path, before, here)) out.push(...stop.path.slice(1, -1));
    out.push([here.lon, here.lat]);
    before = here;
  }
  return out;
}

/** Length of one part of a line in metres. */
function partMetres(stop: ScenarioLineStop, from: Place, to: Place): number {
  const path: LonLat[] = pathFits(stop.path, from, to)
    ? stop.path
    : [
        [from.lon, from.lat],
        [to.lon, to.lat],
      ];
  return path.slice(1).reduce((sum, point, at) => sum + distanceMetres(path[at], point), 0);
}

/** Seconds from the first stop to the last, as the engine times the line; null while a stop's place is not known. */
export function estimateRunTime(line: ScenarioLine, placeOf: PlaceOf): number | null {
  if (line.stops.length < 2) return null;
  let total = 0;
  for (let at = 1; at < line.stops.length; at++) {
    const stop = line.stops[at];
    if (stop.travel_s != null) total += stop.travel_s;
    else {
      const from = placeOf(line.stops[at - 1].stop_id);
      const to = placeOf(stop.stop_id);
      if (!from || !to || !(line.average_speed_kph > 0)) return null;
      total += (partMetres(stop, from, to) / (line.average_speed_kph * 1000)) * 3600;
    }
    if (at < line.stops.length - 1) total += stop.dwell_s ?? line.default_dwell_s;
  }
  return Math.round(total);
}
