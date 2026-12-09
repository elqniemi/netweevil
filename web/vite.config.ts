import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

// NETWEEVIL_ISOLATE=1 serves the page cross-origin isolated (the headers a
// host needs to send for that are in docs/guides/browser-app.md). The app
// works either way; this switch exists to test both.
const isolate = process.env.NETWEEVIL_ISOLATE === "1";
const headers: Record<string, string> = isolate
  ? { "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "credentialless" }
  : {};

export default defineConfig({
  base: "./",
  plugins: [react()],
  server: { port: 5183, headers },
  preview: { port: 5183, headers },
  worker: { format: "es" },
  build: {
    target: "es2022",
    chunkSizeWarningLimit: 1200,
    sourcemap: false,
    rollupOptions: {
      output: {
        manualChunks: { maplibre: ["maplibre-gl"] },
      },
    },
  },
  test: {
    include: ["tests/**/*.test.ts"],
    environment: "node",
  },
});
