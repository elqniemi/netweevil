import type { Page } from "@playwright/test";
import { clickMap, expect, importSample as importShared, needMap, ready, test } from "./helpers";

// Features that go beyond routing on the sample extract: compact import,
// vehicle routing on POST /v1/vrp, location-allocation, the engine's file
// exports and run reports, and the operations outside the HTTP API.

interface Handle {
  engine(): { op(name: string, body: unknown): Promise<{ data: unknown }>; call(method: string, path: string, body?: unknown): Promise<{ data: unknown }> };
  getState(): { running: boolean; result: { error?: string; runs: { response: unknown; error?: string }[]; features: { features: { geometry: { type: string } }[] } } | null };
  setState(patch: unknown): void;
  runTool(tool: string): Promise<void>;
}

const CENTRE = { lon: 6.5665, lat: 53.2194 };
const around = (count: number, prefix: string) =>
  Array.from({ length: count }, (_, index) => ({
    id: `${prefix}${index + 1}`,
    lon: CENTRE.lon + 0.004 * Math.cos((index * 2 * Math.PI) / count),
    lat: CENTRE.lat + 0.0025 * Math.sin((index * 2 * Math.PI) / count),
    weight: 1,
  }));

async function importSample(page: Page, detail?: string) {
  await ready(page);
  await importShared(page, detail);
}

/** Runs a tool on points set directly in the state and returns its result. */
async function run(page: Page, tool: string, points: Record<string, unknown>, form: Record<string, unknown> = {}) {
  return page.evaluate(
    async ([toolId, slots, fields]) => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      const state = handle.getState() as unknown as { points: Record<string, unknown>; form: Record<string, unknown> };
      handle.setState({ tool: toolId, points: { ...state.points, ...(slots as object) }, form: { ...state.form, [toolId as string]: fields } });
      await handle.runTool(toolId as string);
      const result = handle.getState().result;
      return {
        error: result?.error ?? result?.runs.find((entry) => entry.error)?.error ?? null,
        response: result?.runs[0]?.response as { result?: Record<string, unknown> } | null,
        lines: result?.features.features.filter((feature) => feature.geometry.type === "LineString").length ?? 0,
      };
    },
    [tool, points, form] as const,
  );
}

test("imports with compaction and still routes", async ({ page }) => {
  await importSample(page, "tolerance:1");
  const nodes = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    return ((await handle.engine().call("GET", "/v1/service")).data as { dataset: { node_count: number } }).dataset.node_count;
  });
  // The uncompacted sample has more nodes than this; see the first test of app.spec.ts.
  expect(nodes).toBeGreaterThan(100);
  await needMap(page);
  await clickMap(page, 0.4, 0.45);
  await clickMap(page, 0.6, 0.55);
  await expect(page.locator(".results")).toContainText("Travel time");
});

test("imports with junction compaction, with fewer nodes, and routes along the street shapes", async ({ page }) => {
  const nodeCount = () =>
    page.evaluate(async () => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      const service = (await handle.engine().call("GET", "/v1/service")).data as { dataset: { dataset_id: string; node_count: number } };
      return { id: service.dataset.dataset_id, nodes: service.dataset.node_count };
    });
  const route = () =>
    page.evaluate(async () => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      const request = { route_id: "r", origin: { id: "a", lon: 6.5625, lat: 53.2175 }, destination: { id: "b", lon: 6.5705, lat: 53.2213 }, returns: { geometry: "full" } };
      const reply = (await handle.engine().call("POST", "/v1/route", { request })).data;
      // The route's line is a list of positions under `geometry`; the longest one is the whole route.
      let points = 0;
      const walk = (value: unknown) => {
        if (!value || typeof value !== "object") return;
        const line = (value as { geometry?: unknown }).geometry;
        if (Array.isArray(line) && Array.isArray(line[0])) points = Math.max(points, line.length);
        for (const child of Object.values(value)) walk(child);
      };
      walk(reply);
      const distance = /"network_distance_m":([0-9.]+)/.exec(JSON.stringify(reply));
      return { points, distance: distance ? Number(distance[1]) : null, text: JSON.stringify(reply).slice(0, 400) };
    });
  await importSample(page, "tolerance:1");
  const tolerance = await nodeCount();
  const toleranceRoute = await route();
  expect(toleranceRoute.distance, toleranceRoute.text).toBeGreaterThan(300);

  // The same file again under another name, at the junction level.
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await page.getByLabel("Name").fill("groningen-junction");
  await page.getByLabel("Detail").selectOption("junction:1");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-junction", { timeout: 120_000 });
  const junction = await nodeCount();
  expect(junction.id).toBe("groningen-junction");
  expect(junction.nodes).toBeGreaterThan(100);
  expect(junction.nodes).toBeLessThan(tolerance.nodes);

  const junctionRoute = await route();
  // A junction dataset keeps the shape of each edge apart from its nodes: the
  // route's line follows the streets and is more than its two ends.
  expect(junctionRoute.points, junctionRoute.text).toBeGreaterThan(2);
  // Both levels keep line shapes within 1 m, so the route is about as long.
  expect(Math.abs(junctionRoute.distance! - toleranceRoute.distance!)).toBeLessThan(toleranceRoute.distance! * 0.02 + 5);

  // The route drawn from two clicks on the map has the same kind of line.
  await needMap(page);
  await clickMap(page, 0.4, 0.45);
  await clickMap(page, 0.6, 0.55);
  await expect(page.locator(".results")).toContainText("Travel time");
  const drawn = await page.evaluate(() => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const lines = handle.getState().result?.features.features.filter((feature) => feature.geometry.type === "LineString") ?? [];
    return Math.max(0, ...lines.map((feature) => (feature.geometry as unknown as { coordinates: unknown[] }).coordinates.length));
  });
  expect(drawn).toBeGreaterThan(2);
});

test("plans vehicle routes on the vehicle routing endpoint", async ({ page }) => {
  await importSample(page);
  const problem = {
    fleet: { depots: [{ id: "depot", ...CENTRE }], vehicle_types: [{ type_id: "van", count: 2, capacity: [4] }] },
    jobs: around(6, "s").map(({ id, lon, lat }) => ({ id, lon, lat, delivery: [1] })),
    options: { time_limit_s: 1 },
  };
  const outcome = await run(page, "vrp", {}, { problem });
  expect(outcome.error).toBeNull();
  const routes = outcome.response?.result?.routes as { stops: number }[];
  expect(routes.length).toBeGreaterThan(0);
  expect(routes.reduce((sum, route) => sum + route.stops, 0)).toBe(6);
  expect(outcome.lines).toBeGreaterThan(0);
  await expect(page.locator(".results")).toContainText("Feasible");
});

test("solves a VROOM problem given as the problem", async ({ page }) => {
  await importSample(page);
  const vroom = {
    vehicles: [{ id: 1, start: [CENTRE.lon, CENTRE.lat], end: [CENTRE.lon, CENTRE.lat] }],
    jobs: around(3, "j").map((point, index) => ({ id: index + 1, location: [point.lon, point.lat] })),
  };
  // Stored as JSON text, as a shared link or an earlier version of the app has it.
  const outcome = await run(page, "vrp", {}, { problem: JSON.stringify(vroom) });
  expect(outcome.error).toBeNull();
  expect((outcome.response?.result?.routes as unknown[]).length).toBe(1);
});

test("chooses sites with location-allocation", async ({ page }) => {
  await importSample(page);
  const request = {
    demand: { type: "points", points: around(8, "d") },
    candidates: { type: "demand" },
    modes: [{ type: "street", name: "street", cutoff_s: 1800 }],
    problem: { objective: { type: "minimize_impedance" }, facilities: 2 },
  };
  const outcome = await run(page, "location_allocation", {}, { request });
  expect(outcome.error).toBeNull();
});

test("downloads a run report and the result as GeoPackage and Parquet", async ({ page }) => {
  await importSample(page);
  await needMap(page);
  await clickMap(page, 0.4, 0.45);
  await clickMap(page, 0.6, 0.55);
  await expect(page.locator(".results")).toContainText("Travel time");
  const save = async (label: string) => {
    await page.getByRole("button", { name: "Export the result" }).click();
    const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("menuitem", { name: label }).click()]);
    const stream = await download.createReadStream();
    const chunks: Buffer[] = [];
    for await (const chunk of stream) chunks.push(chunk as Buffer);
    return { name: download.suggestedFilename(), bytes: Buffer.concat(chunks) };
  };
  const report = await save("Run report (HTML)");
  expect(report.name).toMatch(/\.html$/);
  expect(report.bytes.toString("utf8")).toContain("groningen-centre");
  const gpkg = await save("Result table (GeoPackage)");
  expect(gpkg.bytes.subarray(0, 15).toString("latin1")).toBe("SQLite format 3");
  const parquet = await save("Result table (Parquet)");
  expect(parquet.bytes.subarray(0, 4).toString("latin1")).toBe("PAR1");
});

test("pages through a matrix and downloads it as Parquet from the Arrow endpoint", async ({ page }) => {
  await importSample(page);
  const outcome = await run(page, "matrix", { origins: around(11, "o"), destinations: around(12, "d") });
  expect(outcome.error).toBeNull();
  const result = page.locator(".results");
  await result.getByRole("tab", { name: "Summary" }).press("ArrowRight");
  await expect(result.getByRole("tab", { name: "Table" })).toHaveAttribute("aria-selected", "true");
  await expect(result.locator("tbody tr")).toHaveCount(100);
  await result.getByRole("button", { name: "Next" }).click();
  await expect(result.locator("tbody tr")).toHaveCount(32);
  await result.getByRole("button", { name: "Previous" }).click();
  await expect(result.locator("tbody tr")).toHaveCount(100);
  await page.getByRole("button", { name: "Export the result" }).click();
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("menuitem", { name: "All cells (Parquet)" }).click()]);
  const chunks: Buffer[] = [];
  for await (const chunk of await download.createReadStream()) chunks.push(chunk as Buffer);
  const bytes = Buffer.concat(chunks);
  expect(bytes.subarray(0, 4).toString("latin1")).toBe("PAR1");
  expect(bytes.length).toBeGreaterThan(200);
});

test("answers the operations outside the HTTP API", async ({ page }) => {
  await importSample(page);
  const answers = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const engine = handle.engine();
    return {
      presets: (await engine.op("demand_presets", {})).data,
      traffic: (await engine.op("traffic_list", {})).data,
      indoor: (await engine.op("indoor_list", {})).data,
    };
  });
  expect(JSON.stringify(answers.presets)).toContain("residential");
  expect(answers.traffic).toBeTruthy();
  expect(answers.indoor).toBeTruthy();
});

test("imports a GeoPackage network with its mapping file", async ({ page }) => {
  await page.goto("./");
  await expect(page.getByRole("heading", { name: "Open a street network" })).toBeVisible();
  await page.locator('input[type="file"][accept*=".gpkg"]').first().setInputFiles("e2e/fixtures/grid_walkways.gpkg");
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("grid-walkways");
  // Without a mapping the import cannot start.
  await expect(page.getByRole("button", { name: "Import", exact: true })).toBeDisabled();
  await page.getByLabel("Mapping file").setInputFiles("e2e/fixtures/grid_walkways_mapping.yml");
  // A network of footways needs a walking profile.
  const profiles = page.locator(".import .checks-grid label");
  await profiles.filter({ hasText: /car/i }).first().getByRole("checkbox").uncheck();
  await profiles.filter({ hasText: /foot|walk|pedestrian/i }).first().getByRole("checkbox").check();
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("grid-walkways", { timeout: 120_000 });
  const nodes = await page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    return ((await handle.engine().call("GET", "/v1/service")).data as { dataset: { node_count: number } }).dataset.node_count;
  });
  expect(nodes).toBe(25);
});
