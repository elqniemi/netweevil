import { expect, test, type Page } from "@playwright/test";

// Each test starts from an empty browser profile, so nothing is stored yet.

interface AppHandle {
  setMemoryLimit(bytes: number | null): void;
}

const app = (page: Page, limit: number | null) => page.evaluate((bytes) => (window as unknown as { netweevil: AppHandle }).netweevil.setMemoryLimit(bytes), limit);

async function ready(page: Page) {
  await page.goto("./");
  await expect(page.getByRole("heading", { name: "Open a street network" })).toBeVisible();
}

async function importSample(page: Page) {
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.getByLabel("Name")).toHaveValue("groningen-centre");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  // The dataset's name appears in the top bar once it is loaded.
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
}

/** Clicks the map at a share of its width and height. */
async function clickMap(page: Page, x: number, y: number) {
  const box = (await page.locator(".map").boundingBox())!;
  await page.mouse.click(box.x + box.width * x, box.y + box.height * y);
}

test("imports the sample and routes between two clicked points", async ({ page }) => {
  await ready(page);
  await importSample(page);
  await clickMap(page, 0.4, 0.45);
  await clickMap(page, 0.6, 0.55);
  const results = page.locator(".results");
  await expect(results).toContainText("Distance");
  await expect(results).toContainText("Travel time");
  await expect(results).not.toContainText("Failed");
});

test("draws a service area with a legend and a table of thresholds", async ({ page }) => {
  await ready(page);
  await importSample(page);
  await page.keyboard.press("Control+k");
  await page.getByPlaceholder("Search analyses and actions").fill("service area");
  await page.keyboard.press("Enter");
  await clickMap(page, 0.5, 0.5);
  await page.getByRole("button", { name: "Run service area" }).click();
  await expect(page.locator(".legend")).toContainText("Reachable in");
  await expect(page.locator(".results")).toContainText("Reachable network length");
});

test("refuses an import the memory limit cannot hold, and allows it once the limit is lifted", async ({ page }) => {
  await ready(page);
  // 24 MB is below what even the sample needs.
  await app(page, 24 * 1024 * 1024);
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.locator(".import")).toContainText("more memory than the limit allows");
  await expect(page.getByRole("button", { name: "Import", exact: true })).toBeDisabled();
  await app(page, null);
  await expect(page.getByRole("button", { name: "Import", exact: true })).toBeEnabled();
});
