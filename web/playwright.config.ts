import { defineConfig } from "@playwright/test";

// The end-to-end tests drive the built app with the small sample extract in
// public/sample. They need the engine module (scripts/build_web.sh builds it
// into public/engine) and Chromium (`pnpm exec playwright install chromium`).
export default defineConfig({
  testDir: "e2e",
  timeout: 180_000,
  expect: { timeout: 60_000 },
  fullyParallel: false,
  workers: 1,
  reporter: "list",
  use: { baseURL: "http://localhost:5184/", viewport: { width: 1280, height: 800 } },
  webServer: {
    command: "pnpm exec vite --port 5184 --strictPort",
    url: "http://localhost:5184/",
    reuseExistingServer: true,
    timeout: 120_000,
  },
});
