// The form editors, as the console uses them. The same cases run in the
// browser app (`web/tests/editors.test.ts`); `editors-drift.test.mjs` keeps
// the two copies of the code equal.
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { EDITORS, fromForm, readDocument, toForm, validateDocument } from "../src/editors/defs.ts";
import { describePath, formatSeconds, fromText, getPath, normalise, parseRows, parseSeconds, rowsFromGeojson, rowsToText, setPath, unknownKeys, validate } from "../src/editors/schema.ts";
import { cellsFromText, cornersOf, polygonFromGeojson, ringOf } from "../src/editors/controls.tsx";
import { describeCostModel } from "../src/editors/specs/costModel.ts";
import { emptySiting } from "../src/editors/specs/siting.ts";
import { emptyVrp, vrpSpecs } from "../src/editors/specs/vrp.ts";
import { looksLikeVroom, vroomHasPlaces, vroomToRequest } from "../src/editors/vroom.ts";

/** The few matchers of the browser app's tests, so the cases read the same in both. */
function expect(actual) {
  return {
    toEqual: (expected) => assert.deepEqual(JSON.parse(JSON.stringify(actual ?? null)), JSON.parse(JSON.stringify(expected ?? null))),
    toBe: (expected) => assert.equal(actual, expected),
    toBeUndefined: () => assert.equal(actual, undefined),
    toBeTruthy: () => assert.ok(actual),
    toContain: (part) => assert.ok(actual !== undefined && actual.includes(part), `${JSON.stringify(actual)} does not contain ${JSON.stringify(part)}`),
    toHaveLength: (length) => assert.equal(actual.length, length),
    toThrow: (text) => assert.throws(actual, text === undefined ? undefined : (error) => String(error.message).includes(text)),
  };
}

/** JSON → form → JSON must give the document back unchanged. */
function roundTrip(def, doc) {
  return fromForm(def, toForm(def, JSON.parse(JSON.stringify(doc))));
}

const costModel = {
  optimize: "generalized",
  currency: "EUR",
  start_fee: 12,
  per_km: 0.35,
  per_minute: 0.45,
  toll_per_km: 0.1,
  value_of_time_per_hour: 28,
  breakdown: true,
  zones: [
    { id: "centre", polygon: [[[6.55, 53.21], [6.58, 53.21], [6.58, 53.23], [6.55, 53.21]]], entry_charge: 5, cost_factor: 1.5 },
    { id: "cells", cells: [{ cell: "891969a2c03ffff", weight: 1.4 }], value_as: "fare_factor" },
    { id: "layer", layer: { layer_id: "demand", column: "surge" }, value_as: "fare_factor", per_km: 0.1 },
  ],
};

const vrp = {
  analysis_id: "round",
  fleet: {
    depots: [{ id: "d1", lon: 6.56, lat: 53.21, time_window: { earliest_s: 21600, latest_s: 64800 }, service_s: 300 }],
    vehicle_types: [
      {
        type_id: "van",
        count: 2,
        depot: "d1",
        capacity: [100, 8],
        shift: { earliest_s: 28800, latest_s: 61200 },
        breaks: [{ earliest_s: 43200, latest_s: 46800, duration_s: 1800 }],
        skills: ["fridge"],
        reload_depots: ["d1"],
        max_reloads: 1,
        cost_model: { per_km: 0.4, start_fee: 2 },
        fixed_cost: 50,
      },
    ],
    vehicles: [{ id: "extra", lon: 6.5, lat: 53.2 }],
  },
  jobs: [
    { id: "a", lon: 6.55, lat: 53.215, delivery: [10], service_s: 120, time_windows: [{ earliest_s: 32400, latest_s: 36000 }, { earliest_s: 50400 }] },
    { id: "b", lon: 6.57, lat: 53.22, pickup: [5], required: false, prize: 600, skills: ["fridge"] },
  ],
  shipments: [{ id: "s1", pickup: { lon: 6.55, lat: 53.21, service_s: 60 }, delivery: { lon: 6.58, lat: 53.22, time_windows: [{ earliest_s: 0, latest_s: 3600 }] }, amount: [3] }],
  objective: { minimize: "money", makespan_cost: 0.1 },
  options: { seed: 3, time_limit_s: 2 },
  departure_time: "2026-05-11T08:00:00+02:00",
  initial_solution: [{ vehicle: "van_1", stops: ["a"] }],
  output: { geometry: true },
};

const siting = {
  demand: { type: "points", points: [{ id: "p1", lon: 6.55, lat: 53.21, weight: 40, segment: "young", fields: { y2030: 55 } }, { lon: 6.57, lat: 53.22 }] },
  candidates: { type: "grid", spacing_m: 400, bbox: [6.5, 53.2, 6.6, 53.25] },
  sites: [{ id: "old", lon: 6.56, lat: 53.215, role: "required", capacity: 300 }],
  modes: [
    { type: "street", name: "car", profile_id: "car", cutoff_s: 1200, cost_model: { per_km: 0.3 }, impedance: "money" },
    { type: "transit", name: "bus", feed_id: "gvb", datetime: "2026-05-11T08:00:00+02:00", fare: { flat: 2.5 } },
  ],
  direction: "from_facility",
  combine: { rule: { type: "shares", shares: { car: 0.6, bus: 0.4 } }, modes: [{ mode: "bus", penalty_s: 300 }] },
  problem: {
    objective: { type: "minimize_facilities", target: { type: "coverage", coverage: { type: "modes", require: { type: "at_least", count: 2 }, thresholds: [{ mode: "car", max_time_s: 600 }, { mode: "bus", max_time_s: 900 }] }, share: 0.9 } },
    capacitated: true,
    require_coverage: [{ type: "impedance", max: 900 }],
    curve: { min: 1, max: 4 },
  },
  scenarios: [{ name: "growth", weight_field: "y2030", problem: { objective: { type: "maximize_attendance", decay: { type: "gaussian", sigma: 600 } }, facilities: 3 } }],
  options: { seed: 1, exact: true },
};

describe("JSON to form and back", () => {
  for (const [id, doc] of [
    ["cost_model", costModel],
    ["vrp", vrp],
    ["siting", siting],
    ["scenario", { id: "works", features: [{ source_feature_id: 7, force_closed: true }, { source_feature_id: 8, speed_factor: 0.5, rules: [{ kind: "x" }] }] }],
    ["avoid", { points: [{ lon: 6.5, lat: 53.2, radius_m: 25, penalty_factor: 3 }], polygons: [{ rings: [[[6.5, 53.2], [6.6, 53.2], [6.6, 53.3], [6.5, 53.2]]] }], source_feature_ids: [12, 13] }],
    ["overlays", [{ id: "shade", rows: [{ feature_id: 9, t_start: "2026-07-10T09:30:00+08:00", t_end: "2026-07-10T10:00:00+08:00", shade_fraction: 0.75 }] }]],
    ["constraints", [{ component: "shade_fraction", max_value: 0.4 }]],
    ["pareto", { component: "shade_fraction", max_routes: 4 }],
    ["attribute_filters", { indoor_location: "outdoor" }],
    ["ranking", [{ source_feature_id: 900002, score: 9 }]],
    ["profile_overrides", { preferences: { use_highways: 0.2 }, turns: { left_penalty_s: 12 }, ferry: { allow: false }, speeds: { motorway: 100 } }],
  ]) {
    it(`${id} is unchanged`, () => {
      expect(roundTrip(EDITORS[id], doc)).toEqual(doc);
    });
  }

  it("keeps keys the form has no field for", () => {
    expect(unknownKeys(EDITORS.vrp.specs, vrp)).toEqual(["initial_solution", "output"]);
    expect(unknownKeys(EDITORS.profile_overrides.specs, { speeds: {}, turns: {} })).toEqual(["speeds"]);
  });

  it("reads a stored document or its JSON text", () => {
    expect(readDocument('{"per_km": 1}').doc).toEqual({ per_km: 1 });
    expect(readDocument({ per_km: 1 }).doc).toEqual({ per_km: 1 });
    expect(readDocument("").doc).toBeUndefined();
    expect(readDocument("{oops").error).toBeTruthy();
  });

  it("an emptied form is no document", () => {
    expect(fromForm(EDITORS.cost_model, {})).toBeUndefined();
    expect(fromForm(EDITORS.ranking, { items: [] })).toBeUndefined();
  });
});

describe("form edits", () => {
  it("writes nested keys and removes what an emptied field leaves behind", () => {
    let job = { id: "a" };
    job = setPath(job, "time_windows.0.earliest_s", 3600);
    expect(job).toEqual({ id: "a", time_windows: [{ earliest_s: 3600 }] });
    job = setPath(job, "time_windows.0.latest_s", 7200);
    job = setPath(job, "time_windows.0.earliest_s", undefined);
    expect(job).toEqual({ id: "a", time_windows: [{ latest_s: 7200 }] });
    job = setPath(job, "time_windows.0.latest_s", undefined);
    expect(job).toEqual({ id: "a" });
    expect(setPath({ shift: { earliest_s: 1 } }, "shift.earliest_s", undefined)).toEqual({});
    expect(getPath({ fleet: { depots: [{ id: "d" }] } }, "fleet.depots.0.id")).toBe("d");
  });

  it("does not write the API's default", () => {
    const factor = { kind: "number", key: "fare_factor", label: "Fare", default: 1 };
    expect(normalise(factor, fromText(factor, "1"))).toBeUndefined();
    expect(normalise(factor, fromText(factor, "1.5"))).toBe(1.5);
    expect(normalise(factor, fromText(factor, ""))).toBeUndefined();
  });

  it("keeps text that is not a value, so validation can name it", () => {
    const count = { kind: "number", key: "count", label: "Count", integer: true, min: 0 };
    expect(fromText(count, "three")).toBe("three");
    expect(validate([count], { count: "three" })).toEqual([{ path: "count", message: "Must be a number" }]);
    expect(validate([count], { count: 1.5 })[0].message).toBe("Must be a whole number");
    expect(validate([count], { count: -1 })[0].message).toBe("Must be 0 or more");
  });

  it("reads and writes clock times", () => {
    expect(parseSeconds("08:30")).toBe(30600);
    expect(parseSeconds("26:00")).toBe(93600);
    expect(parseSeconds("8.05")).toBe(29100);
    expect(parseSeconds("3600")).toBe(3600);
    expect(parseSeconds("")).toBeUndefined();
    expect(() => parseSeconds("8:75")).toThrow();
    expect(formatSeconds(30600)).toBe("08:30");
    expect(formatSeconds(30615)).toBe("08:30:15");
  });
});

describe("validation in plain words", () => {
  it("accepts the documents of the round trip", () => {
    expect(validateDocument(EDITORS.cost_model, costModel, { profiles: [], feeds: [], layers: [] })).toEqual([]);
    expect(validateDocument(EDITORS.vrp, vrp)).toEqual([]);
    expect(validateDocument(EDITORS.siting, siting)).toEqual([]);
  });

  it("names the field of a cost model", () => {
    const issues = validateDocument(EDITORS.cost_model, { optimize: "generalized", per_km: -1, zones: [{ id: "a b" }, { id: "z", polygon: [[[0, 0], [1, 1], [0, 0]]] }] });
    const at = (path) => issues.find((issue) => issue.path === path)?.message;
    expect(at("per_km")).toBe("Must be 0 or more");
    expect(at("value_of_time_per_hour")).toBe("Needed to weigh time against money");
    expect(at("zones.0.id")).toBe("Letters, digits, _ and - only");
    expect(at("zones.0.polygon")).toContain("Draw the area");
    expect(at("zones.1.polygon")).toBe("A polygon needs at least three corners");
  });

  it("checks references between the tables of a vehicle routing problem", () => {
    const broken = { fleet: { depots: [{ id: "d1", lon: 6.5, lat: 53.2 }], vehicle_types: [{ type_id: "van", depot: "nowhere" }, { type_id: "van" }] }, jobs: [{ id: "a", lon: 6.5, lat: 95, time_windows: [{ earliest_s: 7200, latest_s: 3600 }] }], objective: { minimize: "money" } };
    const issues = validateDocument(EDITORS.vrp, broken);
    const at = (path) => issues.find((issue) => issue.path === path)?.message;
    expect(at("fleet.vehicle_types.0.depot")).toBe('"nowhere" is not one of the choices');
    expect(at("fleet.vehicle_types.1.type_id")).toBe("Row 1 already uses this id");
    expect(at("fleet.vehicle_types.0.cost_model")).toContain("cost model");
    expect(at("jobs.0.lat")).toBe("Must be 90 or less");
    expect(at("jobs.0.time_windows.0.latest_s")).toBe("Ends before it starts");
    expect(describePath(vrpSpecs, "jobs.0.time_windows.0.latest_s")).toBe("Jobs, row 1, Until");
    expect(describePath(vrpSpecs, "fleet.vehicle_types.1.type_id")).toBe("Vehicle types, row 2, Id");
  });

  it("says what a new problem still needs", () => {
    expect(validateDocument(EDITORS.vrp, emptyVrp("car")).map((issue) => issue.message)).toEqual(["Add at least one depot", "Add at least one job or shipment"]);
    expect(validateDocument(EDITORS.siting, emptySiting("car"))[0]).toEqual({ path: "demand.points", message: "Add at least one demand point" });
  });

  it("gives each goal of location-allocation only its own parameters", () => {
    const withGoal = (objective, extra = {}) => validateDocument(EDITORS.siting, { ...siting, problem: { objective, ...extra } });
    expect(withGoal({ type: "maximize_coverage" }).map((issue) => issue.path)).toContain("problem.objective.coverage");
    expect(withGoal({ type: "minimize_impedance" }).map((issue) => issue.message)).toContain("Give the number of sites, or a budget");
    expect(withGoal({ type: "minimize_impedance" }, { facilities: 2 })).toEqual([]);
    expect(withGoal({ type: "maximize_attendance", decay: { type: "linear" } }, { facilities: 2 })[0].path).toBe("problem.objective.decay.cutoff");
  });
});

describe("rows from a spreadsheet or a file", () => {
  const jobs = vrpSpecs.find((spec) => spec.key === "jobs");
  const init = (index) => ({ id: `job${index + 1}` });

  it("uses a header line to place the cells", () => {
    const parsed = parseRows("name\tlat\tlon\tdemand\tfrom\tuntil\tcolour\nBakery\t53.21\t6.55\t12\t08:00\t10:30\tred\nCafé\t53.22\t6.57\t4\t\t\tblue", jobs.columns, init);
    expect(parsed.header).toBe(true);
    expect(parsed.ignored).toEqual(["colour"]);
    expect(parsed.rows).toEqual([
      { id: "Bakery", lat: 53.21, lon: 6.55, delivery: [12], time_windows: [{ earliest_s: 28800, latest_s: 37800 }] },
      { id: "Café", lat: 53.22, lon: 6.57, delivery: [4] },
    ]);
  });

  it("reads cells in column order when there is no header, and CSV with quotes", () => {
    const parsed = parseRows('"Shop, north",6.55,53.21,3\n,6.57,53.22', jobs.columns, init);
    expect(parsed.header).toBe(false);
    expect(parsed.rows).toEqual([
      { id: "Shop, north", lon: 6.55, lat: 53.21, delivery: [3] },
      { id: "job2", lon: 6.57, lat: 53.22 },
    ]);
  });

  it("copies rows as text that pastes back to the same rows", () => {
    const rows = [{ id: "a", lon: 6.55, lat: 53.21, delivery: [3, 1], service_s: 120, time_windows: [{ earliest_s: 28800 }] }];
    expect(parseRows(rowsToText(jobs.columns, rows), jobs.columns, init).rows).toEqual(rows);
  });

  it("takes points and their properties from GeoJSON", () => {
    const geojson = JSON.stringify({ type: "FeatureCollection", features: [{ type: "Feature", id: 7, geometry: { type: "Point", coordinates: [6.5512345678, 53.21] }, properties: { demand: 5, service: 60 } }, { type: "Feature", geometry: { type: "LineString", coordinates: [] }, properties: {} }] });
    expect(rowsFromGeojson(geojson, jobs.columns, jobs.points[0], init)).toEqual([{ id: "7", delivery: [5], service_s: 60, lon: 6.551235, lat: 53.21 }]);
  });

  it("reads polygons and cells for zones", () => {
    expect(polygonFromGeojson(JSON.stringify({ type: "Feature", geometry: { type: "MultiPolygon", coordinates: [[[[0, 0], [1, 0], [1, 1], [0, 0]]]] } }))).toEqual([[[0, 0], [1, 0], [1, 1], [0, 0]]]);
    expect(() => polygonFromGeojson('{"type":"FeatureCollection","features":[]}')).toThrow("no polygon");
    expect(ringOf(cornersOf([[0, 0], [1, 0], [1, 1], [0, 0]]))).toEqual([[0, 0], [1, 0], [1, 1], [0, 0]]);
    expect(cellsFromText("cell,value\n891969a2c03ffff,1.5\n891969A2C07FFFF")).toEqual([{ cell: "891969a2c03ffff", weight: 1.5 }, { cell: "891969a2c07ffff", weight: 1 }]);
    expect(cellsFromText('[{"cell":"891969a2c03ffff","weight":2},"891969a2c07ffff"]')).toHaveLength(2);
  });
});

describe("VROOM problems", () => {
  const problem = {
    vehicles: [
      { id: 1, start: [6.56, 53.21], end: [6.56, 53.21], capacity: [10], skills: [1], time_window: [28800, 61200], breaks: [{ id: 1, time_windows: [[43200, 46800]], service: 1800 }] },
      { id: 2, start: [6.6, 53.25], max_tasks: 4, costs: { fixed: 20, per_hour: 3600 } },
    ],
    jobs: [{ id: 5, location: [6.55, 53.215], service: 120, delivery: [2], skills: [1], time_windows: [[32400, 36000]] }],
    shipments: [{ amount: [1], pickup: { id: 9, location: [6.55, 53.21] }, delivery: { id: 10, location: [6.58, 53.22], service: 60 } }],
  };

  it("become a request the form can edit", () => {
    expect(looksLikeVroom(problem)).toBe(true);
    expect(vroomHasPlaces(problem)).toBe(true);
    const { request, notes } = vroomToRequest(problem);
    expect(notes).toEqual([]);
    expect(request).toEqual({
      fleet: {
        depots: [{ id: "depot1", lon: 6.56, lat: 53.21 }, { id: "depot2", lon: 6.6, lat: 53.25 }],
        vehicle_types: [
          { type_id: "v1", count: 1, depot: "depot1", capacity: [10], skills: ["1"], shift: { earliest_s: 28800, latest_s: 61200 }, breaks: [{ earliest_s: 43200, latest_s: 46800, duration_s: 1800 }] },
          { type_id: "v2", count: 1, depot: "depot2", open_end: true, max_stops: 4, fixed_cost: 20 },
        ],
      },
      jobs: [{ id: "5", lon: 6.55, lat: 53.215, delivery: [2], service_s: 120, skills: ["1"], time_windows: [{ earliest_s: 32400, latest_s: 36000 }] }],
      shipments: [{ id: "s9", pickup: { lon: 6.55, lat: 53.21 }, delivery: { lon: 6.58, lat: 53.22, service_s: 60 }, amount: [1] }],
    });
    expect(validateDocument(EDITORS.vrp, request)).toEqual([]);
  });

  it("without places are not taken apart", () => {
    expect(vroomHasPlaces({ vehicles: [{ id: 1, start_index: 0 }], jobs: [{ id: 1, location_index: 1 }] })).toBe(false);
  });
});

describe("summaries", () => {
  it("describe a cost model in one line", () => {
    expect(describeCostModel(undefined)).toBe("none");
    expect(describeCostModel(costModel)).toBe("12 EUR start, 0.35 EUR/km, 0.45 EUR/min, 0.1 EUR/km toll, 3 zones, time and money");
  });
});

describe("timetable scenario form", () => {
  const doc = {
    scenario_id: "s",
    label: "S",
    base_feed_id: null,
    stops: [{ stop_id: "a", name: "A", lon: 6.5, lat: 53.2 }, { stop_id: "b", name: "B", lon: 6.6, lat: 53.2 }],
    lines: [{ line_id: "l", short_name: "1", mode: "bus", average_speed_kph: 20, default_dwell_s: 20, bidirectional: true, stops: [{ stop_id: "a" }, { stop_id: "b" }], services: [{ days: [true, false, false, false, false, true, false], windows: [{ start: "07:00", end: "09:00", headway_min: 10 }], departures: [] }] }],
  };

  it("shows the days of a service as names and writes them back as seven booleans", () => {
    const form = toForm(EDITORS.gtfs_scenario, doc);
    expect(form.lines[0].services[0].days).toEqual(["mon", "sat"]);
    expect(fromForm(EDITORS.gtfs_scenario, form)).toEqual(doc);
  });

  it("accepts a complete scenario and names a line stop that no new stop has", () => {
    expect(validateDocument(EDITORS.gtfs_scenario, doc)).toEqual([]);
    const broken = { ...doc, lines: [{ ...doc.lines[0], stops: [{ stop_id: "a" }, { stop_id: "zz" }] }] };
    expect(validateDocument(EDITORS.gtfs_scenario, broken).map((issue) => issue.path)).toContain("lines.0.stops.1.stop_id");
  });
});

describe("sources and tables added for the console", () => {
  it("keeps a demand source the form has no fields for", () => {
    const csv = { ...siting, demand: { type: "csv", csv: "lon,lat\n6.5,53.2\n" }, candidates: { type: "geojson", geojson: { type: "FeatureCollection", features: [] } } };
    expect(roundTrip(EDITORS.siting, csv)).toEqual(csv);
    expect(validateDocument(EDITORS.siting, csv)).toEqual([]);
    expect(validateDocument(EDITORS.siting, { ...siting, demand: { type: "shapefile" } }).map((issue) => issue.path)).toContain("demand");
  });

  it("takes text values for attribute filters and names what a row lacks", () => {
    expect(validateDocument(EDITORS.attribute_filters, { indoor_location: "outdoor", level: "2" })).toEqual([]);
    expect(validateDocument(EDITORS.attribute_filters, { level: 2 })[0].message).toBe("Every value is text; in JSON a number is written in quotes");
    expect(validateDocument(EDITORS.attribute_filters, { surface: "" })[0].message).toBe("Every row needs an attribute and a value");
    // The shares of travel modes stay numbers.
    expect(validate([{ kind: "pairs", key: "shares", label: "Shares", nameLabel: "Mode", valueLabel: "Share" }], { shares: { car: "0.6" } })[0].message).toBe("Every name needs a number");
  });

  it("edits jobs from cell layers as a table", () => {
    const layered = { fleet: vrp.fleet, job_layers: [{ layer_id: "parcels", column: "count", max_amount: 5, service_s: 60, skills: ["fridge"], time_windows: [{ earliest_s: 28800, latest_s: 36000 }] }] };
    expect(roundTrip(EDITORS.vrp, layered)).toEqual(layered);
    expect(unknownKeys(EDITORS.vrp.specs, layered)).toEqual([]);
    expect(describePath(vrpSpecs, "job_layers.0.column")).toBe("Jobs from cell layers, row 1, Amount column");
  });
});
