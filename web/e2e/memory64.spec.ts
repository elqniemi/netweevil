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
    mount(name: string, file: Blob): Promise<void>;
    unmount(name: string): Promise<void>;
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

  test("memory grows past 4 GB and the engine keeps working", async ({ page }) => {
    test.skip(!process.env.NETWEEVIL_E2E_LARGE, "needs about 10 GB of free memory; set NETWEEVIL_E2E_LARGE=1 to run it");
    test.setTimeout(600_000);
    await ready(page);
    await importSample(page);
    await limit(page, 16);
    const before = await route(page);
    // A file of 4.5 GB that the engine reads whole: a point, blanks, and a
    // second point past 4 GB. The blanks are one block named many times, so
    // only the engine holds the file in memory.
    const points = await page.evaluate(async (gib) => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      const point = (id: string, lon: number) => `{"type":"Feature","properties":{"id":"${id}"},"geometry":{"type":"Point","coordinates":[${lon},53.2194]}}`;
      const block = new Blob([new Uint8Array(64 * 1024 ** 2).fill(32)]);
      const blanks = Array.from({ length: (4.5 * gib) / block.size }, () => block);
      const file = new Blob([`{"type":"FeatureCollection","features":[${point("first", 6.56)},`, ...blanks, `${point("last", 6.57)}]}`]);
      await handle.engine().mount("large.geojson", file);
      const reply = await handle.engine().op("features_read", { source: "large.geojson" });
      await handle.engine().unmount("large.geojson");
      return (reply.data as { features: { properties: { id: string }; geometry: { coordinates: number[] } }[] }).features.map((feature) => [feature.properties.id, feature.geometry.coordinates[0]]);
    }, GIB);
    expect(points).toEqual([
      ["first", 6.56],
      ["last", 6.57],
    ]);
    const worker = await writer(page);
    console.log(`the worker holds ${((worker?.memoryBytes ?? 0) / GIB).toFixed(1)} GiB`);
    expect(worker?.memory64).toBe(true);
    expect(worker?.memoryBytes).toBeGreaterThan(4.5 * GIB);
    expect(await route(page)).toBe(before);
  });
});
