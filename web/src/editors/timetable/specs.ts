/**
 * Forms of the 22 operations of a timetable edit. The selection of trips
 * (`select`, `with`), the stops of drawn lines (`stops`) and their
 * `running` have editors of their own (`SelectionEditor`, `LineStops`);
 * the specs here cover the rest of each change.
 */

import type { Issue, Obj, Spec, TableSpec } from "../schema";
import { DAY_NAMES, MODE_OPTIONS } from "./model";

const TIME = /^\d{1,2}:\d{2}(:\d{2})?$/;
const DATE = /^\d{4}-\d{2}-\d{2}$/;
const TIME_HINT = "A time such as 06:30; after midnight 25:10";
const ID = /^[A-Za-z0-9_-]{1,120}$/;
const ID_HINT = "Letters, digits, _ and -";

const DAY_SELECT = DAY_NAMES.map((value) => ({ value, label: value[0].toUpperCase() + value.slice(1) }));
const MODE_SELECT = MODE_OPTIONS;

export const windowsTable = (label = "Time windows", required = false): TableSpec => ({
  kind: "table",
  key: "windows",
  label,
  noun: "window",
  minRows: required ? 1 : 0,
  hint: "Departures every so many minutes from the start to the end of each window.",
  init: (_, rows) => {
    const last = rows[rows.length - 1];
    return last ? { start: last.end, end: "23:00", headway_min: last.headway_min } : { start: "06:00", end: "20:00", headway_min: 10 };
  },
  columns: [
    { kind: "text", key: "start", label: "From", required: true, pattern: TIME, patternHint: TIME_HINT, placeholder: "06:00" },
    { kind: "text", key: "end", label: "To", required: true, pattern: TIME, patternHint: TIME_HINT, placeholder: "20:00" },
    { kind: "number", key: "headway_min", label: "Every", unit: "min", min: 0, exclusiveMin: true, required: true },
  ],
});

const services: TableSpec = {
  kind: "table",
  key: "services",
  label: "Service",
  noun: "service",
  hint: "When the line runs: the days, and departures every so many minutes or at given times.",
  init: () => ({ days: "weekdays", windows: [{ start: "06:00", end: "22:00", headway_min: 15 }] }),
  columns: [
    { kind: "text", key: "from_date", label: "From date", pattern: DATE, patternHint: "A date as 2027-01-04", placeholder: "first day" },
    { kind: "text", key: "to_date", label: "To date", pattern: DATE, patternHint: "A date as 2027-01-04", placeholder: "last day" },
  ],
  detail: [
    { kind: "custom", key: "days", label: "Days", control: "tt_days" },
    windowsTable("Frequency"),
    { kind: "strings", key: "departures", label: "Single departures", placeholder: "07:12, 07:42", hint: "Times of extra trips from the first stop." },
    { kind: "strings", key: "dates", label: "Dates", placeholder: "2027-04-27", hint: "Single dates on which the line runs, besides the days." },
  ],
};

const stopIds = (key: string, label: string, hint?: string): Spec => ({ kind: "strings", key, label, hint, placeholder: "stop id, stop id", options: (context) => context.lists?.stops ?? [] });
const stopId = (key: string, label: string, required: boolean, hint?: string): Spec => ({ kind: "text", key, label, required, hint, placeholder: "stop id" });
const exact: Spec = { kind: "check", key: "exact_stops", label: "Only these exact stops", default: false, hint: "Otherwise the other stops of the same station count too." };

/** The fields of each operation, besides `select`, `stops` and `running`. */
export const OP_SPECS: Record<string, Spec[]> = {
  add_line: [
    { kind: "text", key: "line_id", label: "Line id", required: true, pattern: ID, patternHint: ID_HINT },
    { kind: "text", key: "short_name", label: "Short name", placeholder: "51" },
    { kind: "text", key: "long_name", label: "Long name", placeholder: "Station - Zernike" },
    { kind: "select", key: "mode", label: "Mode", options: MODE_SELECT, default: "bus" },
    { kind: "text", key: "color", label: "Colour", placeholder: "1E6FD9", pattern: /^#?[0-9A-Fa-f]{6}$/, patternHint: "Six hexadecimal digits" },
    { kind: "check", key: "bidirectional", label: "Both directions", default: true },
    { kind: "number", key: "direction", label: "Direction id", integer: true, min: 0, max: 1, default: 0, when: (line) => line.bidirectional === false },
    { kind: "text", key: "headsign", label: "Headsign", placeholder: "the last stop" },
    { kind: "text", key: "reverse_headsign", label: "Headsign back", placeholder: "the first stop", when: (line) => line.bidirectional !== false },
    { kind: "number", key: "use_stops_within_m", label: "Use stops within", unit: "m", min: 0, hint: "New stops this close to a stop of the base use that stop." },
    { kind: "text", key: "route_id", label: "Trips of route", hint: "New trips of an existing route rather than a new route.", placeholder: "route id" },
    services,
    {
      kind: "object",
      key: "fare",
      label: "Fare",
      optional: true,
      folded: true,
      init: () => ({}),
      fields: [
        { kind: "text", key: "like_route_id", label: "As route", placeholder: "route id" },
        { kind: "number", key: "price", label: "Price", min: 0 },
        { kind: "text", key: "currency", label: "Currency", placeholder: "EUR" },
      ],
    },
  ],
  copy_line: [
    { kind: "text", key: "line_id", label: "New line id", required: true, pattern: ID, patternHint: ID_HINT },
    { kind: "text", key: "short_name", label: "Short name", placeholder: "51X" },
    { kind: "text", key: "long_name", label: "Long name" },
    { kind: "select", key: "mode", label: "Mode", options: MODE_SELECT, emptyLabel: "as the copied line" },
    stopIds("skip_stop_ids", "Passes these stops", "For an express line: the copy does not stop there."),
  ],
  extend_line: [stopId("at_stop_id", "From the end stop", true), exact],
  cut_line: [stopId("from_stop_id", "From stop", false, "Empty: from the first stop."), stopId("to_stop_id", "To stop", false, "Empty: to the last stop."), exact],
  split_line: [
    stopId("at_stop_id", "At stop", true),
    stopId("toward_stop_id", "New line toward stop", true),
    { kind: "text", key: "line_id", label: "New line id", required: true, pattern: ID, patternHint: ID_HINT },
    { kind: "text", key: "short_name", label: "Short name" },
    { kind: "text", key: "long_name", label: "Long name" },
    exact,
  ],
  join_lines: [stopId("at_stop_id", "At stop", false, "Empty: where the trips meet."), { kind: "number", key: "max_wait_s", label: "Longest wait", unit: "s", integer: true, min: 0, default: 1200 }, exact],
  reroute: [
    stopId("from_stop_id", "From stop", true),
    stopId("to_stop_id", "To stop", true),
    { kind: "number", key: "last_travel_s", label: "Time of the last leg", unit: "s", integer: true, min: 1 },
    exact,
  ],
  set_headway: [windowsTable("Time windows", true), { kind: "select", key: "per", label: "Same departures for", options: [{ value: "direction", label: "each direction" }, { value: "pattern", label: "each stop pattern" }], default: "direction" }],
  set_service_hours: [
    { kind: "text", key: "start", label: "First departure", required: true, pattern: TIME, patternHint: TIME_HINT },
    { kind: "text", key: "end", label: "Last departure", required: true, pattern: TIME, patternHint: TIME_HINT },
    { kind: "number", key: "headway_min", label: "New trips every", unit: "min", min: 0, exclusiveMin: true, placeholder: "as the nearest" },
  ],
  copy_service_day: [
    { kind: "select", key: "from_day", label: "Timetable of", options: DAY_SELECT, required: true },
    { kind: "custom", key: "to_days", label: "Runs on", control: "tt_to_days" },
    { kind: "check", key: "keep", label: "Keep the trips of those days", default: false },
  ],
  add_trips: [windowsTable("Time windows"), { kind: "strings", key: "departures", label: "Departures", placeholder: "07:12, 07:42", hint: "Times from the first stop." }],
  remove_trips: [],
  shift_trips: [{ kind: "number", key: "by_s", label: "Shift by", unit: "s", integer: true, required: true, hint: "Later when positive, earlier when negative." }],
  set_running_times: [
    stopId("from_stop_id", "From stop", false, "Empty: the whole trip."),
    stopId("to_stop_id", "To stop", false),
    { kind: "number", key: "factor", label: "Times", min: 0, exclusiveMin: true, step: 0.05, hint: "0.9 is ten per cent faster." },
    { kind: "number", key: "add_s", label: "Add", unit: "s", integer: true },
    { kind: "number", key: "average_speed_kph", label: "Average speed", unit: "km/h", min: 0, exclusiveMin: true },
    {
      kind: "object",
      key: "speed_profile",
      label: "Speed profile",
      optional: true,
      init: () => ({ top_speed_kph: 45, acceleration_ms2: 1, braking_ms2: 1, margin: 0.2 }),
      fields: [
        { kind: "number", key: "top_speed_kph", label: "Top speed", unit: "km/h", min: 0, exclusiveMin: true, required: true },
        { kind: "number", key: "acceleration_ms2", label: "Acceleration", unit: "m/s²", min: 0, exclusiveMin: true, required: true },
        { kind: "number", key: "braking_ms2", label: "Braking", unit: "m/s²", min: 0, exclusiveMin: true, required: true },
        { kind: "number", key: "margin", label: "Margin", min: 0, step: 0.05, default: 0 },
      ],
    },
    { kind: "select", key: "keep", label: "Keep the time of", options: [{ value: "departure", label: "the departure" }, { value: "arrival", label: "the arrival" }], default: "departure" },
  ],
  set_dwell_times: [
    stopIds("stop_ids", "At stops", "Empty: every stop."),
    { kind: "number", key: "dwell_s", label: "Dwell time", unit: "s", integer: true, min: 0 },
    { kind: "number", key: "add_s", label: "Add", unit: "s", integer: true },
    { kind: "number", key: "factor", label: "Times", min: 0, step: 0.1 },
  ],
  insert_stops: [stopId("after_stop_id", "After stop", false), stopId("before_stop_id", "Before stop", false), exact],
  skip_stops: [stopIds("stop_ids", "Stops", undefined), { kind: "number", key: "saves_s", label: "Saves per stop", unit: "s", integer: true, min: 0, placeholder: "the dwell time" }, { kind: "check", key: "keep_times", label: "Keep the times", default: false }, exact],
  close_stops: [stopIds("stop_ids", "Stops"), exact],
  move_stop: [
    stopId("stop_id", "Stop", true),
    { kind: "number", key: "lon", label: "Longitude", min: -180, max: 180 },
    { kind: "number", key: "lat", label: "Latitude", min: -90, max: 90 },
    { kind: "text", key: "name", label: "New name" },
    { kind: "text", key: "new_stop_id", label: "New stop id", pattern: ID, patternHint: ID_HINT },
  ],
  replace_stop: [stopId("stop_id", "Stop", true), stopId("with_stop_id", "Replaced by", true)],
  remove_routes: [],
  set_route: [{ kind: "select", key: "mode", label: "Mode", options: MODE_SELECT, emptyLabel: "unchanged" }, { kind: "text", key: "short_name", label: "Short name" }, { kind: "text", key: "long_name", label: "Long name" }],
};

/** Keys of a change that the form does not show, because another part of the editor does. */
export const ELSEWHERE = new Set(["op", "id", "label", "select", "with", "stops", "running", "geojson", "last_path"]);

/** Rules of an operation that involve several fields. Paths are relative to the change. */
export function checkChange(change: Obj): Issue[] {
  const issues: Issue[] = [];
  const count = (keys: string[]) => keys.filter((key) => change[key] !== undefined && change[key] !== null).length;
  if (change.op === "set_running_times" && count(["factor", "add_s", "average_speed_kph", "speed_profile"]) !== 1) issues.push({ path: "factor", message: "Give exactly one of times, add, average speed and speed profile." });
  if (change.op === "set_dwell_times" && count(["dwell_s", "add_s", "factor"]) !== 1) issues.push({ path: "dwell_s", message: "Give exactly one of dwell time, add and times." });
  if (change.op === "add_trips" && !(Array.isArray(change.windows) && change.windows.length) && !(Array.isArray(change.departures) && change.departures.length)) issues.push({ path: "departures", message: "Give departures or time windows." });
  if (change.op === "move_stop" && (change.lon === undefined) !== (change.lat === undefined)) issues.push({ path: "lon", message: "Give both the longitude and the latitude." });
  if (change.op === "add_line" && !change.geojson && (!Array.isArray(change.stops) || change.stops.length < 2)) issues.push({ path: "stops", message: "A line needs at least two stops." });
  if (change.op === "add_line" && !change.route_id && !(Array.isArray(change.services) && change.services.length)) issues.push({ path: "services", message: "Say when the line runs." });
  return issues;
}
