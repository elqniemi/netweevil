import type { Page } from "@playwright/test";
import { expect, hasMap, importSample, openTool, ready, test } from "./helpers";

// A simulation under way: pause, step, resume, the changes it takes, cancel,
// and the memory it holds. They run on the sample extract and the real
// engine. The commands go through the interface; the state is read from the
// store, because the map draws the agents on a canvas.

interface Status {
  state: string;
  sim_time_s: number;
  agents_active: number;
  agents_arrived: number;
  global_speed_factor: number;
}

interface Handle {
  engine(): {
    call(method: string, path: string, body?: unknown, options?: unknown): Promise<{ data: unknown; totalMs: number }>;
    hold(): Promise<{ call(method: string, path: string, body?: unknown): Promise<{ data: unknown }>; release(): void }>;
    status(): { workers: { role: string; held?: boolean; memoryBytes: number }[] };
  };
  getState(): {
    service: { default_profile_id: string };
    running: boolean;
    result: { underWay?: boolean; error?: string; runs: { response: { result: { summary: Record<string, unknown>; fleets: unknown[] }; simulation: { summary: unknown } } }[]; features: { features: unknown[] } } | null;
    simulation: { status: Status | null; frameCount: number; timeS: number; playing: boolean; agents: { features: { geometry: { coordinates: number[] } }[] } | null; edges: { features: unknown[] } | null };
  };
  setState(patch: unknown): void;
  setMemoryLimit(bytes: number | null): void;
  runTool(tool: string): Promise<void>;
}

type Win = { netweevil: Handle };

/** The sample's centre with enough vehicles that a run lasts longer than the clicks of a test. */
async function setUp(page: Page, agents = 2500, durationS = 14400) {
  await ready(page);
  await importSample(page);
  await openTool(page, "Simulation");
  await page.evaluate(
    ([count, duration]) => {
      const handle = (window as unknown as Win).netweevil;
      const box = [6.555, 53.213, 6.578, 53.226];
      const places = { kind: "random_bbox", bbox: box };
      const body = {
        scenario: {
          scenario: { id: "e2e", seed: 3 },
          time: { duration_s: duration, tick_s: 1, stop_when_all_arrived: false },
          fleets: [{ fleet_id: "cars", profile_id: handle.getState().service.default_profile_id, agent_count: count, demand: { origins: places, destinations: places }, departures: { kind: "uniform", start_s: 0, end_s: duration * 0.9 } }],
          output: { frame_interval_s: 30, edge_stats_interval_s: 60 },
        },
      };
      handle.setState((prev: { raw: object }) => ({ raw: { ...prev.raw, simulation: JSON.stringify(body) } }));
    },
    [agents, durationS],
  );
}

const view = (page: Page) =>
  page.evaluate(() => {
    const { simulation, running, result } = (window as unknown as Win).netweevil.getState();
    return { status: simulation.status, frames: simulation.frameCount, timeS: simulation.timeS, agents: simulation.agents?.features.length ?? 0, at: JSON.stringify(simulation.agents?.features.map((feature) => feature.geometry.coordinates) ?? []), edges: simulation.edges?.features.length ?? 0, running, underWay: !!result?.underWay };
  });
const workers = (page: Page) => page.evaluate(() => (window as unknown as Win).netweevil.engine().status().workers);
const results = (page: Page) => page.locator(".results");

async function startAndPause(page: Page) {
  await page.getByRole("button", { name: "Run simulation" }).click();
  await expect.poll(async () => (await view(page)).status?.sim_time_s ?? 0).toBeGreaterThan(60);
  await results(page).getByRole("button", { name: "Pause", exact: true }).click();
  await expect(results(page).locator(".sim-state")).toHaveText("paused");
}

test("a running simulation is drawn, paused, stepped, changed and resumed", async ({ page }) => {
  await setUp(page);
  await page.getByRole("button", { name: "Run simulation" }).click();

  // The map follows the run while it computes.
  await expect.poll(async () => (await view(page)).status?.state).toBe("running");
  await expect.poll(async () => (await view(page)).agents).toBeGreaterThan(0);
  const early = await view(page);
  await expect.poll(async () => (await view(page)).timeS).toBeGreaterThan(early.timeS);
  expect((await view(page)).at).not.toBe(early.at);
  expect((await view(page)).underWay).toBe(true);

  await results(page).getByRole("button", { name: "Pause", exact: true }).click();
  await expect(results(page).locator(".sim-state")).toHaveText("paused");
  const paused = await view(page);
  expect(paused.status!.sim_time_s).toBeLessThan(14400);
  expect(paused.timeS).toBe(paused.status!.sim_time_s);
  await page.waitForTimeout(700);
  expect((await view(page)).status).toEqual(paused.status);
  // The streets of the last interval are shaded.
  await expect.poll(async () => (await view(page)).edges).toBeGreaterThan(0);
  if (await hasMap(page)) await expect(page.locator(".legend")).toContainText("Mean occupancy");

  // One step of a stated size, shorter than the time between two recorded frames.
  await results(page).getByLabel("Step (s)").fill("7");
  await results(page).getByRole("button", { name: "Step", exact: true }).click();
  await expect.poll(async () => (await view(page)).status!.sim_time_s).toBe(paused.status!.sim_time_s + 7);
  const stepped = await view(page);
  expect(stepped.status!.state).toBe("paused");
  expect(stepped.timeS).toBe(stepped.status!.sim_time_s);
  expect(stepped.at).not.toBe(paused.at);

  // A change made during the pause shows at once and the run stays paused.
  await results(page).getByRole("spinbutton", { name: "Speed factor for all roads" }).fill("0.5");
  await results(page).getByRole("button", { name: "Set speed factor" }).click();
  await expect.poll(async () => (await view(page)).status!.global_speed_factor).toBe(0.5);
  expect((await view(page)).status!.sim_time_s).toBe(stepped.status!.sim_time_s);

  // An earlier moment can be looked at.
  await results(page).getByLabel("Recorded moment").fill("1");
  await expect.poll(async () => (await view(page)).timeS).toBe(30);

  await results(page).getByRole("button", { name: "Resume" }).click();
  await expect.poll(async () => (await view(page)).running, { timeout: 120_000 }).toBe(false);
  await expect(results(page)).toContainText("Moments recorded");
  const done = await page.evaluate(() => {
    const state = (window as unknown as Win).netweevil.getState();
    return { summary: state.result!.runs[0].response.result.summary, frames: state.simulation.frameCount, playing: state.simulation.playing };
  });
  expect(done.summary).toMatchObject({ state: "completed", simulated_s: 14400, agents: 2500, moments_recorded: 481 });
  expect(done).toMatchObject({ frames: 481, playing: true });
  expect((await workers(page)).some((worker) => worker.held)).toBe(false);
});

test("a paused simulation ends with the result of one that was never paused, and of one in a single call", async ({ page }) => {
  await setUp(page);
  await page.getByRole("button", { name: "Run simulation" }).click();
  await expect(results(page)).toContainText("Moments recorded");
  const read = () =>
    page.evaluate(() => {
      const state = (window as unknown as Win).netweevil.getState();
      const run = state.result!.runs[0].response;
      const strip = (value: unknown) => JSON.stringify(value, (key, entry) => (key === "wall_time_ms" ? undefined : entry));
      return { result: strip(run.result), summary: strip(run.simulation.summary), streets: state.result!.features.features.length };
    });
  const straight = await read();
  expect(straight.streets).toBeGreaterThan(0);

  await startAndPause(page);
  await results(page).getByRole("button", { name: "Step", exact: true }).click();
  await expect.poll(async () => (await view(page)).status?.state).toBe("paused");
  await results(page).getByRole("button", { name: "Resume" }).click();
  await expect(results(page)).toContainText("Moments recorded");
  expect(await read()).toEqual(straight);

  // `POST /v1/simulation` runs to the end inside the call, as before.
  const single = await page.evaluate(async () => {
    const handle = (window as unknown as Win).netweevil;
    const body = (handle.getState() as unknown as { raw: { simulation: string } }).raw.simulation;
    const held = await handle.engine().hold();
    const created = (await held.call("POST", "/v1/simulation", JSON.parse(body))).data as { simulation_id: string };
    const info = (await held.call("GET", `/v1/simulation/${created.simulation_id}`)).data as { summary: unknown };
    await held.call("DELETE", `/v1/simulation/${created.simulation_id}`);
    held.release();
    return JSON.stringify(info.summary, (key, entry) => (key === "wall_time_ms" ? undefined : entry));
  });
  expect(single).toBe(straight.summary);
});

test("a cancelled simulation keeps what it computed, and its report and tables work", async ({ page }) => {
  await setUp(page);
  await startAndPause(page);
  const paused = await view(page);
  await results(page).getByRole("button", { name: "Cancel run" }).click();
  await expect(results(page)).toContainText("Moments recorded");
  const summary = await page.evaluate(() => (window as unknown as Win).netweevil.getState().result!.runs[0].response.result.summary);
  expect(summary).toMatchObject({ state: "cancelled", simulated_s: paused.status!.sim_time_s, moments_recorded: paused.frames });
  await page.getByRole("button", { name: "Export" }).click();
  const download = page.waitForEvent("download");
  await page.getByRole("menuitem", { name: "Run report (Markdown)" }).click();
  expect((await download).suggestedFilename()).toMatch(/\.md$/);
});

test("a zone is closed while the run is paused, and opened again", async ({ page }) => {
  await setUp(page);
  await page.evaluate(() => {
    const corner = (id: string, lon: number, lat: number) => ({ id, lon, lat });
    (window as unknown as Win).netweevil.setState((prev: { points: object }) => ({ points: { ...prev.points, zone: [corner("a", 6.562, 53.216), corner("b", 6.572, 53.216), corner("c", 6.572, 53.222), corner("d", 6.562, 53.222)] } }));
  });
  await startAndPause(page);
  await results(page).getByRole("button", { name: "Close zone from map" }).click();
  const reroutes = () => page.evaluate(() => (window as unknown as { netweevil: { getState(): { simulation: { status: { fleets: { reroutes: number }[] } } } } }).netweevil.getState().simulation.status.fleets[0].reroutes);
  const before = await reroutes();
  await results(page).getByLabel("Step (s)").fill("300");
  await results(page).getByRole("button", { name: "Step", exact: true }).click();
  await expect.poll(reroutes).toBeGreaterThan(before);
  await results(page).getByRole("button", { name: "Open the last closed zone" }).click();
  await expect(results(page).getByRole("button", { name: "Open the last closed zone" })).toHaveCount(0);
  await expect(results(page).locator(".run-error")).toHaveCount(0);
});

test("a paused simulation keeps one worker, and gives it back when it is removed, replaced or the page is loaded again", async ({ page }) => {
  await setUp(page);
  await page.evaluate(() => (window as unknown as Win).netweevil.setMemoryLimit(4 * 1024 ** 3));
  await startAndPause(page);
  const held = (await workers(page)).filter((worker) => worker.held);
  expect(held).toHaveLength(1);
  // Another request is answered while the simulation is paused.
  const answered = await page.evaluate(async () => (await (window as unknown as Win).netweevil.engine().call("GET", "/v1/service")).data);
  expect(answered).toBeTruthy();

  await results(page).getByRole("button", { name: "Remove the result" }).click();
  await expect(results(page)).toHaveCount(0);
  await expect.poll(async () => (await workers(page)).some((worker) => worker.held)).toBe(false);
  await expect.poll(async () => (await view(page)).running).toBe(false);

  // A second run uses the memory the first one gave back, and replaces nothing.
  await startAndPause(page);
  const left = await page.evaluate(async () => {
    const handle = (window as unknown as Win).netweevil;
    // Started by the program, as a shared link or a live update would: the paused run is given up.
    const next = handle.runTool("simulation");
    await new Promise((resolve) => setTimeout(resolve, 1500));
    const holders = handle.engine().status().workers.filter((worker) => worker.held).length;
    handle.setState({ result: null });
    await next;
    return holders;
  });
  expect(left).toBe(1);
  await expect.poll(async () => (await workers(page)).some((worker) => worker.held)).toBe(false);

  await startAndPause(page);
  await page.reload();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 60_000 });
  expect((await workers(page)).some((worker) => worker.held)).toBe(false);
  expect((await view(page)).status).toBeNull();
});

test("loading the dataset again ends a paused simulation and says so", async ({ page }) => {
  await setUp(page);
  await startAndPause(page);
  await page.evaluate(() => {
    const handle = (window as unknown as { netweevil: { getState(): { workspace: { active: unknown } }; loadDataset(activation: unknown): Promise<boolean> } }).netweevil;
    return handle.loadDataset(handle.getState().workspace.active);
  });
  await expect(results(page)).toContainText("The simulation ended because the dataset it ran on was unloaded");
  expect((await workers(page)).some((worker) => worker.held)).toBe(false);
});
