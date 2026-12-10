/**
 * The analyses of the browser app. Most definitions are the console's
 * (`registry.ts`, copied from `frontend/`), so a tool has the same name,
 * options and request in both apps. The tools defined here are the ones
 * only this app has a form for.
 */

import type { ToolId } from "../state/store";
import { EDITORS, readDocument, validateDocument, type EditorDef, type EditorId } from "../editors/defs";
import { describePath } from "../editors/schema";
import { emptySiting } from "../editors/specs/siting";
import { emptyVrp } from "../editors/specs/vrp";
import { TOOLS as SHARED_TOOLS, type BuildContext, type Field, type ToolDef } from "./registry";


function text(form: Record<string, unknown>, key: string): string | undefined {
  const value = form[key];
  if (value === undefined || value === null) return undefined;
  const trimmed = String(value).trim();
  return trimmed === "" ? undefined : trimmed;
}



const round = (value: number) => Math.round(value * 1e6) / 1e6;


// --- Vehicle routing ----------------------------------------------------------

/** A problem in VROOM's JSON: vehicles with jobs or shipments, and no fleet. */
function looksLikeVroom(value: unknown): boolean {
  if (!value || typeof value !== "object") return false;
  const record = value as Record<string, unknown>;
  return Array.isArray(record.vehicles) && (Array.isArray(record.jobs) || Array.isArray(record.shipments)) && !("fleet" in record);
}

function firstIssue(def: EditorDef, doc: unknown): string | null {
  const issue = validateDocument(def, doc)[0];
  if (!issue) return null;
  const where = describePath(def.specs, issue.path);
  return where ? `${where}: ${issue.message}` : issue.message;
}

/** The problem of the form, or what a new form starts from. */
function vrpDocument(ctx: BuildContext): unknown {
  const { doc, error } = readDocument(ctx.form.problem);
  if (error) throw new Error(`The problem is not valid JSON: ${error}`);
  return doc ?? emptyVrp(ctx.profileId);
}

/** The body of `POST /v1/vrp` for the problem of the form. */
export function vrpRequest(ctx: BuildContext) {
  const instance = ctx.form.instance as { name?: string; text?: string; doc?: Record<string, unknown> } | undefined;
  if (instance && typeof instance.text === "string") {
    // A VRPLIB or Solomon file: the engine solves it on its own distances (the `vrp_instance_solve` operation).
    const { rounding, options, ...tables } = instance.doc ?? {};
    return { instance: { text: instance.text, ...(rounding ? { rounding } : {}), ...(options ? { options } : {}), ...tables } };
  }
  const doc = vrpDocument(ctx);
  if (looksLikeVroom(doc)) return { vroom: doc, output: { geometry: true } };
  const record = doc as Record<string, unknown>;
  if ("request" in record || "vroom" in record) return record;
  const fleet = (record.fleet ?? {}) as { depots?: { id?: string }[]; vehicle_types?: Record<string, unknown>[] };
  const firstDepot = fleet.depots?.[0]?.id;
  // A type without a depot of its own starts at the first one, as the form says.
  const vehicleTypes = (fleet.vehicle_types ?? []).map((type) => (type.depot === undefined && firstDepot !== undefined && (type.count === undefined || Number(type.count) > 0) ? { ...type, depot: firstDepot } : type));
  const request: Record<string, unknown> = { ...record, fleet: { ...fleet, vehicle_types: vehicleTypes }, output: { geometry: true, ...((record.output ?? {}) as object) } };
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
  usesProfile: false,
  input: "slots",
  runLabel: "Plan routes",
  tableKey: "routes",
  layers: ["line", "point"],
  slots: [],
  fields: [{ key: "problem", label: "Problem", type: "json", editor: "vrp", default: emptyVrp(null) }],
  build: vrpRequest,
  ready: (ctx) => {
    const instance = ctx.form.instance as { doc?: unknown } | undefined;
    if (instance) return firstIssue(EDITORS.vrp_instance, instance.doc ?? {});
    const doc = vrpDocument(ctx);
    if (looksLikeVroom(doc) || (doc as Record<string, unknown>).request !== undefined || (doc as Record<string, unknown>).vroom !== undefined) return null;
    return firstIssue(EDITORS.vrp, doc);
  },
};

// --- Live traffic --------------------------------------------------------------

function trafficDocument(ctx: BuildContext): Record<string, unknown> {
  const { doc, error } = readDocument(ctx.form.body);
  if (error) throw new Error(`The updates are not valid JSON: ${error}`);
  return (doc ?? { updates: [] }) as Record<string, unknown>;
}

const trafficTool: ToolDef = {
  id: "traffic",
  label: "Live traffic",
  group: "street",
  path: "/v1/traffic/live?wait=true",
  runLabel: "Apply the updates",
  layers: ["point"],
  method: "POST",
  description: "Closes or slows roads for a while, or clears them again. Requests with a departure time and traffic set to automatic use the updates until they expire.",
  supportsGeojson: false,
  usesProfile: false,
  input: "slots",
  slots: [],
  fields: [{ key: "body", label: "Updates", type: "json", editor: "traffic_updates", default: { updates: [] } }],
  build: trafficDocument,
  ready: (ctx) => firstIssue(EDITORS.traffic_updates, trafficDocument(ctx)),
};

// --- Location-allocation ------------------------------------------------------

function sitingDocument(ctx: BuildContext): Record<string, unknown> {
  const { doc, error } = readDocument(ctx.form.request);
  if (error) throw new Error(`The request is not valid JSON: ${error}`);
  return (doc ?? emptySiting(ctx.profileId)) as Record<string, unknown>;
}

const locationAllocationTool: ToolDef = {
  id: "location_allocation",
  label: "Location-allocation",
  group: "batch",
  path: "/v1/location-allocation",
  method: "POST",
  description: "Chooses sites for facilities from candidates so that demand is served best, and assigns each demand point to a site.",
  supportsGeojson: true,
  usesProfile: false,
  input: "slots",
  runLabel: "Choose sites",
  layers: ["line", "point"],
  slots: [],
  fields: [{ key: "request", label: "Demand, sites and problem", type: "json", editor: "siting", default: emptySiting(null) }],
  build: (ctx) => ({ request: sitingDocument(ctx) }),
  ready: (ctx) => firstIssue(EDITORS.siting, sitingDocument(ctx)),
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
/** Left out of the shared registry: `traffic` has its own form here. */
const NOT_OFFERED: ToolId[] = ["traffic"];

/** Ids that only label a request go to a group of their own, out of the way of the options that change the result. */
const LABEL_IDS = new Set(["route_id", "trip_id", "analysis_id", "sequence_id", "batch_id", "scenario_id"]);

const DESCRIPTIONS: Partial<Record<ToolId, string>> = {
  transit_editor: "Add stops and lines with a timetable, on top of an imported timetable or on their own, and build them into a timetable the transit analyses use.",
  height: "Terrain heights at clicked points, or a height profile along the line through them. The network must be imported with a height file (Data, Terrain heights).",
  cells: "Stored H3 cell layers: show one on the map, paint values on cells, read a table from a CSV file.",
  simulation: "Agent-based traffic simulation: agents travel between random or chosen places. Play their movement back and see which roads carry the load.",
};

/** The form that edits each JSON field of the shared tools. */
const EDITOR_OF: Record<string, EditorId> = {
  scenario: "scenario",
  scenario_overlay: "scenario",
  avoid: "avoid",
  overlays: "overlays",
  component_constraints: "constraints",
  pareto: "pareto",
  snap_attribute_filters: "attribute_filters",
  ranking: "ranking",
  profile_overrides: "profile_overrides",
};

/** Labels of the shared fields once they are forms. */
const EDITOR_LABEL: Record<string, string> = {
  scenario: "Closed and slowed roads",
  scenario_overlay: "Scenario: closed and slowed roads",
  avoid: "Avoid",
  overlays: "Timed values per road",
  component_constraints: "Limits on cost components",
  pareto: "Trade-off routes",
  snap_attribute_filters: "Snap only to roads with",
  ranking: "Roads to close, by score",
  profile_overrides: "Changes to the profile",
};

/** Tools whose requests take a cost model; the registry's builders add it wherever `temporal` or the trip request is built. */
const COST_MODEL_TOOLS: ToolId[] = ["route", "directions", "waypoints", "od", "matrix", "accessibility", "service_area", "betweenness", "trip"];

const costModelField: Field = {
  key: "cost_model",
  label: "Cost model",
  type: "json",
  editor: "cost_model",
  group: "Cost model",
  hint: "What travel costs in money: rates, tolls and zones. Results then report money.",
};

const impedanceField: Field = {
  key: "impedance",
  label: "Thresholds are in",
  type: "select",
  default: "travel_time",
  group: "Cost model",
  options: [
    { value: "travel_time", label: "travel time (s)" },
    { value: "money", label: "money (needs a cost model)" },
    { value: "generalized_cost", label: "generalized cost" },
  ],
};

function withImpedance(tool: ToolDef): ToolDef {
  const build = tool.build!;
  return {
    ...tool,
    fields: [...tool.fields, impedanceField],
    build: (ctx) => {
      const body = build(ctx) as { request: Record<string, unknown> };
      const impedance = text(ctx.form, "impedance");
      if (impedance && impedance !== "travel_time") body.request.impedance = impedance;
      return body;
    },
  };
}

function tidy(tool: ToolDef): ToolDef {
  let fields = tool.fields.map((field) => {
    let next = field;
    if (!next.group && LABEL_IDS.has(next.key)) next = { ...next, group: "Request label" };
    const editor = next.type === "json" ? EDITOR_OF[next.key] : undefined;
    if (editor) next = { ...next, editor, label: EDITOR_LABEL[next.key] ?? next.label };
    return next;
  });
  if (COST_MODEL_TOOLS.includes(tool.id)) fields = [...fields, costModelField];
  const tidied: ToolDef = { ...tool, description: DESCRIPTIONS[tool.id] ?? tool.description, fields };
  return tool.id === "accessibility" ? withImpedance(tidied) : tidied;
}

export const TOOLS: ToolDef[] = [
  ...SHARED_TOOLS.filter((tool) => !NOT_OFFERED.includes(tool.id)).map(tidy),
  trafficTool,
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
