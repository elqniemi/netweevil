import { existsSync } from "node:fs";
import type { Page } from "@playwright/test";
import { expect, importSample, ready, test } from "./helpers";

// The engine with a 64-bit memory. Its module is optional
// (`scripts/build_web.sh --wasm64`); without it the tests that need it are
// skipped, and the first test shows that the app then works as before.

const GIB = 1024 ** 3;
const MODULE = "public/engine/netweevil64.wasm";

interface WorkerStatus {
  role: string;
  memoryBytes: number;
  ceilingBytes: number;
  memory64: boolean;
}

interface Handle {
  engine(): {
    call(method: string, path: string, body?: unknown, options?: unknown): Promise<{ status: number; data: unknown; bytes: number }>;
    op(name: string, body: unknown): Promise<{ data: unknown }>;
    status(): { workers: WorkerStatus[] };
    restart(): void;
  };
  setMemoryLimit(bytes: number | null): void;
}

/** Sets the limit and starts the engine again, so every worker has the ceiling that follows from it. */
async function limit(page: Page, gigabytes: number) {
  await page.evaluate((bytes) => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    handle.setMemoryLimit(bytes);
    handle.engine().restart();
  }, gigabytes * GIB);
}

const writer = (page: Page) =>
  page.evaluate(() => (window as unknown as { netweevil: Handle }).netweevil.engine().status().workers.find((worker) => worker.role === "writer"));

/** One route through the centre of the sample, without its timings. */
const route = (page: Page) =>
  page.evaluate(async () => {
    const reply = await (window as unknown as { netweevil: Handle }).netweevil.engine().call("POST", "/v1/route", {
      request: {
        route_id: "r",
        origin: { id: "a", lon: 6.5625, lat: 53.2194 },
        destination: { id: "b", lon: 6.5705, lat: 53.2175 },
        snap: { max_distance_m: 500 },
        returns: { geometry: "full" },
      },
    });
    const result = (reply.data as { result: { total_distance_m?: number } }).result;
    return JSON.stringify(result, (key, value) => (key.endsWith("_ms") || key === "timings" ? undefined : value));
  });

test("without the 64-bit module a worker stays at 4 GB and the app works", async ({ page }) => {
  await page.route("**/engine/netweevil64.wasm", (request) => request.fulfill({ status: 404, body: "" }));
  await ready(page);
  await limit(page, 6);
  await importSample(page);
  const worker = await writer(page);
  expect(worker?.memory64).toBe(false);
  expect(worker?.ceilingBytes).toBe(4 * GIB);
  await page.getByRole("button", { name: "Settings" }).click();
  await expect(page.getByText("One task holds at most 4.0 GB")).toBeVisible();
});

test.describe("with the 64-bit module", () => {
  test.skip(!existsSync(MODULE), `${MODULE} is not built (scripts/build_web.sh --engine --wasm64)`);
  test.skip(({ browserName }) => browserName === "webkit", "WebKit was not tried with a 64-bit memory");

  test("a limit of 4 GB keeps the default engine, a higher one takes the 64-bit engine, and both give the same route", async ({ page }) => {
    await ready(page);
    await limit(page, 4);
    await importSample(page);
    expect((await writer(page))?.memory64).toBe(false);
    const narrow = await route(page);
    expect(narrow).toContain("total_distance_m");

    await limit(page, 6);
    // The dataset the 32-bit engine imported is loaded by the other one.
    expect(await route(page)).toBe(narrow);
    const worker = await writer(page);
    expect(worker?.memory64).toBe(true);
    expect(worker?.ceilingBytes).toBe(6 * GIB);

    await page.getByRole("button", { name: "Settings" }).click();
    await expect(page.getByText("One task holds at most 16 GB")).toBeVisible();
  });

  test("imports with the 64-bit engine and routes on the result", async ({ page }) => {
    await ready(page);
    await limit(page, 6);
    await importSample(page);
    expect((await writer(page))?.memory64).toBe(true);
    expect(await route(page)).toContain("total_distance_m");
    const memory = await page.evaluate(async () => (await (window as unknown as { netweevil: Handle }).netweevil.engine().op("memory", {})).data as { linear_memory_bytes: number });
    expect(memory.linear_memory_bytes).toBe((await writer(page))?.memoryBytes);
  });
});
