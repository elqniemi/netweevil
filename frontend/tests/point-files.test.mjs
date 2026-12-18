import assert from "node:assert/strict";
import test from "node:test";
import { POINT_FILE_ACCEPT, pointFileFormat, pointFilePath, pointsAsGeojson, readPointFile } from "../src/api/points.ts";
import { PERSIST_POINT_LIMIT, persistedInputs } from "../src/state/store.ts";
import { MAX_FILE_STOPS, pairPoints, routeStops, slotPoints } from "../src/workspace/pointFiles.ts";

const json = (status, body) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** Replaces the global fetch for one test and records the calls. */
function withFetch(t, answer) {
  const calls = [];
  const original = globalThis.fetch;
  globalThis.fetch = async (url, init = {}) => {
    calls.push({ url: String(url), method: init.method, headers: new Headers(init.headers ?? {}), body: init.body });
    return typeof answer === "function" ? answer() : answer.clone();
  };
  t.after(() => (globalThis.fetch = original));
  return calls;
}

const file = (name, text = "x") => new File([text], name);
let counter = 0;
const nextId = (prefix) => `${prefix}_${++counter}`;

test("the read options go in the query string and empty ones are left out", () => {
  assert.equal(pointFilePath("stops.gpkg"), "/v1/points/read?filename=stops.gpkg");
  assert.equal(
    pointFilePath("my stops.gpkg", { layer: "bus stops", idColumn: " code ", crs: "EPSG:28992" }),
    "/v1/points/read?filename=my+stops.gpkg&layer=bus+stops&id_column=code&crs=EPSG%3A28992",
  );
  assert.equal(pointFilePath("a.csv", { layer: "", idColumn: "  " }), "/v1/points/read?filename=a.csv");
  assert.equal(pointFileFormat("A.GPKG"), "GeoPackage");
  assert.equal(pointFileFormat("x.geoparquet"), "GeoParquet");
  assert.equal(pointFileFormat("x.shp"), null);
  assert.equal(POINT_FILE_ACCEPT, ".geojson,.json,.csv,.gpkg,.parquet,.geoparquet");
});

test("the file goes to the server as it is and the answer becomes points with warnings", async (t) => {
  const bytes = new Uint8Array([0x53, 0x51, 0x4c, 0x69, 0x74, 0x65, 0, 1, 2, 255]);
  const calls = withFetch(t, json(200, { format: "geopackage", count: 2, points: [{ id: "a", lon: 4.9, lat: 52.37, properties: { name: "A" } }, { id: "b", lon: 4.91, lat: 52.38 }], warnings: ["3 polygons were reduced to their centroids"] }));
  const { answer, timing } = await readPointFile("http://api", new File([bytes], "stops.gpkg"), { layer: "stops" });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "http://api/v1/points/read?filename=stops.gpkg&layer=stops");
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].headers.get("content-type"), "application/octet-stream");
  assert.deepEqual(new Uint8Array(await calls[0].body.arrayBuffer()), bytes);
  assert.equal(timing.requestBytes, bytes.length);
  assert.equal(timing.path, "/v1/points/read?filename=stops.gpkg&layer=stops");
  assert.equal(answer.count, 2);
  assert.deepEqual(answer.points[0], { id: "a", lon: 4.9, lat: 52.37, properties: { name: "A" } });
  assert.deepEqual(answer.warnings, ["3 polygons were reduced to their centroids"]);
});

test("a read error shows the server's message, and a server without the endpoint says so", async (t) => {
  withFetch(t, json(400, { error: "the GeoPackage has several layers: stops, depots; name one with layer" }));
  await assert.rejects(readPointFile("", file("a.gpkg")), /several layers: stops, depots/);
  t.mock.method(globalThis, "fetch", async () => json(404, { error: "Not Found" }));
  await assert.rejects(readPointFile("", file("a.gpkg")), /cannot read point files/);
  await assert.rejects(readPointFile("", file("a.shp")), /not a point file/);
});

test("a large answer is read in full", async (t) => {
  const points = Array.from({ length: 100_000 }, (_, i) => ({ id: `p${i}`, lon: 4 + (i % 1000) / 1000, lat: 52 + Math.floor(i / 1000) / 1000 }));
  withFetch(t, json(200, { format: "geoparquet", count: points.length, points, warnings: [] }));
  const started = performance.now();
  const { answer } = await readPointFile("", file("big.parquet"));
  assert.equal(answer.points.length, 100_000);
  assert.equal(answer.points[99_999].id, "p99999");
  const read = slotPoints(answer.points, { prefix: "origins", label: "Origins", nextId });
  assert.equal(read.points.length, 100_000);
  assert.ok(performance.now() - started < 5_000);
  // A slot this large is not written to the saved state.
  const saved = persistedInputs({ points: { origins: read.points, destinations: [{ id: "d", lon: 4, lat: 52 }] }, routes: [], activeRoute: 0 });
  assert.equal(saved.points.origins, undefined);
  assert.equal(saved.points.destinations.length, 1);
  assert.ok(PERSIST_POINT_LIMIT < 100_000);
});

test("a slot of one point takes the first point of the file and says so", () => {
  const points = Array.from({ length: 500 }, (_, i) => ({ id: `s${i}`, lon: i / 100, lat: 50 }));
  const one = slotPoints(points, { prefix: "origin", max: 1, label: "Origin", nextId });
  assert.deepEqual(one.points, [{ id: "s0", lon: 0, lat: 50 }]);
  assert.match(one.notes[0], /The file has 500 points\. Origin takes one: the first is used\./);
});

test("slot points keep unique ids and take the weight of a weighted slot", () => {
  const read = slotPoints([
    { id: "a", lon: 1, lat: 2, properties: { population: "120" } },
    { id: "a", lon: 3, lat: 4, properties: { weight: 2 } },
    { lon: 5, lat: 6 },
  ], { prefix: "dest", weighted: true, label: "Destinations", nextId });
  assert.equal(read.points[0].id, "a");
  assert.equal(read.points[0].weight, 120);
  assert.notEqual(read.points[1].id, "a");
  assert.equal(read.points[1].weight, 2);
  assert.match(read.points[2].id, /^dest_\d+$/);
  assert.equal(read.points[2].weight, undefined);
  assert.match(read.notes.join(" "), /New ids for 1 point/);
});

test("origins and destinations pair by id or by order", () => {
  const origins = [{ id: "1", lon: 0, lat: 0 }, { id: "2", lon: 1, lat: 1 }, { id: "3", lon: 2, lat: 2 }];
  const destinations = [{ id: "2", lon: 5, lat: 5 }, { id: "1", lon: 6, lat: 6 }, { id: "9", lon: 7, lat: 7 }];
  const byId = pairPoints(origins, destinations, "id");
  assert.deepEqual(byId.pairs.map((p) => [p.origin.id, p.destination.id]), [["1", "1"], ["2", "2"]]);
  assert.match(byId.notes.join(" "), /Left out: 1 origin without a destination/);
  assert.match(byId.notes.join(" "), /Not used: 1 destination without an origin/);
  const byOrder = pairPoints(origins, destinations.slice(0, 2), "order");
  assert.deepEqual(byOrder.pairs.map((p) => [p.origin.id, p.destination.id]), [["1", "2"], ["2", "1"]]);
  assert.match(byOrder.notes[0], /Left out: the last 1 origin/);
  assert.throws(() => pairPoints(origins, [{ id: "x", lon: 0, lat: 0 }], "id"), /No origin has a destination with the same id/);
  const capped = pairPoints(origins, destinations, "order", 2);
  assert.equal(capped.pairs.length, 2);
  assert.match(capped.notes.join(" "), /at most 2/);
});

test("a file of 500 points gives one route of the first 100 stops", () => {
  const points = Array.from({ length: 500 }, (_, i) => ({ id: `s${i}`, lon: i / 1000, lat: 52 }));
  const route = routeStops(points, nextId);
  assert.equal(MAX_FILE_STOPS, 100);
  assert.equal(route.origin.id, "s0");
  assert.equal(route.destination.id, "s99");
  assert.equal(route.vias.length, 98);
  assert.match(route.notes[0], /The file has 500 points\. A route takes at most 100 stops/);
  assert.throws(() => routeStops(points.slice(0, 1), nextId), /at least two points/);
});

test("a slot loaded from a large file shows one line with Clear, and route tools offer files", async () => {
  const { createElement } = await import("react");
  const { renderToStaticMarkup } = await import("react-dom/server");
  const { getState, setState } = await import("../src/state/store.ts");
  const { ToolPanel } = await import("../src/ui/ToolPanel.tsx");
  const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
  const render = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: new QueryClient() }, createElement(ToolPanel, { service: null })));
  const previous = getState();
  const previousWindow = globalThis.window;
  globalThis.window = { setTimeout, clearTimeout };
  try {
    const origins = Array.from({ length: 100_000 }, (_, i) => ({ id: `o${i}`, lon: 4 + i / 1e6, lat: 52 }));
    setState({ tool: "matrix", settingsOpen: true, activeSlot: { matrix: "origins" }, points: { origins }, pointFiles: { origins: { name: "stops.gpkg", count: 100_000, format: "geopackage", notes: ["3 polygons were reduced to their centroids"] } }, form: {}, raw: {} });
    const started = performance.now();
    const html = render();
    assert.ok(performance.now() - started < 2_000, "the panel renders quickly with 100,000 points");
    assert.match(html, /Load from file/);
    assert.match(html, /100,000 origins from stops\.gpkg/);
    assert.match(html, /3 polygons were reduced to their centroids/);
    assert.match(html, /and 99940 more/);
    assert.equal((html.match(/aria-label="Point id"/g) ?? []).length, 60, "only the first 60 points get a row");
    setState({ tool: "od", routes: [{ id: "r", origin: null, destination: null, vias: [] }] });
    assert.match(render(), /Load routes from files/);
  } finally {
    setState(previous);
    globalThis.window = previousWindow;
  }
});

test("points become GeoJSON for the tables of the request forms", () => {
  assert.deepEqual(pointsAsGeojson([{ id: "a", lon: 1, lat: 2, properties: { demand: 3 } }]), {
    type: "FeatureCollection",
    features: [{ type: "Feature", geometry: { type: "Point", coordinates: [1, 2] }, properties: { id: "a", demand: 3 } }],
  });
});
