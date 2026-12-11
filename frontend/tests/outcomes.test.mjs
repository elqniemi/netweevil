import assert from "node:assert/strict";
import test from "node:test";
import { splitFigures } from "../src/workspace/Outcomes.tsx";

test("route comparisons lead with time and distance while keeping all other figures", () => {
  const entries = [
    ["status", "routed"],
    ["total_generalized_cost", 20],
    ["total_distance_m", 300],
    ["total_travel_time_s", 40],
    ["warnings", "Check conditions"],
  ];
  const { lead, rest } = splitFigures(entries);
  assert.deepEqual(lead, [entries[3], entries[2]]);
  assert.deepEqual(rest, [entries[0], entries[1], entries[4]]);
});

test("zero counts and negative answers remain visible, missing figures stay in the details", () => {
  const entries = [["duration_s", null], ["feasible", false], ["vehicles_used", 0]];
  assert.deepEqual(splitFigures(entries), { lead: entries.slice(1), rest: entries.slice(0, 1) });
});
