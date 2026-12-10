// The heights of the loaded dataset: what the 3D view knows about them, the
// tiles of its terrain, and the ground height under drawn geometry.

import { EngineError } from "../engine/client";
import { engine } from "./engine";
import { messageOf } from "./extras";
import { getState, setState } from "./store";

/** The imported height file of the loaded dataset, drawn as terrain. */
export interface TerrainSource {
  /** Dataset and time of its import: new tiles after a new import. */
  id: string;
  /** Name of the imported file. */
  name: string;
  resolutionM: number;
  verticalDatum: string | null;
  crs: string;
  bounds: [number, number, number, number];
  maxzoom: number;
  tileSize: number;
}

export interface TerrainState {
  source: TerrainSource | null;
  /** Why there is no relief to show, or that the answer is still awaited. */
  status: string | null;
  /** Why the terrain could not be drawn. */
  error: string | null;
}

export const NO_TERRAIN: TerrainState = { source: null, status: null, error: null };

export const NO_DATASET_STATUS = "Load a street network to see its terrain.";
export const NO_HEIGHTS_STATUS =
  "No relief: this dataset was imported without terrain heights, so the ground is flat. To see relief, import it again and choose a height file under Terrain heights.";

export interface TerrainInfo {
  available: boolean;
  dataset_id: string;
  name?: string;
  resolution_m?: number;
  vertical_datum?: string | null;
  crs?: string;
  maxzoom?: number;
  tile_size?: number;
}

/** The terrain of the loaded dataset from the engine's answer. */
export function terrainState(info: TerrainInfo, dataset: { imported_at: string; topology_bounds: { min_lon: number; min_lat: number; max_lon: number; max_lat: number } | null }): TerrainState {
  const bounds = dataset.topology_bounds;
  if (!info.available || !bounds) return { source: null, status: NO_HEIGHTS_STATUS, error: null };
  return {
    source: {
      id: `${info.dataset_id}@${dataset.imported_at}`,
      name: info.name || "Imported heights",
      resolutionM: info.resolution_m ?? 0,
      verticalDatum: info.vertical_datum ?? null,
      crs: info.crs ?? "EPSG:4326",
      // The import keeps the heights of the network's area only.
      bounds: [bounds.min_lon, bounds.min_lat, bounds.max_lon, bounds.max_lat],
      maxzoom: info.maxzoom ?? 14,
      tileSize: info.tile_size ?? 256,
    },
    status: null,
    error: null,
  };
}

/** Asks the engine whether the loaded dataset has heights. */
export async function refreshTerrain(): Promise<void> {
  const dataset = getState().service?.dataset;
  if (!dataset) {
    setState({ terrain: { ...NO_TERRAIN, status: NO_DATASET_STATUS } });
    return;
  }
  const current = () => getState().service?.dataset.dataset_id === dataset.dataset_id && getState().service?.dataset.imported_at === dataset.imported_at;
  let next: TerrainState;
  try {
    const reply = await engine().op<TerrainInfo>("terrain_info", {});
    next = terrainState(reply.data, dataset);
  } catch (error) {
    next = { ...NO_TERRAIN, status: `The terrain heights could not be read: ${messageOf(error)}` };
  }
  // An answer about a dataset that has been replaced since is dropped.
  if (current() && JSON.stringify(getState().terrain) !== JSON.stringify(next)) setState({ terrain: next });
}

/** RGBA pixels of one terrain tile, in the Terrarium encoding. */
export async function terrainPixels(tile: { z: number; x: number; y: number }): Promise<ArrayBuffer> {
  try {
    return (await engine().op("terrain_tile", tile)).raw;
  } catch (error) {
    // MapLibre shows a wider tile in place of one that answers 404.
    if (error instanceof EngineError) throw Object.assign(new Error(error.message), { status: error.status });
    throw error;
  }
}

/** Largest number of positions one height request takes. */
const HEIGHT_BATCH = 20_000;

/** Ground heights in metres at the positions, null where the file has none. */
export async function groundHeights(positions: [number, number][]): Promise<(number | null)[]> {
  const heights: (number | null)[] = [];
  for (let start = 0; start < positions.length; start += HEIGHT_BATCH) {
    const reply = await engine().call<{ result: { heights: (number | null)[] } }>("POST", "/v1/height", { points: positions.slice(start, start + HEIGHT_BATCH) });
    heights.push(...reply.data.result.heights);
  }
  return heights;
}
