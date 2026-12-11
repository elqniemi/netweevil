import { describe, expect, it } from "vitest";
import type { GtfsScenario } from "../src/api/types";
import { EDITORS, fromForm, toForm, validateDocument } from "../src/editors/defs";
import { clearPaths, estimateRunTime, insertNewStop, insertStop, lineCoordinates, moveStop, newLine, pathAlong, pathFits, removeLine, removeStopAt, settlePaths, shiftStop, type LonLat, type PlaceOf } from "../src/geo/transitLines";

const empty: GtfsScenario = {
  schema_version: 1,
  scenario_id: "s",
  label: "s",
  base_feed_id: null,
  output_feed_id: "s",
  agency: { name: "s", url: "", timezone: "UTC" },
  service_start_date: "2026-05-11",
  service_days: 7,
  stops: [],
  lines: [],
  removed_route_ids: [],
  created_at: "",
  updated_at: "",
};
const places =
  (scenario: GtfsScenario): PlaceOf =>
  (id) =>
    scenario.stops.find((stop) => stop.stop_id === id) ?? null;
/** A line over new stops at the given places, clicked one after another. */
function drawn(...points: LonLat[]): GtfsScenario {
  const start: GtfsScenario = { ...empty, lines: [newLine([])] };
  return points.reduce((scenario, [lon, lat], at) => insertNewStop(scenario, 0, at, lon, lat, places(scenario)), start);
}
const order = (scenario: GtfsScenario) => scenario.lines[0].stops.map((stop) => stop.stop_id);
const always = () => true;
/** Answers what `settlePaths` asks with a detour over a corner. */
function answer(scenario: GtfsScenario, known = new Map<string, LonLat[] | null>()) {
  const asked = settlePaths(scenario, always, places(scenario), known, "bus").missing;
  for (const { key, from, to } of asked) known.set(key, pathAlong(from, [[from.lon, to.lat]], to));
  return { asked, known, scenario: settlePaths(scenario, always, places(scenario), known, "bus").scenario };
}

const A: LonLat = [6.56, 53.215];
const B: LonLat = [6.565, 53.218];
const C: LonLat = [6.57, 53.221];

describe("placing the stops of a line", () => {
  it("puts stops in the order of the clicks, into a document the form accepts", () => {
    const scenario = drawn(A, B, C);
    expect(order(scenario)).toEqual(["new_1", "new_2", "new_3"]);
    expect(scenario.stops.map((stop) => [stop.lon, stop.lat])).toEqual([A, B, C]);
    expect(validateDocument(EDITORS.gtfs_scenario, scenario)).toEqual([]);
  });

  it("inserts between two stops and drops the running time that was from the old one", () => {
    const scenario = drawn(A, C);
    scenario.lines[0].stops[1].travel_s = 90;
    const next = insertNewStop(scenario, 0, 1, ...B, places(scenario));
    expect(order(next)).toEqual(["new_1", "new_3", "new_2"]);
    expect(next.lines[0].stops[2].travel_s).toBeNull();
  });

  it("does not list a stop twice in a row", () => {
    const scenario = drawn(A, B, C);
    expect(insertStop(scenario, 0, 3, "new_3")).toBe(scenario);
    expect(insertStop(scenario, 0, 1, "new_1")).toBe(scenario);
    expect(order(insertStop(scenario, 0, 3, "new_1"))).toEqual(["new_1", "new_2", "new_3", "new_1"]);
    expect(order(removeStopAt(insertStop(drawn(A, B), 0, 2, "new_1"), 0, 1))).toEqual(["new_1"]);
  });

  it("removes a stop, and the stop itself once no line uses it", () => {
    const scenario = drawn(A, B, C);
    expect(removeStopAt(scenario, 0, 1).stops.map((stop) => stop.stop_id)).toEqual(["new_1", "new_3"]);
    const twice: GtfsScenario = { ...scenario, lines: [...scenario.lines, { ...newLine(scenario.lines), stops: [{ stop_id: "new_2" }, { stop_id: "new_3" }] }] };
    expect(removeStopAt(twice, 0, 1).stops).toHaveLength(3);
    expect(removeLine(twice, 0).stops.map((stop) => stop.stop_id)).toEqual(["new_2", "new_3"]);
  });

  it("reorders stops", () => {
    expect(order(shiftStop(drawn(A, B, C), 0, 2, -1))).toEqual(["new_1", "new_3", "new_2"]);
    expect(order(shiftStop(drawn(A, B, C), 0, 0, -1))).toEqual(["new_1", "new_2", "new_3"]);
  });

  it("never reuses an id of the base timetable or of another line", () => {
    const scenario: GtfsScenario = { ...empty, lines: [newLine([])] };
    const next = insertNewStop(scenario, 0, 0, ...A, (id) => (id === "new_1" ? { lon: 0, lat: 0 } : null));
    expect(next.stops[0].stop_id).toBe("new_2");
    const lines = [newLine([]), { ...newLine([]), line_id: "L2" }];
    expect(newLine(lines.slice(1)).line_id).toBe("L3");
  });
});

describe("the way between stops", () => {
  it("asks for each part once and puts the answers into the document", () => {
    const { asked, scenario } = answer(drawn(A, B, C));
    expect(asked).toHaveLength(2);
    expect(scenario.lines[0].stops.map((stop) => stop.path?.length ?? 0)).toEqual([0, 3, 3]);
    expect(lineCoordinates(scenario.lines[0], places(scenario))).toEqual([A, [A[0], B[1]], B, [B[0], C[1]], C]);
    expect(settlePaths(scenario, always, places(scenario), new Map(), "bus")).toEqual({ scenario, missing: [] });
  });

  it("asks only for the parts that a moved, inserted or removed stop changed", () => {
    const { known, scenario } = answer(drawn(A, B, C));
    const dragged = moveStop(scenario, "new_3", 6.572, 53.222);
    // Until the answer is there the changed part is drawn straight.
    expect(lineCoordinates(dragged.lines[0], places(dragged))).toEqual([A, [A[0], B[1]], B, [6.572, 53.222]]);
    expect(answer(dragged, known).asked).toHaveLength(1);
    expect(answer(moveStop(scenario, "new_2", 6.566, 53.219), known).asked).toHaveLength(2);
    const cut = answer(removeStopAt(scenario, 0, 1), known);
    expect(cut.asked).toHaveLength(1);
    expect(pathFits(cut.scenario.lines[0].stops[1].path, { lon: A[0], lat: A[1] }, { lon: C[0], lat: C[1] })).toBe(true);
  });

  it("stays straight where the streets do not join two stops", () => {
    const scenario = drawn(A, B);
    const { missing } = settlePaths(scenario, always, places(scenario), new Map(), "bus");
    const settled = settlePaths(scenario, always, places(scenario), new Map([[missing[0].key, null]]), "bus");
    expect(settled.missing).toEqual([]);
    expect(settled.scenario).toBe(scenario);
  });

  it("leaves lines alone that do not follow the streets", () => {
    const scenario = drawn(A, B);
    expect(settlePaths(scenario, () => false, places(scenario), new Map(), "bus")).toEqual({ scenario, missing: [] });
    const { scenario: along } = answer(scenario);
    expect(lineCoordinates(clearPaths(along, 0).lines[0], places(along))).toEqual([A, B]);
  });

  it("times a line by the length of its path, as the engine does", () => {
    const straight = drawn(A, B);
    const along = answer(straight).scenario;
    const before = estimateRunTime(straight.lines[0], places(straight))!;
    expect(before).toBeGreaterThan(0);
    expect(estimateRunTime(along.lines[0], places(along))!).toBeGreaterThan(before * 1.2);
  });

  it("is kept by the form", () => {
    const { scenario } = answer(drawn(A, B, C));
    expect(fromForm(EDITORS.gtfs_scenario, toForm(EDITORS.gtfs_scenario, scenario))).toEqual(scenario);
    expect(validateDocument(EDITORS.gtfs_scenario, scenario)).toEqual([]);
  });
});
