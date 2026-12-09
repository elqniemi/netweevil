import { defineConfig, devices } from "@playwright/test";

// The end-to-end tests drive the built app with the small sample extract in
// public/sample. They need the engine module (scripts/build_web.sh builds it
// into public/engine) and Chromium (`pnpm exec playwright install chromium`).
// NETWEEVIL_E2E_URL tests a site that is already being served, such as the
// built one: `pnpm preview` and NETWEEVIL_E2E_URL=http://localhost:5183/.
const external = process.env.NETWEEVIL_E2E_URL;

export default defineConfig({
  testDir: "e2e",
  timeout: 180_000,
  expect: { timeout: 60_000 },
  fullyParallel: false,
  workers: 1,
  reporter: "list",
  use: { baseURL: external ?? "http://localhost:5184/", viewport: { width: 1280, height: 800 } },
  // `--project=chromium` runs one browser. Firefox and WebKit need
  // `pnpm exec playwright install firefox webkit`.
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
