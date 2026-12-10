// Terrain of the 3D view. The console draws prepared tiles of its server;
// this app has no server, so MapLibre asks for tiles at an address of its
// own (`netweevil-terrain://`) and the engine cuts them from the heights
// that were imported with the loaded dataset.

import type { GetResourceResponse, Map, RasterDEMSourceSpecification, RequestParameters } from "maplibre-gl";
import type { TerrainSource } from "../state/terrain";

export const TERRAIN_SOURCE = "netweevil-terrain-dem";
export const TERRAIN_HILLSHADE = "netweevil-terrain-hillshade";
export const TERRAIN_PROTOCOL = "netweevil-terrain";

export interface TileAddress {
  z: number;
  x: number;
  y: number;
}

/** The address MapLibre asks for. It names the import, so another dataset never shows stored tiles. */
export function terrainTileUrl(source: TerrainSource): string {
  return `${TERRAIN_PROTOCOL}://${encodeURIComponent(source.id)}/{z}/{x}/{y}`;
}

export function parseTileUrl(url: string): TileAddress | null {
  const match = /^netweevil-terrain:\/\/[^/]+\/(\d+)\/(\d+)\/(\d+)$/.exec(url);
  return match ? { z: Number(match[1]), x: Number(match[2]), y: Number(match[3]) } : null;
}

export function terrainSourceSpec(source: TerrainSource): RasterDEMSourceSpecification {
  return { type: "raster-dem", encoding: "terrarium", tileSize: source.tileSize, tiles: [terrainTileUrl(source)], minzoom: 0, maxzoom: source.maxzoom, bounds: source.bounds };
}

/**
 * Answers MapLibre's tile requests with pixels from `fetchPixels`. A tile
 * that is no longer wanted is not asked of the engine; one that was asked
 * runs to its end, because the engine cannot be interrupted.
 */
export function terrainProtocol(fetchPixels: (tile: TileAddress) => Promise<ArrayBuffer>, size: number) {
  return async (request: RequestParameters, abort: AbortController): Promise<GetResourceResponse<ImageBitmap>> => {
    const tile = parseTileUrl(request.url);
    if (!tile) throw new Error(`not a terrain tile: ${request.url}`);
    abort.signal.throwIfAborted();
    const pixels = await fetchPixels(tile);
    abort.signal.throwIfAborted();
    const image = new ImageData(new Uint8ClampedArray(pixels), size, size);
    // The colours are numbers: the browser must not convert or multiply them.
    return { data: await createImageBitmap(image, { premultiplyAlpha: "none", colorSpaceConversion: "none" }) };
  };
}

interface TerrainOptions {
  view3d: boolean;
  enabled: boolean;
  exaggeration: number;
  source: TerrainSource | null;
}

type TerrainMap = Pick<Map, "getSource" | "getLayer" | "getTerrain" | "getStyle" | "addSource" | "removeSource" | "addLayer" | "removeLayer" | "setTerrain">;

/** Terrain scales source metres exactly like the separate XYZ overlay. */
export function applyTerrain(map: TerrainMap, options: TerrainOptions): void {
  const desired = options.enabled && options.view3d && options.source ? terrainSourceSpec(options.source) : null;
  const existing = map.getSource(TERRAIN_SOURCE);
  const changed = existing && (existing.serialize() as RasterDEMSourceSpecification).tiles?.[0] !== desired?.tiles?.[0];
  if (!desired || changed) {
    if (map.getTerrain()?.source === TERRAIN_SOURCE) map.setTerrain(null);
    if (map.getLayer(TERRAIN_HILLSHADE)) map.removeLayer(TERRAIN_HILLSHADE);
    if (existing) map.removeSource(TERRAIN_SOURCE);
  }
  if (!desired) return;
  if (!map.getSource(TERRAIN_SOURCE)) map.addSource(TERRAIN_SOURCE, desired);
  if (!map.getLayer(TERRAIN_HILLSHADE)) {
    const before = map.getStyle().layers.find((layer) => layer.type === "symbol" || layer.id === "reference-fill")?.id;
    map.addLayer(
      {
        id: TERRAIN_HILLSHADE,
        type: "hillshade",
        source: TERRAIN_SOURCE,
        paint: { "hillshade-exaggeration": 0.25, "hillshade-shadow-color": "#475569", "hillshade-highlight-color": "#ffffff" },
      },
      before,
    );
  }
  const terrain = map.getTerrain();
  if (terrain?.source !== TERRAIN_SOURCE || terrain.exaggeration !== options.exaggeration) {
    map.setTerrain({ source: TERRAIN_SOURCE, exaggeration: options.exaggeration });
  }
}
