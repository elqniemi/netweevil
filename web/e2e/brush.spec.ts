import type { Page } from "@playwright/test";
import { expect, importSample, needMap, openTool, ready, test } from "./helpers";

// The brush of the cell layers panel, on the real map and engine.

interface Cell {
  id: string;
  demand: number;
  ring: string[];
}
interface Handle {
  engine(): { call(method: string, path: string, body?: unknown): Promise<{ data: unknown }> };
}
interface MapHandle {
  getCenter(): { lng: number; lat: number };
  getZoom(): number;
  querySourceFeatures(source: string): { properties: { cell: string } }[];
}

/** The stored layer, read from the engine. The corners are text, so that neighbours share them. */
async function stored(page: Page): Promise<Cell[]> {
  return page.evaluate(async () => {
    const handle = (window as unknown as { netweevil: Handle }).netweevil;
    const reply = await handle.engine().call("GET", "/v1/h3/layers/zones?format=geojson");
    const { features } = reply.data as { features: { geometry: { coordinates: [number, number][][] }; properties: { cell: string; demand: number } }[] };
    return features.map((feature) => ({ id: feature.properties.cell, demand: feature.properties.demand, ring: feature.geometry.coordinates[0].slice(1).map(([lon, lat]) => `${lon.toFixed(5)},${lat.toFixed(5)}`) }));
  });
}

/** The groups of cells that touch along an edge. */
function groups(cells: Cell[]): Cell[][] {
  const left = new Set(cells);
  const out: Cell[][] = [];
  for (const first of cells) {
    if (!left.delete(first)) continue;
    const group = [first];
    for (const cell of group) {
      for (const other of left) {
        if (other.ring.filter((corner) => cell.ring.includes(corner)).length < 2) continue;
        left.delete(other);
        group.push(other);
      }
    }
    out.push(group);
  }
  return out;
}

const view = (page: Page) =>
  page.evaluate(() => {
    const map = (window as unknown as { __map: MapHandle }).__map;
    return { ...map.getCenter(), zoom: map.getZoom() };
  });

async function openPainter(page: Page) {
  await ready(page);
  await importSample(page);
  await needMap(page);
  await openTool(page, "Cell layers");
  await page.getByLabel("New layer").fill("zones");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.locator("label.field").filter({ hasText: /^Layer/ }).locator("select")).toHaveValue("zones", { timeout: 30_000 });
  await page.getByRole("combobox", { name: "Column" }).fill("demand");
  await page.getByLabel("Cell size").selectOption("10");
  await page.getByLabel("Value", { exact: true }).fill("5");
  await page.getByRole("checkbox", { name: "Paint" }).check();
  await expect(page.getByRole("tab", { name: "Brush" })).toHaveAttribute("aria-selected", "true");
  const box = (await page.locator(".map").boundingBox())!;
  return (x: number, y: number) => ({ x: box.x + box.width * x, y: box.y + box.height * y });
}

test("a brush stroke paints a connected run of cells, erases part of it and is stored", async ({ page }) => {
  const at = await openPainter(page);
  const before = await view(page);
  const drag = async (...path: [number, number][]) => {
    const [first, ...rest] = path.map(([x, y]) => at(x, y));
    await page.mouse.move(first.x, first.y);
    await page.mouse.down();
    // One pointer event for each corner, as a very fast drag gives.
    for (const point of rest) await page.mouse.move(point.x, point.y);
    await page.mouse.up();
  };

  await drag([0.2, 0.3], [0.75, 0.35], [0.7, 0.7]);
  await expect(page.getByText(/^\d+ cells changed\.$/)).toBeVisible();
  const painted = await stored(page);
  expect(painted.length).toBeGreaterThan(15);
  expect(new Set(painted.map((cell) => cell.demand))).toEqual(new Set([5]));
  expect(groups(painted)).toHaveLength(1);
  expect(await view(page), "the map does not pan while the brush is down").toEqual(before);

  // Two strokes drawn without waiting for the engine both arrive, in order.
  await page.getByLabel("Change").selectOption("add");
  await page.getByLabel("Value", { exact: true }).fill("2");
  await drag([0.2, 0.3], [0.4, 0.3182]);
  await drag([0.2, 0.3], [0.4, 0.3182]);
  await expect(page.getByText("Painting…")).toHaveCount(0);
  const added = await stored(page);
  expect(added.map((cell) => cell.id).sort()).toEqual(expect.arrayContaining(painted.map((cell) => cell.id)));
  expect(added.filter((cell) => cell.demand === 9).length).toBeGreaterThan(3);
  expect(added.every((cell) => [4, 5, 9].includes(cell.demand))).toBe(true);

  // Erasing across the run cuts it in two.
  await page.getByLabel("Change").selectOption("clear");
  await drag([0.5, 0.2], [0.5, 0.45]);
  await expect.poll(async () => (await stored(page)).length).toBeLessThan(added.length);
  await expect(page.getByText("Painting…")).toHaveCount(0);
  const erased = await stored(page);
  expect(groups(erased).length).toBe(2);
  const kept = new Map(added.map((cell) => [cell.id, cell.demand]));
  for (const cell of erased) expect(cell.demand).toBe(kept.get(cell.id));

  // The map got the changes of the strokes, not only the stored layer.
  const drawn = () =>
    page.evaluate(() => {
      const map = (window as unknown as { __map: MapHandle }).__map;
      return [...new Set(map.querySourceFeatures("reference").map((feature) => feature.properties.cell))].sort();
    });
  await expect.poll(drawn).toEqual(erased.map((cell) => cell.id).sort());

  // With Paint off the same drag pans the map and paints nothing.
  await page.getByRole("checkbox", { name: "Paint" }).uncheck();
  const away = at(0.6, 0.6);
  const start = at(0.4, 0.5);
  await page.mouse.move(start.x, start.y);
  await page.mouse.down();
  await page.mouse.move(away.x, away.y, { steps: 5 });
  await page.mouse.up();
  await expect.poll(async () => (await view(page)).lng).not.toBe(before.lng);
  expect(await stored(page)).toEqual(erased);

  await page.reload();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
  expect(await stored(page)).toEqual(erased);
});

test("an area drag paints a rectangle, and Escape drops a stroke and then ends painting", async ({ page }) => {
  const at = await openPainter(page);
  const [from, to] = [at(0.35, 0.35), at(0.65, 0.65)];
  const press = async () => {
    await page.mouse.move(from.x, from.y);
    await page.mouse.down();
    await page.mouse.move(to.x, to.y, { steps: 3 });
  };
  await press();
  await page.keyboard.press("Escape");
  await page.mouse.up();
  await expect(page.getByRole("checkbox", { name: "Paint" })).not.toBeChecked();
  expect(await stored(page)).toEqual([]);

  await page.getByRole("checkbox", { name: "Paint" }).check();
  await page.getByRole("tab", { name: "Area" }).click();
  await press();
  await page.mouse.up();
  await expect(page.getByText(/^\d+ cells changed\.$/)).toBeVisible();
  const cells = await stored(page);
  expect(cells.length).toBeGreaterThan(20);
  expect(groups(cells)).toHaveLength(1);
});

test("a finger and a pen paint, and two fingers zoom", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "touch and pen input are sent through the Chromium DevTools protocol");
  const at = await openPainter(page);
  const before = await view(page);
  const cdp = await page.context().newCDPSession(page);
  const touch = (type: "touchStart" | "touchMove" | "touchEnd", ...touchPoints: { x: number; y: number; id?: number }[]) => cdp.send("Input.dispatchTouchEvent", { type, touchPoints });

  await touch("touchStart", at(0.2, 0.4));
  for (const x of [0.35, 0.5, 0.65]) await touch("touchMove", at(x, 0.4));
  await touch("touchEnd");
  await expect(page.getByText(/^\d+ cells changed\.$/)).toBeVisible();
  const finger = await stored(page);
  expect(finger.length).toBeGreaterThan(8);
  expect(groups(finger)).toHaveLength(1);
  expect(await view(page)).toEqual(before);

  const pen = (type: "mousePressed" | "mouseMoved" | "mouseReleased", point: { x: number; y: number }) => cdp.send("Input.dispatchMouseEvent", { type, ...point, button: "left", buttons: type === "mouseReleased" ? 0 : 1, clickCount: 1, pointerType: "pen" });
  await pen("mousePressed", at(0.2, 0.6));
  await pen("mouseMoved", at(0.6, 0.6));
  await pen("mouseReleased", at(0.6, 0.6));
  await expect.poll(async () => groups(await stored(page)).length).toBe(2);
  const both = await stored(page);

  const pinch = (gap: number) => [{ ...at(0.5 - gap, 0.5), id: 1 }, { ...at(0.5 + gap, 0.5), id: 2 }];
  await touch("touchStart", pinch(0.05)[0]);
  await touch("touchStart", ...pinch(0.05));
  for (const gap of [0.08, 0.12, 0.16, 0.2]) await touch("touchMove", ...pinch(gap));
  await touch("touchEnd");
  await expect.poll(async () => (await view(page)).zoom).toBeGreaterThan(before.zoom + 0.5);
  expect(await stored(page)).toEqual(both);
});
