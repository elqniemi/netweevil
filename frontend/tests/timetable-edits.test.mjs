// The timetable editor's document model, as the console uses it. The same
// cases run in the browser app (`web/tests/timetable-edits.test.ts`).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { EMPTY_CONTEXT, unknownKeys, validate } from "../src/editors/schema.ts";
import { OPS, addChange, addVariant, editFits, changesOf, dayNames, daysValue, lineDraft, partsOf, profileSeconds, removeChange, requestEdits, selectionText, stopsFromGeojson, stripStored, toggleWithout, withEdits, withLineDraft } from "../src/editors/timetable/model.ts";
import { DEFAULT_CHOICE, withFeedChoice } from "../src/editors/transit/model.ts";
import { ELSEWHERE, OP_SPECS, checkChange } from "../src/editors/timetable/specs.ts";

/** The few matchers of the browser app's tests, so the cases read the same in both. */
function expect(actual, note) {
  return {
    toEqual: (expected) => assert.deepEqual(actual, expected, note),
    toBe: (expected) => assert.equal(actual, expected, note),
    toBeUndefined: () => assert.equal(actual, undefined, note),
    toBeDefined: () => assert.notEqual(actual, undefined, note),
    toBeTruthy: () => assert.ok(actual, note),
    toBeGreaterThan: (value) => assert.ok(actual > value, note),
    toBeLessThan: (value) => assert.ok(actual < value, note),
    toBeCloseTo: (value, digits = 2) => assert.ok(Math.abs(actual - value) < 10 ** -digits / 2, `${actual} is not close to ${value}`),
  };
}

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const example = (name) => JSON.parse(readFileSync(join(root, "examples", "transit-edits", `${name}.json`), "utf8"));
const allChanges = (edit) => [...(edit.changes ?? []), ...(edit.variants ?? []).flatMap((variant) => variant.changes ?? [])];

describe("the example edits", () => {
  for (const name of ["lelylijn", "rantarata"]) {
    const edit = example(name);
    it(`${name}: every change is shown by the forms and comes back unchanged`, () => {
      expect(allChanges(edit).length).toBeGreaterThan(0);
      for (const change of allChanges(edit)) {
        const specs = OP_SPECS[change.op];
        expect(specs, change.op).toBeDefined();
        expect(unknownKeys(specs, change).filter((key) => !ELSEWHERE.has(key)), change.op).toEqual([]);
        expect(validate(specs, change, EMPTY_CONTEXT), change.op).toEqual([]);
        expect(checkChange(change), change.op).toEqual([]);
        expect(withLineDraft(change, lineDraft(change)), change.op).toEqual(change);
      }
    });
    it(`${name}: the document is sent as it was read`, () => {
      expect(JSON.stringify(stripStored(edit))).toBe(JSON.stringify(edit));
      expect(JSON.stringify(stripStored({ ...edit, version: 3, created_at: "x", updated_at: "y" }))).toBe(JSON.stringify(edit));
    });
  }
});

describe("operations", () => {
  it("has the 22 operations, each with a form and a start that the form accepts", () => {
    expect(OPS.length).toBe(22);
    for (const info of OPS) {
      const change = info.init();
      expect(change.op).toBe(info.op);
      expect(OP_SPECS[info.op], info.op).toBeDefined();
      expect(unknownKeys(OP_SPECS[info.op], change).filter((key) => !ELSEWHERE.has(key)), info.op).toEqual([]);
    }
  });

  it("writes a line draft back without losing running fields it does not show", () => {
    const change = { op: "add_line", line_id: "N1", stops: [{ name: "A", lon: 6.5, lat: 53.2 }], running: { follow: { network: "streets", profile_id: "bus" }, default_dwell_s: 25 } };
    const draft = lineDraft(change);
    expect(draft.follow).toBe("streets");
    expect(draft.source).toBe("mode");
    expect(withLineDraft(change, { ...draft, source: "speed", averageSpeedKph: 30 }).running).toEqual({ follow: { network: "streets", profile_id: "bus" }, average_speed_kph: 30, default_dwell_s: 25 });
    expect(withLineDraft(change, { ...draft, follow: "none", defaultDwellS: null }).running).toBeUndefined();
  });

  it("times a leg like the engine's speed profile", () => {
    const bus = { top_speed_kph: 45, acceleration_ms2: 1, braking_ms2: 1, margin: 0.25 };
    // 12.5 m/s top speed: 156.25 m to speed up and brake, 25 s for them, then 843.75 m at 12.5 m/s.
    expect(profileSeconds(bus, 1000)).toBeCloseTo((25 + 843.75 / 12.5) * 1.25, 6);
    expect(profileSeconds(bus, 100)).toBeLessThan(profileSeconds(bus, 156.25));
  });
});

describe("variants and report names", () => {
  const base = { edit_id: "e", base: { feed_ids: ["f"] }, changes: [{ op: "set_headway", select: { modes: ["bus"] }, windows: [{ start: "07:00", end: "19:00", headway_min: 10 }] }] };

  it("names changes as the reports do: the id, else the place and the operation", () => {
    let edit = addVariant(base, "a", "A");
    expect(edit.default_variant).toBe("a");
    edit = addChange(edit, { kind: "variant", variantId: "a" }, { op: "remove_trips", select: {} }).edit;
    const names = partsOf(edit, "a").map((part) => part.name);
    expect(names[0]).toBe("1 (set_headway)");
    expect(names[1]).toBe(changesOf(edit, { kind: "variant", variantId: "a" })[0].id);
  });

  it("leaves a shared change out of a variant, and forgets that when it is removed", () => {
    let edit = addVariant(addVariant(base, "a", "A"), "b", "B");
    edit = toggleWithout(edit, "b", 0);
    const id = edit.changes[0].id;
    expect(id).toBeTruthy();
    expect(edit.variants[1].without).toEqual([id]);
    expect(partsOf(edit, "b")).toEqual([]);
    expect(partsOf(edit, "a").length).toBe(1);
    edit = removeChange(edit, { kind: "shared" }, 0);
    expect(edit.changes).toBeUndefined();
    expect(edit.variants[1].without).toBeUndefined();
  });

  it("copies a variant with its own changes", () => {
    let edit = addVariant(base, "a", "A");
    edit = addChange(edit, { kind: "variant", variantId: "a" }, { op: "add_line", line_id: "N1", stops: [] }).edit;
    edit = addVariant(edit, "b", "B", "a");
    expect(changesOf(edit, { kind: "variant", variantId: "b" })).toEqual(changesOf(edit, { kind: "variant", variantId: "a" }));
  });
});

describe("requests", () => {
  it("adds no `edits` to a request when none is chosen", () => {
    const body = { feed_id: "groningen", request: { route_id: "r" } };
    expect(JSON.stringify(withEdits(body, ""))).toBe(JSON.stringify(body));
    expect(JSON.stringify(withEdits(body, undefined))).toBe(JSON.stringify(body));
    expect(withEdits(body, "more_buses, lelylijn:direct")).toEqual({ ...body, edits: ["more_buses", "lelylijn:direct"] });
  });

  it("puts the stored edits first and the open document last", () => {
    const edit = { edit_id: "e", version: 2, changes: [] };
    expect(requestEdits([{ edit_id: "below" }], edit, "a")).toEqual([{ edit_id: "below" }, { edit: { edit_id: "e", changes: [] }, variant: "a" }]);
  });
});

describe("helpers", () => {
  it("reads days as names and writes the shortest form", () => {
    expect(dayNames("weekdays")).toEqual(["mon", "tue", "wed", "thu", "fri"]);
    expect(dayNames([true, false, false, false, false, false, true])).toEqual(["mon", "sun"]);
    expect(daysValue(["sat", "sun"])).toBe("weekend");
    expect(daysValue(["fri", "mon"])).toEqual(["mon", "fri"]);
    expect(daysValue([])).toBeUndefined();
  });

  it("says what a selection holds", () => {
    expect(selectionText({ modes: ["bus"], area: { bbox: [6.5, 53.2, 6.6, 53.3] }, days: "weekdays" })).toBe("all bus, in an area, weekdays");
    expect(selectionText({})).toBe("every trip");
  });

  it("reads the stops of a GeoJSON line in order along it, with the way between them", () => {
    const line = { type: "Feature", geometry: { type: "LineString", coordinates: [[0, 0], [1, 0], [2, 0], [3, 0]] }, properties: {} };
    const point = (lon, props) => ({ type: "Feature", geometry: { type: "Point", coordinates: [lon, 0] }, properties: props });
    const stops = stopsFromGeojson({ type: "FeatureCollection", features: [line, point(3, { name: "C" }), point(0, { name: "A" }), point(1.9, { stop_id: "B" })] });
    expect(stops.map((stop) => stop.name ?? stop.stop_id)).toEqual(["A", "B", "C"]);
    expect(stops[1]).toEqual({ stop_id: "B", path: [[0, 0], [1, 0], [1.9, 0]] });
    expect(stops[2].path).toEqual([[1.9, 0], [3, 0]]);
  });
});

describe("edits with the feed choice", () => {
  const body = { feed_id: "bus", request: { route_id: "r" } };
  it("carries the feed choice and the edits in one request", () => {
    const both = withFeedChoice(withEdits(body, "more_buses, lelylijn:via_drachten"), { ...DEFAULT_CHOICE, kind: "set", feedSet: "north", realtime: "auto" });
    expect(both).toEqual({ request: body.request, edits: ["more_buses", "lelylijn:via_drachten"], feed_set: "north", realtime: "auto" });
    // Neither chosen: the request is the same object.
    expect(withFeedChoice(withEdits(body, ""), DEFAULT_CHOICE)).toBe(body);
  });

  it("offers edits whose base fits the feeds of the request", () => {
    const sets = { north: { feed_ids: ["bus", "rail"] } };
    const onBus = { feed_ids: ["bus"] };
    const onRail = { feed_ids: ["rail"] };
    const onSet = { feed_ids: [], feed_set: "north" };
    const anywhere = { feed_ids: [] };
    const onCatalog = { feed_ids: ["catalog:nl/ovapi"] };
    expect(editFits(onBus, { feedIds: ["bus"] })).toBe(true);
    expect(editFits(onRail, { feedIds: ["bus"] })).toBe(false);
    expect(editFits(anywhere, { feedIds: ["bus"] })).toBe(true);
    expect(editFits(onCatalog, { feedIds: ["bus"] })).toBe(true);
    // Several feeds: an edit of any of them, or of all.
    expect(editFits(onRail, { feedIds: ["bus", "rail"] })).toBe(true);
    expect(editFits({ feed_ids: ["bus", "rail"] }, { feedIds: ["bus"] })).toBe(false);
    // A feed set: by its name, or by its feeds when they are known.
    expect(editFits(onSet, { feedIds: [], feedSet: "north" })).toBe(true);
    expect(editFits(onSet, { feedIds: ["bus", "rail"] }, sets)).toBe(true);
    expect(editFits(onSet, { feedIds: ["bus"] }, sets)).toBe(false);
    expect(editFits(onBus, { feedIds: sets.north.feed_ids, feedSet: "north" }, sets)).toBe(true);
    // No feed known yet, or a set whose feeds were not read: nothing is hidden.
    expect(editFits(onRail, { feedIds: [] })).toBe(true);
    expect(editFits(onRail, { feedIds: [], feedSet: "unread" })).toBe(true);
  });
});
