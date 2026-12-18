import assert from "node:assert/strict";
import test from "node:test";
import { TOOL_BY_ID, fieldDefaults } from "../src/tools/registry.ts";
import { bottleneckTable, closedStructureIds, closureChange, resilienceFeatures, resilienceStyle, routePoints } from "../src/tools/resilience.ts";
import { styleFeatures } from "../src/geo/features.ts";

const origin = { id: "rotterdam", lon: 4.4777, lat: 51.9244 };
const destination = { id: "warsaw", lon: 21.0122, lat: 52.2297 };

function body(form = {}, routes = [{ route: { id: "r1", origin, destination, vias: [] }, index: 0 }]) {
  const tool = TOOL_BY_ID.bottlenecks;
  return tool.build({ form: { ...fieldDefaults(tool), ...form }, points: () => [], routes, profileId: "truck_heavy_60t_v1", feedId: null, engineMode: "auto", service: null, viewportBbox: null, viewportZoom: null });
}

const response = {
  service: { dataset_id: "nl_de_pl", profile_id: "truck_heavy_60t_v1" },
  result: {
    analysis_id: "sweep",
    pairs: [
      {
        pair_id: "pair",
        status: "ok",
        routes: [
          { rank: 0, role: "best", travel_time_s: 74860, distance_m: 1230453, certainty: 0.6, lowest_score: 0.6, weakest_section: { way_id: 143581562, score: 0.6, structure_id: "bridge-143581562" }, geometry: [[4.47, 51.92], [14.57, 52.31], [21.01, 52.22]] },
          { rank: 1, role: "alternative", travel_time_s: 80088, distance_m: 1360340, certainty: 0.95, lowest_score: 0.95, geometry: [[4.47, 51.92], [13.0, 51.0], [21.01, 52.22]] },
        ],
      },
    ],
    rows: [
      { pair_id: "pair", structure_id: "bridge-1", kind: "bridge", ref: "A 2", length_m: 40, outcome: "detour", extra_time_s: 120, extra_distance_m: 900 },
      { pair_id: "pair", structure_id: "bridge-143581562", kind: "bridge", ref: "A 12", length_m: 553, outcome: "detour", extra_time_s: 8109.7, extra_distance_m: 112129 },
      { pair_id: "pair", structure_id: "tunnel-7", kind: "tunnel", name: "Haventunnel", length_m: 800, outcome: "no_route" },
      { pair_id: "pair", structure_id: "bridge-9", kind: "bridge", length_m: 30, outcome: "unaffected", extra_time_s: 0 },
    ],
    structures: [
      { id: "bridge-1", kind: "bridge", status: "open", ref: "A 2", length_m: 40, score: 0.99, lon: 9.1, lat: 52.2, lines: [[[9.1, 52.2], [9.101, 52.2]]] },
      { id: "bridge-143581562", kind: "bridge", status: "open", ref: "A 12", length_m: 553, score: 0.6, lon: 14.57, lat: 52.31, lines: [[[14.57, 52.31], [14.58, 52.31]], [[14.58, 52.312], [14.57, 52.312]]] },
      { id: "tunnel-7", kind: "tunnel", status: "open", name: "Haventunnel", length_m: 800, lon: 4.5, lat: 51.9, lines: [] },
      { id: "bridge-5", kind: "bridge", status: "closed", length_m: 60, lon: 10, lat: 52, lines: [[[10, 52], [10.001, 52]]] },
    ],
  },
};

test("the bottlenecks tool sends the placed routes as pairs, with certainty only when the form has it", () => {
  const plain = body();
  assert.equal(TOOL_BY_ID.bottlenecks.path, "/v1/resilience/bottlenecks");
  assert.equal(plain.profile_id, "truck_heavy_60t_v1");
  assert.equal(plain.current, undefined);
  assert.deepEqual(plain.request.pairs, [{ id: "pair", origin, destination }]);
  assert.deepEqual(plain.request.alternatives, { max_routes: 3 });
  assert.equal(plain.request.candidates, "best_route");
  assert.equal(plain.request.certainty, undefined);

  const scored = body({ use_current: false, time_per_halving_s: 7200, min_score: 0.5, scores: '[{"structure_id": "bridge-1", "score": 0.8}]', candidates: "all_routes" });
  assert.equal(scored.current, false);
  assert.deepEqual(scored.request.certainty, { scores: [{ structure_id: "bridge-1", score: 0.8 }], time_per_halving_s: 7200, min_score: 0.5 });
  assert.equal(scored.request.candidates, "all_routes");

  const second = { route: { id: "r2", origin: destination, destination: origin, vias: [] }, index: 1 };
  const two = body({}, [{ route: { id: "r1", origin, destination, vias: [] }, index: 0 }, second]);
  assert.deepEqual(two.request.pairs.map((pair) => pair.id), ["pair_1", "pair_2"]);
});

test("the bottleneck table lists no-route structures first, then by extra time", () => {
  const rows = bottleneckTable(response);
  assert.deepEqual(rows.map((row) => row.structureId), ["tunnel-7", "bridge-143581562", "bridge-1"]);
  assert.equal(rows[0].extraTimeS, null);
  assert.equal(rows[0].label, "Haventunnel");
  assert.equal(rows[1].label, "A 12");
  assert.equal(rows[1].extraTimeS, 8109.7);
  assert.equal(bottleneckTable(response, 1).length, 1);
  assert.deepEqual(bottleneckTable({ result: {} }), []);
  // A result without its envelope reads the same.
  assert.equal(bottleneckTable(response.result).length, 3);
});

test("routes report time, certainty and the weakest section", () => {
  const routes = routePoints(response);
  assert.equal(routes.length, 2);
  assert.deepEqual(routes[0], { pairId: "pair", rank: 0, role: "best", travelTimeS: 74860, distanceM: 1230453, certainty: 0.6, lowestScore: 0.6, weakest: "bridge-143581562" });
  assert.equal(routes[1].weakest, null);
});

test("a click closes an open structure and reopens a closed one", () => {
  assert.deepEqual(closureChange("bridge-1", true), { close: { structure_ids: ["bridge-1"] } });
  assert.deepEqual(closureChange("bridge-1", false), { reopen: { structure_ids: ["bridge-1"] } });
  assert.deepEqual(closedStructureIds({ revision: 3, closures: { structure_ids: ["bridge-5"], way_ids: [1] } }), ["bridge-5"]);
  assert.deepEqual(closedStructureIds({ revision: 0, closures: {} }), []);
  assert.deepEqual(closedStructureIds(null), []);
});

test("routes and structures become map features, with the worst outcome of each structure", () => {
  const collection = resilienceFeatures(response);
  const routes = collection.features.filter((f) => f.properties._kind === "resilience_routes");
  const structures = collection.features.filter((f) => f.properties._kind === "resilience_structures");
  assert.equal(routes.length, 2);
  assert.equal(routes[0].geometry.type, "LineString");
  assert.equal(structures.length, 4);
  const byId = Object.fromEntries(structures.map((f) => [f.properties.structure_id, f]));
  assert.equal(byId["bridge-143581562"].geometry.type, "MultiLineString");
  assert.equal(byId["bridge-143581562"].properties.extra_time_s, 8109.7);
  assert.equal(byId["tunnel-7"].geometry.type, "Point");
  assert.equal(byId["tunnel-7"].properties.outcome, "no_route");
  assert.equal(byId["bridge-5"].properties.status, "closed");
  assert.equal(resilienceFeatures(null).features.length, 0);
});

test("structures are coloured by status, by score or by extra time", () => {
  const palette = { open: "open", closed: "closed", blocked: "blocked", route: "route", alternative: "alternative", ramp: (t) => `ramp:${t.toFixed(2)}` };
  const structure = (properties) => ({ _kind: "resilience_structures", ...properties });
  assert.equal(resilienceStyle(structure({ status: "open" }), palette, "status", 0).color, "open");
  assert.equal(resilienceStyle(structure({ status: "closed" }), palette, "status", 0).color, "closed");
  assert.equal(resilienceStyle(structure({ status: "not_passable" }), palette, "status", 0).color, "blocked");
  assert.equal(resilienceStyle(structure({ status: "open", outcome: "no_route" }), palette, "status", 0).color, "blocked");
  assert.equal(resilienceStyle(structure({ status: "open", score: 1 }), palette, "score", 0).color, "ramp:0.00");
  assert.equal(resilienceStyle(structure({ status: "open", score: 0.5 }), palette, "score", 0).color, "ramp:1.00");
  assert.equal(resilienceStyle(structure({ status: "closed", score: 0.5 }), palette, "score", 0).color, "closed");
  assert.equal(resilienceStyle(structure({ status: "open", extra_time_s: 50 }), palette, "extra_time", 100).color, "ramp:0.50");
  assert.equal(resilienceStyle({ _kind: "resilience_routes", rank: 0 }, palette, "status", 0).color, "route");
  assert.equal(resilienceStyle({ _kind: "resilience_routes", rank: 2 }, palette, "status", 0).color, "alternative");

  // The style step of the map gives a closed structure another colour than an open one.
  const styled = styleFeatures(resilienceFeatures(response), { tool: "bottlenecks" });
  const color = (id) => styled.features.find((f) => f.properties.structure_id === id).properties._color;
  assert.notEqual(color("bridge-5"), color("bridge-1"));
  assert.ok(styled.features.every((f) => typeof f.properties._color === "string" && f.properties._width > 0));
});
