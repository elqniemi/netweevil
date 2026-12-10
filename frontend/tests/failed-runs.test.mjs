import assert from "node:assert/strict";
import test from "node:test";
import { failureLines, resultFailed } from "../src/ui/ResultsPanel.tsx";
import { selectedProfiles } from "../src/ui/SetupPanel.tsx";

test("a result with only errors has no tabs to show", () => {
  assert.equal(resultFailed({ error: "Add at least one depot", runs: [] }), true);
  assert.equal(resultFailed({ error: null, runs: [{ error: "no route" }, { error: "no route" }] }), true);
  assert.equal(resultFailed({ error: null, runs: [{ error: "no route" }, { error: null, response: {} }] }), false);
  assert.equal(resultFailed({ error: null, runs: [] }), false);
});

test("the errors of a failed run are listed once each, with the diagnostics of the API", () => {
  const runs = [
    { error: "no route", response: { diagnostics: ["origin is 812 m from the nearest road"] } },
    { error: "no route", response: { diagnostics: ["origin is 812 m from the nearest road"] } },
    { error: "timed out", response: null },
  ];
  assert.deepEqual(failureLines({ runs }), ["no route (2 requests)", "timed out", "origin is 812 m from the nearest road"]);
  // One failed request has its message in the header, so only what the API adds is listed.
  assert.deepEqual(failureLines({ runs: [runs[0]] }), ["origin is 812 m from the nearest road"]);
  assert.deepEqual(failureLines({ runs: [runs[2]] }), []);
  // A diagnostic object is read by its message.
  assert.deepEqual(failureLines({ runs: [{ error: "no candidate", response: { diagnostics: [{ code: "snap_no_candidate", severity: "error", message: "No road within 500 m of point 'a'." }] } }] }), ["No road within 500 m of point 'a'."]);
});

const file = (path, flags = {}) => ({ path, file_name: path.split("/").pop(), source: "examples", profile_id: null, label: null, mode: null, error: null, active: false, is_default: false, ...flags });

test("Setup, Load ticks the profiles the API was started with, whatever way their paths were written", () => {
  const profiles = [file("/repo/examples/profiles/car.yml", { active: true, is_default: true }), file("/repo/examples/profiles/bicycle.yml", { active: true }), file("/repo/examples/profiles/walk.yml")];
  // `api serve --profile examples/profiles/car.yml --profile ./examples/profiles/bicycle.yml`
  const fromCli = { dataset_id: "groningen", default_profile: "examples/profiles/car.yml", profiles: ["./examples/profiles/bicycle.yml"], transit_feeds: [] };
  assert.deepEqual(selectedProfiles(profiles, fromCli, true), { defaultProfile: "/repo/examples/profiles/car.yml", extra: ["/repo/examples/profiles/bicycle.yml"] });
  // A saved selection that is not loaded has no marks: its paths are matched by their end.
  const unmarked = profiles.map((p) => ({ ...p, active: false, is_default: false }));
  assert.deepEqual(selectedProfiles(unmarked, fromCli, false), { defaultProfile: "/repo/examples/profiles/car.yml", extra: ["/repo/examples/profiles/bicycle.yml"] });
  // The default profile is not also listed as an extra one, and a file that is gone is left out.
  const repeated = { ...fromCli, profiles: ["examples/profiles/car.yml", "examples/profiles/gone.yml", "/repo/examples/profiles/walk.yml"] };
  assert.deepEqual(selectedProfiles(unmarked, repeated, false), { defaultProfile: "/repo/examples/profiles/car.yml", extra: ["/repo/examples/profiles/walk.yml"] });
  assert.deepEqual(selectedProfiles(profiles, null, false), { defaultProfile: null, extra: [] });
});
