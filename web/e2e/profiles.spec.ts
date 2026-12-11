import { readFile } from "node:fs/promises";
import { clickMap, expect, hasMap, importSample, ready, test } from "./helpers";

// The profile creator, from a template to a profile the analyses use.
test("creates, compares, saves, exports and deletes a profile", async ({ page }) => {
  await ready(page);
  await importSample(page);
  await page.locator(".dataset-chip").click();
  await page.getByRole("button", { name: "Create or edit profiles" }).click();
  const panel = page.getByRole("region", { name: "Profiles", exact: true });
  await panel.getByRole("button", { name: "Car", exact: true }).click();
  await panel.getByRole("tab", { name: "Both" }).click();
  const yaml = panel.getByLabel("Profile as YAML");

  // The form writes the YAML, and the YAML the form.
  await panel.getByRole("textbox", { name: /^Id\b/ }).fill("no_residential");
  await panel.getByLabel("Use Residential street").uncheck();
  await expect(yaml).toHaveValue(/id: no_residential/);
  await expect(yaml).toHaveValue(/exclude_rules:[\s\S]*highway: residential/);
  const text = await yaml.inputValue();
  await yaml.fill(text.replace(/label: .*/, "label: Main roads"));
  await expect(panel.getByRole("heading", { name: "Main roads" })).toBeVisible();

  // A mistake is named by the engine, and blocks saving.
  await yaml.fill(text.replace(/speed_kph: .*/, "speed_kph: -1"));
  await expect(panel.getByRole("list", { name: "Problems" })).toContainText("speed_kph must be > 0");
  await expect(panel.getByRole("button", { name: "Save", exact: true })).toBeDisabled();
  await yaml.fill(text.replace(/label: .*/, "label: Main roads"));
  await expect(panel.getByRole("list", { name: "Problems" })).toHaveCount(0);

  if (await hasMap(page)) {
    await panel.getByRole("button", { name: "Place start and end" }).click();
    await clickMap(page, 0.4, 0.35);
    await clickMap(page, 0.6, 0.6);
    await expect(panel.locator(".pc-result tbody tr")).toHaveCount(2);
    await expect(panel.locator(".pc-result tbody .pc-problem")).toHaveCount(0);
  }

  await panel.getByRole("button", { name: "Save and use" }).click();
  await expect(panel.getByText("is saved, loaded and selected in the analyses")).toBeVisible();

  // It stays in the app's storage, and leaves it as YAML.
  await panel.getByRole("button", { name: "All profiles" }).click();
  const download = page.waitForEvent("download");
  await panel.getByRole("button", { name: "Export all" }).click();
  const exported = await readFile((await (await download).path())!, "utf8");
  expect(exported).toContain("id: no_residential");

  await panel.getByRole("button", { name: "Close profiles" }).click();
  await page.getByRole("tab", { name: "Analysis" }).click();
  await expect(page.locator("#panel select").filter({ hasText: "no_residential" }).first()).toHaveValue("no_residential");

  // It is still there, and loaded, after the page is opened again.
  await page.reload();
  await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
  await page.locator(".dataset-chip").click();
  await page.getByRole("button", { name: "Create or edit profiles" }).click();
  await expect(panel.locator(".pc-file", { hasText: "Main roads" })).toContainText("loaded");
  await panel.getByRole("button", { name: "Delete Main roads" }).click();
  await panel.getByRole("alertdialog").getByRole("button", { name: "Delete" }).click();
  await expect(panel.getByText("Main roads is deleted.")).toBeVisible();

  // And comes back from the exported file; the car profile of the import is in it too and was not deleted.
  await panel.getByLabel("YAML files").setInputFiles({ name: "netweevil-profiles.yml", mimeType: "application/yaml", buffer: Buffer.from(exported) });
  await expect(panel.getByText("1 of 2 profiles saved.")).toBeVisible();
  await expect(panel.getByRole("button", { name: "Delete Main roads" })).toBeVisible();
});
