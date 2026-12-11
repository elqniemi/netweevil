/**
 * The timetable edit document (`docs/concepts/transit-edits.md`) as the
 * editor sees it: its types, the 22 operations, the variants, and the
 * helpers that change a document. Every function returns a new document;
 * fields the editor does not know stay as they are.
 */

export type Obj = Record<string, unknown>;

export interface HeadwayWindow {
  start: string;
  end: string;
  headway_min: number;
}

export interface LineStop {
  stop_id?: string;
  feed_id?: string;
  name?: string;
  lon?: number;
  lat?: number;
  travel_s?: number;
  dwell_s?: number;
  path?: [number, number][];
  no_pickup?: boolean;
  no_drop_off?: boolean;
}

export interface EditStop {
  stop_id: string;
  name: string;
  lon: number;
  lat: number;
  [key: string]: unknown;
}

/** One change: `op` and the fields of the operation. */
export interface EditChange extends Obj {
  op: string;
  id?: string;
  label?: string;
}

export interface EditVariant {
  variant_id: string;
  label?: string;
  without?: string[];
  stops?: EditStop[];
  changes?: EditChange[];
}

export interface EditBase {
  feed_ids?: string[];
  feed_set?: string;
  feeds?: unknown[];
}

export interface TransitEdit {
  schema_version?: number;
  edit_id: string;
  version?: number;
  label?: string;
  description?: string;
  base?: EditBase;
  stops?: EditStop[];
  changes?: EditChange[];
  variants?: EditVariant[];
  default_variant?: string;
  created_at?: string;
  updated_at?: string;
  [key: string]: unknown;
}

/** An edit as `GET /v1/transit-edits` lists it. */
export interface EditSummary {
  edit_id: string;
  label: string;
  description: string;
  version: number;
  versions: number[];
  variants: { variant_id: string; label: string; change_count: number }[];
  default_variant?: string;
  feed_ids: string[];
  feed_set?: string;
  change_count: number;
  created_at: string;
  updated_at: string;
}

/** One entry of `edits` in a request. */
export interface EditUse {
  edit_id?: string;
  version?: number;
  variant?: string;
  edit?: TransitEdit;
}

// --- Reports -------------------------------------------------------------------

export interface EditIssue {
  severity: "error" | "warning" | "info";
  code: string;
  message: string;
  edit_id: string;
  change?: string;
  feed_id?: string;
  route_id?: string;
  stop_id?: string;
}

export interface EditConflict {
  code: string;
  message: string;
  edit_id: string;
  change: string;
  with_edit_id: string;
  feed_id: string;
  route_id?: string;
  stop_id?: string;
  run_count: number;
}

export interface ChangeEffect {
  edit_id: string;
  change: string;
  op: string;
  changed_runs: number;
  added_runs: number;
  removed_runs: number;
  route_ids?: string[];
}

export interface EditReport {
  edits: { edit_id: string; version?: number; variant?: string; label?: string; base_changed: boolean }[];
  changes: ChangeEffect[];
  conflicts: EditConflict[];
  issues: EditIssue[];
}

export interface FleetFigures {
  trip_count: number;
  vehicle_count: number;
  trips_at_peak: number;
  vehicle_km: number;
  empty_km: number;
  vehicle_hours: number;
}

export interface FleetReport {
  date: string;
  layover_s: number;
  routes: { feed_id: string; route_id: string; short_name: string; long_name: string; mode: string; before: FleetFigures; after: FleetFigures }[];
  before: FleetFigures;
  after: FleetFigures;
  days: { date: string; before: FleetFigures; after: FleetFigures }[];
}

// --- Vocabulary -------------------------------------------------------------------

export const MODES = ["bus", "tram", "subway", "rail", "coach", "ferry", "cable_car", "gondola", "funicular", "air", "other"] as const;
export const MODE_OPTIONS = MODES.map((value) => ({ value, label: value.replace(/_/g, " ") }));
export const DAY_NAMES = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] as const;
export const DAY_OPTIONS = [
  { value: "weekdays", label: "Weekdays" },
  { value: "weekend", label: "Weekend" },
  { value: "daily", label: "Every day" },
  ...DAY_NAMES.map((value) => ({ value, label: value[0].toUpperCase() + value.slice(1) })),
];

export const DAY_SETS: { value: string; label: string; names: string[] }[] = [
  { value: "weekdays", label: "Weekdays", names: ["mon", "tue", "wed", "thu", "fri"] },
  { value: "weekend", label: "Weekend", names: ["sat", "sun"] },
  { value: "daily", label: "Every day", names: [...DAY_NAMES] },
];

/** The day names a `days` value holds; null when it is absent. */
export function dayNames(days: unknown): string[] | null {
  if (days === undefined || days === null) return null;
  if (typeof days === "string") return DAY_SETS.find((set) => set.value === days)?.names ?? [days];
  if (Array.isArray(days) && days.every((day) => typeof day === "boolean")) return DAY_NAMES.filter((_, at) => days[at]);
  return Array.isArray(days) ? days.map(String) : null;
}

/** The shortest `days` value for a set of names. */
export function daysValue(names: string[]): string | string[] | undefined {
  if (!names.length) return undefined;
  const sorted: string[] = DAY_NAMES.filter((day) => names.includes(day));
  const set = DAY_SETS.find((entry) => entry.names.length === sorted.length && entry.names.every((day) => sorted.includes(day)));
  return set ? set.value : sorted;
}

/** Speed profiles of the modes, as the engine has them (`mode_profile`): top speed, acceleration, margin, dwell. */
export const MODE_PROFILES: Record<string, { top_speed_kph: number; acceleration_ms2: number; margin: number; dwell_s: number }> = {
  bus: { top_speed_kph: 45, acceleration_ms2: 1, margin: 0.25, dwell_s: 20 },
  tram: { top_speed_kph: 50, acceleration_ms2: 1, margin: 0.15, dwell_s: 25 },
  subway: { top_speed_kph: 80, acceleration_ms2: 1, margin: 0.05, dwell_s: 30 },
  rail: { top_speed_kph: 140, acceleration_ms2: 0.5, margin: 0.07, dwell_s: 60 },
  coach: { top_speed_kph: 90, acceleration_ms2: 0.7, margin: 0.1, dwell_s: 60 },
  ferry: { top_speed_kph: 25, acceleration_ms2: 0.1, margin: 0.05, dwell_s: 180 },
  cable_car: { top_speed_kph: 20, acceleration_ms2: 0.5, margin: 0.05, dwell_s: 30 },
  gondola: { top_speed_kph: 20, acceleration_ms2: 0.5, margin: 0.05, dwell_s: 30 },
  funicular: { top_speed_kph: 20, acceleration_ms2: 0.5, margin: 0.05, dwell_s: 30 },
  air: { top_speed_kph: 700, acceleration_ms2: 1, margin: 0.1, dwell_s: 0 },
  other: { top_speed_kph: 40, acceleration_ms2: 0.8, margin: 0.1, dwell_s: 30 },
};

export type OpGroup = "lines" | "service" | "times" | "stops" | "routes";

export const OP_GROUPS: { id: OpGroup; label: string }[] = [
  { id: "lines", label: "Lines" },
  { id: "service", label: "Departures and service" },
  { id: "times", label: "Running and dwell times" },
  { id: "stops", label: "Stops" },
  { id: "routes", label: "Routes and agencies" },
];

/** How the stops of a change are drawn on the map. */
export type DrawKind = "line" | "insert" | "extend" | "reroute";

export interface OpInfo {
  op: string;
  label: string;
  group: OpGroup;
  /** One sentence, shown when the operation is chosen. */
  description: string;
  /** The change acts on the trips of `select`. */
  selects: boolean;
  /** The change has a list of stops that can be drawn on the map. */
  draws?: DrawKind;
  init: () => EditChange;
}

const window0 = (): HeadwayWindow => ({ start: "06:00", end: "20:00", headway_min: 10 });

export const OPS: OpInfo[] = [
  { op: "add_line", label: "New line", group: "lines", selects: false, draws: "line", description: "A new route with its stops, its way and its departures.", init: () => ({ op: "add_line", line_id: "", mode: "bus", stops: [], services: [{ days: "weekdays", windows: [{ start: "06:00", end: "22:00", headway_min: 15 }] }] }) },
  { op: "copy_line", label: "Copy of a line", group: "lines", selects: true, description: "A new line with the trips of the selection. Leave stops out for an express line.", init: () => ({ op: "copy_line", select: {}, line_id: "" }) },
  { op: "extend_line", label: "Extend a line", group: "lines", selects: true, draws: "extend", description: "Trips that end at a stop go on to new stops, in both directions.", init: () => ({ op: "extend_line", select: {}, at_stop_id: "", stops: [] }) },
  { op: "cut_line", label: "Cut a line", group: "lines", selects: true, description: "Keeps the part of each trip between two stops.", init: () => ({ op: "cut_line", select: {} }) },
  { op: "split_line", label: "Split a line", group: "lines", selects: true, description: "Ends each trip at a stop; the part toward another stop becomes a line of its own.", init: () => ({ op: "split_line", select: {}, at_stop_id: "", toward_stop_id: "", line_id: "" }) },
  { op: "join_lines", label: "Join lines", group: "lines", selects: true, description: "A trip that ends where a trip of the other selection starts goes on as that trip.", init: () => ({ op: "join_lines", select: {}, with: {} }) },
  { op: "reroute", label: "Reroute", group: "lines", selects: true, draws: "reroute", description: "Another way and other stops between two stops of the trips.", init: () => ({ op: "reroute", select: {}, from_stop_id: "", to_stop_id: "", stops: [] }) },
  { op: "set_headway", label: "Frequency", group: "service", selects: true, description: "Departures every so many minutes in time windows; the trips are like the one nearest in time.", init: () => ({ op: "set_headway", select: {}, windows: [window0()] }) },
  { op: "set_service_hours", label: "Service hours", group: "service", selects: true, description: "Cuts the trips outside the hours and fills the day up to both ends.", init: () => ({ op: "set_service_hours", select: {}, start: "06:00", end: "23:00" }) },
  { op: "copy_service_day", label: "Service days", group: "service", selects: true, description: "Runs the timetable of one day on other days.", init: () => ({ op: "copy_service_day", select: {}, from_day: "sat", to_days: ["sun"] }) },
  { op: "add_trips", label: "Add trips", group: "service", selects: true, description: "Single trips, or trips in windows, like those of the selection.", init: () => ({ op: "add_trips", select: {}, departures: [] }) },
  { op: "remove_trips", label: "Cancel trips", group: "service", selects: true, description: "The selected trips do not run.", init: () => ({ op: "remove_trips", select: {} }) },
  { op: "shift_trips", label: "Shift trips", group: "service", selects: true, description: "Moves trips in time; later when positive.", init: () => ({ op: "shift_trips", select: {}, by_s: 300 }) },
  { op: "set_running_times", label: "Running times and speed", group: "times", selects: true, description: "Changes the time between stops: a factor, seconds, an average speed or a speed profile.", init: () => ({ op: "set_running_times", select: {}, factor: 0.9 }) },
  { op: "set_dwell_times", label: "Dwell times", group: "times", selects: true, description: "Changes the time at stops.", init: () => ({ op: "set_dwell_times", select: {}, dwell_s: 30 }) },
  { op: "insert_stops", label: "Add stops to a line", group: "stops", selects: true, draws: "insert", description: "New calls between two stops that follow each other.", init: () => ({ op: "insert_stops", select: {}, stops: [] }) },
  { op: "skip_stops", label: "Skip stops", group: "stops", selects: true, description: "The trips pass these stops without stopping.", init: () => ({ op: "skip_stops", select: {}, stop_ids: [] }) },
  { op: "close_stops", label: "Close stops", group: "stops", selects: true, description: "No vehicle stops there.", init: () => ({ op: "close_stops", stop_ids: [] }) },
  { op: "move_stop", label: "Move or rename a stop", group: "stops", selects: true, description: "Vehicles stop at another place, or the stop gets another name.", init: () => ({ op: "move_stop", stop_id: "" }) },
  { op: "replace_stop", label: "Replace a stop", group: "stops", selects: true, description: "The trips call at another stop at the same times.", init: () => ({ op: "replace_stop", stop_id: "", with_stop_id: "" }) },
  { op: "remove_routes", label: "Remove routes or an agency", group: "routes", selects: true, description: "Removes whole routes, for example every route of an agency.", init: () => ({ op: "remove_routes", select: {} }) },
  { op: "set_route", label: "Mode and names", group: "routes", selects: true, description: "Changes the names or the mode of routes.", init: () => ({ op: "set_route", select: {} }) },
];

export const OP_BY_ID: Record<string, OpInfo> = Object.fromEntries(OPS.map((info) => [info.op, info]));

export function opLabel(op: string): string {
  return OP_BY_ID[op]?.label ?? op.replace(/_/g, " ");
}

// --- Small helpers ---------------------------------------------------------------

export function isObj(value: unknown): value is Obj {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function clone<T>(value: T): T {
  return value === undefined ? value : (JSON.parse(JSON.stringify(value)) as T);
}

/** Letters, digits, `_` and `-`, as the engine wants an id. */
export function isEditId(id: string): boolean {
  return /^[A-Za-z0-9_-]{1,120}$/.test(id);
}

/** An id from a free text: "Lelylijn 2035" becomes `lelylijn_2035`. */
export function idFrom(text: string): string {
  return text
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .replace(/[^a-z0-9_-]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, 60);
}

/** The first of `prefix1`, `prefix2`, ... that `taken` does not have. */
export function freshId(prefix: string, taken: Iterable<string>): string {
  const used = new Set(taken);
  for (let number = 1; ; number++) {
    const id = `${prefix}${number}`;
    if (!used.has(id)) return id;
  }
}

export function newEdit(editId: string, label: string, base: EditBase): TransitEdit {
  return { schema_version: 1, edit_id: editId, label, base, changes: [] };
}

// --- Variants ------------------------------------------------------------------------

/** Where a change lives: the shared list, or the list of a variant. */
export type Scope = { kind: "shared" } | { kind: "variant"; variantId: string };

export const SHARED: Scope = { kind: "shared" };

export function changesOf(edit: TransitEdit, scope: Scope): EditChange[] {
  if (scope.kind === "shared") return edit.changes ?? [];
  return edit.variants?.find((variant) => variant.variant_id === scope.variantId)?.changes ?? [];
}

/** The document with other changes in a scope. An empty list is left out. */
export function withChanges(edit: TransitEdit, scope: Scope, changes: EditChange[]): TransitEdit {
  if (scope.kind === "shared") {
    const next: TransitEdit = { ...edit, changes };
    if (!changes.length) delete next.changes;
    return next;
  }
  return {
    ...edit,
    variants: (edit.variants ?? []).map((variant) => {
      if (variant.variant_id !== scope.variantId) return variant;
      const next: EditVariant = { ...variant, changes };
      if (!changes.length) delete next.changes;
      return next;
    }),
  };
}

export function allChangeIds(edit: TransitEdit): string[] {
  const ids = [...(edit.changes ?? []), ...(edit.variants ?? []).flatMap((variant) => variant.changes ?? [])].map((change) => change.id);
  return ids.filter((id): id is string => typeof id === "string");
}

/** Adds a change at the end of a scope, with an id of its own so that reports can name it. */
export function addChange(edit: TransitEdit, scope: Scope, change: EditChange): { edit: TransitEdit; id: string } {
  const id = change.id ?? freshId("c", allChangeIds(edit));
  return { edit: withChanges(edit, scope, [...changesOf(edit, scope), { ...change, id }]), id };
}

export function replaceChange(edit: TransitEdit, scope: Scope, index: number, change: EditChange): TransitEdit {
  return withChanges(edit, scope, changesOf(edit, scope).map((entry, at) => (at === index ? change : entry)));
}

export function removeChange(edit: TransitEdit, scope: Scope, index: number): TransitEdit {
  const removed = changesOf(edit, scope)[index];
  let next = withChanges(edit, scope, changesOf(edit, scope).filter((_, at) => at !== index));
  // A variant that left the shared change out has nothing left to leave out.
  if (scope.kind === "shared" && removed?.id) {
    next = { ...next, variants: next.variants?.map((variant) => (variant.without?.includes(removed.id!) ? tidyVariant({ ...variant, without: variant.without.filter((id) => id !== removed.id) }) : variant)) };
  }
  return next;
}

export function moveChange(edit: TransitEdit, scope: Scope, index: number, delta: number): TransitEdit {
  const list = changesOf(edit, scope).slice();
  const target = index + delta;
  if (target < 0 || target >= list.length) return edit;
  [list[index], list[target]] = [list[target], list[index]];
  return withChanges(edit, scope, list);
}

function tidyVariant(variant: EditVariant): EditVariant {
  const next = { ...variant };
  if (!next.without?.length) delete next.without;
  if (!next.stops?.length) delete next.stops;
  if (!next.changes?.length) delete next.changes;
  if (!next.label) delete next.label;
  return next;
}

/** A new variant: empty, or a copy of another one with a new id. */
export function addVariant(edit: TransitEdit, variantId: string, label: string, copyOf?: string): TransitEdit {
  const source = copyOf ? edit.variants?.find((variant) => variant.variant_id === copyOf) : undefined;
  const variant = tidyVariant({ ...(source ? clone(source) : {}), variant_id: variantId, label });
  const variants = [...(edit.variants ?? []), variant];
  return { ...edit, variants, default_variant: edit.default_variant ?? variants[0].variant_id };
}

export function removeVariant(edit: TransitEdit, variantId: string): TransitEdit {
  const variants = (edit.variants ?? []).filter((variant) => variant.variant_id !== variantId);
  const next: TransitEdit = { ...edit, variants };
  if (!variants.length) {
    delete next.variants;
    delete next.default_variant;
  } else if (next.default_variant === variantId) next.default_variant = variants[0].variant_id;
  return next;
}

export function updateVariant(edit: TransitEdit, variantId: string, patch: Partial<EditVariant>): TransitEdit {
  return { ...edit, variants: (edit.variants ?? []).map((variant) => (variant.variant_id === variantId ? tidyVariant({ ...variant, ...patch }) : variant)) };
}

/** Leaves a shared change out of a variant, or takes it in again. Gives the change an id when it has none. */
export function toggleWithout(edit: TransitEdit, variantId: string, index: number): TransitEdit {
  let next = edit;
  let change = (edit.changes ?? [])[index];
  if (!change) return edit;
  if (!change.id) {
    change = { ...change, id: freshId("c", allChangeIds(edit)) };
    next = replaceChange(edit, SHARED, index, change);
  }
  const variant = next.variants?.find((entry) => entry.variant_id === variantId);
  if (!variant) return next;
  const without = variant.without ?? [];
  return updateVariant(next, variantId, { without: without.includes(change.id!) ? without.filter((id) => id !== change.id) : [...without, change.id!] });
}

/**
 * The changes a variant has, in the order the engine applies them, each
 * with the name the reports give it: its `id`, else its place and `op`.
 */
export function partsOf(edit: TransitEdit, variantId: string | null): { change: EditChange; name: string; scope: Scope; index: number }[] {
  const variant = variantId ? edit.variants?.find((entry) => entry.variant_id === variantId) : undefined;
  const without = new Set(variant?.without ?? []);
  const parts: { change: EditChange; scope: Scope; index: number }[] = [];
  (edit.changes ?? []).forEach((change, index) => {
    if (!change.id || !without.has(change.id)) parts.push({ change, scope: SHARED, index });
  });
  if (variant) (variant.changes ?? []).forEach((change, index) => parts.push({ change, scope: { kind: "variant", variantId: variant.variant_id }, index }));
  return parts.map((part, number) => ({ ...part, name: part.change.id ?? `${number + 1} (${part.change.op})` }));
}

/** The variants a request can name; one entry, null, when the edit has none. */
export function variantIds(edit: TransitEdit): (string | null)[] {
  return edit.variants?.length ? edit.variants.map((variant) => variant.variant_id) : [null];
}

// --- Selections ------------------------------------------------------------------

export interface Selection {
  feed_ids?: string[];
  route_ids?: string[];
  route_names?: string[];
  agency_ids?: string[];
  modes?: string[];
  trip_ids?: string[];
  directions?: number[];
  stop_ids?: string[];
  area?: { bbox?: [number, number, number, number]; geojson?: unknown; buffer_m?: number; stops?: "any" | "most" | "all" };
  days?: string | string[] | boolean[];
  dates?: string[];
  from_date?: string;
  to_date?: string;
  from_time?: string;
  to_time?: string;
}

function list(values: unknown, limit = 3): string {
  const items = Array.isArray(values) ? values.map(String) : [];
  return items.length > limit ? `${items.slice(0, limit).join(", ")} and ${items.length - limit} more` : items.join(", ");
}

export function daysText(days: unknown): string {
  if (typeof days === "string") return DAY_OPTIONS.find((option) => option.value === days)?.label.toLowerCase() ?? days;
  if (Array.isArray(days) && days.every((day) => typeof day === "boolean")) return DAY_NAMES.filter((_, at) => days[at]).join(", ");
  return list(days, 7);
}

/** What a selection holds, in a few words: "buses in an area, 07:00 to 09:00". */
export function selectionText(select: unknown): string {
  if (!isObj(select)) return "every trip";
  const s = select as Selection;
  const parts: string[] = [];
  const modes = s.modes?.length ? s.modes.map((mode) => mode.replace(/_/g, " ")).join(" and ") : "";
  if (s.route_names?.length) parts.push(`${modes ? `${modes} ` : ""}line ${list(s.route_names)}`);
  else if (s.route_ids?.length) parts.push(`${modes ? `${modes} ` : ""}route ${list(s.route_ids)}`);
  else if (modes) parts.push(`all ${modes}`);
  if (s.agency_ids?.length) parts.push(`of ${list(s.agency_ids)}`);
  if (s.trip_ids?.length) parts.push(`trip ${list(s.trip_ids)}`);
  if (s.stop_ids?.length) parts.push(`calling at ${list(s.stop_ids)}`);
  if (s.area) parts.push(s.area.geojson ? "in a drawn area" : "in an area");
  if (s.feed_ids?.length) parts.push(`in ${list(s.feed_ids)}`);
  if (s.directions?.length) parts.push(`direction ${s.directions.join(", ")}`);
  if (s.days !== undefined) parts.push(daysText(s.days));
  if (s.dates?.length) parts.push(`on ${list(s.dates)}`);
  if (s.from_date || s.to_date) parts.push(`${s.from_date ?? "…"} to ${s.to_date ?? "…"}`);
  if (s.from_time || s.to_time) parts.push(`leaving ${s.from_time ?? "start of day"} to ${s.to_time ?? "end of day"}`);
  if (!parts.length) return "every trip";
  return parts.join(", ");
}

/** One line about a change, for its card. */
export function changeSummary(change: EditChange): string {
  const c = change as Obj;
  const select = selectionText(c.select);
  const windows = (value: unknown) => (Array.isArray(value) ? value.map((entry) => (isObj(entry) ? `${entry.start}-${entry.end} every ${entry.headway_min} min` : "")).join("; ") : "");
  switch (change.op) {
    case "add_line": {
      const stops = Array.isArray(c.stops) ? c.stops.length : 0;
      const name = String(c.short_name || c.line_id || "new line");
      return `${String(c.mode ?? "bus").replace(/_/g, " ")} ${name}, ${c.geojson ? "stops from GeoJSON" : `${stops} ${stops === 1 ? "stop" : "stops"}`}`;
    }
    case "copy_line":
      return `${select} as line ${String(c.short_name || c.line_id || "?")}${Array.isArray(c.skip_stop_ids) && c.skip_stop_ids.length ? `, passing ${c.skip_stop_ids.length} stops` : ""}`;
    case "set_headway":
      return `${select}: ${windows(c.windows)}`;
    case "set_service_hours":
      return `${select}: ${c.start} to ${c.end}`;
    case "copy_service_day":
      return `${select}: ${c.from_day} on ${daysText(c.to_days)}`;
    case "add_trips":
      return `${select}: ${[windows(c.windows), list(c.departures, 4)].filter(Boolean).join("; ") || "no departures yet"}`;
    case "shift_trips":
      return `${select} by ${c.by_s} s`;
    case "set_running_times": {
      const how = c.factor !== undefined ? `times x ${c.factor}` : c.add_s !== undefined ? `${Number(c.add_s) >= 0 ? "+" : ""}${c.add_s} s` : c.average_speed_kph !== undefined ? `${c.average_speed_kph} km/h` : c.speed_profile ? "speed profile" : "";
      return `${select}: ${how}`;
    }
    case "set_dwell_times": {
      const how = c.dwell_s !== undefined ? `${c.dwell_s} s` : c.add_s !== undefined ? `+${c.add_s} s` : c.factor !== undefined ? `x ${c.factor}` : "";
      return `${select}: ${how}`;
    }
    case "close_stops":
    case "skip_stops":
      return `${list(c.stop_ids)}${c.select && Object.keys(c.select as Obj).length ? ` for ${select}` : ""}`;
    case "move_stop":
      return `${String(c.stop_id)}${c.name ? ` as ${c.name}` : ""}`;
    case "replace_stop":
      return `${String(c.stop_id)} by ${String(c.with_stop_id)}`;
    case "cut_line":
      return `${select}: ${String(c.from_stop_id ?? "start")} to ${String(c.to_stop_id ?? "end")}`;
    case "extend_line":
      return `${select} from ${String(c.at_stop_id)}, ${Array.isArray(c.stops) ? c.stops.length : 0} stops`;
    case "reroute":
      return `${select}: ${String(c.from_stop_id)} to ${String(c.to_stop_id)} via ${Array.isArray(c.stops) ? c.stops.length : 0} stops`;
    case "split_line":
      return `${select} at ${String(c.at_stop_id)}`;
    case "join_lines":
      return `${select} with ${selectionText(c.with)}`;
    case "set_route":
      return `${select}: ${[c.mode, c.short_name, c.long_name].filter(Boolean).join(", ")}`;
    default:
      return select;
  }
}

// --- New lines -------------------------------------------------------------------

/** Where the running times of a line come from. */
export type RunningSource = "mode" | "speed" | "profile";

export interface LineDraft {
  stops: LineStop[];
  /** `follow` of `running`, or none for straight lines and drawn paths. */
  follow: "none" | "streets" | "rail";
  profileId: string | null;
  source: RunningSource;
  averageSpeedKph: number | null;
  speedProfile: { top_speed_kph: number; acceleration_ms2: number; braking_ms2: number; margin: number } | null;
  defaultDwellS: number | null;
  /** Fields of `running` that the editor does not show. */
  rest: Obj;
}

/** The parts of a change with stops that the line editor shows. */
export function lineDraft(change: EditChange): LineDraft {
  const running = isObj(change.running) ? change.running : {};
  const { follow, average_speed_kph, speed_profile, default_dwell_s, ...rest } = running;
  const followed = isObj(follow) ? follow : null;
  return {
    stops: Array.isArray(change.stops) ? (change.stops as LineStop[]) : [],
    follow: followed?.network === "streets" || followed?.network === "rail" ? followed.network : "none",
    profileId: typeof followed?.profile_id === "string" ? followed.profile_id : null,
    source: speed_profile ? "profile" : average_speed_kph !== undefined ? "speed" : "mode",
    averageSpeedKph: typeof average_speed_kph === "number" ? average_speed_kph : null,
    speedProfile: isObj(speed_profile) ? (speed_profile as LineDraft["speedProfile"]) : null,
    defaultDwellS: typeof default_dwell_s === "number" ? default_dwell_s : null,
    rest,
  };
}

/** The change with the stops and running of the draft. Inverse of `lineDraft`. */
export function withLineDraft(change: EditChange, draft: LineDraft): EditChange {
  const running: Obj = {};
  if (draft.follow !== "none") running.follow = { network: draft.follow, ...(draft.follow === "streets" && draft.profileId ? { profile_id: draft.profileId } : {}) };
  if (draft.source === "speed" && draft.averageSpeedKph !== null) running.average_speed_kph = draft.averageSpeedKph;
  if (draft.source === "profile" && draft.speedProfile) running.speed_profile = draft.speedProfile;
  if (draft.defaultDwellS !== null) running.default_dwell_s = draft.defaultDwellS;
  Object.assign(running, draft.rest);
  const next: EditChange = { ...change };
  if (Array.isArray(change.stops) || draft.stops.length || change.op !== "add_line" || !change.geojson) next.stops = draft.stops;
  if (Object.keys(running).length) next.running = running;
  else delete next.running;
  return next;
}

export function defaultSpeedProfile(mode: string): NonNullable<LineDraft["speedProfile"]> {
  const profile = MODE_PROFILES[mode] ?? MODE_PROFILES.other;
  return { top_speed_kph: profile.top_speed_kph, acceleration_ms2: profile.acceleration_ms2, braking_ms2: profile.acceleration_ms2, margin: profile.margin };
}

export type LonLat = [number, number];

export function distanceM(a: LonLat, b: LonLat): number {
  const r = Math.PI / 180;
  const dLat = (b[1] - a[1]) * r;
  const dLon = (b[0] - a[0]) * r;
  const h = Math.sin(dLat / 2) ** 2 + Math.cos(a[1] * r) * Math.cos(b[1] * r) * Math.sin(dLon / 2) ** 2;
  return 2 * 6371008.8 * Math.asin(Math.sqrt(h));
}

export function pathLengthM(points: LonLat[]): number {
  let total = 0;
  for (let at = 1; at < points.length; at++) total += distanceM(points[at - 1], points[at]);
  return total;
}

/** Seconds from standstill to standstill over a distance, as the engine's `SpeedProfile::running_s`. */
export function profileSeconds(profile: NonNullable<LineDraft["speedProfile"]>, distance: number): number {
  const top = profile.top_speed_kph / 3.6;
  const ramps = ((top * top) / 2) * (1 / profile.acceleration_ms2 + 1 / profile.braking_ms2);
  let seconds: number;
  if (distance >= ramps) seconds = top / profile.acceleration_ms2 + top / profile.braking_ms2 + (distance - ramps) / top;
  else {
    const peak = Math.sqrt((2 * distance * profile.acceleration_ms2 * profile.braking_ms2) / (profile.acceleration_ms2 + profile.braking_ms2));
    seconds = peak / profile.acceleration_ms2 + peak / profile.braking_ms2;
  }
  return seconds * (1 + profile.margin);
}

/** Running time of each leg of a line, as an estimate before the engine answers; null where a place is unknown. */
export function legSeconds(draft: LineDraft, mode: string, placeOf: (stop: LineStop) => LonLat | null): (number | null)[] {
  return draft.stops.map((stop, at) => {
    if (at === 0) return 0;
    if (typeof stop.travel_s === "number") return stop.travel_s;
    const from = placeOf(draft.stops[at - 1]);
    const to = placeOf(stop);
    if (!from || !to) return null;
    const metres = stop.path?.length ? pathLengthM(stop.path) : distanceM(from, to) * (draft.follow === "none" ? 1 : 1.25);
    if (draft.source === "speed" && draft.averageSpeedKph) return (metres / (draft.averageSpeedKph * 1000)) * 3600;
    return profileSeconds(draft.source === "profile" && draft.speedProfile ? draft.speedProfile : defaultSpeedProfile(mode), metres);
  });
}

/** Seconds from the first stop to the last one, with the time at the stops between. */
export function lineSeconds(draft: LineDraft, mode: string, placeOf: (stop: LineStop) => LonLat | null): number | null {
  const legs = legSeconds(draft, mode, placeOf);
  if (legs.length < 2 || legs.some((leg) => leg === null)) return null;
  const dwell = draft.defaultDwellS ?? (draft.source === "speed" ? 0 : (MODE_PROFILES[mode] ?? MODE_PROFILES.other).dwell_s);
  const stops = draft.stops.slice(1, -1).reduce((sum, stop) => sum + (stop.dwell_s ?? dwell), 0);
  return Math.round((legs as number[]).reduce((sum, leg) => sum + leg, 0) + stops);
}

/**
 * The stops of a GeoJSON line: each point in the order of `stop_sequence`
 * or along the line, with the part of the line from the stop before as its
 * path. The properties of a point are the fields of the stop.
 */
export function stopsFromGeojson(root: unknown): LineStop[] {
  const features = isObj(root) && Array.isArray(root.features) ? (root.features as Obj[]) : isObj(root) && root.type === "Feature" ? [root] : [];
  let line: LonLat[] = [];
  const points: { stop: LineStop; at: LonLat; sequence: number | null }[] = [];
  for (const feature of features) {
    const geometry = isObj(feature.geometry) ? feature.geometry : null;
    if (!geometry) continue;
    if (geometry.type === "LineString" && Array.isArray(geometry.coordinates)) line = (geometry.coordinates as number[][]).map((point) => [point[0], point[1]] as LonLat);
    if (geometry.type === "MultiLineString" && Array.isArray(geometry.coordinates)) line = (geometry.coordinates as number[][][]).flat().map((point) => [point[0], point[1]] as LonLat);
    if (geometry.type === "Point" && Array.isArray(geometry.coordinates)) {
      const at: LonLat = [Number(geometry.coordinates[0]), Number(geometry.coordinates[1])];
      const props = isObj(feature.properties) ? feature.properties : {};
      const stop: LineStop = { lon: at[0], lat: at[1] };
      for (const key of ["stop_id", "feed_id", "name", "travel_s", "dwell_s", "no_pickup", "no_drop_off"] as const) if (props[key] !== undefined && props[key] !== null) (stop as Obj)[key] = props[key];
      if (stop.stop_id) {
        delete stop.lon;
        delete stop.lat;
      }
      points.push({ stop, at, sequence: typeof props.stop_sequence === "number" ? props.stop_sequence : null });
    }
  }
  if (!points.length) throw new Error("The file has no points for the stops.");
  const nearest = (at: LonLat) => line.reduce((best, point, index) => (distanceM(point, at) < distanceM(line[best], at) ? index : best), 0);
  const ordered = points.every((point) => point.sequence !== null) ? points.sort((a, b) => a.sequence! - b.sequence!) : line.length ? points.map((point) => ({ ...point, position: nearest(point.at) })).sort((a, b) => a.position - b.position) : points;
  return ordered.map((point, index) => {
    if (index === 0 || line.length < 2) return point.stop;
    const from = nearest(ordered[index - 1].at);
    const to = nearest(point.at);
    if (to <= from) return point.stop;
    const path: LonLat[] = [ordered[index - 1].at, ...line.slice(from + 1, to), point.at];
    return { ...point.stop, path };
  });
}

// --- Reports by change ---------------------------------------------------------------

/** The effect, issues and conflicts of a report that belong to one change of the edit. */
export function reportFor(report: EditReport | null, editId: string, name: string) {
  if (!report) return null;
  const mine = (entry: { edit_id: string; change?: string }) => entry.edit_id === editId && entry.change === name;
  return {
    effect: report.changes.find(mine) ?? null,
    issues: report.issues.filter(mine),
    conflicts: report.conflicts.filter(mine),
  };
}

/** Issues of a report that no change of the edit names: of the edit as a whole, or of other edits of the stack. */
export function looseIssues(report: EditReport | null, editId: string, names: Set<string>): EditIssue[] {
  if (!report) return [];
  return report.issues.filter((issue) => issue.edit_id !== editId || !issue.change || !names.has(issue.change));
}

/** `edits` of a request: the stored edits below, then this document as it is now. */
export function requestEdits(stack: EditUse[], edit: TransitEdit | null, variant: string | null): EditUse[] {
  const own: EditUse[] = edit ? [{ edit: stripStored(edit), ...(variant ? { variant } : {}) }] : [];
  return [...stack, ...own];
}

/** The document without what the store writes, for an inline request. */
export function stripStored(edit: TransitEdit): TransitEdit {
  const { version: _version, created_at: _created, updated_at: _updated, ...rest } = edit;
  return rest;
}

/** The feeds of a request with this edit: those of its base. */
export function baseSelection(edit: TransitEdit, fallback: string | null): { feed_id?: string; feed_ids?: string[]; feed_set?: string } {
  if (edit.base?.feed_set) return { feed_set: edit.base.feed_set };
  const ids = edit.base?.feed_ids ?? [];
  if (ids.length === 1) return { feed_id: ids[0] };
  if (ids.length > 1) return { feed_ids: ids };
  return fallback ? { feed_id: fallback } : {};
}

/** The text form of a stored edit of a request: `<edit>[@<version>][:<variant>]`. */
export function useText(use: EditUse): string {
  if (use.edit) return `${use.edit.edit_id || "this edit"}${use.variant ? `:${use.variant}` : ""}`;
  return `${use.edit_id}${use.version ? `@${use.version}` : ""}${use.variant ? `:${use.variant}` : ""}`;
}

/** Whether a JSON document is an old GTFS editor scenario rather than an edit. */
export function isScenarioDocument(value: unknown): boolean {
  return isObj(value) && typeof value.scenario_id === "string" && Array.isArray(value.lines);
}

/** Whether a JSON document looks like a timetable edit. */
export function isEditDocument(value: unknown): value is TransitEdit {
  return isObj(value) && !isScenarioDocument(value) && (Array.isArray(value.changes) || Array.isArray(value.variants) || typeof value.edit_id === "string");
}

// --- Edits of a request ----------------------------------------------------------------

/** The entries of the text form, for `edits` of a request. */
export function parseEditUses(text: unknown): string[] {
  if (typeof text !== "string") return [];
  return text
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
}

/** The feeds of a request: its feed ids, and the feed set it names, if any. */
export interface RequestFeeds {
  feedIds: string[];
  feedSet?: string | null;
}

/**
 * Whether an edit fits the feeds of a request: each feed the edit was made
 * for is among them, or the request names the edit's feed set. An edit with
 * no base, and catalogue ids of a base, fit any request, as in the engine.
 * With no feed known, such as a feed set whose feeds were not read yet,
 * every edit fits.
 */
export function editFits(edit: Pick<EditSummary, "feed_ids" | "feed_set">, request: RequestFeeds, sets: Record<string, { feed_ids: string[] }> = {}): boolean {
  if (!request.feedIds.length) return true;
  if (edit.feed_set) {
    if (edit.feed_set === request.feedSet) return true;
    const members = sets[edit.feed_set]?.feed_ids;
    return !!members && members.length > 0 && members.every((id) => request.feedIds.includes(id));
  }
  return (edit.feed_ids ?? []).filter((id) => !id.startsWith("catalog:")).every((id) => request.feedIds.includes(id));
}

/** Adds `edits` to a request body only when edits were chosen, so that other requests stay as they were. */
export function withEdits<T extends Record<string, unknown>>(body: T, text: unknown): T {
  const uses = parseEditUses(text);
  return uses.length ? { ...body, edits: uses } : body;
}
