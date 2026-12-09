// Vehicle routing and location-allocation: the two tools that plan over
// many points and run as jobs on the server.

import type { InputPoint } from "../state/store";
import { parseClock } from "./clock";
import { costModelBody, type CostModelForm } from "./costModel";
import { bool, num, round, str } from "./formValues";
import type { BuildContext, FieldOption, ToolDef } from "./registry";

const ADVANCED = "Advanced options";

function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

// --- Vehicle routing ---

/** One vehicle type as the fleet editor holds it. */
export interface VehicleTypeForm {
  type_id: string;
  count: number;
  /** Capacity in the unit of the job amounts; blank means no limit. */
  capacity?: number;
  /** Id of the depot the vehicles start and end at; blank means the first depot. */
  depot?: string;
  shift_start?: string;
  shift_end?: string;
  /** Street profile of the type; blank means the profile of the panel. */
  profile_id?: string;
  fixed_cost?: number;
  cost_per_hour?: number;
  cost_model?: CostModelForm;
}

export const DEFAULT_VEHICLE_TYPES: VehicleTypeForm[] = [{ type_id: "van", count: 2, shift_start: "08:00", shift_end: "17:00" }];

export function vehicleTypesOf(form: Record<string, unknown>): VehicleTypeForm[] {
  return Array.isArray(form.vehicle_types) ? (form.vehicle_types as VehicleTypeForm[]) : DEFAULT_VEHICLE_TYPES;
}

export const VRP_OBJECTIVES: FieldOption[] = [
  { value: "time", label: "travel time" },
  { value: "distance", label: "distance" },
  { value: "money", label: "money" },
  { value: "generalized", label: "travel time plus money" },
  { value: "cost", label: "routing cost of the profile" },
];

/** The formats that one run brings back next to the JSON result. */
export const VRP_EXPORTS = ["geojson", "csv", "vroom", "sol"];

function vehicleType(type: VehicleTypeForm, index: number, ctx: BuildContext, depots: InputPoint[]) {
  const typeId = type.type_id?.trim() || `type_${index + 1}`;
  const out: Record<string, unknown> = { type_id: typeId, count: Math.max(0, Math.round(Number(type.count) || 0)) };
  const depot = depots.find((d) => d.id === type.depot) ?? depots[0];
  if (depot) out.depot = depot.id;
  const profile = type.profile_id || ctx.profileId;
  if (profile) out.profile_id = profile;
  if (finite(type.capacity)) {
    if (type.capacity < 0) throw new Error(`Vehicle type ${typeId}: the capacity must not be negative`);
    out.capacity = [type.capacity];
  }
  const start = parseClock(type.shift_start);
  const end = parseClock(type.shift_end);
  if (start !== undefined || end !== undefined) {
    if (start !== undefined && end !== undefined && end <= start) throw new Error(`Vehicle type ${typeId}: the shift ends before it starts`);
    out.shift = end !== undefined ? { earliest_s: start ?? 0, latest_s: end } : { earliest_s: start ?? 0 };
  }
  if (finite(type.fixed_cost) && type.fixed_cost !== 0) out.fixed_cost = type.fixed_cost;
  if (finite(type.cost_per_hour) && type.cost_per_hour !== 0) out.cost_per_hour = type.cost_per_hour;
  const model = costModelBody(type.cost_model);
  if (model) out.cost_model = model;
  return out;
}

function job(p: InputPoint, defaultServiceS: number) {
  const out: Record<string, unknown> = { id: p.id, lon: round(p.lon), lat: round(p.lat) };
  const amount = p.weight ?? 1;
  if (amount > 0) out.delivery = [amount];
  if (finite(p.pickup) && p.pickup > 0) out.pickup = [p.pickup];
  const service = p.service_s ?? defaultServiceS;
  if (service > 0) out.service_s = service;
  if (p.earliest_s !== undefined || p.latest_s !== undefined) {
    const earliest = p.earliest_s ?? 0;
    if (p.latest_s !== undefined && p.latest_s < earliest) throw new Error(`Job ${p.id}: the window closes before it opens`);
    out.time_windows = [p.latest_s !== undefined ? { earliest_s: earliest, latest_s: p.latest_s } : { earliest_s: earliest }];
  }
  return out;
}

function jobLayer(form: Record<string, unknown>) {
  const layerId = str(form, "job_layer");
  if (!layerId) return null;
  const out: Record<string, unknown> = { layer_id: layerId };
  const column = str(form, "job_layer_column");
  if (column) out.column = column;
  const max = num(form, "job_layer_max_amount");
  if (max !== undefined) out.max_amount = max;
  const service = num(form, "service_s");
  if (service) out.service_s = service;
  return out;
}

/** Body of `POST /v1/vrp` for the form: the request, run as a job, with the other formats of the plan. */
export function vrpBody(ctx: BuildContext) {
  const form = ctx.form;
  const depots = ctx.points("depots");
  const types = vehicleTypesOf(form).map((type, index) => vehicleType(type, index, ctx, depots));
  const ids = new Set<string>();
  for (const type of types) {
    if (ids.has(String(type.type_id))) throw new Error(`Two vehicle types are named ${type.type_id}`);
    ids.add(String(type.type_id));
  }
  const minimize = str(form, "objective") ?? "time";
  if ((minimize === "money" || minimize === "generalized") && types.some((type) => !type.cost_model)) {
    throw new Error("Set a cost model on every vehicle type to minimize money");
  }
  const defaultService = num(form, "service_s") ?? 0;
  const request: Record<string, unknown> = {
    analysis_id: "console_vrp",
    fleet: { depots: depots.map((d) => ({ id: d.id, lon: round(d.lon), lat: round(d.lat) })), vehicle_types: types },
    jobs: ctx.points("jobs").map((p) => job(p, defaultService)),
  };
  const layer = jobLayer(form);
  if (layer) request.job_layers = [layer];
  request.objective = { minimize };
  const options: Record<string, unknown> = {};
  for (const key of ["time_limit_s", "seed", "threads", "max_iterations"]) {
    const value = num(form, key);
    if (value !== undefined) options[key] = value;
  }
  request.options = options;
  const snap = num(form, "snap_max_distance_m");
  if (snap !== undefined) request.snap_max_distance_m = snap;
  const departure = str(form, "departure_time");
  if (departure) request.departure_time = departure;
  request.output = { geometry: form.geometry !== false };
  const body: Record<string, unknown> = { request, async: true, exports: VRP_EXPORTS };
  const store = str(form, "store_layer");
  if (store && layer) {
    body.store_layer = store;
    body.replace_layer = true;
  }
  return body;
}

/** A VROOM problem as the body of `POST /v1/vrp`, run as a job with the other formats of the plan. */
export function vroomBody(problem: unknown, timeLimitS: number | undefined) {
  if (typeof problem !== "object" || problem === null || !Array.isArray((problem as { vehicles?: unknown }).vehicles)) {
    throw new Error("The file is not a VROOM problem: it has no vehicles");
  }
  return {
    vroom: problem,
    options: timeLimitS !== undefined ? { time_limit_s: timeLimitS } : {},
    output: { geometry: true },
    async: true,
    exports: VRP_EXPORTS,
  };
}

export const vrpTool: ToolDef = {
  id: "vrp",
  label: "Vehicle routing",
  group: "planning",
  path: "/v1/vrp",
  method: "POST",
  description: "Assigns jobs to the vehicles of a fleet and orders the stops of each route, within capacities, shifts and time windows.",
  supportsGeojson: false,
  usesProfile: true,
  input: "slots",
  job: true,
  inputs: "fleet",
  runLabel: "Plan routes",
  tableKey: "routes",
  layers: ["line", "point"],
  slots: [
    { id: "depots", label: "Depots", idPrefix: "depot", hint: "Each click adds a depot. Vehicles start and end at the depot of their type." },
    {
      id: "jobs",
      label: "Jobs",
      idPrefix: "job",
      weighted: true,
      weightLabel: "Amount delivered",
      timed: true,
      numbered: true,
      file: true,
      hint: "Each click adds a job. A file has the columns lon, lat, id, delivery, pickup, service_s, earliest_s and latest_s.",
    },
  ],
  fields: [
    { key: "objective", label: "Minimize", type: "select", default: "time", options: VRP_OBJECTIVES },
    { key: "time_limit_s", label: "Time limit (s)", type: "number", default: 10, min: 1, step: 5, hint: "The search stops after this time and returns the best plan." },
    { key: "service_s", label: "Service time per job (s)", type: "number", default: 0, min: 0, step: 60, group: ADVANCED, hint: "Used for jobs without their own service time." },
    { key: "snap_max_distance_m", label: "Snap distance (m)", type: "number", min: 1, step: 50, group: ADVANCED, placeholder: "profile default" },
    { key: "departure_time", label: "Departure time", type: "datetime", group: ADVANCED, placeholder: "2026-05-12T08:00:00+02:00", hint: "The instant of 00:00 on the plan clock. With traffic, travel times are those of this instant." },
    { key: "seed", label: "Seed", type: "number", min: 0, step: 1, group: ADVANCED, placeholder: "0" },
    { key: "threads", label: "Search threads", type: "number", min: 1, step: 1, group: ADVANCED, placeholder: "all, at most 16" },
    { key: "max_iterations", label: "Max iterations", type: "number", min: 1, step: 1000, group: ADVANCED, placeholder: "none" },
    { key: "geometry", label: "Route geometry", type: "checkbox", default: true, group: ADVANCED },
    { key: "store_layer", label: "Store plan as cell layer", type: "text", group: ADVANCED, placeholder: "layer id", when: (f) => !!f.job_layer, hint: "Replaces a layer of the same id." },
  ],
  build: vrpBody,
  ready: (ctx) => {
    if (!ctx.points("depots").length) return "Place a depot on the map";
    if (!ctx.points("jobs").length && !str(ctx.form, "job_layer")) return "Place jobs on the map, load a file or choose a cell layer";
    const types = vehicleTypesOf(ctx.form);
    if (!types.some((type) => Number(type.count) > 0)) return "Add a vehicle type with at least one vehicle";
    return null;
  },
};

// --- Location-allocation ---

/** One travel mode as the modes editor holds it. */
export interface SitingModeForm {
  name: string;
  type: "street" | "transit";
  /** Street profile; blank means the profile of the panel. */
  profile_id?: string;
  feed_id?: string;
  /** Local date and time of a transit mode, `YYYY-MM-DDTHH:MM:SS`. */
  datetime?: string;
  cutoff_s?: number;
  impedance?: string;
  cost_model?: CostModelForm;
}

export const DEFAULT_SITING_MODES: SitingModeForm[] = [{ name: "street", type: "street", cutoff_s: 1800 }];

export function sitingModesOf(form: Record<string, unknown>): SitingModeForm[] {
  return Array.isArray(form.modes) ? (form.modes as SitingModeForm[]) : DEFAULT_SITING_MODES;
}

export const SITING_PROBLEMS: FieldOption[] = [
  { value: "minimize_impedance", label: "p-median: least total travel" },
  { value: "maximize_coverage", label: "maximal coverage" },
  { value: "minimize_max_impedance", label: "p-center: least worst travel" },
  { value: "minimize_facilities", label: "set covering: fewest sites" },
  { value: "minimize_cost", label: "fixed costs plus travel" },
  { value: "maximize_attendance", label: "attendance" },
  { value: "maximize_market_share", label: "market share" },
];

export const DEMAND_SOURCES: FieldOption[] = [
  { value: "map", label: "Map" },
  { value: "file", label: "File" },
  { value: "layer", label: "Cell layer" },
];

export const CANDIDATE_SOURCES: FieldOption[] = [
  { value: "map", label: "map points" },
  { value: "file", label: "file" },
  { value: "layer", label: "cell layer" },
  { value: "demand", label: "the demand locations" },
  { value: "grid", label: "grid over the demand" },
];

/** Input names of the point files in the store. */
export const DEMAND_FILE = "la_demand";
export const CANDIDATE_FILE = "la_candidates";

const problemType = (form: Record<string, unknown>) => String(form.problem_type ?? "minimize_impedance");
const usesCoverage = (form: Record<string, unknown>) => ["maximize_coverage", "minimize_facilities"].includes(problemType(form));
const usesDecay = (form: Record<string, unknown>) => ["maximize_attendance", "maximize_market_share"].includes(problemType(form));
const takesCapacity = (form: Record<string, unknown>) => ["minimize_impedance", "minimize_cost", "maximize_coverage", "maximize_attendance"].includes(problemType(form));
const takesBudget = (form: Record<string, unknown>) => ["minimize_cost", "maximize_coverage"].includes(problemType(form));

function fileSource(ctx: BuildContext, key: string, what: string, columns?: Record<string, string>) {
  const file = ctx.file?.(key);
  if (!file) throw new Error(`Choose a ${what} file`);
  const out: Record<string, unknown> = file.kind === "csv" ? { type: "csv", csv: file.text } : { type: "geojson", geojson: JSON.parse(file.text) };
  if (columns && Object.keys(columns).length) out.columns = columns;
  return out;
}

function demandSource(ctx: BuildContext) {
  const form = ctx.form;
  const source = str(form, "demand_source") ?? "map";
  if (source === "file") {
    const weight = str(form, "demand_weight_column");
    return fileSource(ctx, DEMAND_FILE, "demand", weight ? { weight } : undefined);
  }
  if (source === "layer") return { type: "layer", layer_id: str(form, "demand_layer"), column: str(form, "demand_column") };
  return { type: "points", points: ctx.points("demand").map((p) => ({ id: p.id, lon: round(p.lon), lat: round(p.lat), weight: p.weight ?? 1 })) };
}

function candidateSource(ctx: BuildContext) {
  const form = ctx.form;
  const source = str(form, "candidate_source") ?? "map";
  if (source === "file") return fileSource(ctx, CANDIDATE_FILE, "candidate");
  if (source === "layer") {
    const column = str(form, "candidate_column");
    return { type: "layer", layer_id: str(form, "candidate_layer"), ...(column ? { column } : {}) };
  }
  if (source === "demand") return { type: "demand" };
  if (source === "grid") return { type: "grid", spacing_m: num(form, "grid_spacing_m") ?? 1000 };
  const capacity = bool(form, "capacitated") && takesCapacity(form) ? num(form, "site_capacity") : undefined;
  const fixedCost = takesBudget(form) ? num(form, "site_fixed_cost") : undefined;
  return {
    type: "points",
    points: ctx.points("candidates").map((p) => ({
      id: p.id,
      lon: round(p.lon),
      lat: round(p.lat),
      ...(capacity !== undefined ? { capacity } : {}),
      ...(fixedCost !== undefined ? { fixed_cost: fixedCost } : {}),
    })),
  };
}

function sitingMode(mode: SitingModeForm, index: number, ctx: BuildContext) {
  const name = mode.name?.trim() || `mode_${index + 1}`;
  const out: Record<string, unknown> = { type: mode.type, name };
  if (mode.type === "transit") {
    const feed = mode.feed_id || ctx.feedId;
    if (!feed) throw new Error(`Mode ${name}: load a transit feed in Setup first`);
    if (!mode.datetime?.trim()) throw new Error(`Mode ${name}: set the date and time of the transit search`);
    out.feed_id = feed;
    out.datetime = mode.datetime.trim();
  } else {
    const profile = mode.profile_id || ctx.profileId;
    if (profile) out.profile_id = profile;
    const impedance = mode.impedance ?? "time";
    if (impedance !== "time") out.impedance = impedance;
    const model = costModelBody(mode.cost_model);
    if ((impedance === "money" || impedance === "generalized") && !model) throw new Error(`Mode ${name}: set the rates of the cost model for the ${impedance} impedance`);
    if (model) out.cost_model = model;
  }
  if (finite(mode.cutoff_s)) out.cutoff_s = mode.cutoff_s;
  return out;
}

function decay(form: Record<string, unknown>) {
  const type = str(form, "decay_type") ?? "linear";
  const value = num(form, "decay_value") ?? 1800;
  const key = { linear: "cutoff", step: "cutoff", exponential: "rate", power: "exponent", gaussian: "sigma" }[type] ?? "cutoff";
  return { type, [key]: value };
}

function sitingProblem(form: Record<string, unknown>) {
  const type = problemType(form);
  const objective: Record<string, unknown> = { type };
  const coverage = { type: "impedance", max: num(form, "coverage_s") ?? 600 };
  if (type === "maximize_coverage") objective.coverage = coverage;
  if (type === "minimize_facilities") objective.target = { type: "coverage", coverage, share: num(form, "share") ?? 1 };
  if (type === "minimize_cost") objective.impedance_cost = num(form, "impedance_cost") ?? 1;
  if (type === "minimize_max_impedance" && bool(form, "weighted")) objective.weighted = true;
  if (usesDecay(form)) objective.decay = decay(form);
  const problem: Record<string, unknown> = { objective };
  const facilities = num(form, "facilities");
  const budget = takesBudget(form) ? num(form, "budget") : undefined;
  if (type !== "minimize_facilities") {
    if (facilities !== undefined) problem.facilities = facilities;
    if (budget !== undefined) problem.budget = budget;
    if (facilities === undefined && budget === undefined) throw new Error("Set the number of sites or a budget");
  }
  if (bool(form, "capacitated") && takesCapacity(form)) problem.capacitated = true;
  const curveMin = num(form, "curve_min");
  const curveMax = num(form, "curve_max");
  if (curveMin !== undefined && curveMax !== undefined) {
    if (curveMax < curveMin) throw new Error("The trade-off curve ends before it starts");
    problem.curve = { min: curveMin, max: curveMax };
  }
  return problem;
}

/** The tables that one run brings back next to the JSON result: the map layers first, then the CSV tables. */
export function sitingExports(maxLines: number) {
  return [
    { format: "geojson", max_lines: maxLines },
    { format: "csv", table: "sites" },
    { format: "csv", table: "allocation" },
    { format: "csv", table: "demand" },
    { format: "csv", table: "candidates" },
  ];
}

/** Body of `POST /v1/location-allocation` for the form, run as a job. */
export function sitingBody(ctx: BuildContext) {
  const form = ctx.form;
  const modes = sitingModesOf(form).map((mode, index) => sitingMode(mode, index, ctx));
  const names = new Set<string>();
  for (const mode of modes) {
    if (names.has(String(mode.name))) throw new Error(`Two modes are named ${mode.name}`);
    names.add(String(mode.name));
  }
  const request: Record<string, unknown> = {
    analysis_id: "console_location_allocation",
    demand: demandSource(ctx),
    candidates: candidateSource(ctx),
    modes,
  };
  const direction = str(form, "direction") ?? "to_facility";
  if (direction !== "to_facility") request.direction = direction;
  if (str(form, "combine_rule") === "logsum") request.combine = { rule: { type: "logsum", scale: num(form, "logsum_scale") ?? 1 } };
  request.problem = sitingProblem(form);
  const seed = num(form, "seed");
  if (seed !== undefined) request.options = { seed };
  const snap = num(form, "snap_max_distance_m");
  if (snap !== undefined) request.snap_max_distance_m = snap;
  const body: Record<string, unknown> = { request, async: true, exports: sitingExports(num(form, "max_lines") ?? 5000) };
  const store = str(form, "store_layer");
  if (store && str(form, "demand_source") === "layer") {
    body.store_layer = store;
    body.replace_layer = true;
  }
  return body;
}

function sitingReady(ctx: BuildContext): string | null {
  const form = ctx.form;
  const demand = str(form, "demand_source") ?? "map";
  if (demand === "map" && !ctx.points("demand").length) return "Place demand points on the map, or choose a file or a cell layer";
  if (demand === "file" && !ctx.file?.(DEMAND_FILE)) return "Choose a demand file";
  if (demand === "layer" && (!str(form, "demand_layer") || !str(form, "demand_column"))) return "Choose the cell layer and the column of the demand";
  const candidates = str(form, "candidate_source") ?? "map";
  if (candidates === "map" && !ctx.points("candidates").length) return "Place candidate sites on the map, or choose another source";
  if (candidates === "file" && !ctx.file?.(CANDIDATE_FILE)) return "Choose a candidate file";
  if (candidates === "layer" && !str(form, "candidate_layer")) return "Choose the cell layer of the candidates";
  if (!sitingModesOf(form).length) return "Add a travel mode";
  return null;
}

export const locationAllocationTool: ToolDef = {
  id: "location_allocation",
  label: "Location-allocation",
  group: "planning",
  path: "/v1/location-allocation",
  method: "POST",
  description: "Chooses sites from the candidates and allocates the weighted demand to them over one or more travel modes.",
  supportsGeojson: false,
  usesProfile: true,
  input: "slots",
  job: true,
  inputs: "siting",
  runLabel: "Choose sites",
  tableKey: "facilities",
  layers: ["line", "point"],
  slots: [
    { id: "demand", label: "Demand", idPrefix: "demand", weighted: true, hint: "Each click adds a demand point. The weight is the demand at the point." },
    { id: "candidates", label: "Candidates", idPrefix: "site", hint: "Each click adds a place where a site can be." },
  ],
  slotEnabled: (slot, form) => (slot === "demand" ? (form.demand_source ?? "map") === "map" : (form.candidate_source ?? "map") === "map"),
  fields: [
    { key: "problem_type", label: "Problem", type: "select", default: "minimize_impedance", options: SITING_PROBLEMS },
    { key: "facilities", label: "Sites to choose", type: "number", default: 3, min: 1, step: 1, when: (f) => problemType(f) !== "minimize_facilities" },
    { key: "coverage_s", label: "Coverage cutoff (s)", type: "number", default: 600, min: 1, step: 60, when: usesCoverage, hint: "A site covers the demand within this travel time." },
    { key: "share", label: "Share to cover", type: "number", default: 1, min: 0, step: 0.05, when: (f) => problemType(f) === "minimize_facilities", hint: "Part of the demand weight, from 0 to 1." },
    { key: "impedance_cost", label: "Cost per unit of travel", type: "number", default: 1, min: 0, step: 0.1, when: (f) => problemType(f) === "minimize_cost", hint: "Cost of one unit of weighted impedance, in the unit of the fixed costs." },
    { key: "budget", label: "Budget", type: "number", min: 0, step: 1, when: takesBudget, placeholder: "none", hint: "Limit on the fixed costs of the chosen sites." },
    { key: "site_fixed_cost", label: "Fixed cost of a map site", type: "number", min: 0, step: 1, when: (f) => takesBudget(f) && (f.candidate_source ?? "map") === "map", placeholder: "0" },
    {
      key: "decay_type",
      label: "Decay",
      type: "select",
      default: "linear",
      when: usesDecay,
      options: [
        { value: "linear", label: "linear" },
        { value: "exponential", label: "exponential" },
        { value: "power", label: "power" },
        { value: "gaussian", label: "gaussian" },
        { value: "step", label: "step" },
      ],
    },
    { key: "decay_value", label: "Decay parameter", type: "number", default: 1800, min: 0, step: 60, when: usesDecay, hint: "Cutoff in seconds for linear and step, rate for exponential, exponent for power, sigma for gaussian." },
    { key: "capacitated", label: "Obey site capacities", type: "checkbox", default: false, when: takesCapacity },
    { key: "site_capacity", label: "Capacity of a map site", type: "number", min: 0, step: 10, when: (f) => takesCapacity(f) && f.capacitated === true && (f.candidate_source ?? "map") === "map", placeholder: "no limit" },
    {
      key: "direction",
      label: "Direction",
      type: "select",
      default: "to_facility",
      group: ADVANCED,
      options: [
        { value: "to_facility", label: "demand travels to the site" },
        { value: "from_facility", label: "the site serves the demand" },
      ],
    },
    {
      key: "combine_rule",
      label: "Combine modes",
      type: "select",
      default: "best",
      group: ADVANCED,
      options: [
        { value: "best", label: "best mode for each point" },
        { value: "logsum", label: "logsum of the modes" },
      ],
    },
    { key: "logsum_scale", label: "Logsum scale", type: "number", default: 1, min: 0, step: 0.1, group: ADVANCED, when: (f) => f.combine_rule === "logsum" },
    { key: "weighted", label: "Weight the worst travel by demand", type: "checkbox", default: false, group: ADVANCED, when: (f) => problemType(f) === "minimize_max_impedance" },
    { key: "curve_min", label: "Trade-off curve from (sites)", type: "number", min: 1, step: 1, group: ADVANCED, placeholder: "none", hint: "Also solves each number of sites in the range." },
    { key: "curve_max", label: "Trade-off curve to (sites)", type: "number", min: 1, step: 1, group: ADVANCED, placeholder: "none" },
    { key: "max_lines", label: "Allocation lines on the map", type: "number", default: 5000, min: 0, step: 1000, group: ADVANCED, hint: "The lines with the most weight are drawn." },
    { key: "snap_max_distance_m", label: "Snap distance (m)", type: "number", min: 1, step: 50, group: ADVANCED, placeholder: "default" },
    { key: "seed", label: "Seed", type: "number", min: 0, step: 1, group: ADVANCED, placeholder: "0" },
    { key: "store_layer", label: "Store allocation as cell layer", type: "text", group: ADVANCED, placeholder: "layer id", when: (f) => f.demand_source === "layer", hint: "Replaces a layer of the same id." },
  ],
  build: sitingBody,
  ready: sitingReady,
};
