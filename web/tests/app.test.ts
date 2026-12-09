import { describe, expect, it } from "vitest";
import { parsePointsCsv, parsePointsGeojson } from "../src/state/points";
import { decodeShare, encodeShare } from "../src/state/share";
import { getState, type AppState } from "../src/state/store";
import { TOOLS, TOOL_BY_ID, commonFields, fieldGroups, vrpRequest } from "../src/tools/catalog";
import type { BuildContext } from "../src/tools/registry";

describe("point files", () => {
  it("reads lon/lat columns under any of their usual names", () => {
    const points = parsePointsCsv("name,Longitude,Latitude,demand\nA,6.56,53.21,12\nB,6.57,53.22,\nbad,x,y,1\n", "p");
    expect(points).toHaveLength(2);
    expect(points[0]).toMatchObject({ id: "A", lon: 6.56, lat: 53.21, weight: 12 });
    expect(points[1].weight).toBeUndefined();
  });
  it("reads semicolon files and gives duplicate ids a fresh one", () => {
    const points = parsePointsCsv("id;x;y\n1;6.5;53.2\n1;6.6;53.3\n", "p");
    expect(points).toHaveLength(2);
    expect(points[0].id).not.toBe(points[1].id);
  });
  it("says what is missing", () => {
    expect(() => parsePointsCsv("a,b\n1,2\n", "p")).toThrow(/lon and lat/);
  });
  it("reads GeoJSON points and skips other geometry", () => {
    const text = JSON.stringify({
      type: "FeatureCollection",
      features: [
        { type: "Feature", geometry: { type: "Point", coordinates: [6.5, 53.2] }, properties: { name: "depot", weight: 3 } },
        { type: "Feature", geometry: { type: "LineString", coordinates: [[0, 0], [1, 1]] }, properties: {} },
      ],
    });
    expect(parsePointsGeojson(text, "p")).toEqual([{ id: "depot", lon: 6.5, lat: 53.2, weight: 3 }]);
  });
});

describe("shared links", () => {
  it("carry the tool, its points and its options", () => {
    const state: AppState = {
      ...getState(),
      tool: "matrix",
      routes: [{ id: "r", origin: { id: "o", lon: 6.5665, lat: 53.2194 }, destination: { id: "d", lon: 6.7, lat: 53.3 }, vias: [] }],
      points: { origins: [{ id: "a", lon: 6.51234567, lat: 53.2 }], destinations: [{ id: "b", lon: 6.6, lat: 53.25, weight: 4 }] },
      form: { matrix: { geometry: "full" } },
      viewport: { bbox: null, center: [6.55, 53.22], zoom: 12.34 },
    };
    const patch = decodeShare(encodeShare(state));
    expect(patch?.tool).toBe("matrix");
    expect(patch?.routes?.[0].destination).toMatchObject({ lon: 6.7, lat: 53.3 });
    expect(patch?.points?.origins[0].lon).toBe(6.51235);
    expect(patch?.points?.destinations[0].weight).toBe(4);
    expect(patch?.form?.matrix).toEqual({ geometry: "full" });
    expect(patch?.viewport?.zoom).toBe(12.3);
  });
  it("ignore what is not a shared state", () => {
    expect(decodeShare("not json")).toBeNull();
    expect(decodeShare(encodeURIComponent("{}"))).toBeNull();
  });
});

describe("tool catalog", () => {
  it("has unique ids and a form for every tool", () => {
    const ids = TOOLS.map((tool) => tool.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const tool of TOOLS) {
      expect(tool.build ?? tool.buildEach, tool.id).toBeTypeOf("function");
      expect(commonFields(tool).length + fieldGroups(tool).reduce((sum, [, fields]) => sum + fields.length, 0)).toBe(tool.fields.length);
    }
  });
  it("offers the analyses the brief names", () => {
    for (const id of ["route", "directions", "od", "matrix", "service_area", "accessibility", "trip", "transit_route", "simulation", "vrp", "location_allocation", "h3_network", "h3_aggregate"] as const) {
      expect(TOOL_BY_ID[id], id).toBeDefined();
    }
  });
  it("builds a vehicle routing problem from depot and stops", () => {
    const slots: Record<string, { id: string; lon: number; lat: number; weight?: number; latest_s?: number }[]> = {
      depot: [{ id: "depot", lon: 6.56, lat: 53.21 }],
      stops: [
        { id: "s1", lon: 6.57, lat: 53.22, weight: 2 },
        { id: "s2", lon: 6.58, lat: 53.23, latest_s: 3600 },
      ],
    };
    const ctx = { form: { vehicles: 2, capacity: 5, shift_duration_s: 7200, service_s: 60, time_limit_s: 1 }, points: (slot: string) => slots[slot] ?? [], profileId: "car" } as unknown as BuildContext;
    const body = vrpRequest(ctx) as { request: { fleet: { depots: unknown[]; vehicle_types: Record<string, unknown>[] }; jobs: Record<string, unknown>[]; options: Record<string, unknown>; output: Record<string, unknown> } };
    const request = body.request;
    expect(request.fleet.depots).toEqual([{ id: "depot", lon: 6.56, lat: 53.21 }]);
    expect(request.fleet.vehicle_types[0]).toMatchObject({ depot: "depot", count: 2, capacity: [5], open_end: false, profile_id: "car", shift: { earliest_s: 0, latest_s: 7200 } });
    expect(request.jobs[0]).toMatchObject({ id: "s1", delivery: [2], service_s: 60, required: true });
    expect(request.jobs[1]).toMatchObject({ id: "s2", delivery: [1], time_windows: [{ earliest_s: 0, latest_s: 3600 }] });
    expect(request.options).toMatchObject({ seed: 0, time_limit_s: 1 });
    expect(request.output).toEqual({ geometry: true });
  });
  it("passes a pasted VROOM problem on as one", () => {
    const vroom = { vehicles: [{ id: 1, start: [6.56, 53.21] }], jobs: [{ id: 1, location: [6.57, 53.22] }] };
    const ctx = { form: { problem_json: JSON.stringify(vroom) }, points: () => [], profileId: "car" } as unknown as BuildContext;
    expect(vrpRequest(ctx)).toEqual({ vroom, output: { geometry: true } });
  });
});
