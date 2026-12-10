import assert from "node:assert/strict";
import test from "node:test";
import { TOOL_BY_ID, fieldDefaults } from "../src/tools/registry.ts";
import { costModelBody, costModelDocument, firstIssue, hasCostModel } from "../src/tools/costModel.ts";
import { VRP_EXPORTS, importVrpProblem, sitingExports } from "../src/tools/planning.ts";
import { planFeatures, sitingFeatures } from "../src/geo/plan.ts";
import { distributeBody, numericProperties } from "../src/geo/cells.ts";

const route = { id: "r1", origin: { id: "a", lon: 6.5665, lat: 53.2194 }, destination: { id: "b", lon: 6.5, lat: 53.2 }, vias: [] };

function build(toolId, form = {}, points = {}) {
  const tool = TOOL_BY_ID[toolId];
  const ctx = {
    form: { ...fieldDefaults(tool), ...form },
    points: (slot) => points[slot] ?? [],
    routes: [{ route, index: 0 }],
    profileId: "car",
    feedId: null,
    engineMode: "auto",
    service: null,
    viewportBbox: null,
    viewportZoom: null,
  };
  const ready = tool.ready(ctx);
  if (ready) return { ready };
  return tool.buildEach ? tool.buildEach(ctx, route, 0) : tool.build(ctx);
}

const rates = { per_km: 0.3, per_minute: 0.1 };

test("a cost model is sent only when a rate or a zone is set", () => {
  assert.equal(costModelBody({}), undefined);
  assert.equal(costModelBody(""), undefined);
  assert.equal(costModelBody({ optimize: "cheapest", currency: "EUR" }), undefined);
  assert.equal(hasCostModel({ per_km: 0 }), false);
  assert.equal(hasCostModel({ zones: [] }), false);
  assert.deepEqual(costModelBody({ ...rates, currency: "EUR" }), { per_km: 0.3, per_minute: 0.1, currency: "EUR" });
  assert.deepEqual(costModelBody({ optimize: "generalized", per_km: 0.3, value_of_time_per_hour: 12 }), { optimize: "generalized", per_km: 0.3, value_of_time_per_hour: 12 });
  assert.throws(() => costModelBody({ per_km: -1 }), /Cost model: Per km: Must be 0 or more/);
  assert.throws(() => costModelBody({ optimize: "generalized", per_km: 0.3 }), /Value of time per hour: Needed to weigh time against money/);
});

test("the cost model is read from a document, from JSON text and from a session saved before the form", () => {
  assert.deepEqual(costModelBody('{"per_km": 0.3}'), { per_km: 0.3 });
  assert.deepEqual(costModelBody({ zones: '[{"id": "c", "cells": ["881969a4a7fffff"], "entry_charge": 4}]' }).zones, [{ id: "c", cells: ["881969a4a7fffff"], entry_charge: 4 }]);
  assert.deepEqual(costModelDocument({ per_km: 1, zones: "  " }), { per_km: 1 });
  assert.throws(() => costModelBody({ zones: "[" }), /zones/i);
  assert.throws(() => costModelBody("{"), /not valid JSON/);
  // A problem in a zone is named by its table, row and column.
  assert.equal(firstIssue("cost_model", { zones: [{ id: "a", cells: ["881969a4a7fffff"] }, { id: "a b", cells: ["881969a4a7fffff"] }] }), "Zones, row 2, Id: Letters, digits, _ and - only");
});

test("route, trip, service area and accessibility carry the cost model where the API takes it", () => {
  assert.equal(build("route").request.cost_model, undefined);
  assert.deepEqual(build("route", { cost_model: { ...rates, optimize: "cheapest" } }).request.cost_model, { optimize: "cheapest", per_km: 0.3, per_minute: 0.1 });
  const stops = [1, 2, 3].map((i) => ({ id: `s${i}`, lon: 6.5 + i / 100, lat: 53.2 }));
  assert.deepEqual(build("trip", { cost_model: rates }, { stops }).request.cost_model, rates);

  const origins = [{ id: "o", lon: 6.56, lat: 53.21 }];
  // Time thresholds take no model even when rates are typed.
  assert.equal(build("service_area", { cost_model: rates }, { origins }).request.cost_model, undefined);
  const priced = build("service_area", { metric: "money", thresholds: "2, 5", cost_model: rates }, { origins }).request;
  assert.deepEqual(priced.cost_model, rates);
  assert.deepEqual(priced.thresholds.map((t) => [t.limit, t.metric]), [[2, "money"], [5, "money"]]);
  assert.throws(() => build("service_area", { metric: "money" }, { origins }), /cost model/);
  assert.ok(!TOOL_BY_ID.service_area_sequence.fields.some((f) => f.key === "cost_model"));
});

test("every JSON field of a tool but the inline profile has a form editor", () => {
  const plain = Object.values(TOOL_BY_ID).flatMap((tool) => tool.fields.filter((f) => f.type === "json" && !f.editor).map((f) => f.key));
  assert.deepEqual([...new Set(plain)], ["profile_inline"]);
});

test("the documents of the form editors are sent as the request takes them, stored as objects or as JSON text", () => {
  const scenario = { id: "works", features: [{ source_feature_id: 7, force_closed: true }] };
  const constraints = [{ component: "shade_fraction", max_value: 0.4 }];
  const request = build("route", { scenario, avoid: '{"source_feature_ids":[1]}', component_constraints: constraints, snap_attribute_filters: { indoor_location: "outdoor" } }).request;
  assert.deepEqual(request.scenario, scenario);
  assert.deepEqual(request.avoid, { source_feature_ids: [1] });
  assert.deepEqual(request.constraints, constraints);
  assert.deepEqual(request.snap.attribute_filters, { indoor_location: "outdoor" });
  assert.throws(() => build("route", { avoid: "{" }), /avoid/i);
});

const depots = [{ id: "hub", lon: 6.5665, lat: 53.2194 }];
const jobs = [
  { id: "j1", lon: 6.55, lat: 53.21, delivery: [3] },
  { id: "j2", lon: 6.58, lat: 53.22, service_s: 120, time_windows: [{ earliest_s: 32400, latest_s: 36000 }] },
];
const van = { type_id: "van", count: 2, profile_id: "car" };
const problem = (extra = {}) => ({ fleet: { depots, vehicle_types: [van] }, jobs, ...extra });

test("vehicle routing needs a depot and jobs, then builds a job request with the other formats", () => {
  assert.equal(build("vrp").ready, "Depots: Add at least one depot");
  assert.equal(build("vrp", { problem: { fleet: { depots, vehicle_types: [van] } } }).ready, "Jobs: Add at least one job or shipment");
  const body = build("vrp", { problem: problem({ options: { time_limit_s: 5 } }) });
  assert.equal(body.async, true);
  assert.deepEqual(body.exports, VRP_EXPORTS);
  assert.deepEqual(VRP_EXPORTS, ["geojson", "csv", "vroom", "sol"]);
  const request = body.request;
  assert.equal(request.analysis_id, "console_vrp");
  assert.deepEqual(request.fleet.depots, depots);
  // A type without a depot of its own starts at the first one.
  assert.deepEqual(request.fleet.vehicle_types, [{ ...van, depot: "hub" }]);
  assert.deepEqual(request.jobs, jobs);
  assert.equal(request.options.time_limit_s, 5);
  assert.deepEqual(request.output, { geometry: true });
  // The problem can also be held as JSON text, as the JSON view leaves it while it is typed.
  assert.deepEqual(build("vrp", { problem: JSON.stringify(problem()) }).request.jobs, jobs);
  assert.throws(() => build("vrp", { problem: "{" }), /not valid JSON/);
});

test("vehicle routing names the row and column of a problem", () => {
  const priced = { ...van, cost_model: rates };
  assert.deepEqual(build("vrp", { problem: problem({ fleet: { depots, vehicle_types: [priced] }, objective: { minimize: "money" } }) }).request.objective, { minimize: "money" });
  assert.match(build("vrp", { problem: problem({ objective: { minimize: "money" } }) }).ready, /^Vehicle types, row 1, .*cost model/i);
  assert.equal(build("vrp", { problem: problem({ fleet: { depots, vehicle_types: [van, { ...van }] } }) }).ready, "Vehicle types, row 2, Id: Row 1 already uses this id");
  assert.equal(build("vrp", { problem: problem({ fleet: { depots, vehicle_types: [{ ...van, depot: "nowhere" }] } }) }).ready, 'Vehicle types, row 1, Depot: "nowhere" is not one of the choices');
  assert.equal(build("vrp", { problem: problem({ jobs: [{ ...jobs[1], time_windows: [{ earliest_s: 7200, latest_s: 3600 }] }] }) }).ready, "Jobs, row 1, Until: Ends before it starts");
});

test("jobs can come from a cell layer, and the plan can be stored as a layer", () => {
  const layers = [{ layer_id: "parcels", column: "count", max_amount: 5 }];
  const body = build("vrp", { problem: { fleet: { depots, vehicle_types: [van] }, job_layers: layers }, store_layer: "plan" });
  assert.deepEqual(body.request.job_layers, layers);
  assert.equal(body.store_layer, "plan");
  assert.equal(body.replace_layer, true);
  // Without a layer of jobs there is nothing to store on cells.
  assert.equal(build("vrp", { problem: problem(), store_layer: "plan" }).store_layer, undefined);
});

const vroom = {
  vehicles: [{ id: 1, start: [6.56, 53.21], end: [6.56, 53.21], capacity: [10], time_window: [28800, 61200] }],
  jobs: [{ id: 5, location: [6.55, 53.215], service: 120, delivery: [2], time_windows: [[32400, 36000]] }],
};

test("a VROOM file fills the tables of the form", () => {
  const { problem: imported, notes } = importVrpProblem(JSON.stringify(vroom));
  assert.deepEqual(notes, []);
  assert.deepEqual(imported.fleet.depots, [{ id: "depot1", lon: 6.56, lat: 53.21 }]);
  assert.deepEqual(imported.fleet.vehicle_types, [{ type_id: "v1", count: 1, depot: "depot1", capacity: [10], shift: { earliest_s: 28800, latest_s: 61200 } }]);
  assert.deepEqual(imported.jobs, [{ id: "5", lon: 6.55, lat: 53.215, delivery: [2], service_s: 120, time_windows: [{ earliest_s: 32400, latest_s: 36000 }] }]);
  assert.equal(build("vrp", { problem: imported }).request.jobs.length, 1);
  // The same problem wrapped as a body of this API, and a request of this API.
  assert.deepEqual(importVrpProblem(JSON.stringify({ vroom })).problem, imported);
  assert.deepEqual(importVrpProblem(JSON.stringify({ request: problem() })).problem, problem());
  assert.deepEqual(importVrpProblem(JSON.stringify(problem())).problem, problem());
  assert.throws(() => importVrpProblem("{"), /not valid JSON/);
  assert.throws(() => importVrpProblem("[]"), /not a JSON object/);
  assert.throws(() => importVrpProblem('{"type":"FeatureCollection"}'), /neither a VROOM problem nor a vehicle routing request/);
});

test("a VROOM problem with its own matrices is sent as it is, as a job", () => {
  const indexed = { vehicles: [{ id: 1, start_index: 0 }], jobs: [{ id: 1, location_index: 1 }], matrices: { car: { durations: [[0, 60], [60, 0]] } } };
  const imported = importVrpProblem(JSON.stringify(indexed));
  assert.deepEqual(imported.problem, { vroom: indexed });
  assert.equal(imported.notes.length, 1);
  assert.deepEqual(build("vrp", { problem: imported.problem }), { output: { geometry: true }, vroom: indexed, async: true, exports: VRP_EXPORTS });
  // A VROOM problem pasted into the JSON view is sent the same way.
  assert.deepEqual(build("vrp", { problem: vroom }), { vroom, output: { geometry: true }, async: true, exports: VRP_EXPORTS });
});

const demand = [
  { id: "d1", lon: 6.55, lat: 53.21, weight: 40 },
  { id: "d2", lon: 6.58, lat: 53.22 },
];
const candidates = [
  { id: "c1", lon: 6.56, lat: 53.215 },
  { id: "c2", lon: 6.57, lat: 53.225 },
];
const street = { type: "street", name: "street", profile_id: "car", cutoff_s: 1800 };
const siting = (extra = {}) => ({ demand: { type: "points", points: demand }, candidates: { type: "points", points: candidates }, modes: [street], problem: { objective: { type: "minimize_impedance" }, facilities: 1 }, ...extra });

test("location-allocation builds a job request with the map layer and the tables", () => {
  assert.equal(build("location_allocation").ready, "Demand from, Demand points: Add at least one demand point");
  const body = build("location_allocation", { request: siting() });
  assert.equal(body.async, true);
  assert.deepEqual(body.exports, sitingExports(5000));
  assert.deepEqual(body.exports[0], { format: "geojson", max_lines: 5000 });
  assert.deepEqual(body.request, { analysis_id: "console_location_allocation", ...siting() });
  assert.deepEqual(build("location_allocation", { request: siting(), max_lines: 200 }).exports[0], { format: "geojson", max_lines: 200 });
});

test("location-allocation asks each goal for its own parameters", () => {
  const ready = (problem) => build("location_allocation", { request: siting({ problem }) }).ready;
  assert.match(ready({ objective: { type: "minimize_impedance" } }), /Give the number of sites, or a budget/);
  assert.match(ready({ objective: { type: "maximize_coverage" }, facilities: 2 }), /^Problem, /);
  assert.equal(ready({ objective: { type: "maximize_coverage", coverage: { type: "impedance", max: 300 } }, facilities: 2, budget: 100, capacitated: true }), undefined);
  assert.equal(ready({ objective: { type: "minimize_facilities", target: { type: "coverage", coverage: { type: "impedance", max: 600 }, share: 0.9 } } }), undefined);
  assert.match(ready({ objective: { type: "maximize_attendance", decay: { type: "linear" } }, facilities: 2 }), /Needed|needs/i);
});

test("location-allocation sources: a cell layer, the demand points, a grid, and files kept as written", () => {
  const fromLayer = build("location_allocation", { request: siting({ demand: { type: "layer", layer_id: "census", column: "people" }, candidates: { type: "grid", spacing_m: 500 } }), store_layer: "sites" });
  assert.deepEqual(fromLayer.request.demand, { type: "layer", layer_id: "census", column: "people" });
  assert.deepEqual(fromLayer.request.candidates, { type: "grid", spacing_m: 500 });
  assert.equal(fromLayer.store_layer, "sites");
  assert.equal(fromLayer.replace_layer, true);
  assert.equal(build("location_allocation", { request: siting(), store_layer: "sites" }).store_layer, undefined);
  // The form has no fields for CSV text, but a request that has it is not refused.
  const csv = { type: "csv", csv: "lon,lat,people\n6.55,53.21,40\n", columns: { weight: "people" } };
  assert.deepEqual(build("location_allocation", { request: siting({ demand: csv, candidates: { type: "demand" } }) }).request.demand, csv);
});

test("location-allocation modes carry impedance, cost model and the combination rule", () => {
  const modes = [
    { type: "street", name: "car", profile_id: "car", impedance: "generalized", cost_model: { ...rates, value_of_time_per_hour: 12 }, cutoff_s: 900 },
    { type: "street", name: "bike", profile_id: "bicycle" },
  ];
  const combine = { rule: { type: "logsum", scale: 0.5 } };
  const request = build("location_allocation", { request: siting({ modes, combine, direction: "from_facility" }) }).request;
  assert.deepEqual(request.modes, modes);
  assert.deepEqual(request.combine, combine);
  assert.equal(request.direction, "from_facility");
  assert.match(build("location_allocation", { request: siting({ modes: [{ type: "transit", name: "pt" }] }) }).ready, /^Travel modes|^Modes/);
});

test("a plan becomes one line per route, numbered stops, depots and unassigned jobs", () => {
  const stop = (type, id, lon) => ({ type, id, location: [lon, 53.2], arrival_s: 0, departure_s: 0, load: [1] });
  const data = {
    result: {
      routes: [
        { vehicle: "van-1", stop_count: 2, distance_m: 100, geometry: [[6.5, 53.2], [6.51, 53.2], [6.52, 53.2]], stops: [stop("start", "hub", 6.5), stop("job", "a", 6.51), stop("job", "b", 6.52), stop("end", "hub", 6.5)] },
        { vehicle: "van-2", stops: [stop("start", "hub", 6.5), stop("job", "c", 6.49), stop("end", "hub", 6.5)] },
      ],
      unassigned: [{ type: "job", id: "z", location: [6.4, 53.1], reason: "time_window" }],
    },
  };
  const features = planFeatures(data).features;
  const kinds = (kind) => features.filter((f) => f.properties._kind === kind);
  assert.equal(kinds("plan_routes").length, 2);
  assert.deepEqual(kinds("plan_routes").map((f) => [f.properties._part, f.properties._straight]), [[0, 0], [1, 1]]);
  assert.deepEqual(kinds("plan_stops").map((f) => [f.properties._part, f.properties._label]), [[0, "1"], [0, "2"], [1, "1"]]);
  assert.equal(kinds("plan_depots").length, 4);
  assert.deepEqual(kinds("plan_unassigned").map((f) => f.properties.reason), ["time_window"]);
});

test("a location-allocation result draws the sites and lines of its GeoJSON export", () => {
  const point = (properties, lon) => ({ type: "Feature", geometry: { type: "Point", coordinates: [lon, 53.2] }, properties });
  const line = (properties) => ({ type: "Feature", geometry: { type: "LineString", coordinates: [[6.5, 53.2], [6.6, 53.2]] }, properties });
  const content = {
    type: "FeatureCollection",
    features: [point({ kind: "facility", id: "north", candidate: 4 }, 6.5), point({ kind: "facility", id: "south", candidate: 1 }, 6.6), line({ kind: "allocation", facility: "south", weight: 10 }), line({ kind: "allocation", facility: "north", weight: 40 })],
  };
  const features = sitingFeatures({ result: {}, exports: [{ format: "csv", table: "sites", content: "id\n" }, { format: "geojson", content }] }).features;
  const sites = features.filter((f) => f.properties._kind === "siting_sites");
  const lines = features.filter((f) => f.properties._kind === "siting_lines");
  assert.deepEqual(sites.map((f) => [f.properties.id, f.properties._part, f.properties._label]), [["north", 0, "1"], ["south", 1, "2"]]);
  assert.deepEqual(lines.map((f) => [f.properties._part, f.properties._share]), [[1, 0.25], [0, 1]]);
  assert.equal(sitingFeatures({ result: {} }).features.length, 0);
});

test("polygon demand is sent to a cell layer at a resolution", () => {
  const text = JSON.stringify({ type: "FeatureCollection", features: [{ type: "Feature", geometry: { type: "Polygon", coordinates: [] }, properties: { name: "a", people: 120, area: 2.5 } }] });
  assert.deepEqual(numericProperties(text), ["people", "area"]);
  const body = distributeBody(text, { layerId: "census", value: "people", resolution: 9, column: "" });
  assert.equal(body.value, "people");
  assert.equal(body.resolution, 9);
  assert.deepEqual(body.store_layer, { layer_id: "census" });
  assert.equal(distributeBody(text, { layerId: "census", value: "", resolution: 8, column: "n" }).value, undefined);
  assert.throws(() => distributeBody("{", { layerId: "x", value: "", resolution: 8, column: "" }), /not valid JSON/);
  assert.throws(() => distributeBody('{"type":"Feature"}', { layerId: "x", value: "", resolution: 8, column: "" }), /FeatureCollection/);
});
