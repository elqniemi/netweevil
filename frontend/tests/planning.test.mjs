import assert from "node:assert/strict";
import test from "node:test";
import { TOOL_BY_ID, fieldDefaults } from "../src/tools/registry.ts";
import { costModelBody, hasCostModel } from "../src/tools/costModel.ts";
import { vroomBody } from "../src/tools/planning.ts";
import { jobFromRow, parsePointTable } from "../src/geo/pointFiles.ts";
import { planFeatures, sitingFeatures } from "../src/geo/plan.ts";
import { distributeBody, numericProperties } from "../src/geo/cells.ts";

const route = { id: "r1", origin: { id: "a", lon: 6.5665, lat: 53.2194 }, destination: { id: "b", lon: 6.5, lat: 53.2 }, vias: [] };

function build(toolId, form = {}, points = {}, files = {}) {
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
    file: (key) => files[key] ?? null,
  };
  const ready = tool.ready(ctx);
  if (ready) return { ready };
  return tool.buildEach ? tool.buildEach(ctx, route, 0) : tool.build(ctx);
}

const rates = { per_km: 0.3, per_minute: 0.1 };

test("a cost model is sent only when a rate or a zone is set", () => {
  assert.equal(costModelBody({}), undefined);
  assert.equal(costModelBody({ optimize: "cheapest", currency: "EUR" }), undefined);
  assert.equal(hasCostModel({ per_km: 0 }), false);
  assert.deepEqual(costModelBody({ ...rates, currency: " EUR " }), { per_km: 0.3, per_minute: 0.1, currency: "EUR" });
  assert.deepEqual(costModelBody({ optimize: "generalized", per_km: 0.3, value_of_time_per_hour: 12 }), { optimize: "generalized", per_km: 0.3, value_of_time_per_hour: 12 });
  assert.deepEqual(costModelBody({ zones: '[{"id": "c", "cells": ["881969a4a7fffff"], "entry_charge": 4}]' }).zones, [{ id: "c", cells: ["881969a4a7fffff"], entry_charge: 4 }]);
  assert.throws(() => costModelBody({ per_km: -1 }), /must not be negative/);
  assert.throws(() => costModelBody({ optimize: "generalized", per_km: 0.3 }), /value of time/);
  assert.throws(() => costModelBody({ zones: "[" }), /zones/i);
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

const depots = [{ id: "hub", lon: 6.5665, lat: 53.2194 }];
const jobs = [
  { id: "j1", lon: 6.55, lat: 53.21, weight: 3 },
  { id: "j2", lon: 6.58, lat: 53.22, service_s: 120, earliest_s: 32400, latest_s: 36000, pickup: 1 },
];

test("vehicle routing needs a depot and jobs, then builds a job request with the other formats", () => {
  assert.match(build("vrp").ready, /depot/i);
  const body = build("vrp", { service_s: 60 }, { depots, jobs });
  assert.equal(body.async, true);
  assert.deepEqual(body.exports, ["geojson", "csv", "vroom", "sol"]);
  const request = body.request;
  assert.deepEqual(request.fleet.depots, [{ id: "hub", lon: 6.5665, lat: 53.2194 }]);
  assert.deepEqual(request.fleet.vehicle_types, [{ type_id: "van", count: 2, depot: "hub", profile_id: "car", shift: { earliest_s: 28800, latest_s: 61200 } }]);
  assert.deepEqual(request.jobs[0], { id: "j1", lon: 6.55, lat: 53.21, delivery: [3], service_s: 60 });
  assert.deepEqual(request.jobs[1], { id: "j2", lon: 6.58, lat: 53.22, delivery: [1], pickup: [1], service_s: 120, time_windows: [{ earliest_s: 32400, latest_s: 36000 }] });
  assert.deepEqual(request.objective, { minimize: "time" });
  assert.equal(request.options.time_limit_s, 10);
  assert.deepEqual(request.output, { geometry: true });
});

test("minimizing money needs a cost model on every vehicle type", () => {
  const priced = { type_id: "van", count: 1, capacity: 8, fixed_cost: 40, cost_per_hour: 25, cost_model: rates };
  const request = build("vrp", { vehicle_types: [priced], objective: "money" }, { depots, jobs }).request;
  assert.deepEqual(request.fleet.vehicle_types[0], { type_id: "van", count: 1, depot: "hub", profile_id: "car", capacity: [8], fixed_cost: 40, cost_per_hour: 25, cost_model: rates });
  assert.deepEqual(request.objective, { minimize: "money" });
  assert.throws(() => build("vrp", { vehicle_types: [priced, { type_id: "bike", count: 3 }], objective: "money" }, { depots, jobs }), /cost model on every vehicle type/);
  assert.throws(() => build("vrp", { vehicle_types: [priced, { ...priced }] }, { depots, jobs }), /named van/);
  assert.throws(() => build("vrp", { vehicle_types: [{ type_id: "van", count: 1, shift_start: "17:00", shift_end: "08:00" }] }, { depots, jobs }), /shift ends before/);
});

test("jobs can come from a cell layer, and the plan can be stored as a layer", () => {
  const body = build("vrp", { job_layer: "parcels", job_layer_column: "count", job_layer_max_amount: 5, store_layer: "plan" }, { depots });
  assert.deepEqual(body.request.job_layers, [{ layer_id: "parcels", column: "count", max_amount: 5 }]);
  assert.equal(body.store_layer, "plan");
  assert.equal(body.replace_layer, true);
});

test("a VROOM problem is sent as it is, as a job", () => {
  const problem = { vehicles: [{ id: 1, start: [6.56, 53.21] }], jobs: [{ id: 1, location: [6.57, 53.22] }] };
  assert.deepEqual(vroomBody(problem, 5), { vroom: problem, options: { time_limit_s: 5 }, output: { geometry: true }, async: true, exports: ["geojson", "csv", "vroom", "sol"] });
  assert.throws(() => vroomBody({ jobs: [] }, 5), /not a VROOM problem/);
});

const demand = [
  { id: "d1", lon: 6.55, lat: 53.21, weight: 40 },
  { id: "d2", lon: 6.58, lat: 53.22 },
];
const candidates = [
  { id: "c1", lon: 6.56, lat: 53.215 },
  { id: "c2", lon: 6.57, lat: 53.225 },
];

test("location-allocation builds each problem type with its parameters", () => {
  assert.match(build("location_allocation").ready, /demand/i);
  assert.match(build("location_allocation", {}, { demand }).ready, /candidate/i);
  const body = build("location_allocation", {}, { demand, candidates });
  assert.equal(body.async, true);
  assert.deepEqual(body.exports[0], { format: "geojson", max_lines: 5000 });
  assert.deepEqual(body.request.demand, { type: "points", points: [{ id: "d1", lon: 6.55, lat: 53.21, weight: 40 }, { id: "d2", lon: 6.58, lat: 53.22, weight: 1 }] });
  assert.deepEqual(body.request.candidates.points, [{ id: "c1", lon: 6.56, lat: 53.215 }, { id: "c2", lon: 6.57, lat: 53.225 }]);
  assert.deepEqual(body.request.modes, [{ type: "street", name: "street", profile_id: "car", cutoff_s: 1800 }]);
  assert.deepEqual(body.request.problem, { objective: { type: "minimize_impedance" }, facilities: 3 });

  const coverage = build("location_allocation", { problem_type: "maximize_coverage", coverage_s: 300, facilities: 2, budget: 100, site_fixed_cost: 60, capacitated: true, site_capacity: 50 }, { demand, candidates }).request;
  assert.deepEqual(coverage.problem, { objective: { type: "maximize_coverage", coverage: { type: "impedance", max: 300 } }, facilities: 2, budget: 100, capacitated: true });
  assert.deepEqual(coverage.candidates.points[0], { id: "c1", lon: 6.56, lat: 53.215, capacity: 50, fixed_cost: 60 });

  const fewest = build("location_allocation", { problem_type: "minimize_facilities", share: 0.9 }, { demand, candidates }).request;
  assert.deepEqual(fewest.problem, { objective: { type: "minimize_facilities", target: { type: "coverage", coverage: { type: "impedance", max: 600 }, share: 0.9 } } });

  const curve = build("location_allocation", { curve_min: 1, curve_max: 4 }, { demand, candidates }).request;
  assert.deepEqual(curve.problem.curve, { min: 1, max: 4 });
  assert.throws(() => build("location_allocation", { curve_min: 4, curve_max: 1 }, { demand, candidates }), /curve ends before/);
});

test("location-allocation sources: file, cell layer, the demand points and a grid", () => {
  const csv = { name: "d.csv", kind: "csv", text: "lon,lat,people\n6.55,53.21,40\n", rows: 1, columns: ["people"] };
  assert.match(build("location_allocation", { demand_source: "file" }, { candidates }).ready, /demand file/);
  const fromFile = build("location_allocation", { demand_source: "file", demand_weight_column: "people", candidate_source: "demand" }, {}, { la_demand: csv }).request;
  assert.deepEqual(fromFile.demand, { type: "csv", csv: csv.text, columns: { weight: "people" } });
  assert.deepEqual(fromFile.candidates, { type: "demand" });
  const fromLayer = build("location_allocation", { demand_source: "layer", demand_layer: "census", demand_column: "people", candidate_source: "grid", grid_spacing_m: 500, store_layer: "sites" });
  assert.deepEqual(fromLayer.request.demand, { type: "layer", layer_id: "census", column: "people" });
  assert.deepEqual(fromLayer.request.candidates, { type: "grid", spacing_m: 500 });
  assert.equal(fromLayer.store_layer, "sites");
});

test("location-allocation modes carry impedance, cost model and the combination rule", () => {
  const modes = [
    { name: "car", type: "street", cutoff_s: 900, impedance: "generalized", cost_model: { ...rates, value_of_time_per_hour: 12 } },
    { name: "bike", type: "street", profile_id: "bicycle" },
  ];
  const request = build("location_allocation", { modes, combine_rule: "logsum", logsum_scale: 0.5, direction: "from_facility" }, { demand, candidates }).request;
  assert.deepEqual(request.modes[0], { type: "street", name: "car", profile_id: "car", impedance: "generalized", cost_model: { ...rates, value_of_time_per_hour: 12 }, cutoff_s: 900 });
  assert.deepEqual(request.modes[1], { type: "street", name: "bike", profile_id: "bicycle" });
  assert.deepEqual(request.combine, { rule: { type: "logsum", scale: 0.5 } });
  assert.equal(request.direction, "from_facility");
  assert.throws(() => build("location_allocation", { modes: [{ name: "car", type: "street", impedance: "money" }] }, { demand, candidates }), /rates of the cost model/);
  assert.throws(() => build("location_allocation", { modes: [{ name: "pt", type: "transit" }] }, { demand, candidates }), /transit feed/);
});

test("point files: CSV with lon and lat or WKT, and GeoJSON points", () => {
  const csv = parsePointTable("id,lon,lat,delivery,service_s\na,6.55,53.21,3,120\nb,,53.2,1,0\nc,6.6,53.25,,\n");
  assert.equal(csv.kind, "csv");
  assert.equal(csv.rows.length, 2);
  assert.equal(csv.skipped, 1);
  assert.deepEqual(jobFromRow(csv.rows[0], "x"), { id: "a", lon: 6.55, lat: 53.21, weight: 3, pickup: undefined, service_s: 120, earliest_s: undefined, latest_s: undefined });
  const wkt = parsePointTable('name,wkt\nsite,"POINT (6.55 53.21)"\n');
  assert.deepEqual([wkt.rows[0].lon, wkt.rows[0].lat], [6.55, 53.21]);
  const geojson = parsePointTable(JSON.stringify({ type: "FeatureCollection", features: [{ type: "Feature", geometry: { type: "Point", coordinates: [6.5, 53.2] }, properties: { weight: 7 } }] }));
  assert.equal(geojson.kind, "geojson");
  assert.equal(jobFromRow(geojson.rows[0], "job_1").id, "job_1");
  assert.equal(jobFromRow(geojson.rows[0], "job_1").weight, 7);
  assert.throws(() => parsePointTable("{"), /not valid GeoJSON/);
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
