/**
 * Data beside the street network and the timetables: traffic sets, indoor
 * sites, demand layers, cell layers and what storage holds. Each function
 * is one engine operation with the files it needs made available first.
 */

import { changeSelection, engine, refreshCellLayers, refreshWorkspace } from "./engine";
import { getState } from "./store";

/** Makes the files readable by the engine for the duration of `work`. */
export async function withUploads<T>(files: File[], work: (names: string[]) => Promise<T>): Promise<T> {
  const names: string[] = [];
  try {
    for (const file of files) {
      await engine().mount(file.name, file);
      names.push(file.name);
    }
    return await work(names);
  } finally {
    for (const name of names) await engine().unmount(name).catch(() => undefined);
  }
}

export function messageOf(error: unknown): string {
  const text = error instanceof Error ? error.message : String(error);
  const first = text.trim();
  if (!first) return "It did not work, and the engine gave no reason.";
  const sentence = first[0].toUpperCase() + first.slice(1);
  return /[.!?]$/.test(sentence) ? sentence : `${sentence}.`;
}

// --- Traffic ------------------------------------------------------------------------

export interface TrafficSet {
  traffic_id: string;
  dataset_id: string;
  timezone: string;
  bucket_minutes: number;
  pattern_count: number;
  feature_count: number;
  matched_feature_count: number;
  matched_edge_count: number;
}

export interface TrafficStatus {
  enabled: boolean;
  traffic_id?: string;
  timezone?: string;
  bucket_minutes?: number;
  feature_count?: number;
  matched_edge_count?: number;
  current_bucket?: { index: number; label: string };
  live_version?: number;
  live_entry_count?: number;
  live_active_entry_count?: number;
  last_swap?: { version: number; update_count: number; entry_count: number; swap_ms: number; published_at: string; unmatched_feature_ids?: number[] };
}

export async function listTraffic(): Promise<TrafficSet[]> {
  const reply = await engine().op<{ traffic: TrafficSet[] }>("traffic_list", {});
  return reply.data.traffic ?? [];
}

/** Imports a traffic source: a `.yml` or `.json` document, with the CSV files it names. */
export async function importTraffic(files: File[], datasetId: string): Promise<TrafficSet> {
  const source = files.find((file) => /\.(ya?ml|json)$/i.test(file.name));
  if (!source) throw new Error("Choose the .yml or .json document of the traffic set, together with the CSV files it names");
  return withUploads(files, async () => {
    const reply = await engine().op<{ traffic: TrafficSet }>("traffic_import", { source: source.name, dataset_id: datasetId });
    return reply.data.traffic;
  });
}

/** Writes made-up weekday and weekend speeds for the main roads and imports them. For trying out, not observed data. */
export async function synthesizeTraffic(datasetId: string, name: string): Promise<{ files: string[]; feature_count: number }> {
  const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  const reply = await engine().op<{ files: string[]; feature_count: number }>("traffic_synthesize", { dataset_id: datasetId, name, timezone });
  return reply.data;
}

export async function deleteTraffic(name: string): Promise<void> {
  if (getState().workspace?.active?.traffic === name) await changeSelection({ traffic: null });
  await engine().op("traffic_delete", { name });
}

/** Loads the dataset with this traffic set, or without one. */
export async function chooseTraffic(name: string | null): Promise<boolean> {
  return changeSelection({ traffic: name });
}

export async function trafficStatus(): Promise<TrafficStatus> {
  return (await engine().call<TrafficStatus>("GET", "/v1/traffic")).data;
}

/** Removes every live entry, on every worker. */
export async function clearLiveTraffic(): Promise<void> {
  await engine().broadcast("DELETE", "/v1/traffic/live?wait=true", undefined, { replay: "reset" });
}

// --- Indoor sites -------------------------------------------------------------------

export interface IndoorSite {
  site_id: string;
  name?: string;
  levels?: unknown[];
  [key: string]: unknown;
}

export async function listIndoorSites(): Promise<IndoorSite[]> {
  const reply = await engine().op<{ sites: IndoorSite[] }>("indoor_list", {});
  return reply.data.sites ?? [];
}

export interface IndoorPlacement {
  /** Longitude and latitude of the site's origin, for sources in local metres. */
  anchor?: [number, number];
  rotation_deg?: number;
}

export async function importIndoorSite(file: File, name: string, placement: IndoorPlacement): Promise<unknown> {
  return withUploads([file], async () => {
    const reply = await engine().op("indoor_import", { source: file.name, name, ...placement });
    await engine().rescan();
    return reply.data;
  });
}

export async function deleteIndoorSite(name: string): Promise<void> {
  await engine().op("indoor_delete", { name });
  await engine().rescan();
}

// --- Demand --------------------------------------------------------------------------

export interface DemandPreset {
  name: string;
  description: string;
  filters: string[];
}

export async function demandPresets(): Promise<DemandPreset[]> {
  return (await engine().op<{ presets: DemandPreset[] }>("demand_presets", {})).data.presets ?? [];
}

export interface DemandExtractRequest {
  presets: string[];
  custom: { name: string; filters: string[]; weight: string; areas_only: boolean }[];
  /** H3 resolution of the cell layer; null writes no cells. */
  resolution: number | null;
  layerId: string | null;
  pointsFile: string | null;
}

export interface DemandExtractReply {
  source_features: number;
  layers: { layer: string; features: number; weight: number }[];
  point_count: number;
  /** The first points, for the map; the files hold all of them. */
  points: Record<string, unknown>[];
  files: { name: string; bytes: number; rows: number }[];
  cells: { count: number; columns: string[]; stored: { layer_id: string; cells: number } | null } | null;
}

/** Extracts demand from an OpenStreetMap or Overture file. Runs in a worker of its own: it reads the whole file. */
export async function extractDemand(file: File, request: DemandExtractRequest, signal?: AbortSignal): Promise<DemandExtractReply> {
  await engine().mount(file.name, file);
  try {
    const body: Record<string, unknown> = { source: file.name, presets: request.presets, custom: request.custom };
    if (request.resolution !== null) body.resolution = request.resolution;
    if (request.layerId) body.layer_id = request.layerId;
    if (request.pointsFile) body.points_file = request.pointsFile;
    const reply = await engine().isolated(Math.max(256 * 1024 ** 2, file.size * 6), (session) => session.op<DemandExtractReply>("demand_extract", body, { signal }));
    await refreshCellLayers();
    return reply.data;
  } finally {
    await engine().unmount(file.name).catch(() => undefined);
  }
}

/** Spreads the totals of areas (or points) over cells or target points: `POST /v1/demand/distribute`. */
export async function distributeDemand(body: Record<string, unknown>): Promise<Record<string, unknown>> {
  const reply = await engine().call<Record<string, unknown>>("POST", "/v1/demand/distribute", body);
  await refreshCellLayers();
  return reply.data;
}

/** The points and areas of a GeoPackage, GeoParquet, GeoJSON or CSV file as GeoJSON in longitude and latitude. */
export async function readFeatureFile(file: File, options: { table?: string; crs?: string } = {}): Promise<{ type: "FeatureCollection"; features: { type: "Feature"; geometry: { type: string; coordinates: unknown }; properties: Record<string, unknown> }[]; points: number; areas: number; lines_skipped: number }> {
  return withUploads([file], async () => (await engine().op("features_read", { source: file.name, ...options })).data as never);
}

// --- Storage -------------------------------------------------------------------------

export interface StorageItem {
  kind: "dataset" | "timetable" | "traffic" | "indoor" | "export" | "upload" | "cell_layer" | "run";
  id: string;
  bytes: number;
}

export interface StorageReport {
  items: StorageItem[];
  leftover: { files: number; bytes: number };
  other_bytes: number;
  total_bytes: number;
}

export async function storageReport(): Promise<StorageReport> {
  return (await engine().op<StorageReport>("storage", {})).data;
}

/** Removes what an interrupted import left behind. Not to be called while an import runs. */
export async function cleanStorage(options: { uploads?: boolean; runs?: boolean; export?: string } = {}): Promise<{ removed_files: number; freed_bytes: number }> {
  const reply = await engine().op<{ removed_files: number; freed_bytes: number }>("storage_clean", options);
  await engine().rescan();
  await refreshWorkspace().catch(() => undefined);
  return reply.data;
}

/** The tables named by the engine when a GeoPackage has several and none was chosen. */
export function tablesOfError(message: string): string[] | null {
  const found = /several feature tables \(([^)]*)\)/.exec(message);
  return found ? found[1].split(",").map((name) => name.trim()).filter(Boolean) : null;
}

/** The point features of a file; a GeoPackage with several tables gives the points of all of them. */
export async function readPointFile(file: File): Promise<{ type: "FeatureCollection"; features: unknown[] }> {
  try {
    return await readFeatureFile(file);
  } catch (error) {
    const tables = tablesOfError(messageOf(error));
    if (!tables) throw error;
    const features: unknown[] = [];
    for (const table of tables) {
      const part = await readFeatureFile(file, { table });
      features.push(...part.features.filter((feature) => feature.geometry?.type === "Point"));
    }
    if (features.length === 0) throw new Error(`None of the tables of ${file.name} (${tables.join(", ")}) holds points.`);
    return { type: "FeatureCollection", features };
  }
}
