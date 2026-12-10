/** Forms of the smaller request documents: closures, avoided places, overlays, constraints, profile changes. */

import { isObj, type Issue, type NumberSpec, type Obj, type Spec } from "../schema";

const wayId: NumberSpec = { kind: "number", key: "source_feature_id", label: "Road (OSM way id)", integer: true, required: true, aliases: ["way_id", "way", "feature_id", "osm_id", "id"] };
const factor: NumberSpec = { kind: "number", key: "penalty_factor", label: "Cost ×", min: 1, max: 1000, placeholder: "closed", hint: "Empty excludes the place; a number makes it that many times as costly." };

/** A scenario overlay: roads closed, opened or slowed for one request. */
export const scenarioSpecs: Spec[] = [
  { kind: "text", key: "id", label: "Name of the scenario", default: "scenario", placeholder: "scenario" },
  {
    kind: "table",
    key: "features",
    label: "Roads",
    noun: "road",
    pick: { key: "source_feature_id" },
    hint: "Choose Map and click roads, or type OpenStreetMap way ids.",
    init: () => ({ force_closed: true }),
    columns: [
      wayId,
      { kind: "check", key: "force_closed", label: "Closed", default: false, aliases: ["closed"] },
      { kind: "number", key: "speed_factor", label: "Speed ×", min: 0, exclusiveMin: true, max: 10, placeholder: "1", aliases: ["speed"], hint: "0.5 halves the speed on the road." },
      { kind: "check", key: "force_open", label: "Open", default: false, hint: "Opens a road its opening hours or rules would close." },
    ],
    check: (rows) => {
      const issues: Issue[] = [];
      rows.forEach((row, index) => {
        if (row.force_closed === true && row.force_open === true) issues.push({ path: `${index}.force_open`, message: "A road cannot be both closed and open" });
        if (row.force_closed !== true && row.force_open !== true && row.speed_factor === undefined && !Array.isArray(row.rules)) issues.push({ path: `${index}.force_closed`, message: "Close the road, or give it a speed" });
      });
      return issues;
    },
  },
];

/** Whether a scenario document changes anything. */
export function scenarioIsEmpty(value: unknown): boolean {
  return !isObj(value) || !Array.isArray(value.features) || value.features.length === 0;
}

export const avoidSpecs: Spec[] = [
  {
    kind: "table",
    key: "points",
    label: "Places",
    noun: "place to avoid",
    points: [{ lon: "lon", lat: "lat" }],
    init: () => ({}),
    columns: [
      { kind: "number", key: "lon", label: "Lon", min: -180, max: 180, required: true, aliases: ["lng", "longitude", "x"] },
      { kind: "number", key: "lat", label: "Lat", min: -90, max: 90, required: true, aliases: ["latitude", "y"] },
      { kind: "number", key: "radius_m", label: "Radius", unit: "m", min: 0, exclusiveMin: true, default: 10 },
      factor,
    ],
  },
  {
    kind: "table",
    key: "polygons",
    label: "Areas",
    noun: "area to avoid",
    init: () => ({ rings: [] }),
    columns: [factor],
    detail: [{ kind: "custom", key: "rings", label: "Area", control: "avoid_area", validate: (row) => (Array.isArray(row.rings) && Array.isArray(row.rings[0]) && row.rings[0].length >= 4 ? null : "Draw the area on the map or load it from a file") }],
  },
  {
    kind: "table",
    key: "source_feature_ids",
    label: "Roads",
    noun: "road to avoid",
    scalar: "source_feature_id",
    pick: { key: "source_feature_id" },
    init: () => ({}),
    columns: [wayId],
  },
];

const RFC3339 = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:\d{2})$/;
const WHEN = "A date and time with an offset, like 2026-07-10T09:30:00+02:00";

/** Timed values per road, as a list of overlay documents. */
export const overlaysSpecs: Spec[] = [
  {
    kind: "table",
    key: "items",
    label: "Overlays",
    noun: "overlay",
    hint: "Values per road for a time span, such as shade or crowding. A profile that names the value uses it.",
    init: (index) => ({ id: `overlay${index + 1}`, rows: [] }),
    columns: [{ kind: "text", key: "id", label: "Name", required: true }],
    detail: [
      {
        kind: "table",
        key: "rows",
        label: "Rows",
        noun: "row",
        extraColumns: true,
        init: () => ({}),
        columns: [
          { kind: "number", key: "feature_id", label: "Road (OSM way id)", integer: true, required: true, aliases: ["way_id", "source_feature_id"] },
          { kind: "text", key: "t_start", label: "From", required: true, pattern: RFC3339, patternHint: WHEN, aliases: ["start", "from"] },
          { kind: "text", key: "t_end", label: "Until", required: true, pattern: RFC3339, patternHint: WHEN, aliases: ["end", "until"] },
        ],
      },
    ],
  },
];

export const constraintsSpecs: Spec[] = [
  {
    kind: "table",
    key: "items",
    label: "Limits on cost components",
    noun: "limit",
    hint: "A route may not exceed these totals. Components are named by the profile, for example shade_fraction.",
    init: () => ({}),
    columns: [
      { kind: "text", key: "component", label: "Component", required: true },
      { kind: "number", key: "max_value", label: "At most", required: true, aliases: ["max", "limit"] },
    ],
  },
];

export const paretoSpecs: Spec[] = [
  { kind: "text", key: "component", label: "Trade cost against", required: true, placeholder: "shade_fraction", hint: "A cost component of the profile." },
  { kind: "number", key: "max_routes", label: "Most routes", integer: true, min: 1, default: 16 },
  { kind: "number", key: "max_labels_per_state", label: "Search width", integer: true, min: 1, default: 64 },
];

export const attributeFilterSpecs: Spec[] = [{ kind: "pairs", key: "items", label: "Snap only to roads where", nameLabel: "Attribute", valueLabel: "Value", values: "text" }];

export const rankingSpecs: Spec[] = [
  {
    kind: "table",
    key: "items",
    label: "Roads by importance",
    noun: "road",
    pick: { key: "source_feature_id" },
    hint: "The roads with the highest scores are closed.",
    init: () => ({ score: 1 }),
    columns: [wayId, { kind: "number", key: "score", label: "Score", required: true }],
  },
];

const weight = (key: string, label: string, hint?: string): NumberSpec => ({ kind: "number", key, label, min: 0, max: 1, placeholder: "profile", hint });
const penalty = (key: string, label: string): NumberSpec => ({ kind: "number", key, label, unit: "s", min: 0, placeholder: "profile" });

/** The profile settings a request most often changes. Other settings stay editable as JSON. */
export const profileOverrideSpecs: Spec[] = [
  {
    kind: "object",
    key: "preferences",
    label: "Preferences",
    hint: "From 0 (avoid) to 1 (use freely).",
    fields: [
      weight("use_highways", "Motorways"),
      weight("use_tolls", "Toll roads"),
      weight("use_tracks", "Tracks"),
      penalty("service_penalty_s", "Penalty on service roads"),
      penalty("destination_only_penalty_s", "Penalty on access-only roads"),
      { kind: "check", key: "avoid_border_crossings", label: "Avoid border crossings", default: false },
      penalty("border_crossing_penalty_s", "Penalty per border crossing"),
    ],
  },
  {
    kind: "object",
    key: "turns",
    label: "Turns",
    fields: [penalty("left_penalty_s", "Left turn"), penalty("right_penalty_s", "Right turn"), penalty("uturn_penalty_s", "U-turn"), penalty("traffic_signal_penalty_s", "Traffic signal"), penalty("roundabout_entry_penalty_s", "Roundabout entry")],
  },
  {
    kind: "object",
    key: "ferry",
    label: "Ferries",
    folded: true,
    fields: [{ kind: "select", key: "allow", label: "Ferries", emptyLabel: "as the profile says", options: [{ value: "true", label: "allowed" }, { value: "false", label: "not allowed" }] }, weight("use_ferry", "Willingness to take a ferry"), penalty("boarding_cost_s", "Boarding time")],
  },
];

/** `ferry.allow` is a boolean in the document and a choice in the form. */
export function profileOverridesToForm(doc: unknown): Obj {
  if (!isObj(doc)) return {};
  if (isObj(doc.ferry) && typeof doc.ferry.allow === "boolean") return { ...doc, ferry: { ...doc.ferry, allow: String(doc.ferry.allow) } };
  return doc;
}

export function profileOverridesFromForm(form: Obj): Obj {
  if (isObj(form.ferry) && typeof form.ferry.allow === "string") return { ...form, ferry: { ...form.ferry, allow: form.ferry.allow === "true" } };
  return form;
}
