import { describe, expect, it, vi } from "vitest";
import { elevatedData } from "../src/geo/elevation";
import type { Feature, FeatureCollection } from "../src/geo/features";
import { GROUND_HEIGHT, positionsWithoutHeight, withGroundHeights } from "../src/geo/ground";
import { NOTHING_DRAPED, applyAreas, areasNeedGround, withoutAreas } from "../src/map/areas3d";
import { TERRAIN_HILLSHADE, TERRAIN_SOURCE, applyTerrain, parseTileUrl, terrainProtocol, terrainSourceSpec, terrainTileUrl } from "../src/map/terrain";
import { DEFAULT_MAP_STYLE, emptyRoute, getState, moveRouteEnd, setRoutes } from "../src/state/store";
import { NO_HEIGHTS_STATUS, terrainState, type TerrainSource } from "../src/state/terrain";

const dataset = { imported_at: "2026-12-10T08:00:00Z", topology_bounds: { min_lon: 6.5, min_lat: 53.2, max_lon: 6.6, max_lat: 53.25 } };
const info = { available: true, dataset_id: "centre", name: "plane.asc", resolution_m: 200.4, vertical_datum: null, crs: "EPSG:4326", maxzoom: 9, tile_size: 256 };
const source = terrainState(info, dataset).source as TerrainSource;
const options = { view3d: true, enabled: true, exaggeration: 3, source };

const feature = (type: string, coordinates: unknown, properties: Record<string, unknown> = {}): Feature => ({ type: "Feature", geometry: { type, coordinates }, properties }) as Feature;
const collection = (...features: Feature[]): FeatureCollection => ({ type: "FeatureCollection", features });

function mapFixture() {
  const sources = new Map<string, unknown>();
  const layers = new Map<string, { id: string }>();
  const calls: unknown[][] = [];
  let terrain: { source: string; exaggeration?: number } | null = null;
  const map = {
    getSource: (id: string) => (sources.has(id) ? { serialize: () => sources.get(id) } : undefined),
    getLayer: (id: string) => layers.get(id),
    getTerrain: () => terrain,
    getStyle: () => ({ layers: [{ id: "background", type: "background" }, { id: "place-labels", type: "symbol" }] }),
    addSource: (id: string, spec: unknown) => void (calls.push(["source", id]), sources.set(id, spec)),
    removeSource: (id: string) => {
      if (terrain?.source === id) throw new Error("the terrain still uses the source");
      calls.push(["remove-source", id]);
      sources.delete(id);
    },
    addLayer: (layer: { id: string }, before?: string) => void (calls.push(["layer", layer.id, before]), layers.set(layer.id, layer)),
    removeLayer: (id: string) => void layers.delete(id),
    setTerrain: (spec: typeof terrain) => void (calls.push(["terrain", spec]), (terrain = spec)),
  };
  return { calls, sources, layers, terrain: () => terrain, map: map as unknown as Parameters<typeof applyTerrain>[0] };
}

describe("terrain of the loaded dataset", () => {
  it("is described by the engine's answer and the bounds of the network", () => {
    expect(source).toMatchObject({ name: "plane.asc", resolutionM: 200.4, maxzoom: 9, bounds: [6.5, 53.2, 6.6, 53.25] });
    expect(terrainSourceSpec(source)).toMatchObject({ type: "raster-dem", encoding: "terrarium", tileSize: 256, maxzoom: 9, bounds: [6.5, 53.2, 6.6, 53.25] });
  });
  it("says why there is no relief when the import had no heights", () => {
    expect(terrainState({ available: false, dataset_id: "centre" }, dataset)).toEqual({ source: null, status: NO_HEIGHTS_STATUS, error: null });
    expect(NO_HEIGHTS_STATUS).toMatch(/imported without terrain heights/);
  });
  it("has new tile addresses after a new import", () => {
    const url = terrainTileUrl(source);
    expect(parseTileUrl(url.replace("{z}", "12").replace("{x}", "2122").replace("{y}", "1329"))).toEqual({ z: 12, x: 2122, y: 1329 });
    expect(parseTileUrl("https://example.org/1/2/3")).toBeNull();
    const again = terrainState(info, { ...dataset, imported_at: "2026-12-11T08:00:00Z" }).source!;
    expect(terrainTileUrl(again)).not.toBe(url);
  });
  it("does not ask the engine for a tile that is no longer wanted", async () => {
    const fetchPixels = vi.fn(async () => new ArrayBuffer(4));
    const abort = new AbortController();
    abort.abort();
    await expect(terrainProtocol(fetchPixels, 1)({ url: "netweevil-terrain://a/1/0/0" }, abort)).rejects.toThrow();
    expect(fetchPixels).not.toHaveBeenCalled();
    await expect(terrainProtocol(fetchPixels, 1)({ url: "netweevil-terrain://a/nothing" }, new AbortController())).rejects.toThrow(/not a terrain tile/);
  });
});

describe("terrain on the map", () => {
  it("is under the labels, is not added twice, and follows the exaggeration", () => {
    const fixture = mapFixture();
    applyTerrain(fixture.map, options);
    expect(fixture.terrain()).toEqual({ source: TERRAIN_SOURCE, exaggeration: 3 });
    expect(fixture.calls).toContainEqual(["layer", TERRAIN_HILLSHADE, "place-labels"]);
    const before = fixture.calls.length;
    applyTerrain(fixture.map, { ...options });
    expect(fixture.calls).toHaveLength(before);
    applyTerrain(fixture.map, { ...options, exaggeration: 8 });
    expect(fixture.terrain()?.exaggeration).toBe(8);
  });
  it("leaves nothing behind in 2D, when switched off and without heights", () => {
    for (const off of [{ view3d: false }, { enabled: false }, { source: null }]) {
      const fixture = mapFixture();
      applyTerrain(fixture.map, { ...options, ...off });
      expect(fixture.calls).toHaveLength(0);
      applyTerrain(fixture.map, options);
      applyTerrain(fixture.map, { ...options, ...off });
      expect(fixture.terrain()).toBeNull();
      expect(fixture.sources.size + fixture.layers.size).toBe(0);
    }
  });
  it("is replaced when another dataset is loaded", () => {
    const fixture = mapFixture();
    applyTerrain(fixture.map, options);
    applyTerrain(fixture.map, { ...options, source: { ...source, id: "other@1" } });
    expect((fixture.sources.get(TERRAIN_SOURCE) as { tiles: string[] }).tiles[0]).toContain("other%401");
  });
});

describe("ground heights", () => {
  const drawn = collection(
    feature("LineString", [[6.5, 53.2, 4], [6.6, 53.2]]),
    feature("Polygon", [[[6.5, 53.2], [6.6, 53.2], [6.6, 53.25], [6.5, 53.2]]], { _fill: 0.2 }),
    feature("LineString", [[6.5, 53.2], [6.7, 53.2]], { _kind: "off_network_connection", elevation_known: false }),
  );
  const positions = positionsWithoutHeight(drawn);

  it("are asked for once per place that has none", () => {
    expect(positions).toEqual([[6.6, 53.2], [6.5, 53.2], [6.6, 53.25], [6.7, 53.2]]);
  });
  it("fill gaps only, and leave the result as it was", () => {
    const before = JSON.stringify(drawn);
    const lifted = withGroundHeights(drawn, positions, [7, 5, 9, null]);
    expect(JSON.stringify(drawn)).toBe(before);
    expect(lifted.features[0].geometry.coordinates).toEqual([[6.5, 53.2, 4], [6.6, 53.2, 7]]);
    expect(lifted.features[0].properties).toMatchObject({ geometry_elevation_source: GROUND_HEIGHT, elevation_known: true });
    // Heights at its edge would stretch an area through the hills inside it.
    expect(lifted.features[1]).toBe(drawn.features[1]);
    // A straight gap to the network stays an estimate, and the place off the raster stays without a height.
    expect(lifted.features[2].properties.elevation_known).toBe(false);
    expect(lifted.features[2].geometry.coordinates).toEqual([[6.5, 53.2, 5], [6.7, 53.2]]);
  });
  it("count as known in the drawn data, and missing ones as 0 m", () => {
    const style = { verticalExaggeration: 2, altitudeSlice: false, minAltitude: 0, maxAltitude: 0 };
    expect(elevatedData(drawn, style).unknown).toBe(3);
    const lifted = elevatedData(withGroundHeights(drawn, positions, [7, 5, 9, 1]), style);
    expect(lifted.unknown).toBe(2);
    expect([lifted.min, lifted.max]).toEqual([4, 7]);
    expect(lifted.paths[0].path[1][2]).toBe(14);
  });
});

describe("areas on the terrain", () => {
  const area = feature("Polygon", [[[6.5, 53.2], [6.6, 53.2], [6.6, 53.25], [6.5, 53.2]]], { _run: 0 });
  const room = feature("Polygon", [[[6.5, 53.2, 3], [6.6, 53.2, 3], [6.6, 53.25, 3], [6.5, 53.2, 3]]]);
  const line = feature("LineString", [[6.5, 53.2], [6.6, 53.2]]);
  it("are those without heights", () => {
    expect(areasNeedGround(collection(area, line))).toBe(true);
    expect(areasNeedGround(collection(area, room))).toBe(false);
    expect(areasNeedGround(collection(line))).toBe(false);
    expect(areasNeedGround(null)).toBe(false);
    expect(withoutAreas([area, line, room])).toEqual([line]);
  });
  it("get layers of their own, as strong as the faded map allows, and leave none behind", () => {
    const layers = new Map<string, { paint: Record<string, unknown> }>();
    const map = {
      getLayer: (id: string) => layers.get(id),
      addLayer: (layer: { id: string; paint: Record<string, unknown> }) => void layers.set(layer.id, layer),
      removeLayer: (id: string) => void layers.delete(id),
      getPaintProperty: (id: string, name: string) => layers.get(id)?.paint[name],
      setPaintProperty: vi.fn((id: string, name: string, value: unknown) => void (layers.get(id)!.paint[name] = value)),
    };
    const on = map as unknown as Parameters<typeof applyAreas>[0];
    applyAreas(on, { results: true, reference: false }, 0.5, null);
    expect([...layers.keys()]).toEqual(["results-3d-fill", "results-3d-outline"]);
    expect(layers.get("results-3d-fill")!.paint["fill-opacity"]).toEqual(["min", 1, ["/", ["coalesce", ["get", "_fill"], 0], 0.5]]);
    applyAreas(on, { results: true, reference: false }, 0.5, null);
    expect(map.setPaintProperty).not.toHaveBeenCalled();
    applyAreas(on, { results: true, reference: false }, 1, 2);
    expect(JSON.stringify(layers.get("results-3d-fill")!.paint["fill-opacity"])).toContain('["==",["get","_run"],2]');
    applyAreas(on, NOTHING_DRAPED, 1, null);
    expect(layers.size).toBe(0);
  });
});

describe("the 3D settings", () => {
  it("start flat, without terrain", () => {
    expect(DEFAULT_MAP_STYLE).toMatchObject({ view3d: false, terrainEnabled: false });
  });
  it("drop a fixed altitude when its marker moves", () => {
    setRoutes([{ ...emptyRoute("r"), origin: { id: "a", lon: 6.5, lat: 53.2, z: 12 } }], 0);
    moveRouteEnd(0, "origin", 6.51, 53.2);
    expect(getState().routes[0].origin).toEqual({ id: "a", lon: 6.51, lat: 53.2 });
    setRoutes([emptyRoute()], 0);
  });
});
