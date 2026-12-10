/** A timetable scenario of the GTFS editor: new stops and lines on top of an imported timetable, or on their own. */

import { isObj, type Issue, type Obj, type Spec, type TableSpec } from "../schema";

export const DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] as const;
const DAY_OPTIONS = [
  { value: "mon", label: "Mon" },
  { value: "tue", label: "Tue" },
  { value: "wed", label: "Wed" },
  { value: "thu", label: "Thu" },
  { value: "fri", label: "Fri" },
  { value: "sat", label: "Sat" },
  { value: "sun", label: "Sun" },
];

const MODES = ["bus", "tram", "subway", "rail", "ferry", "cable_tram", "aerial_lift", "funicular", "trolleybus", "monorail"].map((value) => ({ value, label: value.replace(/_/g, " ") }));

const freshId = (prefix: string, rows: Obj[], key: string) => {
  const taken = new Set(rows.map((row) => row[key]));
  let index = rows.length + 1;
  while (taken.has(`${prefix}${index}`)) index += 1;
  return `${prefix}${index}`;
};

const services: TableSpec = {
  kind: "table",
  key: "services",
  label: "Service",
  noun: "service pattern",
  hint: "When the line runs: days of the week, and either a frequency per time window or a list of departures.",
  init: () => ({ days: ["mon", "tue", "wed", "thu", "fri"], windows: [{ start: "06:00", end: "22:00", headway_min: 15 }], departures: [] }),
  columns: [{ kind: "strings", key: "days", label: "Days", options: () => DAY_OPTIONS }],
  detail: [
    {
      kind: "table",
      key: "windows",
      label: "Frequency windows",
      noun: "window",
      init: () => ({ start: "06:00", end: "22:00", headway_min: 15 }),
      columns: [
        { kind: "text", key: "start", label: "From", required: true, pattern: /^\d{1,2}:\d{2}(:\d{2})?$/, patternHint: "A time such as 06:30", placeholder: "06:00" },
        { kind: "text", key: "end", label: "To", required: true, pattern: /^\d{1,2}:\d{2}(:\d{2})?$/, patternHint: "A time such as 22:00", placeholder: "22:00" },
        { kind: "number", key: "headway_min", label: "Every", unit: "min", min: 0, exclusiveMin: true, required: true },
      ],
    },
    { kind: "strings", key: "departures", label: "Single departures", placeholder: "07:12, 07:42", hint: "Times of day of extra trips, from the first stop." },
  ],
};

export const gtfsScenarioSpecs: Spec[] = [
  { kind: "text", key: "label", label: "Name", required: true },
  { kind: "text", key: "service_start_date", label: "First day", placeholder: "2026-01-05", pattern: /^\d{4}-\d{2}-\d{2}$/, patternHint: "A date as year-month-day" },
  { kind: "number", key: "service_days", label: "Days of service", integer: true, min: 1, max: 366 },
  {
    kind: "table",
    key: "stops",
    label: "New stops",
    noun: "stop",
    hint: "Choose Map and click where the stops are.",
    points: [{ lon: "lon", lat: "lat", color: "primary" }],
    init: (_, rows) => {
      const id = freshId("new_", rows, "stop_id");
      return { stop_id: id, name: `Stop ${rows.length + 1}` };
    },
    columns: [
      { kind: "text", key: "stop_id", label: "Id", required: true, aliases: ["id"] },
      { kind: "text", key: "name", label: "Name", required: true },
      { kind: "number", key: "lon", label: "Longitude", min: -180, max: 180, required: true, aliases: ["lng", "x", "stop_lon"] },
      { kind: "number", key: "lat", label: "Latitude", min: -90, max: 90, required: true, aliases: ["y", "stop_lat"] },
    ],
  },
  {
    kind: "table",
    key: "lines",
    label: "Lines",
    noun: "line",
    init: (_, rows) => {
      const id = freshId("line_", rows, "line_id");
      return { line_id: id, short_name: String(rows.length + 1), long_name: "", mode: "bus", stops: [], average_speed_kph: 20, default_dwell_s: 20, bidirectional: true, services: [services.init(0, [])] };
    },
    columns: [
      { kind: "text", key: "line_id", label: "Id", required: true },
      { kind: "text", key: "short_name", label: "Number", required: true },
      { kind: "select", key: "mode", label: "Vehicle", options: MODES, required: true },
      { kind: "number", key: "average_speed_kph", label: "Speed", unit: "km/h", min: 0, exclusiveMin: true, required: true },
    ],
    detail: [
      { kind: "text", key: "long_name", label: "Long name" },
      { kind: "text", key: "headsign", label: "Destination sign", placeholder: "the last stop" },
      { kind: "number", key: "default_dwell_s", label: "Time at each stop", unit: "s", min: 0, required: true },
      { kind: "check", key: "bidirectional", label: "Runs in both directions", default: true },
      {
        kind: "table",
        key: "stops",
        label: "Stops in order",
        noun: "stop",
        hint: "Ids of new stops above, or stop ids of the timetable the scenario is based on.",
        minRows: 2,
        init: () => ({}),
        columns: [
          { kind: "text", key: "stop_id", label: "Stop id", required: true, aliases: ["stop", "id"] },
          { kind: "number", key: "travel_s", label: "Travel from the previous", unit: "s", min: 0, placeholder: "from the speed" },
          { kind: "number", key: "dwell_s", label: "Time at the stop", unit: "s", min: 0, placeholder: "as the line" },
        ],
      },
      services,
    ],
  },
  { kind: "strings", key: "removed_route_ids", label: "Routes removed from the base timetable", placeholder: "route ids", hint: "Route ids of the base timetable that the built timetable leaves out." },
];

const mapServices = (doc: unknown, convert: (days: unknown) => unknown): Obj => {
  if (!isObj(doc)) return {};
  if (!Array.isArray(doc.lines)) return doc;
  return {
    ...doc,
    lines: doc.lines.map((line) => (isObj(line) && Array.isArray(line.services) ? { ...line, services: line.services.map((service) => (isObj(service) ? { ...service, days: convert(service.days) } : service)) } : line)),
  };
};

/** The form shows the days of a service as names; the document holds seven booleans, Monday first. */
export const gtfsScenarioToForm = (doc: unknown): Obj => mapServices(doc, (days) => (Array.isArray(days) && days.every((day) => typeof day === "boolean") ? DAYS.filter((_, index) => days[index] === true) : days));

export const gtfsScenarioFromForm = (form: Obj): unknown => mapServices(form, (days) => (Array.isArray(days) && days.every((day) => typeof day === "string") ? DAYS.map((day) => days.includes(day)) : (days ?? DAYS.map(() => false))));

export function checkGtfsScenario(form: Obj): Issue[] {
  const issues: Issue[] = [];
  const lines = Array.isArray(form.lines) ? form.lines : [];
  lines.forEach((line, index) => {
    if (!isObj(line)) return;
    const list = Array.isArray(line.services) ? line.services : [];
    if (list.length === 0) issues.push({ path: `lines.${index}.services`, message: "A line needs at least one service pattern" });
    list.forEach((service, at) => {
      if (!isObj(service)) return;
      const days = Array.isArray(service.days) ? service.days : [];
      if (days.length === 0) issues.push({ path: `lines.${index}.services.${at}.days`, message: "Choose at least one day" });
      const windows = Array.isArray(service.windows) ? service.windows.length : 0;
      const departures = Array.isArray(service.departures) ? service.departures.length : 0;
      if (windows + departures === 0) issues.push({ path: `lines.${index}.services.${at}.windows`, message: "Give a frequency window or a departure" });
    });
  });
  const ids = (Array.isArray(form.stops) ? form.stops : []).map((stop) => (isObj(stop) ? stop.stop_id : undefined));
  ids.forEach((id, index) => {
    if (id !== undefined && ids.indexOf(id) !== index) issues.push({ path: `stops.${index}.stop_id`, message: "This id is used twice" });
  });
  // Without a base timetable every stop of a line is one of the new stops.
  if (typeof form.base_feed_id !== "string" || form.base_feed_id === "") {
    lines.forEach((line, index) => {
      (isObj(line) && Array.isArray(line.stops) ? line.stops : []).forEach((stop, at) => {
        if (isObj(stop) && typeof stop.stop_id === "string" && stop.stop_id !== "" && !ids.includes(stop.stop_id)) issues.push({ path: `lines.${index}.stops.${at}.stop_id`, message: "No new stop has this id" });
      });
    });
  }
  return issues;
}
