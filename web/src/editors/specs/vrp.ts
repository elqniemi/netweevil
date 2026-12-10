/** The form of a vehicle routing request (`VrpRequest`, the body of `POST /v1/vrp` under `request`). */

import { freshId, getPath, isObj, uniqueIssues, type ClockSpec, type EditorContext, type Issue, type NumberSpec, type Obj, type Spec, type TableSpec } from "../schema";
import { checkCostModel, costModelSpecs } from "./costModel";

const lon: NumberSpec = { kind: "number", key: "lon", label: "Lon", min: -180, max: 180, required: true, aliases: ["lng", "long", "longitude", "x"] };
const lat: NumberSpec = { kind: "number", key: "lat", label: "Lat", min: -90, max: 90, required: true, aliases: ["latitude", "y"] };
const at = (prefix: string, spec: NumberSpec, label: string): NumberSpec => ({ ...spec, key: `${prefix}.${spec.key}`, label, aliases: [`${prefix}_${spec.key}`] });
const clock = (key: string, label: string, hint?: string, aliases?: string[]): ClockSpec => ({ kind: "clock", key, label, hint, aliases });
const seconds = (key: string, label: string, hint?: string): NumberSpec => ({ kind: "number", key, label, unit: "s", min: 0, default: 0, hint });

const depotOptions = (context: EditorContext) => context.lists?.depots ?? [];
const typeOptions = (context: EditorContext) => context.lists?.vehicle_types ?? [];
const profileOptions = (context: EditorContext) => context.profiles.map((value) => ({ value, label: value }));

const windows = (key: string): TableSpec => ({
  kind: "table",
  key,
  label: "Time windows",
  noun: "time window",
  init: () => ({ earliest_s: 8 * 3600, latest_s: 17 * 3600 }),
  columns: [
    { kind: "clock", key: "earliest_s", label: "From", required: true },
    { kind: "clock", key: "latest_s", label: "Until" },
  ],
  check: windowIssues,
});

function windowIssues(rows: Obj[]): Issue[] {
  const issues: Issue[] = [];
  rows.forEach((row, index) => {
    if (typeof row.earliest_s === "number" && typeof row.latest_s === "number" && row.latest_s < row.earliest_s) issues.push({ path: `${index}.latest_s`, message: "Ends before it starts" });
  });
  return issues;
}

const depots: TableSpec = {
  kind: "table",
  key: "fleet.depots",
  label: "Depots",
  noun: "depot",
  minRows: 1,
  hint: "Where vehicles start, end and reload.",
  points: [{ lon: "lon", lat: "lat", color: "fixed", mark: "D" }],
  init: (_, rows) => ({ id: freshId("depot", rows) }),
  columns: [{ kind: "text", key: "id", label: "Id", required: true, aliases: ["name", "depot"] }, lon, lat, clock("time_window.earliest_s", "Opens", undefined, ["opens", "open"]), clock("time_window.latest_s", "Closes", undefined, ["closes", "close"]), seconds("service_s", "Loading", "Time a vehicle spends at the depot per visit.")],
  check: (rows) => uniqueIssues(rows, "id", "id"),
};

const vehicleTypes: TableSpec = {
  kind: "table",
  key: "fleet.vehicle_types",
  label: "Vehicle types",
  noun: "vehicle type",
  minRows: 1,
  init: (_, rows) => ({ type_id: freshId("vehicle", rows, "type_id"), count: 1 }),
  columns: [
    { kind: "text", key: "type_id", label: "Id", required: true, aliases: ["type", "vehicle", "name"] },
    { kind: "number", key: "count", label: "Count", integer: true, min: 0, default: 1, aliases: ["vehicles", "number"] },
    { kind: "select", key: "depot", label: "Depot", options: depotOptions, emptyLabel: "the first depot", hint: "Where the vehicles start and end." },
    { kind: "numbers", key: "capacity", label: "Capacity", placeholder: "unlimited", hint: "One number per load dimension, for example weight, volume." },
    clock("shift.earliest_s", "Shift from", undefined, ["shift_start", "start"]),
    clock("shift.latest_s", "Shift until", undefined, ["shift_end", "end"]),
  ],
  detail: [
    { kind: "select", key: "profile_id", label: "Travel profile", options: profileOptions, emptyLabel: "the default profile" },
    { kind: "select", key: "end_depot", label: "End depot", options: depotOptions, emptyLabel: "the start depot", when: (row) => row.open_end !== true },
    { kind: "check", key: "open_end", label: "Routes end at the last stop", default: false },
    { kind: "number", key: "fixed_cost", label: "Fixed cost per vehicle used", min: 0, default: 0 },
    { kind: "number", key: "cost_per_hour", label: "Cost per hour on the road", min: 0, default: 0 },
    { kind: "number", key: "max_duration_s", label: "Longest route", unit: "s", min: 0, exclusiveMin: true, placeholder: "unlimited" },
    clock("latest_start_s", "Latest start"),
    { kind: "number", key: "max_overtime_s", label: "Overtime allowed", unit: "s", min: 0, default: 0 },
    { kind: "number", key: "overtime_cost_per_hour", label: "Overtime cost per hour", min: 0, default: 0 },
    { kind: "number", key: "max_distance_m", label: "Longest distance", unit: "m", min: 0, exclusiveMin: true, placeholder: "unlimited" },
    { kind: "number", key: "max_stops", label: "Most stops", integer: true, min: 1, placeholder: "unlimited" },
    { kind: "strings", key: "skills", label: "Skills", placeholder: "fridge, crane", hint: "A job that asks for a skill goes only to a vehicle that has it." },
    { kind: "numbers", key: "initial_load", label: "Load at the start", placeholder: "from the jobs" },
    {
      kind: "table",
      key: "breaks",
      label: "Breaks",
      noun: "break",
      init: () => ({ earliest_s: 12 * 3600, latest_s: 13 * 3600, duration_s: 1800 }),
      columns: [
        { kind: "clock", key: "earliest_s", label: "From", required: true },
        { kind: "clock", key: "latest_s", label: "Until", required: true },
        { kind: "number", key: "duration_s", label: "Length", unit: "s", min: 0, exclusiveMin: true, required: true },
      ],
      check: windowIssues,
    },
    { kind: "strings", key: "reload_depots", label: "Depots to reload at", placeholder: "none", hint: "Depot ids. A vehicle may return there mid-route to load again." },
    { kind: "number", key: "max_reloads", label: "Most reloads", integer: true, min: 0, placeholder: "unlimited", when: (row) => Array.isArray(row.reload_depots) && row.reload_depots.length > 0 },
    { kind: "object", key: "cost_model", label: "Cost model", optional: true, folded: true, fields: () => costModelSpecs, check: checkCostModel, hint: "Routes the legs under these rates and gives each route its money." },
  ],
  check: (rows) => uniqueIssues(rows, "type_id", "id"),
};

const jobDetail: Spec[] = [
  { kind: "check", key: "required", label: "Must be served", default: true },
  { kind: "number", key: "prize", label: "Value of serving it", min: 0, default: 0, when: (row) => row.required === false, hint: "An optional job is served when its value outweighs the detour." },
  clock("release_s", "Ready at the depot from"),
  clock("soft_latest_s", "Preferred latest arrival"),
  { kind: "number", key: "lateness_cost", label: "Cost per second late", min: 0, default: 0, when: (row) => row.soft_latest_s !== undefined },
  { kind: "text", key: "group", label: "Group", placeholder: "none", hint: "Of the jobs in one group, exactly one is served." },
  { kind: "strings", key: "skills", label: "Skills needed", placeholder: "none" },
  { kind: "strings", key: "vehicle_types", label: "Only these vehicle types", placeholder: "any", options: typeOptions },
  windows("time_windows"),
];

const jobs: TableSpec = {
  kind: "table",
  key: "jobs",
  label: "Jobs",
  noun: "job",
  hint: "Stops with a delivery, a pickup or a visit.",
  points: [{ lon: "lon", lat: "lat", color: "secondary" }],
  init: (_, rows) => ({ id: freshId("job", rows) }),
  columns: [
    { kind: "text", key: "id", label: "Id", required: true, aliases: ["name", "job", "stop"] },
    lon,
    lat,
    { kind: "numbers", key: "delivery", label: "Delivery", placeholder: "0", aliases: ["demand", "weight", "amount", "load"], hint: "Amount brought from the depot, per load dimension." },
    { kind: "numbers", key: "pickup", label: "Pickup", placeholder: "0", hint: "Amount taken back to the depot." },
    { ...seconds("service_s", "Service"), aliases: ["service", "service_time", "duration"] },
    clock("time_windows.0.earliest_s", "From", "Earliest arrival.", ["from", "earliest", "tw_start", "ready", "open"]),
    clock("time_windows.0.latest_s", "Until", "Latest arrival.", ["until", "latest", "tw_end", "due", "close"]),
  ],
  detail: jobDetail,
  check: (rows) => uniqueIssues(rows, "id", "id"),
};

const end = (prefix: "pickup" | "delivery", title: string): Spec[] => [
  { ...seconds(`${prefix}.service_s`, `${title}: service`) },
  clock(`${prefix}.time_windows.0.earliest_s`, `${title}: from`),
  clock(`${prefix}.time_windows.0.latest_s`, `${title}: until`),
];

const shipments: TableSpec = {
  kind: "table",
  key: "shipments",
  label: "Shipments",
  noun: "shipment",
  hint: "Loads carried from one place to another by the same vehicle.",
  points: [
    { lon: "pickup.lon", lat: "pickup.lat", mark: "↑", noun: "pickup", color: "primary" },
    { lon: "delivery.lon", lat: "delivery.lat", mark: "↓", noun: "delivery", color: "primary" },
  ],
  init: (_, rows) => ({ id: freshId("shipment", rows) }),
  columns: [
    { kind: "text", key: "id", label: "Id", required: true, aliases: ["name", "shipment"] },
    at("pickup", lon, "Pickup lon"),
    at("pickup", lat, "Pickup lat"),
    at("delivery", lon, "Delivery lon"),
    at("delivery", lat, "Delivery lat"),
    { kind: "numbers", key: "amount", label: "Amount", placeholder: "0", aliases: ["demand", "weight", "load"] },
  ],
  detail: [
    ...end("pickup", "Pickup"),
    ...end("delivery", "Delivery"),
    { kind: "check", key: "required", label: "Must be served", default: true },
    { kind: "number", key: "prize", label: "Value of serving it", min: 0, default: 0, when: (row) => row.required === false },
    { kind: "strings", key: "skills", label: "Skills needed", placeholder: "none" },
    { kind: "strings", key: "vehicle_types", label: "Only these vehicle types", placeholder: "any", options: typeOptions },
  ],
  check: (rows) => uniqueIssues(rows, "id", "id"),
};

const layerOptions = (context: EditorContext) => context.layers.map((layer) => ({ value: layer.layer_id, label: layer.layer_id }));

const jobLayers: TableSpec = {
  kind: "table",
  key: "job_layers",
  label: "Jobs from cell layers",
  noun: "cell layer",
  hint: "Each cell of a stored layer becomes a job at the centre of the cell.",
  init: () => ({}),
  columns: [
    { kind: "select", key: "layer_id", label: "Cell layer", required: true, options: layerOptions },
    { kind: "text", key: "column", label: "Amount column", placeholder: "one job per cell", hint: "The column with the amount to deliver." },
    { kind: "number", key: "max_amount", label: "Largest job", min: 0, exclusiveMin: true, placeholder: "no limit", hint: "A cell with more becomes several jobs." },
    seconds("service_s", "Service"),
  ],
  detail: [
    { kind: "text", key: "pickup_column", label: "Pickup column", placeholder: "none" },
    { kind: "number", key: "dimension", label: "Load dimension", integer: true, min: 0, default: 0 },
    { kind: "number", key: "service_s_per_unit", label: "Service per unit", unit: "s", min: 0, default: 0 },
    { kind: "check", key: "required", label: "Must be served", default: true },
    { kind: "number", key: "prize_per_unit", label: "Value of serving one unit", min: 0, default: 0, when: (row) => row.required === false },
    { kind: "strings", key: "skills", label: "Skills needed", placeholder: "none" },
    { kind: "text", key: "id_prefix", label: "Start of the job ids", placeholder: "none" },
    windows("time_windows"),
  ],
};

const RFC3339 = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:\d{2})$/;

export const vrpSpecs: Spec[] = [
  depots,
  vehicleTypes,
  jobs,
  shipments,
  jobLayers,
  {
    kind: "object",
    key: "objective",
    label: "Objective",
    fields: [
      {
        kind: "select",
        key: "minimize",
        label: "Minimise",
        default: "time",
        wide: true,
        options: [
          { value: "time", label: "travel time" },
          { value: "distance", label: "distance" },
          { value: "money", label: "money of the cost models" },
          { value: "generalized", label: "time plus money at the value of time" },
          { value: "cost", label: "the cost the profile routes by" },
        ],
      },
      { kind: "number", key: "value_of_time_per_hour", label: "Value of time per hour", min: 0, exclusiveMin: true, placeholder: "from the cost model", when: (objective) => objective.minimize === "generalized" },
      { kind: "number", key: "makespan_cost", label: "Cost per second of the longest route", min: 0, default: 0, hint: "Above 0 evens out the routes." },
    ],
  },
  {
    kind: "object",
    key: "options",
    label: "Search",
    folded: true,
    fields: [
      { kind: "number", key: "time_limit_s", label: "Search time", unit: "s", min: 0, exclusiveMin: true, placeholder: "by iterations" },
      { kind: "number", key: "seed", label: "Seed", integer: true, min: 0, default: 0 },
      { kind: "number", key: "max_iterations", label: "Most iterations", integer: true, min: 1, placeholder: "by time" },
      { kind: "number", key: "max_iterations_without_improvement", label: "Stop after iterations without improvement", integer: true, min: 1, placeholder: "off", wide: true },
      { kind: "number", key: "neighbours", label: "Neighbourhood size", integer: true, min: 1, placeholder: "default" },
      { kind: "number", key: "target_cost", label: "Stop at this cost", min: 0, placeholder: "off" },
    ],
  },
  { kind: "text", key: "departure_time", label: "Departure time", wide: true, placeholder: "2026-05-11T08:00:00+02:00", pattern: RFC3339, patternHint: "A date and time with an offset, like 2026-05-11T08:00:00+02:00", hint: "With a traffic set loaded, travel times follow the time of day." },
  { kind: "number", key: "snap_max_distance_m", label: "Snap distance", unit: "m", min: 1, placeholder: "default", hint: "Furthest a place may be from a road." },
  { kind: "text", key: "analysis_id", label: "Label of the run", placeholder: "none" },
];

/** Rules across the tables: references between them, and what the objective needs. */
export function checkVrp(request: Obj): Issue[] {
  const issues: Issue[] = [];
  const depotIds = new Set(rowsAt(request, "fleet.depots").map((row) => row.id));
  const types = rowsAt(request, "fleet.vehicle_types");
  const minimize = getPath(request, "objective.minimize");
  types.forEach((type, index) => {
    const base = `fleet.vehicle_types.${index}`;
    if ((minimize === "money" || minimize === "generalized") && !isObj(type.cost_model)) issues.push({ path: `${base}.cost_model`, message: "Minimising money needs a cost model on every vehicle type" });
    for (const depot of Array.isArray(type.reload_depots) ? type.reload_depots : []) {
      if (!depotIds.has(depot)) issues.push({ path: `${base}.reload_depots`, message: `There is no depot "${String(depot)}"` });
    }
  });
  if (!rowsAt(request, "jobs").length && !rowsAt(request, "shipments").length && !rowsAt(request, "job_layers").length) issues.push({ path: "jobs", message: "Add at least one job or shipment" });
  rowsAt(request, "shipments").forEach((shipment, index) => {
    if (!isObj(shipment.delivery) || typeof shipment.delivery.lon !== "number") issues.push({ path: `shipments.${index}.delivery.lon`, message: "Place the delivery" });
  });
  return issues;
}

function rowsAt(request: Obj, path: string): Obj[] {
  const value = getPath(request, path);
  return Array.isArray(value) ? value.filter(isObj) : [];
}

/** Lists of the document that its own fields choose from. */
export function vrpLists(request: unknown): Record<string, { value: string; label: string }[]> {
  const ids = (path: string, key: string) =>
    (isObj(request) ? rowsAt(request, path) : [])
      .map((row) => row[key])
      .filter((id): id is string => typeof id === "string" && id !== "")
      .map((id) => ({ value: id, label: id }));
  return { depots: ids("fleet.depots", "id"), vehicle_types: ids("fleet.vehicle_types", "type_id") };
}

/** A problem with one vehicle type and nothing placed: what a new form starts from. */
export function emptyVrp(profileId: string | null): Obj {
  const type: Obj = { type_id: "vehicle", count: 3 };
  if (profileId) type.profile_id = profileId;
  return { fleet: { vehicle_types: [type] }, options: { time_limit_s: 5 } };
}
