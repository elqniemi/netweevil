import { randomBytes } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { crc32 } from "node:zlib";
import type { Page } from "@playwright/test";
import { expect, importSample, needMap, openTool, ready, test } from "./helpers";

// Importing a timetable through the form: what the form allows is what runs,
// also when a large feed is cut to the area of the street network.

interface Handle {
  engine(): { call(method: string, path: string, body?: unknown): Promise<{ data: unknown }> };
  setMemoryLimit(bytes: number | null): void;
  getState(): { jobs: { label: string; state: string; message?: string; problem?: { title: string; remedies: string[] } | null }[] };
}

const app = <T>(page: Page, work: (handle: Handle) => T | Promise<T>) =>
  page.evaluate(`(${work.toString()})(window.netweevil)`) as Promise<T>;

/** A zip with stored entries. */
function zip(files: Record<string, string | Buffer>): Buffer {
  const parts: Buffer[] = [];
  const directory: Buffer[] = [];
  let offset = 0;
  for (const [name, content] of Object.entries(files)) {
    const data = Buffer.from(content);
    const sizes = Buffer.alloc(16);
    sizes.writeUInt32LE(crc32(data), 0);
    sizes.writeUInt32LE(data.length, 4);
    sizes.writeUInt32LE(data.length, 8);
    sizes.writeUInt16LE(name.length, 12);
    const local = Buffer.alloc(14);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x21, 12);
    const central = Buffer.alloc(16);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x21, 14);
    const tail = Buffer.alloc(14);
    tail.writeUInt32LE(offset, 10);
    parts.push(local, sizes, Buffer.from(name), data);
    directory.push(central, sizes, tail, Buffer.from(name));
    offset += 30 + name.length + data.length;
  }
  const listing = Buffer.concat(directory);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(Object.keys(files).length, 8);
  end.writeUInt16LE(Object.keys(files).length, 10);
  end.writeUInt32LE(listing.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...parts, listing, end]);
}

const GTFS = {
  "agency.txt": "agency_id,agency_name,agency_url,agency_timezone\na,A,https://example.org,Europe/Amsterdam\n",
  "calendar.txt": "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nd,1,1,1,1,1,1,1,20260101,20261231\n",
  "routes.txt": "route_id,agency_id,route_short_name,route_long_name,route_type\nr,a,1,Centre,3\nfar,a,2,Elsewhere,3\n",
  "stops.txt": "stop_id,stop_name,stop_lat,stop_lon\nw,West,53.2180,6.5600\ne,East,53.2200,6.5720\nx,Far one,52.00,5.00\ny,Far two,52.01,5.02\n",
  "trips.txt": "route_id,service_id,trip_id\nr,d,t1\nfar,d,t2\n",
  "stop_times.txt": "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt1,08:40:00,08:40:00,w,1\nt1,08:45:00,08:45:00,e,2\nt2,08:40:00,08:40:00,x,1\nt2,08:45:00,08:45:00,y,2\n",
};

async function openForm(page: Page, path: string, firstDay: string, days: number) {
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.locator('input[type="file"][accept*=".zip"]').first().setInputFiles(path);
  await page.getByLabel("First service day").fill(firstDay);
  await page.getByLabel("Days", { exact: true }).fill(String(days));
}

test("a feed too large for the limit is imported when it is cut to the area", async ({ page }) => {
  const folder = await mkdtemp(join(tmpdir(), "netweevil-feed-"));
  try {
    // 60 MB of something the import does not read, so that the size of the file is that of a large feed.
    const path = join(folder, "large.zip");
    await writeFile(path, zip({ ...GTFS, "notes.bin": randomBytes(60 * 1024 ** 2) }));
    await ready(page);
    await importSample(page);
    await app(page, (handle) => handle.setMemoryLimit(512 * 1024 ** 2));
    await openForm(page, path, "2026-03-02", 28);
    const start = page.getByRole("button", { name: "Import", exact: true });
    const clip = page.getByLabel("Keep only the area of groningen-centre");
    await expect(clip).toBeChecked();
    await expect(start).toBeEnabled();
    await clip.uncheck();
    await expect(page.locator(".import")).toContainText("more memory than the limit allows");
    await expect(start).toBeDisabled();
    // Fewer days are less memory.
    await page.getByLabel("Days", { exact: true }).fill("7");
    await expect(start).toBeEnabled();
    await page.getByLabel("Days", { exact: true }).fill("28");
    await clip.check();
    await start.click();
    await expect.poll(() => app(page, (handle) => handle.getState().jobs.filter((job) => job.label.includes("large")).map((job) => `${job.state} ${job.message ?? ""} ${job.problem?.title ?? ""}`).join())).toContain("2 of 4 stop times kept for the area");
    await expect.poll(() => app(page, async (handle) => ((await handle.engine().call("GET", "/v1/workspace")).data as { active: { transit_feeds: string[] } }).active.transit_feeds)).toEqual(["large"]);
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
});

test("the whole calendar of a feed is imported as trip patterns and routed on", async ({ page }) => {
  const folder = await mkdtemp(join(tmpdir(), "netweevil-feed-"));
  try {
    const path = join(folder, "year.zip");
    await writeFile(path, zip(GTFS));
    await ready(page);
    await importSample(page);
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await page.locator('input[type="file"][accept*=".zip"]').first().setInputFiles(path);
    await page.locator('.import select:has(option[value="patterns"])').selectOption("patterns");
    await expect(page.getByLabel("First service day")).toHaveCount(0);
    await expect(page.getByLabel("Days", { exact: true })).toHaveCount(0);
    await page.getByRole("button", { name: "Import", exact: true }).click();
    await expect.poll(() => app(page, async (handle) => ((await handle.engine().call("GET", "/v1/workspace")).data as { active: { transit_feeds: string[] } }).active.transit_feeds)).toEqual(["year"]);
    await expect(page.getByText("stored as trip patterns")).toContainText("from 2026-01-01, 365 days");
    const reply = await app(page, (handle) =>
      handle.engine().call("POST", "/v1/transit-route", {
        feed_id: "year",
        request: { route_id: "r", origin: { id: "o", lon: 6.56, lat: 53.218 }, destination: { id: "d", lon: 6.572, lat: 53.22 }, time: { datetime: "2026-11-30T08:30:00" } },
      }),
    );
    expect(reply.data).toMatchObject({ service: { route_engine: "trip_pattern_rounds_street_transit" }, result: { outcome: "scheduled" } });
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
});

// Real feeds are not in the repository. Name a feed and the extract of an
// area it serves, with a day the calendar covers, two places and a weekday time:
//   NETWEEVIL_E2E_FEED=gtfs-nl.zip NETWEEVIL_E2E_FEED_EXTRACT=groningen-latest.osm.pbf
//   NETWEEVIL_E2E_FEED_DAY=2026-12-14 NETWEEVIL_E2E_FEED_PLACES=6.564,53.211,6.856,53.33
const FEED = process.env.NETWEEVIL_E2E_FEED ?? "";
const EXTRACT = process.env.NETWEEVIL_E2E_FEED_EXTRACT ?? "";

test("a real feed is cut to the area of a street network and routed on", async ({ page }) => {
  test.skip(!FEED || !EXTRACT, "set NETWEEVIL_E2E_FEED and NETWEEVIL_E2E_FEED_EXTRACT to a GTFS zip and an .osm.pbf file");
  test.setTimeout(15 * 60_000);
  await ready(page);
  const dataset = "network";
  await page.locator('input[type="file"][accept*=".pbf"]').first().setInputFiles(EXTRACT);
  await page.getByLabel("Name").fill(dataset);
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText(dataset, { timeout: 8 * 60_000 });
  await openForm(page, FEED, process.env.NETWEEVIL_E2E_FEED_DAY ?? "2026-12-14", 7);
  const feed = "feed";
  await page.getByLabel("Name").fill(feed);
  await expect(page.getByLabel(`Keep only the area of ${dataset}`)).toBeChecked();
  await page.getByRole("button", { name: "Import", exact: true }).click();
  const job = () => app(page, (handle) => handle.getState().jobs.filter((entry) => entry.label.startsWith("Import timetable")).map((entry) => `${entry.state}: ${entry.message ?? ""} ${entry.problem?.title ?? ""}`).join());
  await expect.poll(job, { timeout: 5 * 60_000 }).toMatch(/^(done|failed)/);
  console.log(await job());
  expect(await job()).toContain("stop times kept for the area");
  await expect.poll(() => app(page, async (handle) => ((await handle.engine().call("GET", "/v1/workspace")).data as { active: { transit_feeds: string[] } | null }).active?.transit_feeds ?? []), { timeout: 120_000 }).toEqual([feed]);

  await needMap(page);
  await openTool(page, "Transit route");
  const places = (process.env.NETWEEVIL_E2E_FEED_PLACES ?? "6.564,53.211,6.856,53.33").split(",").map(Number);
  for (const place of [places.slice(0, 2), places.slice(2, 4)]) {
    const at = (await page.evaluate(([lon, lat]) => {
      const map = (window as unknown as { __map: { project(at: number[]): { x: number; y: number } } }).__map;
      return map.project([lon, lat]);
    }, place)) as { x: number; y: number };
    const box = (await page.locator(".map").boundingBox())!;
    await page.mouse.click(box.x + at.x, box.y + at.y);
  }
  const results = page.locator(".results");
  await expect(results).toContainText("Travel time");
  console.log((await results.innerText()).replace(/\s+/g, " ").slice(0, 600));
  await page.screenshot({ path: process.env.NETWEEVIL_E2E_FEED_SHOT ?? test.info().outputPath("route.png") });
});
