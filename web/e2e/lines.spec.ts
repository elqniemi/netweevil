import type { Page } from "@playwright/test";
import { clickMap, expect, importSample, needMap, openTool, ready, test } from "./helpers";

// Drawing a transit line on the map: stops by clicks, the way between them
// along the streets, and dragging, inserting and removing stops. The tests
// read the document the GTFS editor keeps, not only what the panel shows.

type LonLat = [number, number];

interface Line {
  line_id: string;
  stops: { stop_id: string; path?: LonLat[] | null }[];
}

interface Scenario {
  stops: { stop_id: string; name: string; lon: number; lat: number }[];
  lines: Line[];
}

interface Handle {
  engine(): { call(method: string, path: string, body?: unknown): Promise<{ data: unknown; raw?: ArrayBuffer }> };
}

async function openScenario(page: Page, id: string) {
  await ready(page);
  await importSample(page);
  await needMap(page);
  await openTool(page, "GTFS editor");
  await page.getByLabel("Id", { exact: true }).fill(id);
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.getByRole("button", { name: "Build and load" })).toBeVisible({ timeout: 30_000 });
}

/** The document as the editor has it, from its JSON view. */
async function documentOf(page: Page): Promise<Scenario> {
  await page.getByRole("tab", { name: "JSON", exact: true }).first().click();
  const text = await page.locator(".structured textarea").first().inputValue();
  await page.getByRole("tab", { name: "Form", exact: true }).first().click();
  return JSON.parse(text) as Scenario;
}

/** The document once every part of its first line has a path from stop to stop. */
async function settled(page: Page, stops: number): Promise<Scenario> {
  let scenario!: Scenario;
  await expect(async () => {
    scenario = await documentOf(page);
    expect(scenario.lines[0].stops).toHaveLength(stops);
    for (const [at, stop] of scenario.lines[0].stops.entries()) {
      if (at === 0) continue;
      const place = (id: string) => scenario.stops.find((entry) => entry.stop_id === id)!;
      const [from, to] = [place(scenario.lines[0].stops[at - 1].stop_id), place(stop.stop_id)];
      expect(stop.path?.[0]).toEqual([from.lon, from.lat]);
      expect(stop.path?.at(-1)).toEqual([to.lon, to.lat]);
    }
  }).toPass({ timeout: 30_000 });
  return scenario;
}

const metres = (a: LonLat, b: LonLat) => Math.hypot((b[0] - a[0]) * Math.cos((a[1] * Math.PI) / 180), b[1] - a[1]) * 111_195;
const length = (path: LonLat[]) => path.slice(1).reduce((sum, point, at) => sum + metres(path[at], point), 0);
/** Furthest a point of the path lies from the straight line between its ends. */
function bulge(path: LonLat[]): number {
  const scale = Math.cos((path[0][1] * Math.PI) / 180);
  const [ax, ay] = [path[0][0] * scale, path[0][1]];
  const [dx, dy] = [path.at(-1)![0] * scale - ax, path.at(-1)![1] - ay];
  return Math.max(...path.map(([lon, lat]) => (Math.abs((lon * scale - ax) * dy - (lat - ay) * dx) / Math.hypot(dx, dy)) * 111_195));
}

/** Where a place is on the page. */
async function onPage(page: Page, lon: number, lat: number): Promise<{ x: number; y: number }> {
  const box = (await page.locator(".map").boundingBox())!;
  const point = await page.evaluate(([x, y]) => {
    const at = (window as unknown as { __map: { project(place: [number, number]): { x: number; y: number } } }).__map.project([x, y]);
    return { x: at.x, y: at.y };
  }, [lon, lat] as const);
  return { x: box.x + point.x, y: box.y + point.y };
}

test("a line is drawn on the map along the streets, changed and built", async ({ page }) => {
  await openScenario(page, "drawn");
  await page.getByRole("button", { name: "Add line" }).click();
  await expect(page.getByText("Click stops on the map in order. Right-click a stop to remove it.", { exact: true })).toBeVisible();
  await clickMap(page, 0.35, 0.4);
  await clickMap(page, 0.5, 0.6);
  await clickMap(page, 0.65, 0.4);

  // Three stops, and between them more than the straight segments.
  const first = await settled(page, 3);
  expect(first.stops.map((stop) => stop.name)).toEqual(["1 1", "1 2", "1 3"]);
  const paths = first.lines[0].stops.slice(1).map((stop) => stop.path!);
  expect(paths[0].length + paths[1].length - 1).toBeGreaterThan(10);
  for (const path of paths) {
    expect(bulge(path)).toBeGreaterThan(20);
    expect(length(path)).toBeGreaterThan(metres(path[0], path.at(-1)!) * 1.02);
  }
  // The same way as the engine's own route between the two places.
  const route = await page.evaluate(
    async ([from, to]) => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      const request = { route_id: "r", origin: { id: "a", lon: from[0], lat: from[1] }, destination: { id: "b", lon: to[0], lat: to[1] }, returns: { geometry: "full" } };
      return ((await handle.engine().call("POST", "/v1/route", { request })).data as { result: { geometry: number[][] } }).result.geometry;
    },
    [paths[0][0], paths[0].at(-1)!] as const,
  );
  for (const [lon, lat] of route) expect(Math.min(...paths[0].map((point) => metres(point, [lon, lat])))).toBeLessThan(1);

  // Dragging the middle stop moves it and both ways, and adds no stop.
  const middle = first.stops[1];
  const from = await onPage(page, middle.lon, middle.lat);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x + 30, from.y - 10, { steps: 4 });
  await page.mouse.move(from.x + 70, from.y - 20, { steps: 4 });
  await page.mouse.up();
  const dragged = await settled(page, 3);
  expect(dragged.stops).toHaveLength(3);
  expect(dragged.stops[0]).toEqual(first.stops[0]);
  expect(dragged.stops[2]).toEqual(first.stops[2]);
  const target = await onPage(page, dragged.stops[1].lon, dragged.stops[1].lat);
  expect(Math.hypot(target.x - from.x - 70, target.y - from.y + 20)).toBeLessThan(2);
  expect(dragged.lines[0].stops[1].path).not.toEqual(paths[0]);
  expect(dragged.lines[0].stops[2].path).not.toEqual(paths[1]);

  // A stop inserted after the first one is the second of the line.
  await page.getByRole("button", { name: "Insert stops after stop 1" }).click();
  await clickMap(page, 0.4, 0.62);
  const inserted = await settled(page, 4);
  expect(inserted.lines[0].stops.map((stop) => stop.stop_id)).toEqual(["new_1", "new_4", "new_2", "new_3"]);
  // A right click takes it out again, from the line and from the new stops.
  const extra = inserted.stops.find((stop) => stop.stop_id === "new_4")!;
  const spot = await onPage(page, extra.lon, extra.lat);
  await page.mouse.click(spot.x, spot.y, { button: "right" });
  const removed = await settled(page, 3);
  expect(removed.stops.map((stop) => stop.stop_id)).toEqual(["new_1", "new_2", "new_3"]);
  expect(removed.lines[0].stops[1].path).toEqual(dragged.lines[0].stops[1].path);
  await page.locator(".banner").getByRole("button", { name: "Done" }).click();

  // The path is stored with the scenario, and the built line runs along it.
  await page.getByRole("button", { name: "Build and load" }).click();
  await expect(page.getByText(/Built drawn: 3 stops, 1 routes, \d+ trips/)).toBeVisible({ timeout: 120_000 });
  expect((await settled(page, 3)).lines[0].stops).toEqual(removed.lines[0].stops.map((stop) => expect.objectContaining(stop)));
  const ride = await page.evaluate(
    async ([from, to]) => {
      const handle = (window as unknown as { netweevil: Handle }).netweevil;
      const service = (await handle.engine().call("GET", "/v1/service")).data as { loaded_transit_feeds: { feed_id: string; service_start_date: string }[] };
      const feed = service.loaded_transit_feeds.find((entry) => entry.feed_id === "drawn")!;
      // The first weekday of the service: the new line runs Monday to Friday.
      const day = new Date(`${feed.service_start_date}T00:00:00Z`);
      while (day.getUTCDay() === 0 || day.getUTCDay() === 6) day.setUTCDate(day.getUTCDate() + 1);
      const request = { route_id: "t", origin: { id: "a", lon: from.lon, lat: from.lat }, destination: { id: "b", lon: to.lon, lat: to.lat }, time: { datetime: `${day.toISOString().slice(0, 10)}T08:00:00` }, returns: { include_geometry: true } };
      return JSON.stringify((await handle.engine().call("POST", "/v1/transit-route", { feed_id: "drawn", request })).data);
    },
    [removed.stops[0], removed.stops[2]] as const,
  );
  const legs = (JSON.parse(ride) as { result: { legs: { mode?: string; route_id?: string; geometry?: number[][] }[] } }).result.legs;
  const onLine = legs.filter((leg) => leg.route_id === "L1");
  expect(onLine, ride.slice(0, 800)).toHaveLength(1);
  const drawnPoints = removed.lines[0].stops.flatMap((stop) => stop.path ?? []);
  expect(onLine[0].geometry!.length).toBeGreaterThan(10);
  for (const [lon, lat] of onLine[0].geometry!) expect(Math.min(...drawnPoints.map((point) => metres(point, [lon, lat])))).toBeLessThan(1);
});

test("a line can be straight, and can call at stops of the base timetable", async ({ page }) => {
  await openScenario(page, "base");
  await page.getByRole("button", { name: "Add line" }).click();
  await clickMap(page, 0.35, 0.4);
  await clickMap(page, 0.65, 0.4);
  await settled(page, 2);
  await page.getByLabel("Follow the streets").uncheck();
  const straight = await documentOf(page);
  expect(straight.lines[0].stops.every((stop) => !stop.path)).toBe(true);
  await page.getByLabel("Follow the streets").check();
  const base = await settled(page, 2);
  await page.getByRole("button", { name: "Build and load" }).click();
  await expect(page.getByText(/Built base: 2 stops/)).toBeVisible({ timeout: 120_000 });

  // A second scenario on the first: its stops are on the map to be clicked.
  await page.getByRole("button", { name: "Scenarios", exact: true }).click();
  await page.getByLabel("Id", { exact: true }).fill("branch");
  await page.getByLabel("Based on").selectOption("base");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.getByRole("button", { name: "Add line" }).click();
  const known = base.stops[0];
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { __map: { querySourceFeatures(id: string): { properties: { kind: string } }[] } }).__map.querySourceFeatures("transit-lines").filter((feature) => feature.properties.kind === "base").length))
    .toBeGreaterThan(0);
  const at = await onPage(page, known.lon, known.lat);
  await page.mouse.click(at.x, at.y);
  await clickMap(page, 0.5, 0.65);
  await expect(page.getByRole("list", { name: "Stops of line 1" }).getByRole("listitem")).toHaveCount(2);
  await expect(page.getByRole("button", { name: "Build and load" })).toBeEnabled();
  const branch = await documentOf(page);
  expect(branch.stops).toHaveLength(1);
  expect(branch.lines[0].stops[0].stop_id).toBe(known.stop_id);
  expect(branch.stops[0].stop_id).not.toBe(known.stop_id);
  expect(branch.lines[0].stops[1].path?.[0]).toEqual([known.lon, known.lat]);
  expect(branch.lines[0].stops[1].path!.length).toBeGreaterThan(2);
});
