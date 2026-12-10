import { existsSync } from "node:fs";
import { expect, test, type Page } from "@playwright/test";
import { clickMap, hasMap, importSample, openTool, ready } from "./helpers";

// The second pass: forms for request documents, large jobs shared among
// workers, live and historical traffic, storage, exports and benchmark
// problem files. The tests that click the map are skipped where the
// browser has no WebGL.

interface Reply {
  data: unknown;
  parts?: number;
  raw?: ArrayBuffer;
}

interface Handle {
  engine(): {
    op(name: string, body: unknown): Promise<Reply>;
    call(method: string, path: string, body?: unknown, options?: unknown): Promise<Reply>;
    callSplit(method: string, path: string, body: unknown, options?: unknown): Promise<Reply>;
    matrixToFile(request: unknown, rows: number, name: string, options?: unknown): Promise<Reply>;
    parallelism(): number;
    broadcast(method: string, path: string, body?: unknown, options?: unknown): Promise<Reply>;
    status(): { workers: { role: string }[] };
  };
  getState(): { result: { error?: string; runs: { response: unknown; requestBody: unknown; error?: string }[] } | null; form: Record<string, Record<string, unknown>>; workspace: { datasets: unknown[] } | null };
  setState(patch: unknown): void;
  setMemoryLimit(bytes: number | null): void;
  runTool(tool: string): Promise<void>;
  readExport(name: string): Promise<File>;
  storageReport(): Promise<{ items: { kind: string; id: string; bytes: number }[]; leftover: { files: number; bytes: number }; total_bytes: number }>;
}

const CENTRE = { lon: 6.5665, lat: 53.2194 };
const ring = (count: number, prefix: string, radius = 1) =>
  Array.from({ length: count }, (_, index) => ({
    id: `${prefix}${index + 1}`,
    lon: CENTRE.lon + radius * 0.004 * Math.cos((index * 2 * Math.PI) / count),
    lat: CENTRE.lat + radius * 0.0025 * Math.sin((index * 2 * Math.PI) / count),
  }));

async function start(page: Page) {
  await ready(page);
  await importSample(page);
}

test("a matrix and an OD batch split over workers equal the unsplit ones", async ({ page }) => {
  await start(page);
  const outcome = await page.evaluate(
    async ([origins, destinations]) => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      // Room for four workers on the sample, whatever the machine reports.
      handle.setMemoryLimit(8 * 1024 ** 3);
      const engine = handle.engine();
      const strip = (value: unknown) => JSON.stringify(value, (key, entry) => (key.endsWith("_ms") || key === "timings" ? undefined : entry));
      const matrix = { request: { origins: { points: origins }, destinations: { points: destinations } } };
      const whole = await engine.call("POST", "/v1/matrix", matrix);
      const split = await engine.callSplit("POST", "/v1/matrix", matrix, { heavy: true });
      const pairs = { request: { pairs: (origins as { id: string }[]).map((origin, index) => ({ pair_id: `p${index}`, origin, destination: (destinations as unknown[])[index % (destinations as unknown[]).length] })) } };
      const wholeOd = await engine.call("POST", "/v1/od", pairs);
      const splitOd = await engine.callSplit("POST", "/v1/od", pairs, { heavy: true });
      // The same matrix as a file: one worker, then several.
      await engine.matrixToFile(matrix, 4, "one.csv", { maxParts: 1 });
      const many = await engine.matrixToFile(matrix, 4, "many.csv");
      const one = await (await handle.readExport("one.csv")).text();
      const joined = await (await handle.readExport("many.csv")).text();
      return {
        capacity: engine.parallelism(),
        matrixParts: split.parts,
        matrixEqual: strip((whole.data as { result: unknown }).result) === strip((split.data as { result: unknown }).result),
        cells: ((whole.data as { result: { cells: unknown[] } }).result.cells ?? []).length,
        odParts: splitOd.parts,
        odEqual: strip((wholeOd.data as { result: unknown }).result) === strip((splitOd.data as { result: unknown }).result),
        fileParts: many.parts,
        filesEqual: one === joined,
        fileLines: one.trim().split("\n").length,
      };
    },
    [ring(32, "o"), ring(6, "d", 0.6)] as const,
  );
  expect(outcome.capacity).toBeGreaterThan(1);
  expect(outcome.matrixParts).toBeGreaterThan(1);
  expect(outcome.cells).toBe(32 * 6);
  expect(outcome.matrixEqual).toBe(true);
  expect(outcome.odParts).toBeGreaterThan(1);
  expect(outcome.odEqual).toBe(true);
  expect(outcome.fileParts).toBeGreaterThan(1);
  expect(outcome.filesEqual).toBe(true);
  expect(outcome.fileLines).toBe(32 * 6 + 1);
});

test("a second worker loads the dataset after the import, before any analysis", async ({ page }) => {
  await start(page);
  await expect
    .poll(async () => page.evaluate(() => (window as unknown as { netweevil: Handle }).netweevil.engine().status().workers.filter((worker) => worker.role === "reader").length), { timeout: 60_000 })
    .toBeGreaterThan(0);
});

test("live traffic reaches every worker and makes example speeds usable", async ({ page }) => {
  await start(page);
  await openTool(page, "Live traffic");
  await expect(page.getByText("Live entries", { exact: true })).toBeVisible();
  // A way of the sample, found the way the form's map button finds it.
  const wayId = await page.evaluate(async (centre) => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const located = await handle.engine().call("POST", "/v1/locate", { request: { points: [{ id: "p", ...centre }], count: 1 } });
    return (located.data as { result: { nearest: { edges: { way_id: number }[] }[] }[] }).result[0].nearest[0].edges[0].way_id;
  }, CENTRE);
  await page.getByRole("button", { name: "Add", exact: true }).click();
  await page.getByLabel("Way id, row 1").fill(String(wayId));
  await page.getByLabel("Way id, row 1").blur();
  await page.getByRole("button", { name: "Apply the updates" }).click();
  await expect(page.getByText(/^[12] in effect/)).toBeVisible({ timeout: 30_000 });
  // Both the writer and a reader answer with the entry.
  const counts = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const writer = await handle.engine().call("GET", "/v1/traffic");
    const reader = await handle.engine().call("GET", "/v1/traffic", undefined, { heavy: true });
    return [(writer.data as { live_entry_count: number }).live_entry_count, (reader.data as { live_entry_count: number }).live_entry_count];
  });
  expect(counts[0]).toBeGreaterThan(0);
  expect(counts[1]).toBe(counts[0]);
  await page.getByRole("button", { name: "Clear all live entries" }).click();
  await expect(page.getByText("0 in effect")).toBeVisible();

  // Historical speeds: made-up rush hours for the sample, then in use.
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: "Traffic sets" }).click();
  await page.getByRole("button", { name: "Make example speeds" }).click();
  await expect(page.getByText("These are invented rush hours")).toBeVisible({ timeout: 60_000 });
  await page.getByRole("button", { name: "Use", exact: true }).click();
  await expect(page.getByRole("button", { name: "Stop using" })).toBeVisible({ timeout: 60_000 });
  const status = await page.evaluate(async () => ((await (window as unknown as { netweevil: Handle }).netweevil.engine().call("GET", "/v1/traffic")).data as { traffic_id?: string }).traffic_id);
  expect(status).toBe("groningen-centre-example");
});

test("storage lists what is stored and an interrupted import leaves nothing behind", async ({ page }) => {
  await start(page);
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: /^Storage/ }).click();
  await expect(page.locator(".list").filter({ hasText: "Street network" })).toContainText("groningen-centre");
  const before = await page.evaluate(() => (window as unknown as { netweevil: Handle }).netweevil.storageReport());
  expect(before.items.find((item) => item.kind === "dataset")?.bytes).toBeGreaterThan(100_000);
  expect(before.leftover.files).toBe(0);

  // A second import is cut off by a reload while it runs.
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await page.locator(".import input[type=text]").first().fill("cut-off");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await page.waitForTimeout(400);
  await page.reload();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
  const after = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    return { report: await handle.storageReport(), datasets: handle.getState().workspace?.datasets.length };
  });
  // Either the import had finished, or nothing of it is listed and nothing of it is left.
  expect(after.report.leftover.files).toBe(0);
  expect(after.datasets === 1 || after.datasets === 2).toBe(true);
  expect(after.report.items.filter((item) => item.kind === "dataset").length).toBe(after.datasets);
});

test("the memory limit takes any number of gigabytes", async ({ page }) => {
  await start(page);
  await page.getByRole("button", { name: "Settings" }).click();
  const limit = page.getByLabel("Memory limit (GB)");
  await limit.fill("48");
  await expect(page.locator(".dialog .pairs")).toContainText("of 48 GB");
  await limit.fill("0.1");
  await expect(page.getByText("A number of gigabytes, at least 0.25")).toBeVisible();
  await limit.fill("");
  await expect(page.locator(".dialog .pairs")).not.toContainText("48 GB");
});

test("a VRPLIB file is solved on its own distances and exported as .sol", async ({ page }) => {
  await start(page);
  await openTool(page, "Vehicle routing");
  const lines = ["NAME : tiny", "TYPE : CVRP", "DIMENSION : 7", "EDGE_WEIGHT_TYPE : EUC_2D", "CAPACITY : 10", "NODE_COORD_SECTION", "1 0 0", "2 0 10", "3 10 0", "4 0 -10", "5 -10 0", "6 7 7", "7 -7 -7", "DEMAND_SECTION", "1 0", "2 4", "3 4", "4 4", "5 4", "6 4", "7 4", "DEPOT_SECTION", "1", "-1", "EOF", ""];
  await page.locator('input[type="file"][accept*=".vrp"]').setInputFiles({ name: "tiny.vrp", mimeType: "text/plain", buffer: Buffer.from(lines.join("\n")) });
  await expect(page.getByText("tiny is a benchmark problem")).toBeVisible();
  await expect(page.getByLabel("Amount, row 6")).toHaveValue("4");
  await page.getByRole("button", { name: "Plan routes" }).click();
  await expect(page.locator(".results")).toContainText("Feasible", { timeout: 60_000 });
  const routes = async () => page.evaluate(() => ((window as unknown as { netweevil: Handle }).netweevil.getState().result?.runs[0].response as { result: { routes: unknown[] } }).result.routes.length);
  // Six clients of 4 with capacity 10: three routes.
  expect(await routes()).toBe(3);
  // With a capacity of 24 one vehicle carries all of them.
  await page.getByLabel("Capacity, row 1").fill("24");
  await page.getByLabel("Capacity, row 1").blur();
  await page.getByRole("button", { name: "Plan routes" }).click();
  await expect.poll(routes, { timeout: 60_000 }).toBe(1);
  const download = page.waitForEvent("download");
  await page.getByRole("button", { name: "Export the result" }).click();
  await page.getByRole("menuitem", { name: "Solution (.sol)" }).click();
  expect((await download).suggestedFilename()).toMatch(/\.sol$/);
});

test("exports plans and tables in the other formats", async ({ page }) => {
  await start(page);
  const texts = await page.evaluate(
    async ([jobs, centre]) => {
      const handle = (window as unknown as { netweevil: Handle & { planExport(format: string): Promise<string | null>; arrowTable(format: string): Promise<ArrayBuffer | null> } }).netweevil;
      const set = (tool: string, form: Record<string, unknown>, extra: Record<string, unknown> = {}) => handle.setState({ tool, form: { ...handle.getState().form, [tool]: form }, ...extra });
      set("vrp", { problem: { fleet: { depots: [{ id: "depot", ...(centre as object) }], vehicle_types: [{ type_id: "van", count: 2 }] }, jobs, options: { time_limit_s: 1 } } });
      await handle.runTool("vrp");
      const vroom = JSON.parse((await handle.planExport("vroom"))!) as { routes: unknown[] };
      const csv = (await handle.planExport("csv"))!;
      const geojson = JSON.parse((await handle.planExport("geojson"))!) as { features: unknown[] };
      const sol = (await handle.planExport("sol"))!;
      const magic = (bytes: ArrayBuffer | null) => (bytes ? new TextDecoder().decode(new Uint8Array(bytes).slice(0, 4)) : "");
      const sizes: Record<string, string> = {};
      const points = jobs as { id: string; lon: number; lat: number }[];
      const tables: [string, Record<string, unknown>, Record<string, unknown>][] = [
        ["locate", {}, { points: { points } }],
        ["service_area", {}, { points: { origins: points.slice(0, 1) } }],
        ["accessibility", {}, { points: { origins: points.slice(0, 3), destinations: points.slice(3) } }],
      ];
      for (const [tool, form, extra] of tables) {
        set(tool, form, { points: { ...(handle.getState() as unknown as { points: object }).points, ...(extra.points as object) } });
        await handle.runTool(tool);
        const error = handle.getState().result?.error ?? handle.getState().result?.runs.find((run) => run.error)?.error;
        sizes[tool] = error ? `failed: ${error}` : magic(await handle.arrowTable("parquet"));
      }
      return { vroomRoutes: vroom.routes.length, csvLines: csv.trim().split("\n").length, features: geojson.features.length, sol, sizes };
    },
    [ring(5, "j"), CENTRE] as const,
  );
  expect(texts.vroomRoutes).toBeGreaterThan(0);
  expect(texts.csvLines).toBeGreaterThan(5);
  expect(texts.features).toBeGreaterThan(0);
  expect(texts.sol).toContain("Route #1");
  expect(texts.sizes).toEqual({ locate: "PAR1", service_area: "PAR1", accessibility: "PAR1" });
});

test("places are added to a table by clicking the map, and the JSON view shows the same document", async ({ page }) => {
  await start(page);
  test.skip(!(await hasMap(page)), "this browser draws no map");
  await openTool(page, "Location-allocation");
  const demand = page.locator(".ed-table").filter({ hasText: "Demand points" }).first();
  await demand.getByRole("button", { name: "Map", exact: true }).click();
  for (const [x, y] of [
    [0.45, 0.4],
    [0.6, 0.5],
    [0.5, 0.62],
    [0.7, 0.35],
  ]) {
    await clickMap(page, x, y);
  }
  await page.getByRole("button", { name: "Done" }).first().click();
  await expect(demand.locator("tbody tr")).toHaveCount(4);
  await page.getByRole("tab", { name: "JSON", exact: true }).first().click();
  const text = await page.locator(".structured textarea").first().inputValue();
  expect((JSON.parse(text) as { demand: { points: unknown[] } }).demand.points).toHaveLength(4);
  await page.getByRole("tab", { name: "Form", exact: true }).first().click();
  await page.getByRole("button", { name: "Choose sites" }).click();
  await expect(page.locator(".results")).toContainText("Candidate count", { timeout: 60_000 });
});

test("an indoor site is imported and routed in, and a route goes from a street to a room", async ({ page }) => {
  await start(page);
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: "Indoor sites" }).click();
  await page.locator('input[type="file"][accept*=".osm"]').setInputFiles("e2e/fixtures/demo_site.json");
  const section = page.locator(".group").filter({ hasText: "Indoor sites" });
  await section.getByLabel("Name").fill("demo");
  await section.getByLabel("Longitude of the origin").fill("6.5665");
  await section.getByLabel("Latitude of the origin").fill("53.2194");
  await section.getByRole("button", { name: "Import the site" }).click();
  await expect(section.getByText("Imported demo")).toBeVisible({ timeout: 60_000 });

  await openTool(page, "Indoor route");
  await expect(page.getByLabel("Site")).toHaveValue("demo");
  await expect(page.locator("label.field").filter({ hasText: /^Level/ }).locator("select")).toHaveValue("0");
  const outcome = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const run = async (tool: string, form: Record<string, unknown>, points: Record<string, unknown> = {}) => {
      const state = handle.getState() as unknown as { points: object; form: Record<string, Record<string, unknown>> };
      handle.setState({ tool, form: { ...state.form, [tool]: { ...state.form[tool], ...form } }, points: { ...state.points, ...points } });
      await handle.runTool(tool);
      const result = handle.getState().result;
      return { error: result?.error ?? result?.runs.find((entry) => entry.error)?.error ?? null, response: result?.runs[0]?.response as Record<string, unknown> | null };
    };
    const inside = await run("indoor_route", { origin_poi: "Workshop", destination_poi: "1.14", indoor_profile: "wheelchair", indoor_mode: "mixed" });
    const door = await run("door_to_door", { origin_indoor: false, destination_indoor: true, destination_poi: "1.14" }, { indoor_origin: [{ id: "street", lon: 6.5655, lat: 53.2186 }] });
    return { inside, door };
  });
  expect(outcome.inside.error).toBeNull();
  expect((outcome.inside.response as { summary: { length_m: number } }).summary.length_m).toBeGreaterThan(20);
  expect(outcome.door.error).toBeNull();
});

test("a cell layer is made, painted from the map and listed", async ({ page }) => {
  await start(page);
  await openTool(page, "Cell layers");
  await page.getByLabel("New layer").fill("zones");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.locator("label.field").filter({ hasText: /^Layer/ }).locator("select")).toHaveValue("zones", { timeout: 30_000 });
  await page.getByRole("combobox", { name: "Column" }).fill("demand");
  await page.getByLabel("Value", { exact: true }).fill("5");
  if (await hasMap(page)) {
    await page.getByRole("button", { name: "Paint cells by clicking" }).click();
    await clickMap(page, 0.5, 0.5);
    await expect(page.getByText("1 cell changed.")).toBeVisible({ timeout: 30_000 });
    await page.getByRole("button", { name: "Done", exact: true }).first().click();
  } else {
    await page.evaluate(async (centre) => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      await handle.engine().call("POST", "/v1/h3/layers/zones/paint", { column: "demand", op: "set", value: 5, bbox: [centre.lon, centre.lat, centre.lon, centre.lat], resolution: 9 });
    }, CENTRE);
  }
  const layers = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    return (await handle.engine().call("GET", "/v1/h3/layers")).data as { layers: { layer_id: string; cell_count: number; columns: { name: string; max: number }[] }[] };
  });
  const zones = layers.layers.find((layer) => layer.layer_id === "zones");
  expect(zones?.cell_count).toBe(1);
  expect(zones?.columns[0]?.name).toBe("demand");
});

test("demand is counted from the sample file and spread from districts of a GeoPackage", async ({ page }) => {
  await start(page);
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: "Demand from map data" }).click();
  const section = page.locator(".group").filter({ hasText: "Demand from map data" });
  await section.locator('input[type="file"][accept=".pbf,.parquet"]').setInputFiles("public/sample/groningen-centre.osm.pbf");
  // The sample holds streets only, so the layer of the test counts those.
  await section.getByLabel("Own layer: name").fill("streets");
  await section.getByLabel("Own layer: tags").fill("highway");
  await section.getByRole("button", { name: "Extract", exact: true }).click();
  await expect(section.getByText(/stored as layer demand/)).toBeVisible({ timeout: 120_000 });
  await expect(section.locator("dl.pairs").first()).toContainText(/streets\s*[1-9]/);

  await section.locator('input[type="file"][accept*=".gpkg"]').setInputFiles("e2e/fixtures/places.gpkg");
  await section.getByLabel("Table of the GeoPackage").fill("districts");
  await section.getByLabel("Column with the number").fill("population");
  await section.getByRole("button", { name: "Spread over cells" }).click();
  await expect(section.getByText(/stored as layer own_demand/)).toBeVisible({ timeout: 60_000 });
  const layers = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    return (await handle.engine().call("GET", "/v1/h3/layers")).data as { layers: { layer_id: string; cell_count: number; columns: { name: string; sum?: number }[] }[] };
  });
  const own = layers.layers.find((layer) => layer.layer_id === "own_demand");
  expect(own?.cell_count).toBeGreaterThan(1);
  expect(layers.layers.some((layer) => layer.layer_id === "demand")).toBe(true);
});

test("a table of points is read from a GeoPackage file", async ({ page }) => {
  await start(page);
  await openTool(page, "Location-allocation");
  const demand = page.locator(".ed-table").filter({ hasText: "Demand points" }).first();
  await demand.locator('input[type="file"]').setInputFiles("e2e/fixtures/places.gpkg");
  await expect(demand.locator("tbody tr")).toHaveCount(4, { timeout: 60_000 });
  await page.getByRole("tab", { name: "JSON", exact: true }).first().click();
  const text = await page.locator(".structured textarea").first().inputValue();
  const points = (JSON.parse(text) as { demand: { points: { lon: number; lat: number; weight?: number }[] } }).demand.points;
  expect(points[0].lon).toBeCloseTo(6.564, 4);
  expect(points[3].lat).toBeCloseTo(53.22, 4);
});

test("a network imported with a height grid answers the height tool", async ({ page }) => {
  await ready(page);
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.getByLabel("Name")).toHaveValue("groningen-centre");
  // A plane that rises one metre per column from west to east, as an ESRI ASCII grid.
  const rows = Array.from({ length: 20 }, () => Array.from({ length: 20 }, (_, column) => column).join(" "));
  const grid = ["ncols 20", "nrows 20", "xllcorner 6.54", "yllcorner 53.20", "cellsize 0.003", "NODATA_value -9999", ...rows].join("\n");
  await page.locator('input[type="file"][accept*=".asc"]').setInputFiles({ name: "plane.asc", mimeType: "text/plain", buffer: Buffer.from(grid) });
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
  const outcome = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const state = handle.getState() as unknown as { points: object };
    handle.setState({
      tool: "height",
      points: {
        ...state.points,
        probe: [
          { id: "west", lon: 6.56, lat: 53.219 },
          { id: "east", lon: 6.572, lat: 53.219 },
        ],
      },
    });
    await handle.runTool("height");
    const result = handle.getState().result;
    return { error: result?.error ?? result?.runs.find((entry) => entry.error)?.error ?? null, response: result?.runs[0]?.response };
  });
  expect(outcome.error).toBeNull();
  const heights = (outcome.response as { result: { heights: number[] } }).result.heights;
  expect(heights).toHaveLength(2);
  expect(heights[1] - heights[0]).toBeGreaterThan(3);
});

test("a timetable scenario is written, built and loaded", async ({ page }) => {
  await start(page);
  await openTool(page, "GTFS editor");
  await page.getByLabel("Id", { exact: true }).fill("loop");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.getByRole("button", { name: "Build and load" })).toBeVisible({ timeout: 30_000 });

  // Two stops and a line through the JSON view; the form shows them afterwards.
  await page.getByRole("tab", { name: "JSON", exact: true }).first().click();
  const area = page.locator(".structured textarea").first();
  const doc = JSON.parse(await area.inputValue()) as Record<string, unknown>;
  doc.stops = [
    { stop_id: "a", name: "West", lon: 6.56, lat: 53.218 },
    { stop_id: "b", name: "East", lon: 6.572, lat: 53.22 },
  ];
  doc.lines = [
    {
      line_id: "l1",
      short_name: "1",
      long_name: "Loop",
      mode: "bus",
      stops: [{ stop_id: "a" }, { stop_id: "b" }],
      average_speed_kph: 20,
      default_dwell_s: 20,
      bidirectional: true,
      services: [{ days: [true, true, true, true, true, false, true], windows: [{ start: "07:00", end: "09:00", headway_min: 10 }], departures: [] }],
    },
  ];
  await area.fill(JSON.stringify(doc));
  await page.getByRole("tab", { name: "Form", exact: true }).first().click();
  const stops = page.locator(".ed-table").filter({ hasText: "New stops" }).first();
  await expect(stops.locator("tbody tr")).toHaveCount(2);

  await page.getByRole("button", { name: "Build and load" }).click();
  await expect(page.getByText(/Built loop: 2 stops, 1 routes, \d+ trips/)).toBeVisible({ timeout: 120_000 });
  const feeds = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const workspace = (await handle.engine().call("GET", "/v1/workspace")).data as { active: { transit_feeds: string[] } | null };
    const saved = (await handle.engine().call("GET", "/v1/gtfs-editor/scenarios/loop")).data as { scenario: { lines: { services: { days: unknown[] }[] }[] } };
    return { loaded: workspace.active?.transit_feeds ?? [], days: saved.scenario.lines[0].services[0].days };
  });
  expect(feeds.loaded).toContain("loop");
  expect(feeds.days).toEqual([true, true, true, true, true, false, true]);
});

// An Overture transportation extract is not in the repository. Fetch one with
//   uvx overturemaps download --bbox=6.545,53.208,6.59,53.228 -f geoparquet --type=segment -o segments.parquet
// and name it in NETWEEVIL_OVERTURE_FILE.
const OVERTURE = process.env.NETWEEVIL_OVERTURE_FILE ?? "";

test("an Overture segments file is imported and routed on", async ({ page }) => {
  test.skip(!OVERTURE || !existsSync(OVERTURE), "no Overture file is named in NETWEEVIL_OVERTURE_FILE");
  await ready(page);
  await page.locator('input[type="file"]').first().setInputFiles(OVERTURE);
  await page.getByLabel("Name").fill("overture-test");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("overture-test", { timeout: 240_000 });
  const outcome = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const reply = await handle.engine().call("POST", "/v1/route", { request: { route_id: "r", origin: { id: "a", lon: 6.56, lat: 53.2165 }, destination: { id: "b", lon: 6.575, lat: 53.221 } } });
    return JSON.stringify(reply.data);
  });
  const found = /"network_distance_m":([0-9.]+)/.exec(outcome);
  expect(found, outcome.slice(0, 400)).not.toBeNull();
  expect(Number(found![1])).toBeGreaterThan(500);
});
