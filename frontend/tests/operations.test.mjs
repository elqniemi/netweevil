import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import test from "node:test";
import { parse } from "yaml";
import { prepareRequest, operations, operationPath, streetScenario, comparisonBody, batchExamples } from "../src/workspace/operationModel.ts";
import { utilities } from "../src/workspace/catalog.ts";

const spec = parse(readFileSync(new URL("../../docs/api/openapi.yaml", import.meta.url), "utf8"));
const all = operations(spec);

test("both clients offer every documented operation outside Documentation, including all direct links", () => {
  const actions = Object.values(spec.paths).flatMap(Object.values).filter((entry) => entry.operationId && !entry.tags.includes("Documentation"));
  assert.deepEqual(all.map((op) => op.id), actions.map((entry) => entry.operationId));
  const links = [];
  const noop = () => {};
  utilities((options) => { if (options.operationId) links.push(options.operationId); }, noop, noop, noop).forEach((item) => item.run());
  for (const id of links) assert.ok(all.some((op) => op.id === id), id);
  for (const op of all) {
    const values = Object.fromEntries(op.params.map((p) => [p.name, "x"]));
    assert.doesNotMatch(operationPath(op, values), /[{}]/);
  }
  assert.ok(all.find((op) => op.id === "route").examples[0].value.request.origin);
});

test("paths and query strings encode identifiers without crossing path boundaries", () => {
  const op = all.find((entry) => entry.id === "getPlannerDocument");
  assert.equal(operationPath(op, { kind: "plans", id: "A & B", version: "2" }), "/v1/planner/plans/A%20%26%20B?version=2");
  assert.throws(() => operationPath(op, { kind: "plans", id: ".." }));
  assert.throws(() => operationPath(op, { kind: "plans" }));
});

test("comparison preserves request inputs while replacing previous planner choices", () => {
  const input = { scenario: "old", request: { route_id: "r1" }, async: true };
  const draft = streetScenario("slow", "  Main Street\n\nBridge ", "traffic", 50);
  assert.deepEqual(draft.changes[0], { id: "roads", kind: "traffic", factor: 0.5, where: { names: ["Main Street", "Bridge"], required: true } });
  assert.throws(() => streetScenario("slow", "Main", "set_edges", -30));
  assert.deepEqual(comparisonBody(input, [draft]), { request: input.request, plan: { id: "comparison", scenarios: [draft] } });
  assert.equal(input.scenario, "old");
  assert.deepEqual(comparisonBody({ scenario: { fleets: [] } }, [draft], "/v1/simulation/run").simulation, { fleets: [] });
});

test("map-derived batch examples keep profiles apart and preserve transit options", () => {
  const request = { origin: { lon: 1, lat: 2 }, destination: { lon: 3, lat: 4 } };
  const rows = ["car", "bike", "car"].map((profile_id) => ({ body: { profile_id, request } }));
  const examples = batchExamples("routeBarebonesBatch", rows);
  assert.equal(examples.length, 2);
  assert.deepEqual(examples[0].value.request.pairs, [[1,2,3,4], [1,2,3,4]]);
  const body = { feed_ids: ["a", "b"], request };
  assert.deepEqual(batchExamples("transitBatch", [{ body }])[0].value, { feed_ids: body.feed_ids, requests: [request] });
});

test("guided imports validate longitude and latitude and use the selected profile", () => {
  const csv = "6.56, 53.2\n6.57, 53.21";
  const trace = prepareRequest("matchTrace", csv, "", 9, "foot");
  assert.equal(trace.profile_id, "foot");
  assert.deepEqual(trace.request.observations[1].point, { id: "p1", lon: 6.57, lat: 53.21 });
  assert.throws(() => prepareRequest("dispatch", csv, "12, 100", 9));
  assert.equal(prepareRequest("dispatch", csv, "6, 53", 9).request.vehicles.length, 2);
  assert.throws(() => prepareRequest("demandDistribute", "{}", "", 9));
  assert.deepEqual(prepareRequest("routeBarebonesBatch", "0,0,1,1", "", 9).request.pairs, [[0, 0, 1, 1]]);
});
