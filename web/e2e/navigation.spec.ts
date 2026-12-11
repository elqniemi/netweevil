import { expect, importSample, ready, test } from "./helpers";

test("finds a tool by task and compares a street change using map inputs", async ({ page }) => {
  await ready(page);
  await importSample(page);
  const nav = page.getByRole("navigation", { name: "Tools" });
  await page.getByRole("button", { name: "Find a tool" }).click();
  const search = page.getByRole("combobox", { name: "Search", exact: true });
  await search.fill("isochrone");
  await search.press("Enter");
  await expect(nav.getByRole("button", { name: "Reach" })).toHaveAttribute("aria-current", "true");
  await nav.getByRole("button", { name: "Routes", exact: true }).click();
  await page.locator("#nw-route").click();
  for (const [label, value] of [["Start", "6.563, 53.218"], ["Destination", "6.570, 53.220"]]) {
    const field = page.getByRole("textbox", { name: label, exact: true });
    await field.fill(value);
    await field.blur();
  }
  await expect(page.locator(".results")).toContainText("Distance");
  await nav.getByRole("button", { name: "Plan", exact: true }).click();
  await page.locator("#nw-planner").click();
  const dialog = page.getByRole("dialog", { name: "Scenario planner" });
  await dialog.getByLabel("Street names").fill("Herestraat");
  await dialog.getByRole("button", { name: "Compare with baseline" }).click();
  await expect(dialog.locator(".ops-output, [role=alert]").first()).toContainText("Result");
  await expect(dialog.locator(".ops-main")).toContainText("road_change");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page.locator(".results")).toContainText("Distance");
});
