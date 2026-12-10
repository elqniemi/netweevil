/**
 * Running an analysis: the request bodies of the form, the engine calls,
 * and the result as map features and rows.
 */

import type { NetworkEdgesMeta, ServiceInfo, SimulationFrame, SimulationFramesResponse, SimulationInfo } from "../api/types";
import { planMatrix, type MatrixPlan } from "../engine/budget";
import { EngineError, EngineFailure, type EngineReply, type Progress } from "../engine/client";
import { fmtNumber } from "../ui/format";
import { PALETTE, cleanFeatures, extractFeatures, ramp, routeColor, styleFeatures, type Feature, type FeatureCollection } from "../geo/features";
import { styleNetworkFeatures, type NetworkLegend } from "../geo/network";
import { addTransitConnections } from "../geo/transitConnections";
import { heightFeatures, tripFeatures } from "../geo/trip";
import { TOOL_BY_ID, isHeavy } from "../tools/catalog";
import { fieldDefaults, requestPath, type BuildContext, type ToolDef } from "../tools/registry";
import { describeFailure, engine } from "./engine";
import { completeRoutes, getForm, getPoints, getState, requestFit, setState, subscribe, type JobProblem, type ResponseFormat, type ResultRecord, type RunRecord, type ToolId } from "./store";

const EMPTY: FeatureCollection = { type: "FeatureCollection", features: [] };

export function buildContext(tool: ToolDef, service: ServiceInfo | null = getState().service): BuildContext {
  const state = getState();
  const form = { ...fieldDefaults(tool), ...getForm(tool.id) };
  return {
    form,
    points: (slot) => getPoints(slot),
    routes: completeRoutes(state.routes),
    profileId: tool.usesProfile ? (state.profileId ?? service?.default_profile_id ?? null) : null,
    feedId: state.feedId ?? service?.loaded_transit_feeds[0]?.feed_id ?? null,
    engineMode: String(form.engine_mode ?? "auto"),
    service,
    viewportBbox: state.viewport.bbox,
    viewportZoom: state.viewport.zoom,
  };
}

export interface PlannedRequest {
  label: string;
  routeIndex: number | null;
  profile: string | null;
  colorIndex: number;
  body: unknown;
}

export interface Plan {
  requests: PlannedRequest[];
  error: string | null;
  /** True when the request editor's text is used instead of the form. */
  raw: boolean;
}

/** The request bodies a run would send: the edited request, or the form's. */
export function currentPlan(toolId: ToolId, service: ServiceInfo | null = getState().service): Plan {
  const tool = TOOL_BY_ID[toolId];
  const raw = getState().raw[toolId];
  if (raw !== null && raw !== undefined) {
    try {
      return { requests: [{ label: tool.label, routeIndex: null, profile: null, colorIndex: 0, body: JSON.parse(raw) }], error: null, raw: true };
    } catch (error) {
      return { requests: [], error: `The request is not valid JSON: ${(error as Error).message}`, raw: true };
    }
  }
  const ctx = buildContext(tool, service);
  const ready = tool.ready(ctx);
  if (ready) return { requests: [], error: ready, raw: false };
  try {
    if (tool.buildEach) {
      const each = tool.buildEach;
      const profiles = tool.usesProfile ? [ctx.profileId, ...getState().compareProfiles.filter((id) => id !== ctx.profileId)] : [null];
      const requests: PlannedRequest[] = [];
      profiles.forEach((profile, p) => {
        const profileCtx = profiles.length > 1 ? { ...ctx, profileId: profile } : ctx;
        for (const { route, index } of ctx.routes) {
          const routeLabel = ctx.routes.length > 1 ? `Route ${index + 1}` : tool.label;
          requests.push({
            label: profiles.length > 1 ? `${routeLabel} · ${profile}` : routeLabel,
            routeIndex: index,
            profile: profiles.length > 1 ? profile : null,
            colorIndex: profiles.length > 1 ? p : index,
            body: each(profileCtx, route, index),
          });
        }
      });
      return { requests, error: null, raw: false };
    }
    return { requests: [{ label: tool.label, routeIndex: null, profile: null, colorIndex: 0, body: tool.build!(ctx) }], error: null, raw: false };
  } catch (error) {
    return { requests: [], error: (error as Error).message, raw: false };
  }
}

export function currentBody(toolId: ToolId): { body: unknown; error: string | null; raw: boolean; count: number } {
  const plan = currentPlan(toolId);
  return { body: plan.requests[0]?.body ?? null, error: plan.error, raw: plan.raw, count: plan.requests.length };
}

/** How a matrix of the current inputs would run, for the note under the form. */
export function matrixPlanFor(toolId: ToolId): MatrixPlan | null {
  if (toolId !== "matrix") return null;
  const origins = getPoints("origins").length;
  const destinations = getPoints("destinations").length || origins;
  if (!origins) return null;
  return planMatrix(origins, destinations);
}

// --- Features of one reply ---------------------------------------------------------

/** Legend of the last network view (what the line colours mean). */
export let networkLegend: NetworkLegend | null = null;

function applyNetworkStyle(features: FeatureCollection, data: unknown): NetworkLegend {
  const state = getState();
  const form = { ...fieldDefaults(TOOL_BY_ID.network), ...getForm("network") };
  const meta = ((data as { meta?: NetworkEdgesMeta } | null)?.meta ?? null) as NetworkEdgesMeta | null;
  const compare = !!form.compare_profile_id && !!meta?.compare_profile_id;
  const key = compare ? String(form.compare_by ?? "delta_speed_kph") : String(form.color_by ?? "speed_kph");
  return styleNetworkFeatures(features, key, meta, { onlyAllowed: form.only_allowed === true, lineScale: state.mapStyle.lineScale, lineOpacity: state.mapStyle.lineOpacity });
}

/** Unstyled features of one reply: the generic walk plus what single tools add. */
export function responseFeatures(toolId: ToolId, data: unknown, body: unknown): FeatureCollection {
  if (toolId === "height") return heightFeatures(body, data);
  const features = addTransitConnections(extractFeatures(data), body);
  return toolId === "trip" ? tripFeatures(features, body, data) : features;
}

function featuresFor(tool: ToolDef, data: unknown, body: unknown, runIndex: number, runCount: number): FeatureCollection {
  if (tool.id === "network") {
    const features = extractFeatures(data);
    networkLegend = applyNetworkStyle(features, data);
    return features;
  }
  if (tool.id === "h3_network" || tool.id === "h3_aggregate") return cellFeatures(data);
  if (tool.id === "location_allocation") return sitingFeatures(data, body);
  const styled = styleFeatures(responseFeatures(tool.id, data, body), { tool: tool.id, runIndex, runCount, mapStyle: getState().mapStyle });
  return styled.features.length ? styled : synthesizeFeatures(tool.id, data);
}

function mergeRunFeatures(runs: RunRecord[]): FeatureCollection {
  const features: Feature[] = [];
  runs.forEach((run, runIndex) => {
    for (const feature of run.features.features) {
      features.push({ ...feature, id: features.length, properties: { ...feature.properties, _run: runIndex, _run_label: run.label } });
    }
  });
  return { type: "FeatureCollection", features };
}

const base = { _width: 1, _opacity: 1, _radius: 5, _dash: 0, _fill: 0, _sort: 0 };

/** H3 cells of a GeoJSON reply, shaded by the first count-like property. */
function cellFeatures(data: unknown): FeatureCollection {
  const collection = data as FeatureCollection | null;
  if (!collection || !Array.isArray(collection.features)) return EMPTY;
  const key = ["weight", "count", "length_m", "edge_count", "node_count"].find((candidate) => collection.features.some((feature) => typeof feature.properties?.[candidate] === "number"));
  const values = key ? collection.features.map((feature) => Number(feature.properties[key] ?? 0)) : [];
  const max = Math.max(1e-9, ...values);
  // Square root spreads the low end, where most cells of a count sit.
  const features = collection.features.map((feature, index) => ({
    ...feature,
    id: index,
    properties: { ...feature.properties, ...base, _kind: "cells", _synthetic: true, _color: ramp(key ? Math.sqrt(values[index] / max) : 0.5), _t: key ? Math.sqrt(values[index] / max) : 0.5, _fill: 0.55, _width: 0.5, _value_key: key ?? null },
  }));
  return { type: "FeatureCollection", features };
}

/** Sites and allocation lines of a location-allocation reply. */
function sitingFeatures(data: unknown, body: unknown): FeatureCollection {
  const result = (data as { result?: Record<string, unknown> } | null)?.result;
  if (!result) return EMPTY;
  const features: Feature[] = [];
  const request = (body as { request?: { demand?: { points?: { id: string; lon: number; lat: number }[] } } } | null)?.request;
  const demand = request?.demand?.points ?? [];
  const sites = new Map<number, { lon: number; lat: number; index: number }>();
  const placed = (result.sites ?? []) as { candidate: number; id: string; lon: number; lat: number }[];
  placed.forEach((site, index) => sites.set(site.candidate, { lon: site.lon, lat: site.lat, index }));
  const solution = (result.solution ?? {}) as { allocation?: Record<string, unknown>[]; facilities?: Record<string, unknown>[] };
  for (const row of solution.allocation ?? []) {
    const from = demand[Number(row.demand)];
    const to = typeof row.facility === "number" ? sites.get(row.facility) : undefined;
    if (!from || !to) continue;
    features.push({
      type: "Feature",
      id: features.length,
      geometry: { type: "LineString", coordinates: [[from.lon, from.lat], [to.lon, to.lat]] },
      properties: { demand: from.id, site: to.index + 1, weight: row.weight, time_s: row.time_s, distance_m: row.distance_m, ...base, _kind: "allocations", _synthetic: true, _color: routeColor(to.index), _ci: to.index, _width: 1.5, _opacity: 0.75, _row: to.index },
    });
  }
  placed.forEach((site, index) => {
    const facility = (solution.facilities ?? []).find((entry) => entry.candidate === site.candidate) ?? {};
    features.push({
      type: "Feature",
      id: features.length,
      geometry: { type: "Point", coordinates: [site.lon, site.lat] },
      properties: { site: index + 1, id: site.id, ...scalarOnly(facility), ...base, _kind: "sites", _synthetic: true, _color: routeColor(index), _ci: index, _label: String(index + 1) },
    });
  });
  return { type: "FeatureCollection", features };
}

/**
 * Draws results that carry no geometry (matrix cells, accessibility rows)
 * as straight lines or graded points between the input points.
 */
function synthesizeFeatures(toolId: ToolId, response: unknown): FeatureCollection {
  const result = (response as { result?: Record<string, unknown> } | null)?.result;
  if (!result) return EMPTY;
  const lookup = new Map<string, { lon: number; lat: number }>();
  for (const slot of ["origins", "destinations"]) for (const point of getPoints(slot)) lookup.set(point.id, point);
  const features: Feature[] = [];
  if (toolId === "matrix" && Array.isArray(result.cells)) {
    const cells = result.cells as Record<string, unknown>[];
    if (cells.length > 4000) return EMPTY;
    const times = cells.map((cell) => (typeof cell.total_travel_time_s === "number" ? cell.total_travel_time_s : NaN)).filter(Number.isFinite);
    const min = Math.min(...times);
    const span = Math.max(...times) - min || 1;
    cells.forEach((cell, index) => {
      const origin = lookup.get(String(cell.origin_id));
      const destination = lookup.get(String(cell.destination_id));
      if (!origin || !destination) return;
      const ok = typeof cell.total_travel_time_s === "number";
      features.push({
        type: "Feature",
        id: index,
        geometry: { type: "LineString", coordinates: [[origin.lon, origin.lat], [destination.lon, destination.lat]] },
        properties: { ...scalarOnly(cell), ...base, _kind: "cells", _synthetic: true, _color: ok ? ramp(((cell.total_travel_time_s as number) - min) / span) : PALETTE.grey, ...(ok ? { _t: ((cell.total_travel_time_s as number) - min) / span } : {}), _width: 2, _opacity: 0.8, _radius: 4, _dash: ok ? 0 : 1 },
      });
    });
  } else if (toolId === "accessibility" && Array.isArray(result.rows)) {
    const rows = result.rows as Record<string, unknown>[];
    const counts = rows.map(countOf);
    const max = Math.max(1, ...counts);
    rows.forEach((row, index) => {
      const origin = lookup.get(String(row.origin_id));
      if (!origin) return;
      features.push({
        type: "Feature",
        id: index,
        geometry: { type: "Point", coordinates: [origin.lon, origin.lat] },
        properties: { ...scalarOnly(row), ...thresholdCounts(row), ...base, _kind: "rows", _synthetic: true, _color: ramp(0.3 + 0.7 * (counts[index] / max)), _t: 0.3 + 0.7 * (counts[index] / max), _opacity: 0.9, _radius: 6 + 10 * (counts[index] / max) },
      });
    });
  }
  return { type: "FeatureCollection", features };
}

function countOf(row: Record<string, unknown>): number {
  const counts = row.counts_within_threshold_s;
  let max = 0;
  if (typeof counts === "object" && counts !== null) {
    for (const value of Object.values(counts as Record<string, unknown>)) if (typeof value === "number" && value > max) max = value;
  }
  return max;
}

function scalarOnly(object: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(object)) if (value === null || typeof value !== "object") out[key] = value;
  return out;
}

function thresholdCounts(row: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const counts = row.counts_within_threshold_s;
  if (typeof counts === "object" && counts !== null) {
    for (const [key, value] of Object.entries(counts as Record<string, unknown>)) out[`within_${key}_s`] = value;
  }
  return out;
}

// --- Running ----------------------------------------------------------------------

let activeController: AbortController | null = null;
let runSequence = 0;

export interface RunOptions {
  /** Fit the map to the result (the Run button). */
  fit?: boolean;
  /** Started by live updating: never fits, never switches tabs. */
  live?: boolean;
}

/** Formats the tools ask the engine for. Cell and siting replies carry their geometry only as GeoJSON. */
function formatFor(tool: ToolDef): ResponseFormat {
  if (tool.id === "h3_network" || tool.id === "h3_aggregate") return "geojson";
  return getState().format;
}

function pathFor(tool: ToolDef, body: unknown): { method: string; path: string; body: unknown } {
  const path = requestPath(tool, formatFor(tool));
  if (tool.method === "GET") {
    const query = new URLSearchParams();
    for (const [key, value] of Object.entries((body ?? {}) as Record<string, unknown>)) if (value !== undefined && value !== null && value !== "") query.set(key, String(value));
    const text = query.toString();
    return { method: "GET", path: text ? `${path}${path.includes("?") ? "&" : "?"}${text}` : path, body: undefined };
  }
  return { method: "POST", path, body };
}

function failureRecord(toolId: ToolId, path: string, message: string, problem?: JobProblem): ResultRecord {
  return { tool: toolId, path, runs: [], features: EMPTY, wallMs: 0, error: message, problem, live: false };
}

/** Runs the tool on its current inputs and stores the result for the map and panels. */
export async function runTool(toolId: ToolId, options: RunOptions = {}): Promise<void> {
  const tool = TOOL_BY_ID[toolId];
  const plan = currentPlan(toolId);
  const path = requestPath(tool, formatFor(tool));
  liveSignature = planSignature(toolId, plan);
  // A live update still waiting to start would only repeat this run.
  if (liveTimer !== null) {
    clearTimeout(liveTimer);
    liveTimer = null;
  }
  if (plan.error || !plan.requests.length) {
    if (!options.live) setState({ result: failureRecord(toolId, path, plan.error ?? "There is nothing to run yet."), selectedRun: null, resultsOpen: true });
    return;
  }
  activeController?.abort();
  const controller = new AbortController();
  activeController = controller;
  const sequence = ++runSequence;
  setState({ running: true, runProgress: null });
  const started = performance.now();
  const onProgress = (progress: Progress) => {
    if (sequence === runSequence) setState({ runProgress: { message: progress.message || progress.stage, percent: progress.percent } });
  };
  try {
    let record: ResultRecord;
    if (toolId === "traffic") record = await runTraffic(tool, plan.requests[0]);
    else if (toolId === "vrp") record = await runVrp(tool, plan.requests[0], controller.signal, onProgress);
    else if (toolId === "simulation") record = await runSimulation(tool, plan.requests[0], controller.signal, onProgress);
    else if (toolId === "matrix" && !plan.raw && matrixPlanFor(toolId)?.streamed) record = await runStreamedMatrix(tool, plan.requests[0], matrixPlanFor(toolId)!, controller.signal, onProgress);
    else record = await runRequests(tool, plan, controller.signal, onProgress);
    if (controller.signal.aborted) return;
    record.wallMs = performance.now() - started;
    record.live = !!options.live;
    const previous = getState();
    let resultsTab = previous.resultsTab;
    const allFailed = record.runs.length > 0 && record.runs.every((run) => run.error);
    if (toolId === "directions" || toolId === "transit_directions") resultsTab = resultsTab === "summary" ? "steps" : resultsTab;
    else if (resultsTab === "steps") resultsTab = "summary";
    setState({
      result: allFailed ? { ...record, error: record.runs[0].error, problem: record.problem ?? explainRunError(record.runs[0].error ?? "") ?? undefined } : record,
      selectedRun: previous.selectedRun !== null && previous.selectedRun < record.runs.length ? previous.selectedRun : null,
      resultsTab,
      resultsOpen: options.live ? previous.resultsOpen : true,
    });
    if (options.fit && record.features.features.length) requestFit();
  } catch (error) {
    if (controller.signal.aborted || (error instanceof EngineFailure && error.kind === "cancelled")) return;
    const problem = describeFailure(error, "analysis", { cells: matrixPlanFor(toolId)?.cells });
    setState({ result: failureRecord(toolId, path, problem.title, problem), selectedRun: null, resultsOpen: true });
  } finally {
    if (sequence === runSequence) {
      activeController = null;
      setState({ running: false, runProgress: null });
    }
  }
}

export function abortRun(): void {
  activeController?.abort();
}

function runRecord(tool: ToolDef, request: PlannedRequest, reply: EngineReply | null, error: string | undefined, count: number): RunRecord {
  return {
    label: request.label,
    routeIndex: request.routeIndex,
    profile: request.profile,
    colorIndex: request.colorIndex,
    requestBody: request.body,
    response: reply?.data ?? null,
    engineMs: reply?.engineMs ?? 0,
    bytes: reply?.bytes ?? 0,
    features: reply && !error ? featuresFor(tool, reply.data, request.body, request.colorIndex, count) : EMPTY,
    error,
  };
}

async function runRequests(tool: ToolDef, plan: Plan, signal: AbortSignal, onProgress: (progress: Progress) => void): Promise<ResultRecord> {
  const path = requestPath(tool, formatFor(tool));
  const count = plan.requests.length;
  const one = async (request: PlannedRequest): Promise<RunRecord> => {
    const target = pathFor(tool, request.body);
    try {
      // A request that splits along its origins or pairs is shared among the workers that hold the dataset.
      const reply = isHeavy(tool)
        ? await engine().callSplit(target.method, target.path, target.body, { signal, onProgress, heavy: true })
        : await engine().call(target.method, target.path, target.body, { signal, onProgress });
      return runRecord(tool, request, reply, undefined, count);
    } catch (error) {
      if (error instanceof EngineError) return { ...runRecord(tool, request, null, error.message, count), response: error.body };
      throw error;
    }
  };
  let runs: RunRecord[];
  if (count === 1) {
    runs = [await one(plan.requests[0])];
  } else {
    // Several routes: every worker that holds the dataset takes a share.
    const targets = plan.requests.map((request) => pathFor(tool, request.body));
    const settled = await Promise.allSettled([engine().callAll(targets as { method: string; path: string; body: unknown }[], { signal, onProgress })]);
    if (settled[0].status === "fulfilled") {
      runs = settled[0].value.map((reply, index) => runRecord(tool, plan.requests[index], reply, undefined, count));
    } else {
      if (!(settled[0].reason instanceof EngineError)) throw settled[0].reason;
      // One of them was refused: run them singly so each reports its own outcome.
      runs = [];
      for (const request of plan.requests) runs.push(await one(request));
    }
  }
  return { tool: tool.id, path, runs, features: mergeRunFeatures(runs), wallMs: 0, live: false };
}

async function runStreamedMatrix(tool: ToolDef, request: PlannedRequest, plan: MatrixPlan, signal: AbortSignal, onProgress: (progress: Progress) => void): Promise<ResultRecord> {
  const fileName = `matrix-${new Date().toISOString().replace(/[-:]/g, "").slice(0, 15)}.csv`;
  const reply = await engine().matrixToFile<{ file_name: string; bytes: number; cells: number; succeeded: number; failed: number; preview: Record<string, unknown>[] }>(request.body, plan.rowsPerChunk, fileName, {
    signal,
    onProgress,
  });
  const data = reply.data;
  const response = {
    result: {
      summary: { cells: data.cells, succeeded: data.succeeded, failed: data.failed, parts: plan.chunks, workers: reply.parts, file: data.file_name },
      cells: data.preview,
    },
  };
  const run: RunRecord = { label: tool.label, routeIndex: null, profile: null, colorIndex: 0, requestBody: request.body, response, engineMs: reply.engineMs, bytes: data.bytes, features: EMPTY };
  return { tool: tool.id, path: tool.path, runs: [run], features: EMPTY, wallMs: 0, file: { name: data.file_name, bytes: data.bytes, rows: data.cells }, live: false };
}

// --- Live traffic ------------------------------------------------------------------------

/**
 * Live traffic is state in the memory of an engine worker, so the updates
 * go to every worker that holds the dataset, and are kept for workers that
 * start later.
 */
async function runTraffic(tool: ToolDef, request: PlannedRequest): Promise<ResultRecord> {
  const body = request.body as { replace?: boolean };
  const reply = await engine().broadcast<Record<string, unknown>>("POST", tool.path, body, { replay: "keep", reset: body.replace === true });
  const report = reply.data;
  const unmatched = Array.isArray(report.unmatched_feature_ids) ? (report.unmatched_feature_ids as number[]) : [];
  const response = {
    result: {
      summary: { ...scalarOnly(report), ...(unmatched.length ? { ways_not_in_the_dataset: unmatched.join(", ") } : {}) },
    },
  };
  setState((prev) => ({ trafficRevision: prev.trafficRevision + 1 }));
  const run: RunRecord = { label: tool.label, routeIndex: null, profile: null, colorIndex: 0, requestBody: request.body, response, engineMs: reply.engineMs, bytes: reply.bytes, features: EMPTY };
  return { tool: tool.id, path: tool.path, runs: [run], features: EMPTY, wallMs: 0, live: false };
}

// --- Vehicle routing ------------------------------------------------------------------

interface VrpStop {
  type: string;
  id: string;
  location?: [number, number];
  arrival_s: number;
  departure_s: number;
  waiting_s: number;
  [key: string]: unknown;
}

interface VrpRoute {
  vehicle: string;
  vehicle_type: string;
  stops: VrpStop[];
  distance_m: number;
  duration_s: number;
  start_s: number;
  end_s: number;
  stop_count: number;
  money?: number;
  cost: number;
  geometry?: [number, number][];
}

interface VrpReply {
  result: {
    feasible: boolean;
    summary: Record<string, unknown>;
    routes: VrpRoute[];
    unassigned: { id: string; reason: unknown; [key: string]: unknown }[];
    stats: Record<string, unknown>;
    objective: Record<string, unknown>;
    warnings: string[];
    matrices: unknown[];
    timings: Record<string, unknown>;
    [key: string]: unknown;
  };
}

async function runVrp(tool: ToolDef, request: PlannedRequest, signal: AbortSignal, onProgress: (progress: Progress) => void): Promise<ResultRecord> {
  const file = (request.body as { instance?: unknown }).instance;
  // A benchmark file needs no dataset: it is solved on the distances it defines.
  const reply = file ? await engine().op<VrpReply>("vrp_instance_solve", file, { signal, onProgress }) : await engine().call<VrpReply>("POST", "/v1/vrp", request.body, { signal, onProgress, heavy: true });
  // The plan members are at the top level of the result.
  const plan = reply.data.result;
  const extra = reply.data as unknown as { sol?: string; csv?: string; vroom?: unknown };
  lastPlan = { result: plan, requestBody: request.body, files: file ? { sol: extra.sol, csv: extra.csv, vroom: extra.vroom } : {} };
  const features: Feature[] = [];
  plan.routes.forEach((route, routeIndex) => {
    if (route.geometry && route.geometry.length > 1) {
      features.push({
        type: "Feature",
        id: features.length,
        geometry: { type: "LineString", coordinates: route.geometry },
        properties: { ...base, _kind: "routes", _synthetic: true, _color: routeColor(routeIndex), _ci: routeIndex, _width: 4, _opacity: 0.9, _sort: routeIndex, vehicle: route.vehicle, _row: routeIndex },
      });
    }
    let order = 0;
    for (const stop of route.stops) {
      if (stop.type === "start" || stop.type === "end" || !stop.location) continue;
      order += 1;
      features.push({
        type: "Feature",
        id: features.length,
        geometry: { type: "Point", coordinates: stop.location },
        properties: {
          ...base,
          _kind: "trip_stops",
          _synthetic: true,
          _color: routeColor(routeIndex),
          _ci: routeIndex,
          _label: String(order),
          vehicle: route.vehicle,
          stop: stop.id,
          activity: stop.type,
          arrival_s: stop.arrival_s,
          departure_s: stop.departure_s,
          waiting_s: stop.waiting_s,
          _row: routeIndex,
        },
      });
    }
  });
  const collection: FeatureCollection = { type: "FeatureCollection", features };
  const response = {
    result: {
      summary: { feasible: plan.feasible, ...scalarOnly(plan.summary ?? {}) },
      routes: plan.routes.map((route) => ({
        vehicle: route.vehicle,
        stops: route.stop_count,
        distance_m: route.distance_m,
        duration_s: route.duration_s,
        start_s: route.start_s,
        end_s: route.end_s,
        ...(route.money !== undefined ? { money: route.money } : {}),
        cost: route.cost,
        order: route.stops.map((stop) => stop.id).join(" → "),
      })),
      unassigned: plan.unassigned,
      warnings: reply.data.result.warnings,
      objective: reply.data.result.objective,
      matrices: reply.data.result.matrices,
      timings: reply.data.result.timings,
      stats: plan.stats,
    },
  };
  const run: RunRecord = { label: tool.label, routeIndex: null, profile: null, colorIndex: 0, requestBody: request.body, response, engineMs: reply.engineMs, bytes: reply.bytes, features: collection };
  return { tool: tool.id, path: tool.path, runs: [run], features: mergeRunFeatures([run]), wallMs: 0, live: false };
}

// --- Simulation -------------------------------------------------------------------------

let simulationFrames: SimulationFrame[] = [];
let playTimer: ReturnType<typeof setInterval> | null = null;


function frameFeatures(frame: SimulationFrame, fleets: string[]): FeatureCollection {
  const features: Feature[] = [];
  const agents = frame.agents;
  for (let index = 0; index < agents.id.length; index++) {
    features.push({
      type: "Feature",
      id: index,
      geometry: { type: "Point", coordinates: [agents.lon[index], agents.lat[index]] },
      properties: { id: agents.id[index], fleet: agents.fleet[index], speed_kph: Math.round(agents.speed_mps[index] * 3.6), _color: routeColor(Math.max(0, fleets.indexOf(agents.fleet[index])) + 1) },
    });
  }
  return { type: "FeatureCollection", features };
}

function simulationFleets(): string[] {
  const seen: string[] = [];
  for (const frame of simulationFrames) for (const fleet of frame.agents.fleet) if (!seen.includes(fleet)) seen.push(fleet);
  return seen;
}

/** Shows one recorded moment of the simulation on the map. */
export function showSimulationFrame(index: number): void {
  if (!simulationFrames.length) return;
  const clamped = Math.max(0, Math.min(index, simulationFrames.length - 1));
  const frame = simulationFrames[clamped];
  setState((prev) => ({ simulation: { ...prev.simulation, frameIndex: clamped, timeS: frame.t, agents: frameFeatures(frame, simulationFleets()) } }));
}

export function playSimulation(playing: boolean): void {
  if (playTimer) clearInterval(playTimer);
  playTimer = null;
  setState((prev) => ({ simulation: { ...prev.simulation, playing } }));
  if (!playing) return;
  playTimer = setInterval(() => {
    const view = getState().simulation;
    if (!view.playing || !simulationFrames.length) return;
    showSimulationFrame(view.frameIndex + 1 >= simulationFrames.length ? 0 : view.frameIndex + 1);
  }, 120);
}

async function runSimulation(tool: ToolDef, request: PlannedRequest, signal: AbortSignal, onProgress: (progress: Progress) => void): Promise<ResultRecord> {
  playSimulation(false);
  simulationFrames = [];
  onProgress({ stage: "Simulation", message: "Simulating", percent: null, memoryBytes: 0 });
  // The simulation lives in the worker that ran it, so everything about it goes to the same one.
  const created = await engine().call<{ simulation_id: string }>("POST", "/v1/simulation", request.body, { signal, onProgress });
  const id = encodeURIComponent(created.data.simulation_id);
  const info = await engine().call<SimulationInfo>("GET", `/v1/simulation/${id}`, undefined, { signal });
  const frames = await engine().call<SimulationFramesResponse>("GET", `/v1/simulation/${id}/frames?start_s=0&max_agents=3000`, undefined, { signal });
  simulationFrames = frames.data.frames ?? [];
  let edges: FeatureCollection = EMPTY;
  try {
    const edgeReply = await engine().call("GET", `/v1/simulation/${id}/edges?mode=summary&min_traversals=2&format=geojson`, undefined, { signal });
    edges = styleSimulationEdges(extractFeatures(edgeReply.data));
  } catch {
    edges = EMPTY;
  }
  await engine().call("DELETE", `/v1/simulation/${id}`).catch(() => undefined);
  setState((prev) => ({ simulation: { ...prev.simulation, id: created.data.simulation_id, frameIndex: 0, frameCount: simulationFrames.length, playing: false, timeS: 0, agents: null, edges } }));
  if (simulationFrames.length) {
    showSimulationFrame(0);
    playSimulation(true);
  }
  const status = info.data.status;
  const response = {
    result: {
      summary: {
        state: status.state,
        simulated_s: status.sim_time_s,
        agents: status.agents_total,
        arrived: status.agents_arrived,
        still_travelling: status.agents_active,
        not_departed: status.agents_pending,
        failed: status.agents_failed,
        moments_recorded: simulationFrames.length,
      },
      fleets: status.fleets,
    },
    simulation: info.data,
  };
  const run: RunRecord = { label: tool.label, routeIndex: null, profile: null, colorIndex: 0, requestBody: request.body, response, engineMs: created.engineMs, bytes: frames.bytes, features: edges, error: info.data.error };
  return { tool: tool.id, path: tool.path, runs: [run], features: mergeRunFeatures([run]), wallMs: 0, live: false };
}

function styleSimulationEdges(collection: FeatureCollection): FeatureCollection {
  const values = collection.features.map((feature) => Number(feature.properties.traversals ?? feature.properties.mean_occupancy ?? 0));
  const max = Math.max(1, ...values);
  return {
    type: "FeatureCollection",
    features: collection.features.map((feature, index) => {
      const share = Math.sqrt(values[index] / max);
      return { ...feature, properties: { ...scalarOnly(feature.properties), ...base, _kind: "edges", _synthetic: true, _color: ramp(share), _t: share, _width: 1 + 4 * share, _opacity: 0.85, _sort: values[index] } };
    }),
  };
}

/**
 * Says what a refused request means and what to change. The engine's messages
 * name request fields; a person placing points on a map needs the cause.
 */
export function explainRunError(message: string): JobProblem | null {
  const snap = /point '([^']+)' has no traversable candidate node or edge within ([\d.]+) m/.exec(message);
  if (snap) {
    const who = snap[1] === "o" ? "The start point" : snap[1] === "d" ? "The end point" : `Point ${snap[1]}`;
    return {
      kind: "error",
      title: `${who} is more than ${fmtNumber(Number(snap[2]))} m from any road this travel profile can use.`,
      remedies: ["Move the point closer to a road inside the imported area.", "Raise the search distance under Snapping.", "Try another travel profile; some roads are closed to this one."],
      detail: message,
    };
  }
  if (/no route found|no path|unreachable|disconnected/i.test(message)) {
    return {
      kind: "error",
      title: "No route connects these points for this travel profile.",
      remedies: ["Move a point; it may sit on a road that is cut off from the rest of the network.", "Under Connectivity, allow routing between separate parts of the network.", "Try another travel profile."],
      detail: message,
    };
  }
  if (/no (itinerary|journey|trip)|outside.*service|no service/i.test(message)) {
    return {
      kind: "error",
      title: "No public transport trip was found for this time.",
      remedies: ["Choose a departure inside the days the timetable was imported for.", "Raise the walking limits under Street access."],
      detail: message,
    };
  }
  return null;
}

// --- Restyle, live updating, export ------------------------------------------------------

/** Applies the current map style to the stored result without new requests. */
export function restyleResult(): void {
  const result = getState().result;
  if (!result) return;
  const tool = TOOL_BY_ID[result.tool];
  const runs = result.runs.map((run) => {
    if (run.error) return run;
    if (run.features.features.some((feature) => feature.properties._synthetic)) return { ...run, features: recolor(run.features) };
    return { ...run, features: featuresFor(tool, run.response, run.requestBody, run.colorIndex, result.runs.length) };
  });
  setState((prev) => ({
    result: { ...result, runs, features: mergeRunFeatures(runs) },
    simulation: { ...prev.simulation, edges: prev.simulation.edges ? recolor(prev.simulation.edges) : null },
  }));
}

/** Features drawn by this file carry their place on a ramp (`_t`) or their series (`_ci`), so they can take the colours of another map background. */
function recolor(collection: FeatureCollection): FeatureCollection {
  return {
    ...collection,
    features: collection.features.map((feature) => {
      const { _t, _ci } = feature.properties;
      if (typeof _t === "number") return { ...feature, properties: { ...feature.properties, _color: ramp(_t) } };
      if (typeof _ci === "number") return { ...feature, properties: { ...feature.properties, _color: routeColor(_ci) } };
      return feature;
    }),
  };
}

let liveTimer: ReturnType<typeof setTimeout> | null = null;
let liveSignature = "";
let lastInputs: unknown[] = [];

function planSignature(toolId: ToolId, plan: Plan): string {
  return `${toolId}|${plan.error ?? ""}|${JSON.stringify(plan.requests.map((request) => request.body))}`;
}

/**
 * Runs quick tools again whenever their request changes (a point dragged,
 * an option edited), a short moment after the last change.
 */
export function startLiveRunner(delayMs = 100): () => void {
  return subscribe(() => {
    const state = getState();
    const tool = TOOL_BY_ID[state.tool];
    if (!tool) return;
    const inputs = [state.tool, state.live, state.routes, state.points, state.form[state.tool], state.raw[state.tool], state.profileId, state.feedId, state.service, state.compareProfiles, tool.input === "viewport" ? state.viewport : null];
    if (inputs.length === lastInputs.length && inputs.every((value, index) => value === lastInputs[index])) return;
    lastInputs = inputs;
    if (!state.live || !tool.live || !state.service) return;
    const plan = currentPlan(state.tool);
    if (plan.error || !plan.requests.length) return;
    if (planSignature(state.tool, plan) === liveSignature) return;
    if (liveTimer !== null) clearTimeout(liveTimer);
    liveTimer = setTimeout(() => {
      liveTimer = null;
      void runTool(state.tool, { live: true });
    }, delayMs);
  });
}

export function mapGeojson(): FeatureCollection | null {
  const result = getState().result;
  return result ? cleanFeatures(result.features) : null;
}

/** The reply to save: the single one, or one entry per route. */
export function exportResponse(result: ResultRecord): unknown {
  if (result.runs.length === 1) return result.runs[0].response;
  return result.runs.map((run) => ({ route: run.label, request: run.requestBody, response: run.response, error: run.error ?? null }));
}

export function exportRequest(result: ResultRecord): unknown {
  if (result.runs.length === 1) return result.runs[0].requestBody;
  return result.runs.map((run) => run.requestBody);
}

/** Analyses the engine writes a run report for. */
const REPORT_KINDS = new Set(["route", "directions", "route_batch", "od", "matrix", "accessibility", "location_allocation", "vrp", "service_area", "service_area_sequence", "betweenness", "scenario_batch", "simulation", "trip"]);
/** Analyses whose result the engine writes as GeoPackage, Parquet or CSV. */
const TABLE_KINDS = new Set(["route", "od", "matrix", "service_area", "service_area_sequence", "betweenness"]);

export function canReport(result: ResultRecord): boolean {
  return REPORT_KINDS.has(result.tool) && result.runs.length > 0 && !result.error;
}

export function canExportTable(result: ResultRecord): boolean {
  return TABLE_KINDS.has(result.tool) && result.runs.length === 1 && !result.error && !result.file;
}

function inner(value: unknown, key: "request" | "result"): unknown {
  return value && typeof value === "object" && key in (value as Record<string, unknown>) ? (value as Record<string, unknown>)[key] : value;
}

/** The run report of the shown result, rendered by the engine (`crates/report`). */
export async function runReport(): Promise<{ run_id: string; markdown: string; html: string } | null> {
  const state = getState();
  const result = state.result;
  const service = state.service;
  if (!result || !service || !canReport(result)) return null;
  const run = result.runs[state.selectedRun ?? 0] ?? result.runs[0];
  const profileId = run.profile ?? state.profileId ?? service.default_profile_id;
  const profile = service.loaded_profiles.find((entry) => entry.profile_id === profileId) ?? service.loaded_profiles[0];
  if (!profile) return null;
  const reply = await engine().op<{ run_id: string; markdown: string; html: string }>("report", {
    kind: result.tool,
    dataset_id: service.dataset.dataset_id,
    profile_path: profile.source_path,
    request: run.requestBody ?? {},
    result: inner(run.response, "result") ?? {},
    engine: service.engine.route_engine,
    acceleration: service.engine.acceleration,
  });
  return reply.data;
}

/** Writes the shown result as a file of the given extension (`gpkg`, `parquet`, `csv`) and returns its name under exports. */
export async function exportTable(extension: string, base: string): Promise<string | null> {
  const result = getState().result;
  if (!result || !canExportTable(result)) return null;
  const run = result.runs[0];
  const fileName = `${base}.${extension}`;
  await engine().op("export_result", { kind: result.tool, file_name: fileName, request: inner(run.requestBody, "request"), result: inner(run.response, "result") });
  return fileName;
}

/** The analyses that have a table endpoint under `/v1/arrow`. */
const ARROW_PATH: Partial<Record<ToolId, string>> = {
  matrix: "/v1/arrow/matrix",
  od: "/v1/arrow/od",
  service_area: "/v1/arrow/service-area",
  accessibility: "/v1/arrow/accessibility",
  locate: "/v1/arrow/snap",
  route: "/v1/arrow/routes",
  directions: "/v1/arrow/routes",
};

export function canExportArrow(result: ResultRecord): boolean {
  return ARROW_PATH[result.tool] !== undefined && result.runs.length > 0 && !result.error;
}

type LonLat = { lon: number; lat: number };

/** The body the table endpoint of the shown result takes; null when the request has nothing to tabulate. */
export function arrowRequest(result: ResultRecord): { path: string; body: unknown } | null {
  const path = ARROW_PATH[result.tool];
  const first = result.runs[0]?.requestBody as { profile_id?: string; engine_mode?: string; request?: Record<string, unknown> } | undefined;
  if (!path || !first?.request) return null;
  const profile = first.profile_id ? { profile_id: first.profile_id } : {};
  if (result.tool === "matrix") {
    type Side = { points?: LonLat[]; snap?: { max_distance_m?: number } } | LonLat[];
    const pointsOf = (side: Side | undefined) => (Array.isArray(side) ? side : (side?.points ?? [])).map((point) => [point.lon, point.lat]);
    const origins = pointsOf(first.request.origins as Side);
    const destinations = pointsOf(first.request.destinations as Side);
    if (!origins.length || !destinations.length) return null;
    const side = first.request.origins as Side;
    const snap = Array.isArray(side) ? undefined : side?.snap?.max_distance_m;
    return { path: `${path}?layout=long`, body: { ...profile, request: { origins, destinations, ...(snap !== undefined ? { snap_max_distance_m: snap } : {}), metrics: ["travel_time_s", "distance_m"] } } };
  }
  if (result.tool === "locate") {
    const points = ((first.request.points as LonLat[] | undefined) ?? []).map((point) => [point.lon, point.lat]);
    if (!points.length) return null;
    const snap = (first.request.snap as { max_distance_m?: number } | undefined)?.max_distance_m;
    return { path, body: { ...profile, request: { points, ...(snap !== undefined ? { snap_max_distance_m: snap } : {}), ...(first.request.direction ? { direction: first.request.direction } : {}) } } };
  }
  if (result.tool === "route" || result.tool === "directions") {
    // One row per route shown: the table endpoint routes the pairs again without the options that shape a single route.
    const pairs: number[][] = [];
    for (const run of result.runs) {
      const request = (run.requestBody as { request?: { origin?: LonLat; destination?: LonLat } } | undefined)?.request;
      if (request?.origin && request.destination) pairs.push([request.origin.lon, request.origin.lat, request.destination.lon, request.destination.lat]);
    }
    if (!pairs.length) return null;
    const snap = (first.request.snap as { max_distance_m?: number } | undefined)?.max_distance_m;
    return { path, body: { ...profile, request: { pairs, ...(snap !== undefined ? { snap_max_distance_m: snap } : {}), geometry: "polyline" } } };
  }
  // OD pairs, service areas and accessibility take the request of the analysis as it is.
  return { path, body: first };
}

/** The shown result as an Arrow stream, a Parquet file or CSV, from the table endpoints under `/v1/arrow`. */
export async function arrowTable(format: "arrow" | "parquet" | "csv"): Promise<ArrayBuffer | null> {
  const result = getState().result;
  if (!result || !canExportArrow(result)) return null;
  const target = arrowRequest(result);
  if (!target) return null;
  const reply = await engine().call("POST", `${target.path}${target.path.includes("?") ? "&" : "?"}format=${format}`, target.body, { heavy: true });
  return reply.raw;
}

// --- Vehicle routing plans in other formats ---------------------------------------------

/** The last plan as the engine returned it, and the files a benchmark problem came with. */
let lastPlan: { result: unknown; requestBody: unknown; files: { sol?: string; csv?: string; vroom?: unknown } } | null = null;

export type PlanFormat = "vroom" | "csv" | "sol" | "geojson";

/** The shown vehicle routing plan in another format: text for `csv` and `sol`, JSON text otherwise. */
export async function planExport(format: PlanFormat): Promise<string | null> {
  const result = getState().result;
  if (!result || result.tool !== "vrp" || !lastPlan || result.runs[0]?.requestBody !== lastPlan.requestBody) return null;
  if (format === "sol") {
    if (lastPlan.files.sol !== undefined) return lastPlan.files.sol;
    // The numbering of a .sol file comes from the problem, which only the solver has: it runs again.
    const reply = await engine().call("POST", "/v1/vrp?format=sol", lastPlan.requestBody, { heavy: true });
    return new TextDecoder().decode(reply.raw);
  }
  const reply = await engine().op<{ json?: unknown; text?: string }>("vrp_plan_export", { result: lastPlan.result, format });
  return reply.data.text ?? JSON.stringify(reply.data.json, null, 2);
}

/** The engine's own GeoJSON for the last requests, when the tool offers one. */
export async function engineGeojson(): Promise<string | null> {
  const result = getState().result;
  if (!result || !result.runs.length) return null;
  const tool = TOOL_BY_ID[result.tool];
  if (!tool.supportsGeojson || tool.method !== "POST") return null;
  const replies = await engine().callAll(result.runs.map((run) => ({ method: "POST", path: `${tool.path}?format=geojson`, body: run.requestBody })));
  if (replies.length === 1) return JSON.stringify(replies[0].data);
  const merged: FeatureCollection = { type: "FeatureCollection", features: [] };
  replies.forEach((reply, index) => {
    for (const feature of (reply.data as FeatureCollection | null)?.features ?? []) merged.features.push({ ...feature, properties: { ...(feature.properties ?? {}), route: result.runs[index].label } });
  });
  return JSON.stringify(merged);
}
