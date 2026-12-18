import assert from "node:assert/strict";
import test from "node:test";

// The store reads the saved state when the module loads, so the saved state
// is in place before the import.
const saved = {
  tool: "bottlenecks",
  sidebarWidth: 656,
  points: { origins: [{ id: "rotterdam", lon: 4.4777, lat: 51.9244 }], destinations: [{ id: "warsaw", lon: 21.0122, lat: 52.2297 }] },
};
const items = new Map([["netweevil-console-v2", JSON.stringify(saved)]]);
globalThis.localStorage = {
  getItem: (key) => items.get(key) ?? null,
  setItem: (key, value) => void items.set(key, String(value)),
  removeItem: (key) => void items.delete(key),
};

test("the console restores its saved state on load", async () => {
  const { getState, SIDEBAR_WIDTH } = await import("../src/state/store.ts");
  const state = getState();
  assert.equal(state.tool, "bottlenecks");
  assert.equal(state.sidebarWidth, 656);
  assert.deepEqual(state.points.origins, saved.points.origins);
  assert.deepEqual(state.points.destinations, saved.points.destinations);
  assert.ok(SIDEBAR_WIDTH.min <= state.sidebarWidth && state.sidebarWidth <= SIDEBAR_WIDTH.max);
});
