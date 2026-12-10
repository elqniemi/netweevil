import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test as base, type Page } from "@playwright/test";

/**
 * The test function of every spec. It keeps what the browser wrote to its
 * console, the errors of the page and its workers, and the requests to the
 * app's own files that failed. When a test fails, these lines and the
 * engine's state are printed and attached to the report, so a failure in
 * CI says what the browser said.
 */
export const test = base.extend<{ browserLog: string[]; privateWindow: boolean }>({
  /**
   * Playwright's contexts are what a private window is. WebKit gives a
   * private window no private file storage (`navigator.storage.getDirectory`
   * is refused), so the app cannot run in one and says so. A normal Safari
   * window has the storage. The WebKit tests therefore run in a context
   * with a profile folder, which is what a normal window is; the folder is
   * new for every test. `test.use({ privateWindow: true })` keeps the
   * private window, for the test of the notice.
   */
  privateWindow: [false, { option: true }],
  context: async ({ context, browserName, playwright, privateWindow, baseURL, viewport, userAgent, launchOptions }, use) => {
    if (browserName !== "webkit" || privateWindow) {
      await use(context);
      return;
    }
    const profile = await mkdtemp(join(tmpdir(), "netweevil-webkit-"));
    const persistent = await playwright.webkit.launchPersistentContext(profile, { ...launchOptions, baseURL, viewport, userAgent, acceptDownloads: true });
    try {
      await use(persistent);
    } finally {
      await persistent.close();
      await rm(profile, { recursive: true, force: true });
    }
  },
  /**
   * NETWEEVIL_E2E_MEMORY_GB sets the memory limit of every test. With 8 and
   * the 64-bit module built, the whole suite runs on the 64-bit engine.
   */
  page: async ({ page }, use) => {
    const limit = Number(process.env.NETWEEVIL_E2E_MEMORY_GB ?? 0);
    if (limit > 0) {
      await page.addInitScript((memoryLimit) => {
        const key = "netweevil-web-v1";
        try {
          if (!localStorage.getItem(key)) localStorage.setItem(key, JSON.stringify({ memoryLimit }));
        } catch {
          // No storage: the default limit.
        }
      }, limit * 1024 ** 3);
    }
    await use(page);
  },
  browserLog: [
    async ({ page, baseURL }, use, testInfo) => {
      const lines: string[] = [];
      const origin = baseURL ? new URL(baseURL).origin : "";
      page.on("console", (message) => {
        if (message.type() === "error" || message.type() === "warning") lines.push(`console ${message.type()}: ${message.text()}`);
      });
      page.on("pageerror", (error) => lines.push(`page error: ${error.stack || error.message}`));
      page.on("crash", () => lines.push("the page crashed"));
      page.on("requestfailed", (request) => {
        // Basemap tiles come from other hosts and may be out of reach; the app's own files may not.
        if (origin && request.url().startsWith(origin)) lines.push(`request failed: ${request.method()} ${request.url()} ${request.failure()?.errorText ?? ""}`);
      });
      await use(lines);
      if (testInfo.status === testInfo.expectedStatus) return;
      const state = await page
        .evaluate(() => {
          const handle = (window as unknown as { netweevil?: { getState(): Record<string, unknown> } }).netweevil;
          if (!handle) return "the app did not start (window.netweevil is not set)";
          const state = handle.getState();
          const jobs = (state.jobs as { label?: string; state?: string; message?: string; problem?: unknown }[] | undefined) ?? [];
          return JSON.stringify({
            enginePhase: state.enginePhase,
            engineError: state.engineError,
            tool: state.tool,
            running: state.running,
            jobs: jobs.map((job) => ({ label: job.label, state: job.state, message: job.message, problem: job.problem })),
            map: document.querySelector(".map-unavailable") ? "unavailable" : document.querySelector(".map canvas") ? "drawn" : "absent",
          });
        })
        .catch((error: unknown) => `the page could not be asked: ${String(error)}`);
      const text = [`app state: ${state}`, ...(lines.length ? lines : ["the browser wrote no errors or warnings"])].join("\n");
      console.log(`\n--- browser log of "${testInfo.title}" [${testInfo.project.name}] ---\n${text}\n---`);
      await testInfo.attach("browser-log", { body: text, contentType: "text/plain" });
    },
    { auto: true },
  ],
});

export { expect };

export async function ready(page: Page) {
  await page.goto("./");
  await expect(page.getByRole("heading", { name: "Open a street network" })).toBeVisible();
}

/** Imports the sample extract. `detail` is a value of the Detail list, such as `tolerance:1` or `junction:1`. */
export async function importSample(page: Page, detail?: string) {
  await page.getByRole("button", { name: "Use the sample area" }).first().click();
  await expect(page.getByLabel("Name")).toHaveValue("groningen-centre");
  if (detail) await page.getByLabel("Detail").selectOption(detail);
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

/**
 * For tests that click the map. The map needs WebGL. Headless Firefox has
 * it only when an X display exists (`xvfb-run` on a machine without one),
 * and without WebGL the app shows a notice where the map would be. The
 * workflow runs with a display, so there (CI is set) a missing map fails
 * the test. On a developer's machine the test is skipped with the reason.
 */
export async function needMap(page: Page) {
  const unavailable = (await page.locator(".map-unavailable").count()) > 0;
  if (unavailable && !process.env.CI) test.skip(true, "this browser has no WebGL here, so it draws no map; headless Firefox needs an X display (xvfb-run)");
  await expect(page.locator(".map-unavailable"), "the map needs WebGL; run headless Firefox under xvfb-run").toHaveCount(0);
  await expect(page.locator(".map canvas")).toBeVisible();
}

/**
 * Whether the browser of this run draws the map, for tests that have
 * another way to do the same thing without it. In the workflow a missing
 * map is a failure, as in `needMap`.
 */
export async function hasMap(page: Page): Promise<boolean> {
  const unavailable = (await page.locator(".map-unavailable").count()) > 0;
  if (unavailable && process.env.CI) throw new Error("the map needs WebGL; run headless Firefox under xvfb-run");
  return !unavailable;
}
