import type { Page } from "@playwright/test";
import { expect, needMap, openTool, ready, test } from "./helpers";

// The feed catalogue against real publishers' servers. It downloads real
// feeds, so it runs only when asked, with a street network of the area:
//   NETWEEVIL_E2E_CATALOGUE=fr/reseau-urbain-mat,fr/breizhgo-ter
//   NETWEEVIL_E2E_CATALOGUE_EXTRACT=stmalo.osm.pbf NETWEEVIL_E2E_FEED_DAY=2026-12-14
//   NETWEEVIL_E2E_FEED_PLACES=-2.0076,48.6466,-1.9850,48.6620
//   NETWEEVIL_E2E_LIVE_TIME=2026-12-11T21:00:00 (optional)
// The servers of these feeds allow requests from other sites (CORS).

const app = <T>(page: Page, work: string) => page.evaluate(`(${work})(window.netweevil)`) as Promise<T>;

const FEEDS = (process.env.NETWEEVIL_E2E_CATALOGUE ?? "").split(",").filter(Boolean);
const EXTRACT = process.env.NETWEEVIL_E2E_CATALOGUE_EXTRACT ?? "";
const DAY = process.env.NETWEEVIL_E2E_FEED_DAY ?? "2026-12-14";
// A time when the live data has runs, such as now; without it the route keeps its time.
const LIVE_TIME = process.env.NETWEEVIL_E2E_LIVE_TIME ?? "";
const PLACES = (process.env.NETWEEVIL_E2E_FEED_PLACES ?? "").split(",").map(Number);

test("catalogue feeds are found, downloaded in the page, imported and routed on", async ({ page }) => {
  test.skip(FEEDS.length < 2 || !EXTRACT || PLACES.length !== 4, "set NETWEEVIL_E2E_CATALOGUE (two feeds), NETWEEVIL_E2E_CATALOGUE_EXTRACT and NETWEEVIL_E2E_FEED_PLACES");
  test.setTimeout(15 * 60_000);
  const started = Date.now();
  const mark = (text: string) => console.log(`${((Date.now() - started) / 1000).toFixed(1)} s: ${text}`);
  const catalogRequests: string[] = [];
  page.on("request", (request) => {
    // The dev server also serves the address itself as a module (`?import`).
    if (request.url().includes("catalog.json") && !request.url().includes("?import")) catalogRequests.push(request.url());
  });
  await ready(page);
  // The start of the app does not load the catalogue.
  expect(catalogRequests).toEqual([]);
  await page.locator('input[type="file"][accept*=".pbf"]').first().setInputFiles(EXTRACT);
  await page.getByLabel("Name").fill("area");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect(page.locator(".dataset-chip")).toContainText("area", { timeout: 8 * 60_000 });
  expect(catalogRequests).toEqual([]);

  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.getByRole("button", { name: "Feed catalogue" }).click();
  const panel = page.getByRole("complementary", { name: "Transit feeds" });
  for (const id of FEEDS) {
    await panel.getByPlaceholder("city, operator or feed id").fill(id.split("/")[1]);
    await panel.getByRole("button", { name: "Search" }).click();
    await panel.getByRole("list", { name: "Catalogue feeds" }).getByRole("button", { name: id }).click();
    const detail = panel.getByRole("region", { name: `Feed ${id}` });
    await expect(detail).toContainText("Licence");
    await detail.getByLabel("First service day").fill(DAY);
    await detail.getByLabel("Days", { exact: true }).fill("7");
    await detail.getByLabel("I have read the licence").check();
    await detail.getByRole("button", { name: "Download and import" }).click();
    await expect(detail.locator(".tf-done, .tf-error").first()).toBeVisible({ timeout: 8 * 60_000 });
    await page.waitForTimeout(1500);
    console.log(id, (await detail.locator(".tf-done, .tf-error").allInnerTexts()).join(" | ").replace(/\s+/g, " "));
    await expect(detail.locator(".tf-done")).toContainText("loaded");
  }
  console.log("catalogue requests", catalogRequests);
  expect(catalogRequests.length).toBe(1);

  const ids = await app<string[]>(page, `async (handle) => (await handle.engine().call("GET", "/v1/workspace")).data.active.transit_feeds`);
  console.log("loaded feeds", ids);
  expect(ids.length).toBeGreaterThanOrEqual(2);

  mark("imported");
  // A route over both feeds, and one with live data, through the tool.
  await needMap(page);
  await panel.getByRole("button", { name: "Close" }).click().catch(() => undefined);
  await openTool(page, "Transit route");
  mark("tool open");
  await page.getByLabel("Feeds", { exact: true }).selectOption("several");
  for (const id of ids) await page.getByRole("checkbox", { name: id, exact: true }).check();
  for (const place of [PLACES.slice(0, 2), PLACES.slice(2, 4)]) {
    const at = (await page.evaluate(([lon, lat]) => {
      const map = (window as unknown as { __map: { project(at: number[]): { x: number; y: number } } }).__map;
      return map.project([lon, lat]);
    }, place)) as { x: number; y: number };
    const box = (await page.locator(".map").boundingBox())!;
    await page.mouse.click(box.x + at.x, box.y + at.y);
  }
  mark("points placed");
  const results = page.locator(".results");
  await expect(results).toContainText("Feeds", { timeout: 120_000 });
  console.log("several feeds:", (await results.innerText()).replace(/\s+/g, " ").slice(0, 900));
  await page.screenshot({ path: test.info().outputPath("several.png") });

  mark("several feeds routed");
  await page.getByLabel("Live data", { exact: true }).selectOption("auto");
  if (LIVE_TIME) {
    await page.getByText("Time", { exact: true }).click();
    await page.getByLabel("Date and time (feed timezone)").fill(LIVE_TIME);
    // The page reads the live source every few seconds once live data is on.
    await page.waitForTimeout(12_000);
  }
  await page.getByRole("button", { name: /^Run/ }).first().click();
  await expect(results).toContainText("Live data", { timeout: 120_000 });
  console.log("live data:", (await results.innerText()).replace(/\s+/g, " ").slice(0, 1200));
  mark("live data routed");
  await page.screenshot({ path: test.info().outputPath("realtime.png") });
});
