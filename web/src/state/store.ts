import { useSyncExternalStore } from "react";
import type { LabeledPoint, ServiceInfo, SimulationStatus } from "../api/types";
import type { PoolStatus } from "../engine/client";
import type { FatalKind } from "../engine/protocol";
import type { FeatureCollection } from "../geo/features";
import type { TerrainState } from "./terrain";

/**
 * Analyses of the browser app. The first block is shared with the local
 * console (`frontend/`), whose tool definitions this app reuses; the second
 * block is tools only this app has.
 */
export type ToolId =
  | "route"
  | "directions"
  | "locate"
  | "waypoints"
  | "od"
  | "matrix"
  | "accessibility"
  | "service_area"
  | "service_area_sequence"
  | "betweenness"
  | "scenario_batch"
  | "transit_route"
  | "transit_directions"
  | "transit_service_area"
  | "transit_editor"
  | "network"
  | "simulation"
  | "trip"
  | "height"
  | "traffic"
  | "indoor_route"
  | "door_to_door"
  | "cells"
  | "vrp"
  | "location_allocation"
  | "h3_network"
  | "h3_aggregate";

export type Basemap = "positron" | "dark" | "osm";
export type ResponseFormat = "json" | "geojson";
export type Theme = "system" | "light" | "dark";

/** A map-placed input point. `kind` is used by waypoint vias (break/through). */
export interface InputPoint extends LabeledPoint {
  kind?: string;
  weight?: number;
  /** Trip and delivery stops: service time and time window, in seconds. */
  service_s?: number;
  earliest_s?: number;
  latest_s?: number;
  way_id?: number;
  way_name?: string | null;
}

export type RouteEnd = "origin" | "destination";

/** One start/end pair shared by every route-like tool. */
export interface RouteInput {
  id: string;
  origin: InputPoint | null;
  destination: InputPoint | null;
  vias: InputPoint[];
}

export type PolygonPalette = "blue" | "heat" | "green" | "grey" | "single";

/** Styling of result layers; the shared feature styling reads it. */
export interface MapStyle {
  lineScale: number;
  lineOpacity: number;
  lineColor: string | null;
  pointScale: number;
  pointColor: string | null;
  markerScale: number;
  polygonPalette: PolygonPalette;
  polygonColor: string;
  polygonOpacity: number;
  polygonOutline: number;
  networkWidth: number;
  view3d: boolean;
  stationPlatforms: boolean;
  terrainEnabled: boolean;
  terrainSourceId: string | null;
  verticalExaggeration: number;
  pitch: number;
  xray: boolean;
  basemapOpacity: number;
  elevationColor: boolean;
  altitudeSlice: boolean;
  minAltitude: number;
  maxAltitude: number;
  networkTiles: boolean;
}

export const DEFAULT_MAP_STYLE: MapStyle = {
  lineScale: 1,
  lineOpacity: 1,
  lineColor: null,
  pointScale: 1,
  pointColor: null,
  markerScale: 1,
  polygonPalette: "blue",
  polygonColor: "#1F5FBF",
  polygonOpacity: 0.22,
  polygonOutline: 1.5,
  networkWidth: 2,
  view3d: false,
  stationPlatforms: true,
  terrainEnabled: false,
  terrainSourceId: null,
  verticalExaggeration: 3,
  pitch: 60,
  xray: true,
  basemapOpacity: 0.3,
  elevationColor: false,
  altitudeSlice: false,
  minAltitude: -100,
  maxAltitude: 100,
  networkTiles: false,
};

/** One request and its reply. Multi-route tools produce one per route. */
export interface RunRecord {
  label: string;
  routeIndex: number | null;
  profile: string | null;
  colorIndex: number;
  requestBody: unknown;
  response: unknown;
  /** Time inside the engine, ms. */
  engineMs: number;
  /** Size of the reply, bytes. */
  bytes: number;
  features: FeatureCollection;
  error?: string;
}

export interface ResultRecord {
  tool: ToolId;
  path: string;
  runs: RunRecord[];
  /** All run features merged, each tagged with `_run`. */
  features: FeatureCollection;
  wallMs: number;
  /** Set when nothing was sent, or the whole run failed. */
  error?: string;
  /** Why the run failed and what to change, when the engine said so. */
  problem?: JobProblem;
  /** A file in storage holding the full result (large matrices). */
  file?: { name: string; bytes: number; rows: number };
  live: boolean;
  /** A simulation that still runs or is paused; it has no runs yet. */
  underWay?: boolean;
}

/** What went wrong with a job, in words for the person who started it. */
export interface JobProblem {
  kind: FatalKind | "error" | "cancelled" | "too-large";
  /** One sentence: what happened. */
  title: string;
  /** What to change; each is one concrete step. */
  remedies: string[];
  /** The engine's own message, for a report. */
  detail?: string;
}

export interface JobEntry {
  id: number;
  label: string;
  kind: "import" | "analysis" | "load";
  state: "running" | "done" | "failed" | "cancelled";
  stage: string;
  message: string;
  percent: number | null;
  startedAt: number;
  finishedAt: number | null;
  /** The steps of the job in order, when it has several. */
  phases?: string[];
  /** Index of the step that is running. */
  phase?: number;
  /** Memory of the job's worker, shown while it is a relevant share. */
  memoryBytes: number;
  /** The most memory the job's worker held. */
  peakBytes: number;
  ceilingBytes: number;
  problem: JobProblem | null;
  cancellable: boolean;
}

export interface DatasetSummary {
  dataset_id: string;
  label: string;
  source_path: string;
  source_format: string;
  source_size_bytes: number;
  imported_at: string;
  node_count: number | null;
  edge_count: number | null;
  has_acceleration: boolean;
  compiled_profile_ids: string[];
  active: boolean;
}

export interface ProfileFile {
  path: string;
  file_name: string;
  source: string;
  profile_id: string | null;
  label: string | null;
  mode: string | null;
  error: string | null;
  active: boolean;
  is_default: boolean;
}

export interface FeedSummary {
  feed_id: string;
  label: string;
  imported_at: string;
  service_start_date: string;
  service_days: number;
  agency_timezone: string;
  stop_count: number;
  route_count: number;
  trip_count: number;
  timetable?: "patterns";
  loaded: boolean;
}

export interface WorkspaceInfo {
  loaded: boolean;
  active: { dataset_id: string; default_profile: string; profiles: string[]; transit_feeds: string[]; traffic?: string | null } | null;
  saved: { dataset_id: string; default_profile: string; profiles: string[]; transit_feeds: string[]; traffic?: string | null } | null;
  datasets: DatasetSummary[];
  profiles: ProfileFile[];
  transit_feeds: FeedSummary[];
  uploads: { name: string; path: string; size_bytes: number; kind: string }[];
}

/** A file the user chose that has not been imported yet. */
export interface PendingFile {
  name: string;
  size: number;
  kind: "osm" | "gtfs" | "overture" | "geopackage" | "points" | "unknown";
}

/** A rectangle being drawn or already drawn on the map. */
export interface AreaDraw {
  /** Why the area is drawn; decides what the map does when it is finished. */
  purpose: "clip";
  active: boolean;
  bbox: [number, number, number, number] | null;
}

export type EnginePhase =
  /** The engine module is being fetched and compiled. */
  | "starting"
  | "ready"
  /** The browser lacks something the app needs; `engineError` says what. */
  | "unsupported"
  | "failed";

export interface SimulationView {
  id: string | null;
  frameIndex: number;
  frameCount: number;
  playing: boolean;
  /** Seconds of simulation time of the shown frame. */
  timeS: number;
  agents: FeatureCollection | null;
  edges: FeatureCollection | null;
  /** Where the simulation under way stands; null when none is. */
  status: SimulationStatus | null;
}

export interface AppState {
  theme: Theme;
  basemap: Basemap | null;
  tool: ToolId;
  /** What the side panel shows. */
  panel: "tool" | "data";
  profileId: string | null;
  feedId: string | null;
  format: ResponseFormat;
  live: boolean;
  mapStyle: MapStyle;
  compareProfiles: string[];
  flyRequest: { lon: number; lat: number; zoom: number; n: number } | null;
  points: Record<string, InputPoint[]>;
  activeSlot: Partial<Record<ToolId, string>>;
  routes: RouteInput[];
  activeRoute: number;
  activeEnd: RouteEnd;
  form: Partial<Record<ToolId, Record<string, unknown>>>;
  raw: Partial<Record<ToolId, string | null>>;
  /** Option groups the user opened, per tool. */
  openGroups: Record<string, boolean>;
  service: ServiceInfo | null;
  workspace: WorkspaceInfo | null;
  enginePhase: EnginePhase;
  engineError: string | null;
  engineVersion: string | null;
  /** Memory limit chosen in settings, bytes; null uses the default. */
  memoryLimit: number | null;
  /** Geometry a panel shows under the results: the level of an indoor site, a cell layer. */
  reference: FeatureCollection | null;
  /** GeoJSON files shown in the 3D view. */
  referenceLayers: { name: string; features: FeatureCollection }[];
  /** The loaded dataset's heights as terrain, read when the 3D view is on. */
  terrain: TerrainState;
  /** Counts live traffic changes, so the status shown follows them. */
  trafficRevision: number;
  /** Ids of the stored indoor sites. */
  indoorSites: string[];
  /** Counts memory probes, so views that show the automatic limit follow a new one. */
  probeRevision: number;
  pendingFiles: PendingFile[];
  /** Memory the engine workers hold. */
  pool: PoolStatus | null;
  result: ResultRecord | null;
  selectedRun: number | null;
  running: boolean;
  /** What the running analysis reports, and when it started (`Date.now()`). Message and share stay empty when the engine reports nothing. */
  runProgress: { message: string; percent: number | null; startedAt: number } | null;
  jobs: JobEntry[];
  jobsOpen: boolean;
  resultsOpen: boolean;
  resultsTab: "summary" | "table" | "steps" | "json";
  sidebarOpen: boolean;
  paletteOpen: boolean;
  settingsOpen: boolean;
  hoverInfo: { x: number; y: number; props: Record<string, unknown> } | null;
  viewport: { bbox: [number, number, number, number] | null; zoom: number | null; center: [number, number] | null };
  fitRequest: number;
  fitRun: number | null;
  /** Bounds the map should show (a newly loaded dataset). */
  fitBounds: { bbox: [number, number, number, number]; n: number } | null;
  area: AreaDraw | null;
  simulation: SimulationView;
  /** Whether a newer version of the app is waiting to be used. */
  updateReady: boolean;
  /** Stored cell layers and their column names, for forms that choose one. */
  cellLayers: { layer_id: string; columns: string[] }[];
}

let pointCounter = 0;
export function nextPointId(prefix: string): string {
  pointCounter += 1;
  return `${prefix}_${pointCounter}`;
}

export function emptyRoute(id?: string): RouteInput {
  return { id: id ?? nextPointId("r"), origin: null, destination: null, vias: [] };
}

const initialState: AppState = {
  theme: "system",
  basemap: null,
  tool: "route",
  panel: "tool",
  profileId: null,
  feedId: null,
  format: "json",
  live: true,
  mapStyle: DEFAULT_MAP_STYLE,
  compareProfiles: [],
  flyRequest: null,
  points: {},
  activeSlot: {},
  routes: [{ id: "r1", origin: null, destination: null, vias: [] }],
  activeRoute: 0,
  activeEnd: "origin",
  form: {},
  raw: {},
  openGroups: {},
  service: null,
  workspace: null,
  enginePhase: "starting",
  engineError: null,
  engineVersion: null,
  memoryLimit: null,
  probeRevision: 0,
  indoorSites: [],
  trafficRevision: 0,
  reference: null,
  referenceLayers: [],
  terrain: { source: null, status: null, error: null },
  pendingFiles: [],
  pool: null,
  result: null,
  selectedRun: null,
  running: false,
  runProgress: null,
  jobs: [],
  jobsOpen: false,
  resultsOpen: true,
  resultsTab: "summary",
  sidebarOpen: true,
  paletteOpen: false,
  settingsOpen: false,
  hoverInfo: null,
  viewport: { bbox: null, zoom: null, center: null },
  fitRequest: 0,
  fitRun: null,
  fitBounds: null,
  area: null,
  simulation: { id: null, frameIndex: 0, frameCount: 0, playing: false, timeS: 0, agents: null, edges: null, status: null },
  updateReady: false,
  cellLayers: [],
};

const PERSIST_KEY = "netweevil-web-v1";
const PERSISTED: (keyof AppState)[] = [
  "theme",
  "basemap",
  "tool",
  "profileId",
  "feedId",
  "live",
  "mapStyle",
  "points",
  "activeSlot",
  "routes",
  "activeRoute",
  "activeEnd",
  "form",
  "openGroups",
  "memoryLimit",
  "sidebarOpen",
];

function loadPersisted(base: AppState): AppState {
  try {
    const stored = globalThis.localStorage?.getItem(PERSIST_KEY);
    if (!stored) return base;
    const parsed = JSON.parse(stored) as Partial<AppState>;
    const next: AppState = { ...base };
    for (const key of PERSISTED) {
      if (parsed[key] !== undefined) (next as unknown as Record<string, unknown>)[key] = parsed[key];
    }
    next.routes = Array.isArray(parsed.routes) && parsed.routes.length ? parsed.routes : base.routes;
    next.activeRoute = Math.min(next.activeRoute, next.routes.length - 1);
    next.mapStyle = { ...DEFAULT_MAP_STYLE, ...(parsed.mapStyle ?? {}) };
    return next;
  } catch {
    return base;
  }
}

let state: AppState = loadPersisted(initialState);
const listeners = new Set<() => void>();
let persistTimer: ReturnType<typeof setTimeout> | null = null;

function schedulePersist() {
  if (persistTimer !== null || !globalThis.localStorage) return;
  persistTimer = setTimeout(() => {
    persistTimer = null;
    try {
      const out: Record<string, unknown> = {};
      for (const key of PERSISTED) out[key] = state[key];
      localStorage.setItem(PERSIST_KEY, JSON.stringify(out));
    } catch {
      // Storage full or blocked: the session still works.
    }
  }, 250);
}

export function getState(): AppState {
  return state;
}

export function setState(patch: Partial<AppState> | ((prev: AppState) => Partial<AppState>)) {
  const next = typeof patch === "function" ? patch(state) : patch;
  state = { ...state, ...next };
  for (const listener of listeners) listener();
  schedulePersist();
}

export function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useStore<T>(selector: (s: AppState) => T): T {
  return useSyncExternalStore(
    subscribe,
    () => selector(state),
    () => selector(state),
  );
}

// --- Points -----------------------------------------------------------------

export function getPoints(slot: string): InputPoint[] {
  return state.points[slot] ?? [];
}

export function setPoints(slot: string, points: InputPoint[]) {
  setState((prev) => ({ points: { ...prev.points, [slot]: points } }));
}

export function addPoint(slot: string, point: InputPoint, max?: number) {
  const current = getPoints(slot);
  let next: InputPoint[];
  if (max === 1) next = [point];
  else if (max !== undefined && current.length >= max) next = [...current.slice(1), point];
  else next = [...current, point];
  setPoints(slot, next);
}

export function updatePoint(slot: string, index: number, patch: Partial<InputPoint>) {
  const current = getPoints(slot);
  if (!current[index]) return;
  const next = current.slice();
  next[index] = { ...current[index], ...patch };
  setPoints(slot, next);
}

export function removePoint(slot: string, index: number) {
  setPoints(
    slot,
    getPoints(slot).filter((_, i) => i !== index),
  );
}

export function clearSlots(slots: string[]) {
  setState((prev) => {
    const points = { ...prev.points };
    for (const slot of slots) delete points[slot];
    return { points };
  });
}

// --- Routes -----------------------------------------------------------------

export function completeRoutes(routes: RouteInput[] = state.routes): { route: RouteInput; index: number }[] {
  const out: { route: RouteInput; index: number }[] = [];
  routes.forEach((route, index) => {
    if (route.origin && route.destination) out.push({ route, index });
  });
  return out;
}

export function setRoutes(routes: RouteInput[], active?: number) {
  const list = routes.length ? routes : [emptyRoute()];
  setState((prev) => ({ routes: list, activeRoute: Math.min(active ?? prev.activeRoute, list.length - 1) }));
}

export function addRoute(): number {
  const routes = [...state.routes, emptyRoute()];
  setState({ routes, activeRoute: routes.length - 1, activeEnd: "origin" });
  return routes.length - 1;
}

export function removeRoute(index: number) {
  const routes = state.routes.filter((_, i) => i !== index);
  setRoutes(routes, state.activeRoute > index ? state.activeRoute - 1 : state.activeRoute);
}

export function setActiveRoute(index: number, end?: RouteEnd) {
  setState((prev) => ({ activeRoute: Math.max(0, Math.min(index, prev.routes.length - 1)), ...(end ? { activeEnd: end } : {}) }));
}

export function setRouteEnd(index: number, end: RouteEnd, point: InputPoint | null) {
  setState((prev) => {
    const routes = prev.routes.slice();
    if (!routes[index]) return {};
    routes[index] = { ...routes[index], [end]: point };
    return { routes };
  });
}

/** A point at another place. Its fixed altitude was for the old one. */
function movedPoint(point: InputPoint, lon: number, lat: number): InputPoint {
  const { z: _, ...rest } = point;
  return { ...rest, lon, lat };
}

export function moveRouteEnd(index: number, end: RouteEnd, lon: number, lat: number) {
  const current = state.routes[index]?.[end];
  if (!current) return;
  setRouteEnd(index, end, movedPoint(current, lon, lat));
}

export function swapRoute(index: number) {
  const route = state.routes[index];
  if (!route) return;
  const routes = state.routes.slice();
  routes[index] = { ...route, origin: route.destination, destination: route.origin, vias: route.vias.slice().reverse() };
  setState({ routes });
}

export function addVia(index: number, point: InputPoint) {
  setState((prev) => {
    const routes = prev.routes.slice();
    if (!routes[index]) return {};
    routes[index] = { ...routes[index], vias: [...routes[index].vias, point] };
    return { routes };
  });
}

export function updateVia(index: number, via: number, patch: Partial<InputPoint>) {
  setState((prev) => {
    const routes = prev.routes.slice();
    const route = routes[index];
    if (!route || !route.vias[via]) return {};
    const vias = route.vias.slice();
    vias[via] = { ...vias[via], ...patch };
    routes[index] = { ...route, vias };
    return { routes };
  });
}

export function removeVia(index: number, via: number) {
  setState((prev) => {
    const routes = prev.routes.slice();
    const route = routes[index];
    if (!route) return {};
    routes[index] = { ...route, vias: route.vias.filter((_, i) => i !== via) };
    return { routes };
  });
}

/**
 * Places a clicked point into the active route the way a maps app does:
 * fill the missing end (start first), otherwise replace the active end.
 */
export function placeRoutePoint(lon: number, lat: number, viaMode = false): RouteEnd | "via" {
  const index = Math.min(state.activeRoute, state.routes.length - 1);
  const route = state.routes[index];
  const point = (prefix: string) => ({ id: nextPointId(prefix), lon, lat });
  if (!route.origin) {
    setRouteEnd(index, "origin", point("origin"));
    setState({ activeEnd: "destination" });
    return "origin";
  }
  if (!route.destination) {
    setRouteEnd(index, "destination", point("destination"));
    setState({ activeEnd: "destination" });
    return "destination";
  }
  if (viaMode) {
    addVia(index, { ...point("via"), kind: "break" });
    return "via";
  }
  setRouteEnd(index, state.activeEnd, movedPoint(route[state.activeEnd]!, lon, lat));
  return state.activeEnd;
}

/** Removes every placed point and route, and the current result. */
export function clearAll() {
  clearMap();
  setState({ routes: [emptyRoute()], activeRoute: 0, activeEnd: "origin", points: {} });
}

/** Removes drawn results, keeping the placed points. */
export function clearMap() {
  setState((prev) => ({
    result: null,
    selectedRun: null,
    hoverInfo: null,
    simulation: { ...prev.simulation, agents: null, edges: null, playing: false, id: null },
  }));
}

export function setMapStyle(patch: Partial<MapStyle>) {
  setState((prev) => ({ mapStyle: { ...prev.mapStyle, ...patch } }));
}

export function setForm(tool: ToolId, key: string, value: unknown) {
  setState((prev) => ({ form: { ...prev.form, [tool]: { ...(prev.form[tool] ?? {}), [key]: value } } }));
}

export function getForm(tool: ToolId): Record<string, unknown> {
  return state.form[tool] ?? {};
}

export function requestFit(run: number | null = null) {
  setState((prev) => ({ fitRequest: prev.fitRequest + 1, fitRun: run }));
}

// --- Jobs -------------------------------------------------------------------

let jobCounter = 0;

export function startJob(job: Pick<JobEntry, "label" | "kind" | "cancellable"> & Partial<JobEntry>): number {
  const id = ++jobCounter;
  const entry: JobEntry = {
    state: "running",
    stage: "",
    message: "",
    percent: null,
    startedAt: Date.now(),
    finishedAt: null,
    memoryBytes: 0,
    peakBytes: 0,
    ceilingBytes: 0,
    problem: null,
    ...job,
    id,
  };
  setState((prev) => ({ jobs: [entry, ...prev.jobs].slice(0, 30) }));
  return id;
}

export function updateJob(id: number, patch: Partial<JobEntry>) {
  setState((prev) => ({ jobs: prev.jobs.map((job) => (job.id === id ? { ...job, ...patch, peakBytes: Math.max(job.peakBytes, patch.memoryBytes ?? 0) } : job)) }));
}

export function finishJob(id: number, patch: Partial<JobEntry> = {}) {
  updateJob(id, { state: "done", percent: 100, finishedAt: Date.now(), cancellable: false, ...patch });
}

export function dismissJob(id: number) {
  setState((prev) => ({ jobs: prev.jobs.filter((job) => job.id !== id) }));
}

/** The theme in effect, resolving "system" against the device setting. */
export function resolvedTheme(theme: Theme = state.theme): "light" | "dark" {
  if (theme !== "system") return theme;
  return globalThis.matchMedia?.("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

/** The basemap in effect: the user's choice, or the one that fits the theme. */
export function resolvedBasemap(s: AppState = state): Basemap {
  return s.basemap ?? (resolvedTheme(s.theme) === "dark" ? "dark" : "positron");
}
