import { expect, type Page } from "@playwright/test";

export async function ready(page: Page) {
  await page.goto("./");
  await expect(page.getByRole("heading", { name: "Open a street network" })).toBeVisible();
}

export async function importSample(page: Page) {
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.getByLabel("Name")).toHaveValue("groningen-centre");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  // The dataset's name appears in the top bar once it is loaded.
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
}

/** Clicks the map at a share of its width and height. */
export async function clickMap(page: Page, x: number, y: number) {
  const box = (await page.locator(".map").boundingBox())!;
  await page.mouse.click(box.x + box.width * x, box.y + box.height * y);
}

/** Opens an analysis by its name through the search. */
export async function openTool(page: Page, name: string) {
  await page.keyboard.press("Control+k");
  await page.getByPlaceholder("Search analyses and actions").fill(name);
  await page.keyboard.press("Enter");
}

/** Whether the browser of this run draws the map; headless Firefox on some machines has no WebGL. */
export async function hasMap(page: Page): Promise<boolean> {
  return (await page.locator(".map-unavailable").count()) === 0;
}
