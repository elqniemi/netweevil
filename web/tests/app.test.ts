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
      // The GTFS editor and the cell layers are panels of their own and send no request from a form.
      if (tool.input !== "editor" && tool.input !== "cells") expect(tool.build ?? tool.buildEach, tool.id).toBeTypeOf("function");
      expect(commonFields(tool).length + fieldGroups(tool).reduce((sum, [, fields]) => sum + fields.length, 0)).toBe(tool.fields.length);
    }
  });
  it("offers the analyses the brief names", () => {
    for (const id of ["route", "directions", "od", "matrix", "service_area", "accessibility", "trip", "transit_route", "simulation", "vrp", "location_allocation", "h3_network", "h3_aggregate"] as const) {
      expect(TOOL_BY_ID[id], id).toBeDefined();
    }
  });
  it("sends the vehicle routing problem of the form, with the first depot for types that name none", () => {
    const problem = {
      fleet: { depots: [{ id: "depot", lon: 6.56, lat: 53.21 }], vehicle_types: [{ type_id: "van", count: 2, capacity: [5] }, { type_id: "bike", depot: "depot" }] },
      jobs: [{ id: "s1", lon: 6.57, lat: 53.22, delivery: [2] }],
      options: { time_limit_s: 1 },
    };
    for (const stored of [problem, JSON.stringify(problem)]) {
      const ctx = { form: { problem: stored }, points: () => [], profileId: "car" } as unknown as BuildContext;
      const body = vrpRequest(ctx) as { request: { fleet: { depots: unknown[]; vehicle_types: Record<string, unknown>[] }; jobs: unknown[]; options: unknown; output: unknown } };
      expect(body.request.fleet.depots).toEqual(problem.fleet.depots);
      expect(body.request.fleet.vehicle_types).toEqual([{ type_id: "van", count: 2, capacity: [5], depot: "depot" }, { type_id: "bike", depot: "depot" }]);
      expect(body.request.jobs).toEqual(problem.jobs);
      expect(body.request.options).toEqual({ time_limit_s: 1 });
      expect(body.request.output).toEqual({ geometry: true });
    }
    expect(TOOL_BY_ID.vrp.ready({ form: { problem }, points: () => [], profileId: "car" } as unknown as BuildContext)).toBeNull();
    expect(TOOL_BY_ID.vrp.ready({ form: {}, points: () => [], profileId: "car" } as unknown as BuildContext)).toBe("Depots: Add at least one depot");
  });
  it("adds the cost model of the form to the requests that take one", () => {
    const model = { per_km: 0.35, zones: [{ id: "centre", entry_charge: 5, polygon: [[[6.5, 53.2], [6.6, 53.2], [6.6, 53.3], [6.5, 53.2]]] }] };
    const route = { id: "r", origin: { id: "o", lon: 6.5, lat: 53.2 }, destination: { id: "d", lon: 6.6, lat: 53.3 }, vias: [] };
    const ctx = (form: Record<string, unknown>) => ({ form, points: () => [{ id: "p", lon: 6.5, lat: 53.2 }], routes: [{ route, index: 0 }], profileId: "car", engineMode: "auto" }) as unknown as BuildContext;
    const routed = TOOL_BY_ID.route.buildEach!(ctx({ cost_model: model }), route, 0) as { request: Record<string, unknown> };
    expect(routed.request.cost_model).toEqual(model);
    expect((TOOL_BY_ID.route.buildEach!(ctx({}), route, 0) as { request: Record<string, unknown> }).request.cost_model).toBeUndefined();
    const matrix = TOOL_BY_ID.matrix.build!(ctx({ cost_model: JSON.stringify(model) })) as { request: { origins: Record<string, unknown> } };
    expect(matrix.request.origins.cost_model).toEqual(model);
    const reach = TOOL_BY_ID.accessibility.build!(ctx({ cost_model: model, impedance: "money", thresholds_s: "5, 10" })) as { request: Record<string, unknown> };
    expect(reach.request.impedance).toBe("money");
    for (const id of ["route", "directions", "waypoints", "od", "matrix", "accessibility", "service_area", "betweenness", "trip"] as const) {
      expect(TOOL_BY_ID[id].fields.find((field) => field.key === "cost_model")?.editor, id).toBe("cost_model");
    }
  });
  it("gives every JSON field of a request a form, except whole profile documents", () => {
    const plain = TOOLS.flatMap((tool) => tool.fields.filter((field) => field.type === "json" && !field.editor).map((field) => `${tool.id}.${field.key}`));
    expect([...new Set(plain.map((name) => name.split(".")[1]))]).toEqual(["profile_inline"]);
  });
  it("leaves out a scenario that names no road, and names one that has none", () => {
    const route = { id: "r", origin: { id: "o", lon: 6.5, lat: 53.2 }, destination: { id: "d", lon: 6.6, lat: 53.3 }, vias: [] };
    const build = (scenario: unknown) => (TOOL_BY_ID.route.buildEach!({ form: { scenario }, points: () => [], routes: [{ route, index: 0 }], profileId: "car", engineMode: "auto" } as unknown as BuildContext, route, 0) as { request: Record<string, unknown> }).request.scenario;
    expect(build({ features: [] })).toBeUndefined();
    expect(build({ id: "x" })).toBeUndefined();
    expect(build({ features: [{ source_feature_id: 7, force_closed: true }] })).toEqual({ id: "scenario", features: [{ source_feature_id: 7, force_closed: true }] });
  });
  it("passes a pasted VROOM problem on as one", () => {
    const vroom = { vehicles: [{ id: 1, start: [6.56, 53.21] }], jobs: [{ id: 1, location: [6.57, 53.22] }] };
    const ctx = { form: { problem: vroom }, points: () => [], profileId: "car" } as unknown as BuildContext;
    expect(vrpRequest(ctx)).toEqual({ vroom, output: { geometry: true } });
  });
});
