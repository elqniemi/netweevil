import { expect, importSample, ready, test } from "./helpers";

test("route fields validate typed locations, add a stop and find a route option", async ({ page }) => {
  await ready(page);
  await importSample(page);
  const panel = page.locator(".analysis-inputs");
  const enter = async (label: string, value: string) => {
    const field = panel.getByLabel(label, { exact: true });
    await field.fill(value);
    await field.press("Enter");
  };
  await expect(panel.locator(".analysis-options > summary")).toHaveText("Options");
  await enter("Start", "6.568, 96");
  await expect(panel.getByRole("alert")).toContainText("Point unchanged");
  await enter("Start", "6.568, 53.218");
  await enter("Destination", "6.570, 53.222");
  await expect(page.locator(".results")).toContainText("Travel time");
  await panel.getByRole("button", { name: "Add stop" }).click();
  await enter("New stop", "6.569, 53.22");
  await expect(panel.getByRole("heading", { name: "Waypoints" })).toBeVisible();
  await expect(panel.getByLabel("Stop 1", { exact: true })).toHaveValue("6.569000, 53.220000");
  await panel.locator(".analysis-options > summary").click();
  await panel.getByPlaceholder("Find an option").fill("avoid");
  await expect(panel.locator(".option-section > summary")).toHaveText("Avoid");
});
