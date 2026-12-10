import { expect, test, type Page } from "@playwright/test";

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
  await page.goto("./");
  await expect(page.getByRole("heading", { name: "Open a street network" })).toBeVisible();
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.getByLabel("Name")).toHaveValue("groningen-centre");
  if (detail) await page.getByLabel("Detail").selectOption(detail);
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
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
  const box = (await page.locator(".map").boundingBox())!;
  await page.mouse.click(box.x + box.width * 0.4, box.y + box.height * 0.45);
  await page.mouse.click(box.x + box.width * 0.6, box.y + box.height * 0.55);
  await expect(page.locator(".results")).toContainText("Travel time");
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
  const box = (await page.locator(".map").boundingBox())!;
  await page.mouse.click(box.x + box.width * 0.4, box.y + box.height * 0.45);
  await page.mouse.click(box.x + box.width * 0.6, box.y + box.height * 0.55);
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

test("downloads a matrix as Parquet from the Arrow endpoint", async ({ page }) => {
  await importSample(page);
  const outcome = await run(page, "matrix", { origins: around(3, "o"), destinations: around(4, "d") });
  expect(outcome.error).toBeNull();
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
