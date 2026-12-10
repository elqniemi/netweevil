import type { Page } from "@playwright/test";
import { clickMap, expect, importSample, needMap, openTool, ready, test } from "./helpers";

// The 3D view: results at their elevations, terrain cut by the engine from
// the imported heights, and the flat map unchanged after it.

interface TestMap {
  getPitch(): number;
  getBearing(): number;
  getMaxPitch(): number;
  isMoving(): boolean;
  getCanvas(): HTMLCanvasElement;
  getTerrain(): { source: string; exaggeration: number } | null;
  getStyle(): { layers: { id: string; layout?: { visibility?: string } }[]; sources: Record<string, unknown> };
  areTilesLoaded(): boolean;
  isSourceLoaded(id: string): boolean;
  queryTerrainElevation(at: [number, number]): number | null;
}

/** What the flat view is made of: camera, layers, sources, terrain, controls. */
const flatState = (page: Page) =>
  page.evaluate(() => {
    const map = (window as unknown as { __map: TestMap }).__map;
    const style = map.getStyle();
    return {
      pitch: map.getPitch(),
      bearing: map.getBearing(),
      maxPitch: map.getMaxPitch(),
      terrain: map.getTerrain() ?? null,
      opacity: getComputedStyle(map.getCanvas()).opacity,
      layers: style.layers.map((layer) => `${layer.id}:${layer.layout?.visibility ?? "visible"}`),
      sources: Object.keys(style.sources),
      compass: document.querySelectorAll(".maplibregl-ctrl-compass").length,
    };
  });

const still = (page: Page) => page.waitForFunction(() => !(window as unknown as { __map: TestMap }).__map.isMoving());

async function drawRoute(page: Page) {
  await needMap(page);
  await clickMap(page, 0.3, 0.35);
  await clickMap(page, 0.7, 0.45);
  await expect(page.locator(".results")).toContainText("Distance");
  await still(page);
}

async function leave3d(page: Page, flat: Awaited<ReturnType<typeof flatState>>) {
  await page.getByRole("button", { name: "3D", exact: true }).click();
  await expect(page.locator(".style-panel")).toHaveCount(0);
  await expect.poll(() => flatState(page)).toEqual(flat);
}

test("3D without imported heights tilts the map, says why it is flat, and leaves the flat map as it was", async ({ page }) => {
  await ready(page);
  await importSample(page);
  await drawRoute(page);
  const flat = await flatState(page);
  expect(flat).toMatchObject({ pitch: 0, bearing: 0, terrain: null, compass: 0 });

  await page.getByRole("button", { name: "3D", exact: true }).click();
  await expect(page.locator(".style-panel")).toContainText("No relief: this dataset was imported without terrain heights");
  await expect(page.getByLabel("DEM terrain")).toBeDisabled();
  await expect(page.locator("#deckgl-overlay, .maplibregl-control-container canvas").first()).toBeAttached();
  await expect.poll(async () => (await flatState(page)).pitch).toBe(60);
  const tilted = await flatState(page);
  expect(tilted.terrain).toBeNull();
  expect(tilted.layers).toContain("results-line:none");
  expect(tilted.opacity).toBe("0.3");
  // An altitude can be set for the ends of a route.
  await expect(page.getByLabel("A altitude m")).toBeVisible();

  // Right button drag turns and tilts; the compass turns back to north.
  const box = (await page.locator(".map").boundingBox())!;
  await page.mouse.move(box.x + box.width * 0.3, box.y + box.height * 0.3);
  await page.mouse.down({ button: "right" });
  await page.mouse.move(box.x + box.width * 0.45, box.y + box.height * 0.34, { steps: 5 });
  await page.mouse.up({ button: "right" });
  await still(page);
  const turned = await flatState(page);
  expect(Math.abs(turned.bearing)).toBeGreaterThan(5);
  expect(turned.pitch).not.toBe(60);
  await expect(page.getByLabel("Tilt")).toHaveValue(String(Math.round(turned.pitch)));
  await page.locator(".maplibregl-ctrl-compass").click();
  await expect.poll(async () => Math.abs((await flatState(page)).bearing)).toBeLessThan(0.01);

  await leave3d(page, flat);
});

test("3D with an imported height grid draws its terrain and the route on it", async ({ page }, testInfo) => {
  await ready(page);
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.getByLabel("Name")).toHaveValue("groningen-centre");
  // Two hills on a 5 m plain: 0.0005 degrees, about 55 m, per cell.
  const size = 140;
  const height = (column: number, row: number) => 5 + 60 * Math.exp(-((column - 62) ** 2 + (row - 70) ** 2) / 120) + 35 * Math.exp(-((column - 34) ** 2 + (row - 58) ** 2) / 70);
  const rows = Array.from({ length: size }, (_, row) => Array.from({ length: size }, (_, column) => height(column, row).toFixed(2)).join(" "));
  const grid = [`ncols ${size}`, `nrows ${size}`, "xllcorner 6.53", "yllcorner 53.185", "cellsize 0.0005", "NODATA_value -9999", ...rows].join("\n");
  await page.locator('input[type="file"][accept*=".asc"]').setInputFiles({ name: "hills.asc", mimeType: "text/plain", buffer: Buffer.from(grid) });
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
  await drawRoute(page);
  const flat = await flatState(page);

  await page.getByRole("button", { name: "3D", exact: true }).click();
  await expect(page.locator(".style-panel")).toContainText("33 m grid");
  await page.getByLabel("DEM terrain").check();
  await page.getByLabel("X-ray basemap for underground paths").uncheck();
  await expect.poll(async () => (await flatState(page)).terrain).toEqual({ source: "netweevil-terrain-dem", exaggeration: 3 });
  const relief = await flatState(page);
  expect(relief.pitch).toBeGreaterThan(50);
  expect(relief.sources).toContain("netweevil-terrain-dem");
  expect(relief.layers).toContain("netweevil-terrain-hillshade:visible");

  // The terrain the map drew has the file's heights, three times exaggerated.
  const at: [number, number] = [6.53 + 62.5 * 0.0005, 53.185 + (size - 70.5) * 0.0005];
  await expect.poll(() => page.evaluate((lngLat) => {
    const map = (window as unknown as { __map: TestMap }).__map;
    return map.isSourceLoaded("netweevil-terrain-dem") && map.areTilesLoaded() ? map.queryTerrainElevation(lngLat) : null;
  }, at)).not.toBeNull();
  // `queryTerrainElevation` counts from the ground at the middle of the view.
  const rise = await page.evaluate(([top, foot]) => {
    const map = (window as unknown as { __map: TestMap }).__map;
    return map.queryTerrainElevation(top)! - map.queryTerrainElevation(foot)!;
  }, [at, [at[0], at[1] - 0.012]] as [number, number][]);
  expect(rise).toBeGreaterThan(120);
  expect(rise).toBeLessThan(200);

  await page.getByLabel("Colour by elevation").check();
  await expect(page.locator(".elevation-ramp")).toContainText("m");
  // For the picture: the hills close by and steeper, without the panels.
  const picture = async (name: string) => {
    await page.getByLabel("Exaggeration").fill("8");
    await page.getByRole("button", { name: "Style", exact: true }).click();
    await page.evaluate((center) => {
      const map = (window as unknown as { __map: { jumpTo(camera: object): void } }).__map;
      map.jumpTo({ center, zoom: 13.2, bearing: -20, pitch: 65 });
    }, at);
    await page.waitForFunction(() => (window as unknown as { __map: TestMap }).__map.areTilesLoaded());
    await page.waitForTimeout(1500);
    await page.screenshot({ path: testInfo.outputPath(name) });
    await page.getByRole("button", { name: "Style", exact: true }).click();
    await page.getByLabel("Exaggeration").fill("3");
  };
  await picture("view3d-terrain.png");
  await page.getByLabel("Colour by elevation").uncheck();

  // An area has no heights of its own: the map lays it on the terrain.
  await openTool(page, "service area");
  await clickMap(page, 0.4, 0.5);
  await page.getByRole("button", { name: "Run service area" }).click();
  await expect(page.locator(".results")).toContainText("Reachable network length");
  await expect(page.locator(".style-panel")).not.toContainText("geometries have missing");
  await expect.poll(async () => (await flatState(page)).layers).toContain("results-3d-fill:visible");
  await picture("view3d-service-area.png");

  // A new background map keeps the terrain.
  await page.evaluate(() => (window as unknown as { netweevil: { setState(patch: object): void } }).netweevil.setState({ basemap: "dark" }));
  await expect.poll(async () => (await flatState(page)).terrain).toEqual({ source: "netweevil-terrain-dem", exaggeration: 3 });
  await page.evaluate(() => (window as unknown as { netweevil: { setState(patch: object): void } }).netweevil.setState({ basemap: null }));
  await expect.poll(async () => (await flatState(page)).layers.filter((layer) => layer.startsWith("netweevil-terrain"))).toHaveLength(1);
  await leave3d(page, flat);
});

test("3D draws an indoor route between levels at their heights", async ({ page }, testInfo) => {
  await ready(page);
  await importSample(page);
  await needMap(page);
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: "Indoor sites" }).click();
  await page.locator('input[type="file"][accept*=".osm"]').setInputFiles("e2e/fixtures/demo_site.json");
  const section = page.locator(".group").filter({ hasText: "Indoor sites" });
  await section.getByLabel("Name").fill("demo");
  await section.getByLabel("Longitude of the origin").fill("6.5665");
  await section.getByLabel("Latitude of the origin").fill("53.2194");
  await section.getByRole("button", { name: "Import the site" }).click();
  await expect(section.getByText("Imported demo")).toBeVisible();

  await openTool(page, "Indoor route");
  await page.getByRole("button", { name: "3D", exact: true }).click();
  await expect.poll(async () => (await flatState(page)).pitch).toBe(60);
  const heights = await page.evaluate(async () => {
    const app = (window as unknown as { netweevil: { getState(): { form: Record<string, object>; result: { features: GeoJSON.FeatureCollection } | null }; setState(patch: object): void; runTool(tool: string): Promise<void> } }).netweevil;
    const form = app.getState().form;
    app.setState({ form: { ...form, indoor_route: { ...form.indoor_route, origin_poi: "Workshop", destination_poi: "1.14", indoor_profile: "wheelchair", indoor_mode: "mixed" } } });
    await app.runTool("indoor_route");
    const seen: number[] = [];
    for (const { geometry } of app.getState().result?.features.features ?? []) {
      if (geometry.type === "LineString") seen.push(...geometry.coordinates.map((at) => at[2]!));
    }
    return { lowest: Math.min(...seen), highest: Math.max(...seen) };
  });
  // The route climbs from the ground floor to the first.
  expect(heights.highest - heights.lowest).toBeGreaterThan(2);
  await page.getByRole("button", { name: "Style", exact: true }).click();
  await page.evaluate(() => (window as unknown as { __map: { jumpTo(camera: object): void } }).__map.jumpTo({ center: [6.5669, 53.2195], zoom: 18.6, bearing: -25, pitch: 65 }));
  await page.waitForTimeout(3000);
  await page.screenshot({ path: testInfo.outputPath("view3d-indoor.png") });
});
