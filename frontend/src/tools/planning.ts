// Vehicle routing and location-allocation: the two tools that plan over
// many points and run as jobs on the server. Each has one document, the
// request of the API, which a form editor and its JSON view edit.

import { readDocument } from "../editors/defs";
import { isObj, type Obj } from "../editors/schema";
import { emptySiting } from "../editors/specs/siting";
import { emptyVrp } from "../editors/specs/vrp";
import { looksLikeVroom, vroomHasPlaces, vroomToRequest } from "../editors/vroom";
import { firstIssue } from "./costModel";
import { num, str } from "./formValues";
import type { BuildContext, ToolDef } from "./registry";

const ADVANCED = "Advanced options";

// --- Vehicle routing ---

/** The formats that one run brings back next to the JSON result. */
export const VRP_EXPORTS = ["geojson", "csv", "vroom", "sol"];

/** The problem of the form, or what a new form starts from. */
export function vrpDocument(form: Record<string, unknown>): Obj {
  const { doc, error } = readDocument(form.problem);
  if (error) throw new Error(`The problem is not valid JSON: ${error}`);
  return isObj(doc) ? doc : emptyVrp(null);
}

/** Whether the document is sent as it is: a VROOM problem, or a whole body with `request` or `vroom`. */
function sentAsWritten(doc: Obj): boolean {
  return looksLikeVroom(doc) || "request" in doc || "vroom" in doc;
}

function hasJobLayers(request: unknown): boolean {
  return isObj(request) && Array.isArray(request.job_layers) && request.job_layers.length > 0;
}

/** Body of `POST /v1/vrp` for the problem of the form: run as a job, with the other formats of the plan. */
export function vrpBody(ctx: BuildContext) {
  const doc = vrpDocument(ctx.form);
  const job = { async: true, exports: VRP_EXPORTS };
  if (looksLikeVroom(doc)) return { vroom: doc, output: { geometry: true }, ...job };
  if ("request" in doc || "vroom" in doc) return { ...("vroom" in doc ? { output: { geometry: true } } : {}), ...doc, ...job };
  const fleet = isObj(doc.fleet) ? doc.fleet : {};
  const depots = Array.isArray(fleet.depots) ? fleet.depots.filter(isObj) : [];
  const firstDepot = depots[0]?.id;
  // A type without a depot of its own starts at the first one, as the form says.
  const types = (Array.isArray(fleet.vehicle_types) ? fleet.vehicle_types.filter(isObj) : []).map((type) => (type.depot === undefined && firstDepot !== undefined && (type.count === undefined || Number(type.count) > 0) ? { ...type, depot: firstDepot } : type));
  const request: Obj = { analysis_id: "console_vrp", ...doc, fleet: { ...fleet, vehicle_types: types }, output: { geometry: true, ...(isObj(doc.output) ? doc.output : {}) } };
  const body: Obj = { request, ...job };
  const store = str(ctx.form, "store_layer");
  if (store && hasJobLayers(doc)) {
    body.store_layer = store;
    body.replace_layer = true;
  }
  return body;
}

export interface ImportedProblem {
  /** What the form holds after the import. */
  problem: Obj;
  /** What the form does not carry over, and what was read, in sentences. */
  notes: string[];
}

/**
 * A problem file as the document of the form: a VROOM problem becomes a
 * request that the tables edit, and a request of this API is taken as it is.
 */
export function importVrpProblem(text: string): ImportedProblem {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new Error("The file is not valid JSON");
  }
  if (!isObj(parsed)) throw new Error("The file is not a JSON object");
  if (looksLikeVroom(parsed)) {
    if (!vroomHasPlaces(parsed)) return { problem: { vroom: parsed }, notes: ["This VROOM problem gives its own matrices in place of coordinates, so it is sent as it is. Edit it in the JSON view."] };
    const converted = vroomToRequest(parsed);
    return { problem: converted.request, notes: converted.notes };
  }
  if (isObj(parsed.vroom)) return importVrpProblem(JSON.stringify(parsed.vroom));
  const request = isObj(parsed.request) ? parsed.request : parsed;
  if (!isObj(request.fleet) && !Array.isArray(request.jobs)) throw new Error("The file is neither a VROOM problem nor a vehicle routing request");
  return { problem: request, notes: [] };
}

export const vrpTool: ToolDef = {
  id: "vrp",
  label: "Vehicle routing",
  group: "planning",
  path: "/v1/vrp",
  method: "POST",
  description: "Assigns jobs to the vehicles of a fleet and orders the stops of each route, within capacities, shifts and time windows.",
  supportsGeojson: false,
  usesProfile: false,
  input: "slots",
  runLabel: "Plan routes",
  tableKey: "routes",
  layers: ["line", "point"],
  slots: [],
  fields: [
    { key: "problem", label: "Problem", type: "json", editor: "vrp", default: emptyVrp(null) },
    { key: "store_layer", label: "Store plan as cell layer", type: "text", group: ADVANCED, placeholder: "layer id", when: (f) => hasJobLayers(readDocument(f.problem).doc), hint: "Replaces a layer of the same id." },
  ],
  build: vrpBody,
  ready: (ctx) => {
    const doc = vrpDocument(ctx.form);
    return sentAsWritten(doc) ? null : firstIssue("vrp", doc);
  },
};

// --- Location-allocation ---

/** The request of the form, or what a new form starts from. */
export function sitingDocument(form: Record<string, unknown>): Obj {
  const { doc, error } = readDocument(form.request);
  if (error) throw new Error(`The request is not valid JSON: ${error}`);
  return isObj(doc) ? doc : emptySiting(null);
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

const demandIsLayer = (request: unknown) => isObj(request) && isObj(request.demand) && request.demand.type === "layer";

/** Body of `POST /v1/location-allocation` for the form, run as a job. */
export function sitingBody(ctx: BuildContext) {
  const doc = sitingDocument(ctx.form);
  const request: Obj = { analysis_id: "console_location_allocation", ...doc };
  const body: Obj = { request, async: true, exports: sitingExports(num(ctx.form, "max_lines") ?? 5000) };
  const store = str(ctx.form, "store_layer");
  if (store && demandIsLayer(doc)) {
    body.store_layer = store;
    body.replace_layer = true;
  }
  return body;
}

export const locationAllocationTool: ToolDef = {
  id: "location_allocation",
  label: "Location-allocation",
  group: "planning",
  path: "/v1/location-allocation",
  method: "POST",
  description: "Chooses sites from the candidates and allocates the weighted demand to them over one or more travel modes.",
  supportsGeojson: false,
  usesProfile: false,
  input: "slots",
  runLabel: "Choose sites",
  tableKey: "facilities",
  layers: ["line", "point"],
  slots: [],
  fields: [
    { key: "request", label: "Demand, sites and problem", type: "json", editor: "siting", default: emptySiting(null) },
    { key: "max_lines", label: "Allocation lines on the map", type: "number", default: 5000, min: 0, step: 1000, group: ADVANCED, hint: "The lines with the most weight are drawn." },
    { key: "store_layer", label: "Store allocation as cell layer", type: "text", group: ADVANCED, placeholder: "layer id", when: (f) => demandIsLayer(readDocument(f.request).doc), hint: "Replaces a layer of the same id." },
  ],
  build: sitingBody,
  ready: (ctx) => firstIssue("siting", sitingDocument(ctx.form)),
};
