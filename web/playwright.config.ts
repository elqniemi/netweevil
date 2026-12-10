import { defineConfig, devices } from "@playwright/test";

// The end-to-end tests drive the app with the small sample extract in
// public/sample. They need the engine module (scripts/build_web.sh builds it
// into public/engine) and the browsers (`pnpm exec playwright install`).
// NETWEEVIL_E2E_URL tests a site that is already being served, such as the
// built one: `pnpm preview` and NETWEEVIL_E2E_URL=http://localhost:5183/.
//
// The map needs WebGL. Headless Firefox has it only with an X display, so
// on a machine without one run the tests under `xvfb-run -a`. WebKit runs
// with a profile folder (see e2e/helpers.ts): it gives private windows no
// file storage.
const external = process.env.NETWEEVIL_E2E_URL;
const ci = !!process.env.CI;

export default defineConfig({
  testDir: "e2e",
  timeout: 180_000,
  expect: { timeout: 60_000 },
  fullyParallel: false,
  workers: 1,
  forbidOnly: ci,
  // In CI one retry tells a flaky test from a broken one; the report marks it flaky.
  retries: ci ? 1 : 0,
  reporter: ci ? [["list"], ["github"], ["html", { open: "never", outputFolder: "playwright-report" }]] : "list",
  use: {
    baseURL: external ?? "http://localhost:5184/",
    viewport: { width: 1280, height: 800 },
    trace: ci ? "retain-on-failure" : "off",
    screenshot: "only-on-failure",
  },
  // `--project=chromium` runs one browser.
  projects: [
    { name: "chromium", use: { ...devices["Desktop Chrome"], viewport: { width: 1280, height: 800 } } },
    { name: "firefox", use: { ...devices["Desktop Firefox"], viewport: { width: 1280, height: 800 } } },
    { name: "webkit", use: { ...devices["Desktop Safari"], viewport: { width: 1280, height: 800 } } },
  ],
  webServer: external
    ? undefined
    : {
        command: "pnpm exec vite --port 5184 --strictPort",
        url: "http://localhost:5184/",
        reuseExistingServer: true,
        timeout: 120_000,
      },
});
