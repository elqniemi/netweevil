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
  await importSample(page, "1");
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
  const outcome = await run(page, "vrp", { depot: [{ id: "depot", ...CENTRE }], stops: around(6, "s") }, { vehicles: 2, time_limit_s: 1, capacity: 4 });
  expect(outcome.error).toBeNull();
  const routes = outcome.response?.result?.routes as { stops: number }[];
  expect(routes.length).toBeGreaterThan(0);
  expect(routes.reduce((sum, route) => sum + route.stops, 0)).toBe(6);
  expect(outcome.lines).toBeGreaterThan(0);
  await expect(page.locator(".results")).toContainText("Feasible");
});

test("solves a VROOM problem pasted as the full problem", async ({ page }) => {
  await importSample(page);
  const vroom = {
    vehicles: [{ id: 1, start: [CENTRE.lon, CENTRE.lat], end: [CENTRE.lon, CENTRE.lat] }],
    jobs: around(3, "j").map((point, index) => ({ id: index + 1, location: [point.lon, point.lat] })),
  };
  const outcome = await run(page, "vrp", {}, { time_limit_s: 1, problem_json: JSON.stringify(vroom) });
  expect(outcome.error).toBeNull();
  expect((outcome.response?.result?.routes as unknown[]).length).toBe(1);
});

test("chooses sites with location-allocation", async ({ page }) => {
  await importSample(page);
  const outcome = await run(page, "location_allocation", { demand: around(8, "d"), candidates: [], existing: [] }, { candidate_source: "demand", facilities: 2 });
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
