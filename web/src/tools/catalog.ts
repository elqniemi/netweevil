/**
 * The analyses of the browser app. Most definitions are the console's
 * (`registry.ts`, copied from `frontend/`), so a tool has the same name,
 * options and request in both apps. The tools defined here are the ones
 * only this app has a form for.
 */

import type { InputPoint, ToolId } from "../state/store";
import { TOOLS as SHARED_TOOLS, type BuildContext, type Field, type ToolDef } from "./registry";

function num(form: Record<string, unknown>, key: string): number | undefined {
  const value = form[key];
  if (value === undefined || value === null || value === "") return undefined;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : undefined;
}

function text(form: Record<string, unknown>, key: string): string | undefined {
  const value = form[key];
  if (value === undefined || value === null) return undefined;
  const trimmed = String(value).trim();
  return trimmed === "" ? undefined : trimmed;
}

function flag(form: Record<string, unknown>, key: string): boolean {
  return form[key] === true || form[key] === "true";
}

function json(form: Record<string, unknown>, key: string, label: string): unknown {
  const raw = text(form, key);
  if (!raw) return undefined;
  try {
    return JSON.parse(raw);
  } catch {
    throw new Error(`${label} is not valid JSON`);
  }
}

const round = (value: number) => Math.round(value * 1e6) / 1e6;

function place(point: InputPoint) {
  return { id: point.id, lon: round(point.lon), lat: round(point.lat) };
}

// --- Vehicle routing ----------------------------------------------------------

/** A problem in VROOM's JSON: vehicles with jobs or shipments, and no fleet. */
function looksLikeVroom(value: unknown): boolean {
  if (!value || typeof value !== "object") return false;
  const record = value as Record<string, unknown>;
  return Array.isArray(record.vehicles) && (Array.isArray(record.jobs) || Array.isArray(record.shipments)) && !("fleet" in record);
}

/** The body of `POST /v1/vrp`, built from depot and stop points. */
export function vrpRequest(ctx: BuildContext) {
  const form = ctx.form;
  const override = json(form, "problem_json", "Problem");
  if (override !== undefined) {
    if (looksLikeVroom(override)) return { vroom: override, output: { geometry: true } };
    const record = override as Record<string, unknown>;
    return "request" in record || "vroom" in record ? record : { request: record };
  }
  const depots = ctx.points("depot");
  const stops = ctx.points("stops");
  const capacity = num(form, "capacity");
  const shiftStart = num(form, "shift_start_s") ?? 0;
  const shiftDuration = num(form, "shift_duration_s");
  const defaultService = num(form, "service_s") ?? 0;
  const vehicle: Record<string, unknown> = {
    type_id: "vehicle",
    depot: depots[0]?.id,
    count: num(form, "vehicles") ?? 3,
    open_end: flag(form, "open_routes"),
    fixed_cost: num(form, "fixed_cost") ?? 0,
    cost_per_hour: num(form, "cost_per_hour") ?? 0,
  };
  if (ctx.profileId) vehicle.profile_id = ctx.profileId;
  if (capacity !== undefined) vehicle.capacity = [capacity];
  if (shiftDuration !== undefined) vehicle.shift = { earliest_s: shiftStart, latest_s: shiftStart + shiftDuration };
  const maxStops = num(form, "max_stops");
  if (maxStops !== undefined) vehicle.max_stops = maxStops;
  const maxDistance = num(form, "max_distance_m");
  if (maxDistance !== undefined) vehicle.max_distance_m = maxDistance;
  const costModel = json(form, "cost_model_json", "Cost model");
  if (costModel !== undefined) vehicle.cost_model = costModel;
  const required = !flag(form, "optional_stops");
  const prize = num(form, "prize") ?? 0;
  const jobs = stops.map((stop) => {
    const job: Record<string, unknown> = { ...place(stop), service_s: stop.service_s ?? defaultService, required };
    if (capacity !== undefined) job.delivery = [stop.weight ?? 1];
    if (!required) job.prize = prize;
    if (stop.earliest_s !== undefined || stop.latest_s !== undefined) {
      job.time_windows = [{ earliest_s: stop.earliest_s ?? 0, ...(stop.latest_s !== undefined ? { latest_s: stop.latest_s } : {}) }];
    }
    return job;
  });
  const options: Record<string, unknown> = { seed: num(form, "seed") ?? 0 };
  const timeLimit = num(form, "time_limit_s");
  if (timeLimit !== undefined) options.time_limit_s = timeLimit;
  const iterations = num(form, "max_iterations");
  if (iterations !== undefined) options.max_iterations = iterations;
  const stall = num(form, "max_iterations_without_improvement");
  if (stall !== undefined) options.max_iterations_without_improvement = stall;
  const neighbours = num(form, "neighbours");
  if (neighbours !== undefined) options.neighbours = neighbours;
  const objective: Record<string, unknown> = { minimize: text(form, "minimize") ?? "time", makespan_cost: num(form, "makespan_cost") ?? 0 };
  const request: Record<string, unknown> = {
    fleet: { depots: depots.map(place), vehicle_types: [vehicle] },
    jobs,
    objective,
    options,
    snap_max_distance_m: num(form, "snap_max_distance_m") ?? 500,
    output: { geometry: true },
  };
  const departure = text(form, "departure_time");
  if (departure) request.departure_time = departure;
  return { request };
}

const vrpTool: ToolDef = {
  id: "vrp",
  label: "Vehicle routing",
  group: "batch",
  path: "/v1/vrp",
  method: "POST",
  description: "Plans the rounds of a fleet: which vehicle visits which stop, in what order, within capacity, shift and time windows.",
  supportsGeojson: true,
  usesProfile: true,
  input: "slots",
  runLabel: "Plan routes",
  tableKey: "routes",
  layers: ["line", "point"],
  slots: [
    { id: "depot", label: "Depot", max: 1, hint: "Where vehicles start and end." },
    { id: "stops", label: "Stops", weighted: true, timed: true, hint: "Weight is the load delivered at the stop." },
  ],
  fields: [
    { key: "vehicles", label: "Vehicles", type: "number", default: 3, min: 1, step: 1 },
    { key: "capacity", label: "Capacity per vehicle", type: "number", min: 0, step: 1, placeholder: "unlimited", hint: "In the unit of the stop weights." },
    { key: "shift_duration_s", label: "Shift length (s)", type: "number", min: 0, step: 600, placeholder: "unlimited" },
    { key: "service_s", label: "Service time per stop (s)", type: "number", default: 120, min: 0, step: 30 },
    { key: "time_limit_s", label: "Search time (s)", type: "number", default: 5, min: 0.5, step: 1 },
    { key: "shift_start_s", label: "Shift start (s)", type: "number", default: 0, min: 0, step: 600, group: "Fleet" },
    { key: "open_routes", label: "Routes end at the last stop", type: "checkbox", default: false, group: "Fleet" },
    { key: "max_stops", label: "Max stops per vehicle", type: "number", min: 1, step: 1, placeholder: "unlimited", group: "Fleet" },
    { key: "max_distance_m", label: "Max distance per vehicle (m)", type: "number", min: 0, step: 1000, placeholder: "unlimited", group: "Fleet" },
    {
      key: "minimize",
      label: "Minimise",
      type: "select",
      default: "time",
      group: "Costs",
      options: [
        { value: "time", label: "travel time" },
        { value: "distance", label: "distance" },
        { value: "money", label: "money of the cost model" },
        { value: "generalized", label: "time plus money at the value of time" },
        { value: "cost", label: "the cost the profile routes by" },
      ],
    },
    {
      key: "cost_model_json",
      label: "Cost model (JSON)",
      type: "json",
      group: "Costs",
      placeholder: '{"per_km": 0.35, "per_minute": 0.45, "start_fee": 12, "value_of_time_per_hour": 28}',
      hint: "What driving costs in money: per kilometre, per minute, start fee, tolls and zones. Needed to minimise money.",
    },
    { key: "fixed_cost", label: "Fixed cost per vehicle used", type: "number", default: 0, min: 0, step: 100, group: "Costs" },
    { key: "cost_per_hour", label: "Cost per hour on the road", type: "number", default: 0, min: 0, step: 1, group: "Costs" },
    { key: "makespan_cost", label: "Cost per second of the longest route", type: "number", default: 0, min: 0, step: 0.1, group: "Costs" },
    { key: "optional_stops", label: "Stops may be skipped", type: "checkbox", default: false, group: "Costs" },
    { key: "prize", label: "Value of serving a stop", type: "number", default: 3600, min: 0, step: 100, group: "Costs", when: (f) => flag(f, "optional_stops") },
    { key: "departure_time", label: "Departure time", type: "text", group: "Search", placeholder: "2026-05-11T08:00:00+02:00", hint: "With a traffic set loaded, travel times follow the time of day." },
    { key: "seed", label: "Seed", type: "number", default: 0, min: 0, step: 1, group: "Search" },
    { key: "max_iterations", label: "Max iterations", type: "number", min: 1, step: 1000, placeholder: "by time", group: "Search" },
    { key: "max_iterations_without_improvement", label: "Stop after iterations without improvement", type: "number", min: 1, step: 1000, placeholder: "off", group: "Search" },
    { key: "neighbours", label: "Neighbourhood size", type: "number", default: 25, min: 1, step: 5, group: "Search" },
    { key: "snap_max_distance_m", label: "Snap distance (m)", type: "number", default: 500, min: 1, step: 50, group: "Search" },
    {
      key: "problem_json",
      label: "Problem (JSON)",
      type: "json",
      group: "Full problem",
      placeholder: '{"fleet": {"depots": [{"id": "d", "lon": 6.57, "lat": 53.22}], "vehicle_types": [{"type_id": "van", "depot": "d", "count": 2}]}, "jobs": [{"id": "a", "lon": 6.55, "lat": 53.21}]}',
      hint: "Replaces the problem built from this form. Takes a request of POST /v1/vrp or a VROOM problem: shipments, breaks, reloads, skills, several depots and vehicle types.",
    },
  ],
  build: vrpRequest,
  ready: (ctx) => {
    if (typeof ctx.form.problem_json === "string" && ctx.form.problem_json.trim()) return null;
    if (ctx.points("depot").length < 1) return "Place the depot on the map";
    if (ctx.points("stops").length < 1) return "Place at least one stop on the map";
    return null;
  },
};

// --- Location-allocation ------------------------------------------------------

const OBJECTIVES: { value: string; label: string }[] = [
  { value: "minimize_impedance", label: "Shortest total travel (p-median)" },
  { value: "maximize_coverage", label: "Most demand within a limit" },
  { value: "minimize_max_impedance", label: "Shortest worst-case travel (p-centre)" },
  { value: "minimize_facilities", label: "Fewest sites that cover the demand" },
];

function locationAllocationRequest(ctx: BuildContext) {
  const form = ctx.form;
  const demand = ctx.points("demand").map((point) => ({ ...place(point), weight: point.weight ?? 1 }));
  const candidatePoints = ctx.points("candidates");
  const source = text(form, "candidate_source") ?? (candidatePoints.length ? "points" : "demand");
  const candidates =
    source === "points"
      ? { type: "points", points: candidatePoints.map(place) }
      : source === "grid"
        ? { type: "grid", spacing_m: num(form, "grid_spacing_m") ?? 500 }
        : source === "h3"
          ? { type: "h3", resolution: num(form, "h3_resolution") ?? 9 }
          : { type: "demand" };
  const limit = num(form, "coverage_limit_s") ?? 600;
  const coverage = { type: "impedance", max: limit };
  const objectiveKind = text(form, "objective") ?? "minimize_impedance";
  const objective =
    objectiveKind === "maximize_coverage"
      ? { type: "maximize_coverage", coverage }
      : objectiveKind === "minimize_max_impedance"
        ? { type: "minimize_max_impedance", weighted: flag(form, "weighted_max") }
        : objectiveKind === "minimize_facilities"
          ? { type: "minimize_facilities", target: { type: "coverage", coverage, share: num(form, "coverage_share") ?? 1 } }
          : { type: "minimize_impedance" };
  const problem: Record<string, unknown> = { objective };
  if (objectiveKind !== "minimize_facilities") problem.facilities = num(form, "facilities") ?? 2;
  if (flag(form, "capacitated")) problem.capacitated = true;
  const mode: Record<string, unknown> = { type: "street", name: "street", cutoff_s: num(form, "cutoff_s") ?? 1800 };
  if (ctx.profileId) mode.profile_id = ctx.profileId;
  const existing = ctx.points("existing").map((point) => ({ ...place(point), role: "required" }));
  const request: Record<string, unknown> = {
    demand: { type: "points", points: demand },
    candidates,
    modes: [mode],
    direction: text(form, "direction") ?? "to_facility",
    problem: json(form, "problem_json", "Problem") ?? problem,
  };
  if (existing.length) request.sites = existing;
  const snapDistance = num(form, "snap_max_distance_m");
  if (snapDistance !== undefined) request.snap_max_distance_m = snapDistance;
  return { request };
}

const locationAllocationTool: ToolDef = {
  id: "location_allocation",
  label: "Location-allocation",
  group: "batch",
  path: "/v1/location-allocation",
  method: "POST",
  description: "Chooses sites for facilities from candidates so that demand is served best, and assigns each demand point to a site.",
  supportsGeojson: true,
  usesProfile: true,
  input: "slots",
  runLabel: "Choose sites",
  layers: ["line", "point"],
  slots: [
    { id: "demand", label: "Demand", weighted: true, hint: "Weight is the demand at the point." },
    { id: "candidates", label: "Candidate sites", hint: "Optional; without them a source below supplies candidates." },
    { id: "existing", label: "Existing sites", hint: "Optional; always part of the solution." },
  ],
  fields: [
    { key: "objective", label: "Goal", type: "select", default: "minimize_impedance", options: OBJECTIVES },
    { key: "facilities", label: "Sites to choose", type: "number", default: 2, min: 1, step: 1, when: (f) => f.objective !== "minimize_facilities" },
    {
      key: "coverage_limit_s",
      label: "Travel time limit (s)",
      type: "number",
      default: 600,
      min: 1,
      step: 60,
      when: (f) => f.objective === "maximize_coverage" || f.objective === "minimize_facilities",
    },
    { key: "coverage_share", label: "Share of demand to cover (0-1)", type: "number", default: 1, min: 0, step: 0.05, when: (f) => f.objective === "minimize_facilities" },
    {
      key: "candidate_source",
      label: "Candidates",
      type: "select",
      default: "points",
      options: [
        { value: "points", label: "the candidate points placed on the map" },
        { value: "demand", label: "every demand location" },
        { value: "grid", label: "a grid over the demand area" },
        { value: "h3", label: "H3 cell centres over the demand area" },
      ],
    },
    { key: "grid_spacing_m", label: "Grid spacing (m)", type: "number", default: 500, min: 10, step: 100, when: (f) => f.candidate_source === "grid" },
    { key: "h3_resolution", label: "H3 resolution", type: "number", default: 9, min: 5, step: 1, when: (f) => f.candidate_source === "h3" },
    {
      key: "direction",
      label: "Direction",
      type: "select",
      default: "to_facility",
      group: "Travel",
      options: [
        { value: "to_facility", label: "demand travels to the site" },
        { value: "from_facility", label: "the site travels to the demand" },
      ],
    },
    { key: "cutoff_s", label: "Longest trip considered (s)", type: "number", default: 1800, min: 60, step: 300, group: "Travel" },
    { key: "snap_max_distance_m", label: "Snap distance (m)", type: "number", min: 1, step: 50, placeholder: "default", group: "Travel" },
    { key: "capacitated", label: "Respect site capacities", type: "checkbox", default: false, group: "Problem" },
    { key: "weighted_max", label: "Weigh the worst case by demand", type: "checkbox", default: false, group: "Problem", when: (f) => f.objective === "minimize_max_impedance" },
    {
      key: "problem_json",
      label: "Problem (JSON)",
      type: "json",
      group: "Problem",
      placeholder: '{"objective": {"type": "minimize_impedance"}, "facilities": 3, "budget": 100}',
      hint: "Replaces the problem built from this form: budgets, required coverage, equity, trade-off curves, attendance and market share objectives.",
    },
  ],
  build: locationAllocationRequest,
  ready: (ctx) => {
    if (ctx.points("demand").length < 1) return "Place at least one demand point on the map";
    const source = String(ctx.form.candidate_source ?? "points");
    if (source === "points" && ctx.points("candidates").length < 1) return "Place candidate sites on the map, or choose another source of candidates";
    return null;
  },
};

// --- H3 cells -----------------------------------------------------------------

const resolutionField: Field = {
  key: "resolution",
  label: "Resolution",
  type: "select",
  default: "8",
  options: [
    { value: "6", label: "6 (36 km², region)" },
    { value: "7", label: "7 (5.2 km², district)" },
    { value: "8", label: "8 (0.74 km², neighbourhood)" },
    { value: "9", label: "9 (0.11 km², block)" },
    { value: "10", label: "10 (0.015 km², street segment)" },
  ],
};

const h3NetworkTool: ToolDef = {
  id: "h3_network",
  label: "Network by cell",
  group: "cells",
  path: "/v1/h3/network",
  method: "GET",
  description: "Summarises the loaded network per H3 cell: nodes, edges and road length.",
  supportsGeojson: true,
  usesProfile: false,
  input: "viewport",
  runLabel: "Summarise network",
  tableKey: "cells",
  layers: ["polygon"],
  slots: [],
  fields: [resolutionField],
  build: (ctx) => ({ resolution: text(ctx.form, "resolution") ?? "8" }),
  ready: () => null,
};

const h3AggregateTool: ToolDef = {
  id: "h3_aggregate",
  label: "Points by cell",
  group: "cells",
  path: "/v1/h3/aggregate",
  method: "POST",
  description: "Counts points per H3 cell and sums their weights.",
  supportsGeojson: true,
  usesProfile: false,
  input: "slots",
  runLabel: "Aggregate points",
  tableKey: "cells",
  layers: ["polygon"],
  slots: [{ id: "cell_points", label: "Points", weighted: true, hint: "Place points, or load a CSV with lon and lat columns." }],
  fields: [resolutionField],
  build: (ctx) => ({
    points: ctx.points("cell_points").map((point) => ({ lon: round(point.lon), lat: round(point.lat), weight: point.weight ?? 1 })),
    resolutions: [Number(text(ctx.form, "resolution") ?? "8")],
  }),
  ready: (ctx) => (ctx.points("cell_points").length ? null : "Place at least one point on the map"),
};

/**
 * Console tools this app has no form for. Their endpoints still answer in
 * the engine; see docs/guides/browser-app.md for why each is left out.
 */
const NOT_OFFERED: ToolId[] = ["transit_editor", "indoor_route", "door_to_door", "cells", "traffic", "height"];

/** Ids that only label a request go to a group of their own, out of the way of the options that change the result. */
const LABEL_IDS = new Set(["route_id", "trip_id", "analysis_id", "sequence_id", "batch_id", "scenario_id"]);

const DESCRIPTIONS: Partial<Record<ToolId, string>> = {
  simulation: "Agent-based traffic simulation: agents travel between random or chosen places. Play their movement back and see which roads carry the load.",
};

function tidy(tool: ToolDef): ToolDef {
  return { ...tool, description: DESCRIPTIONS[tool.id] ?? tool.description, fields: tool.fields.map((field) => (!field.group && LABEL_IDS.has(field.key) ? { ...field, group: "Request label" } : field)) };
}

export const TOOLS: ToolDef[] = [
  ...SHARED_TOOLS.filter((tool) => !NOT_OFFERED.includes(tool.id)).map(tidy),
  vrpTool,
  locationAllocationTool,
  h3NetworkTool,
  h3AggregateTool,
];

export const TOOL_BY_ID = Object.fromEntries(TOOLS.map((tool) => [tool.id, tool])) as Record<ToolId, ToolDef>;

export const GROUP_ORDER: ToolDef["group"][] = ["street", "batch", "transit", "simulation", "cells", "indoor"];

export const GROUP_LABELS: Record<ToolDef["group"], string> = {
  street: "Street routing",
  batch: "Batch analysis",
  transit: "Transit",
  indoor: "Indoor",
  simulation: "Simulation",
  cells: "H3 cells",
};

/** Tools that need a loaded transit feed. */
export function needsFeed(tool: ToolDef): boolean {
  return tool.group === "transit";
}

/** Tools whose runs are long enough to deserve a worker that can be cancelled cheaply. */
export function isHeavy(tool: ToolDef): boolean {
  return ["matrix", "od", "accessibility", "betweenness", "scenario_batch", "vrp", "location_allocation", "simulation", "service_area_sequence", "trip"].includes(tool.id);
}

/** Options shown without opening a group: the ungrouped fields of a tool. */
export function commonFields(tool: ToolDef): Field[] {
  return tool.fields.filter((field) => !field.group);
}

export function fieldGroups(tool: ToolDef): [string, Field[]][] {
  const groups = new Map<string, Field[]>();
  for (const field of tool.fields) {
    if (!field.group) continue;
    const list = groups.get(field.group) ?? [];
    list.push(field);
    groups.set(field.group, list);
  }
  return [...groups.entries()];
}
