/** The form of a location-allocation request (`SitingRequest`, the body of `POST /v1/location-allocation` under `request`). */

import { freshId, getPath, isObj, uniqueIssues, type EditorContext, type Issue, type NumberSpec, type Obj, type ScalarSpec, type Spec, type TableSpec, type VariantSpec } from "../schema";
import { checkCostModel, costModelSpecs } from "./costModel";

const lon: NumberSpec = { kind: "number", key: "lon", label: "Lon", min: -180, max: 180, required: true, aliases: ["lng", "long", "longitude", "x"] };
const lat: NumberSpec = { kind: "number", key: "lat", label: "Lat", min: -90, max: 90, required: true, aliases: ["latitude", "y"] };
const layerOptions = (context: EditorContext) => context.layers.map((layer) => ({ value: layer.layer_id, label: layer.layer_id }));
const modeOptions = (context: EditorContext) => context.lists?.modes ?? [];
const positive = (key: string, label: string, extra: Partial<NumberSpec> = {}): NumberSpec => ({ kind: "number", key, label, min: 0, exclusiveMin: true, ...extra });

const siteColumns: ScalarSpec[] = [
  { kind: "text", key: "id", label: "Id", aliases: ["name", "site"] },
  lon,
  lat,
  { kind: "number", key: "capacity", label: "Capacity", min: 0, placeholder: "unlimited", hint: "Most demand the site can serve. Used with \"Respect site capacities\"." },
  { kind: "number", key: "fixed_cost", label: "Fixed cost", min: 0, default: 0, aliases: ["cost"], hint: "Counted against a budget and by the cost objective." },
  { kind: "number", key: "attractiveness", label: "Attraction", min: 0, exclusiveMin: true, default: 1, hint: "Weight of the site in attendance and market share." },
];

const demandPoints: TableSpec = {
  kind: "table",
  key: "points",
  label: "Demand points",
  noun: "demand point",
  minRows: 1,
  points: [{ lon: "lon", lat: "lat" }],
  init: (_, rows) => ({ id: freshId("demand", rows) }),
  columns: [
    { kind: "text", key: "id", label: "Id", aliases: ["name"] },
    lon,
    lat,
    { kind: "number", key: "weight", label: "Weight", min: 0, default: 1, aliases: ["demand", "population", "value", "count"], hint: "The demand at the point." },
    { kind: "text", key: "segment", label: "Segment", placeholder: "none", hint: "A group of demand, for mode shares per group." },
  ],
};

const demand: VariantSpec = {
  kind: "variant",
  key: "demand",
  label: "Demand from",
  tag: "type",
  default: "points",
  other: ["geojson", "csv"],
  options: [
    { value: "points", label: "points in the table below", fields: [demandPoints] },
    {
      value: "layer",
      label: "a stored cell layer",
      fields: [
        { kind: "select", key: "layer_id", label: "Cell layer", options: layerOptions, required: true },
        { kind: "text", key: "column", label: "Weight column", placeholder: "every cell weighs 1" },
        { kind: "strings", key: "fields", label: "Columns for scenarios", placeholder: "none" },
      ],
    },
  ],
};

const area: Spec[] = [{ kind: "numbers", key: "bbox", label: "Only inside (west, south, east, north)", placeholder: "the area of the demand", wide: true }];

const candidates: VariantSpec = {
  kind: "variant",
  key: "candidates",
  label: "Candidate sites from",
  tag: "type",
  default: "demand",
  other: ["geojson", "csv"],
  options: [
    {
      value: "points",
      label: "points in the table below",
      fields: [{ kind: "table", key: "points", label: "Candidate sites", noun: "candidate site", minRows: 1, points: [{ lon: "lon", lat: "lat", color: "secondary" }], init: (_, rows) => ({ id: freshId("site", rows) }), columns: siteColumns }],
    },
    { value: "demand", label: "every demand location", fields: [] },
    { value: "grid", label: "a grid over the demand area", init: () => ({ spacing_m: 500 }), fields: [positive("spacing_m", "Grid spacing", { unit: "m", required: true }), ...area] },
    { value: "h3", label: "H3 cell centres over the demand area", init: () => ({ resolution: 9 }), fields: [{ kind: "number", key: "resolution", label: "H3 resolution", integer: true, min: 0, max: 15, required: true }, ...area] },
    {
      value: "layer",
      label: "the cells of a stored layer",
      fields: [
        { kind: "select", key: "layer_id", label: "Cell layer", options: layerOptions, required: true },
        { kind: "text", key: "column", label: "Only cells with a value in", placeholder: "every cell" },
        { kind: "text", key: "capacity_column", label: "Capacity column", placeholder: "none" },
        { kind: "text", key: "fixed_cost_column", label: "Fixed cost column", placeholder: "none" },
        { kind: "text", key: "attractiveness_column", label: "Attraction column", placeholder: "none" },
      ],
    },
  ],
};

const existing: TableSpec = {
  kind: "table",
  key: "sites",
  label: "Existing sites",
  noun: "existing site",
  hint: "Sites that are already there: always part of the solution, or competitors.",
  points: [{ lon: "lon", lat: "lat", color: "fixed" }],
  init: (_, rows) => ({ id: freshId("existing", rows), role: "required" }),
  columns: [
    ...siteColumns.slice(0, 3),
    {
      kind: "select",
      key: "role",
      label: "Role",
      default: "candidate",
      options: [
        { value: "required", label: "ours, kept" },
        { value: "competitor", label: "competitor" },
        { value: "candidate", label: "candidate" },
      ],
    },
    ...siteColumns.slice(3),
  ],
};

const isStreet = (row: Obj) => (row.type ?? "street") === "street";
const isTransit = (row: Obj) => row.type === "transit";
const hasFeedIds = (row: Obj) => Array.isArray(row.feed_ids) && row.feed_ids.length > 0;
const hasFeedSet = (row: Obj) => typeof row.feed_set === "string" && row.feed_set !== "";
/** How many of `feed_id`, `feed_ids` and `feed_set` a transit mode names; the API takes exactly one. */
const feedNames = (row: Obj) => [typeof row.feed_id === "string" && row.feed_id !== "", hasFeedIds(row), hasFeedSet(row)].filter(Boolean).length;

function feedIssues(rows: Obj[]): Issue[] {
  return rows.flatMap((row, index) => {
    if (!isTransit(row)) return [];
    const count = feedNames(row);
    if (count === 1) return [];
    return [{ path: `${index}.feed_id`, message: count === 0 ? "Choose a timetable, several timetables or a feed set" : "Give one of Timetable, Several timetables and Feed set" }];
  });
}
const IMPEDANCE = [
  { value: "time", label: "travel time" },
  { value: "cost", label: "the profile's cost" },
  { value: "money", label: "money" },
  { value: "generalized", label: "time and money" },
];

const modes: TableSpec = {
  kind: "table",
  key: "modes",
  label: "Travel modes",
  noun: "travel mode",
  minRows: 1,
  hint: "How demand reaches a site. Several modes are combined by the rule below.",
  init: (_, rows) => ({ type: "street", name: freshId("mode", rows, "name") }),
  columns: [
    { kind: "text", key: "name", label: "Name", required: true },
    { kind: "select", key: "type", label: "By", default: "street", options: [{ value: "street", label: "street" }, { value: "transit", label: "transit" }] },
    { kind: "select", key: "profile_id", label: "Profile", when: isStreet, emptyLabel: "default", options: (context) => context.profiles.map((value) => ({ value, label: value })) },
    { kind: "select", key: "feed_id", label: "Timetable", when: isTransit, emptyLabel: "none", options: (context) => context.feeds.map((value) => ({ value, label: value })) },
    positive("cutoff_s", "Longest trip", { unit: "s", placeholder: "1800" }),
    { kind: "select", key: "impedance", label: "Measured in", default: "time", options: IMPEDANCE },
  ],
  detail: [
    { kind: "text", key: "datetime", label: "Departure", when: isTransit, required: true, wide: true, placeholder: "2026-05-11T08:00:00+02:00" },
    { kind: "number", key: "search_window_s", label: "Departure window", unit: "s", integer: true, min: 0, when: isTransit, placeholder: "default" },
    { kind: "strings", key: "feed_ids", label: "Several timetables", when: isTransit, wide: true, hint: "Searched as one network, in place of Timetable.", options: (context) => context.feeds.map((value) => ({ value, label: value })) },
    { kind: "text", key: "feed_set", label: "Feed set", when: isTransit, placeholder: "none", hint: "A saved feed set, in place of Timetable." },
    { kind: "select", key: "duplicates", label: "Runs in several feeds", when: (row) => isTransit(row) && (hasFeedIds(row) || hasFeedSet(row)), default: "merge", options: [{ value: "merge", label: "kept once" }, { value: "keep", label: "all kept" }] },
    { kind: "select", key: "realtime", label: "Live data", when: isTransit, default: "off", options: [{ value: "off", label: "schedule" }, { value: "auto", label: "live where there is" }, { value: "required", label: "live, required" }] },
    { kind: "custom", key: "edits", label: "Timetable edits", control: "edit_uses", when: isTransit, wide: true },
    { kind: "number", key: "fare.flat", label: "Fare per trip", min: 0, when: isTransit, placeholder: "0" },
    { kind: "number", key: "fare.per_boarding", label: "Fare per boarding", min: 0, when: isTransit, placeholder: "0" },
    positive("max_distance_m", "Longest distance", { unit: "m", placeholder: "unlimited", when: isStreet }),
    positive("value_of_time_per_hour", "Value of time per hour", { placeholder: "from the cost model", when: (row) => row.impedance === "generalized" }),
    { kind: "object", key: "cost_model", label: "Cost model", optional: true, folded: true, when: isStreet, fields: () => costModelSpecs, check: checkCostModel },
  ],
  check: (rows) => [...uniqueIssues(rows, "name", "name"), ...feedIssues(rows)],
};

const combine: Spec = {
  kind: "object",
  key: "combine",
  label: "Combining modes",
  folded: true,
  hint: "Which mode a demand point is taken to use when there are several.",
  fields: [
    {
      kind: "variant",
      key: "rule",
      label: "Rule",
      tag: "type",
      default: "best",
      options: [
        { value: "best", label: "the best mode for each pair", fields: [] },
        { value: "shares", label: "fixed shares per mode", fields: [{ kind: "pairs", key: "shares", label: "Share of demand per mode", nameLabel: "Mode", valueLabel: "Share" }] },
        { value: "logsum", label: "logsum over the modes", init: () => ({ scale: 600 }), fields: [positive("scale", "Scale", { unit: "s", required: true, hint: "A larger scale spreads demand more evenly over the modes." })] },
      ],
    },
    {
      kind: "table",
      key: "modes",
      label: "Weights per mode",
      noun: "mode weight",
      init: () => ({}),
      columns: [
        { kind: "select", key: "mode", label: "Mode", required: true, options: modeOptions },
        { kind: "number", key: "time_weight", label: "Time ×", min: 0, default: 1 },
        { kind: "number", key: "distance_weight", label: "s per m", min: 0, default: 0 },
        { kind: "number", key: "penalty_s", label: "Penalty", unit: "s", min: 0, default: 0 },
        positive("cutoff_s", "Longest trip", { unit: "s", placeholder: "the mode's" }),
      ],
    },
  ],
};

const coverage = (key: string): VariantSpec => ({
  kind: "variant",
  key,
  label: "Covered means",
  tag: "type",
  options: [
    { value: "impedance", label: "within a limit", init: () => ({ max: 600 }), fields: [positive("max", "Limit", { unit: "s", required: true, hint: "In the unit the modes measure: seconds for time." })] },
    {
      value: "modes",
      label: "within a limit per mode",
      init: () => ({ thresholds: [] }),
      fields: [
        {
          kind: "variant",
          key: "require",
          label: "By",
          tag: "type",
          default: "any",
          options: [
            { value: "any", label: "any of the modes", fields: [] },
            { value: "all", label: "all of the modes", fields: [] },
            { value: "at_least", label: "at least a number of modes", init: () => ({ count: 2 }), fields: [{ kind: "number", key: "count", label: "Modes", integer: true, min: 1, required: true }] },
          ],
        },
        {
          kind: "table",
          key: "thresholds",
          label: "Limits",
          noun: "limit",
          minRows: 1,
          init: () => ({ max_time_s: 600 }),
          columns: [
            { kind: "select", key: "mode", label: "Mode", required: true, options: modeOptions },
            positive("max_time_s", "Time", { unit: "s" }),
            positive("max_distance_m", "Distance", { unit: "m" }),
          ],
        },
      ],
    },
  ],
});

const decay = (key: string): VariantSpec => ({
  kind: "variant",
  key,
  label: "Use falls with travel",
  tag: "type",
  options: [
    { value: "linear", label: "in a straight line to zero", init: () => ({ cutoff: 1800 }), fields: [positive("cutoff", "Zero at", { unit: "s", required: true })] },
    { value: "exponential", label: "exponentially", init: () => ({ rate: 0.002 }), fields: [positive("rate", "Rate per second", { required: true }), positive("cutoff", "Zero beyond", { unit: "s", placeholder: "never" })] },
    { value: "power", label: "by a power", init: () => ({ exponent: 2 }), fields: [positive("exponent", "Exponent", { required: true }), { kind: "number", key: "min_impedance", label: "Shortest trip counted", unit: "s", min: 0, placeholder: "default" }, positive("cutoff", "Zero beyond", { unit: "s", placeholder: "never" })] },
    { value: "gaussian", label: "as a bell curve", init: () => ({ sigma: 600 }), fields: [positive("sigma", "Width", { unit: "s", required: true }), positive("cutoff", "Zero beyond", { unit: "s", placeholder: "never" })] },
    { value: "step", label: "all or nothing", init: () => ({ cutoff: 600 }), fields: [positive("cutoff", "Limit", { unit: "s", required: true })] },
  ],
});

const transform: VariantSpec = {
  kind: "variant",
  key: "transform",
  label: "Travel counts",
  tag: "type",
  default: "linear",
  options: [
    { value: "linear", label: "as it is", fields: [] },
    { value: "power", label: "raised to a power", init: () => ({ exponent: 2 }), fields: [positive("exponent", "Exponent", { required: true })] },
    { value: "exponential", label: "exponentially", init: () => ({ rate: 0.001 }), fields: [positive("rate", "Rate", { required: true })] },
  ],
};

const unserved: NumberSpec = positive("unserved_impedance", "Travel counted for unserved demand", { placeholder: "demand must be served", wide: true });

/** Each goal with exactly the parameters it has. */
const objective: VariantSpec = {
  kind: "variant",
  key: "objective",
  label: "Goal",
  tag: "type",
  options: [
    { value: "minimize_impedance", label: "Shortest total travel (p-median)", fields: [transform, unserved] },
    { value: "maximize_coverage", label: "Most demand within a limit", init: () => ({ coverage: { type: "impedance", max: 600 } }), fields: [coverage("coverage"), { kind: "numbers", key: "levels", label: "Value of the 1st, 2nd, … site that covers a point", placeholder: "only the first counts", wide: true }] },
    { value: "minimize_max_impedance", label: "Shortest worst-case travel (p-centre)", fields: [{ kind: "check", key: "weighted", label: "Weigh the worst case by demand", default: false }] },
    { value: "minimize_facilities", label: "Fewest sites that reach a target", init: () => ({ target: { type: "coverage", coverage: { type: "impedance", max: 600 }, share: 1 } }), fields: [
      {
        kind: "variant",
        key: "target",
        label: "Target",
        tag: "type",
        options: [
          { value: "coverage", label: "a share of demand covered", init: () => ({ coverage: { type: "impedance", max: 600 } }), fields: [coverage("coverage"), { kind: "number", key: "share", label: "Share of demand (0 to 1)", min: 0, max: 1, default: 1 }] },
          { value: "mean_impedance", label: "an average travel", init: () => ({ max: 600 }), fields: [positive("max", "Average at most", { unit: "s", required: true }), unserved] },
          { value: "market_share", label: "a market share", init: () => ({ share: 0.3, decay: { type: "exponential", rate: 0.002 } }), fields: [{ kind: "number", key: "share", label: "Share (0 to 1)", min: 0, max: 1, required: true }, decay("decay"), { kind: "number", key: "outside_utility", label: "Pull of not going at all", min: 0, default: 0 }] },
        ],
      },
    ] },
    { value: "maximize_attendance", label: "Most use, falling with travel", init: () => ({ decay: { type: "linear", cutoff: 1800 } }), fields: [decay("decay")] },
    { value: "maximize_market_share", label: "Largest share against competitors", init: () => ({ decay: { type: "exponential", rate: 0.002 } }), fields: [decay("decay"), { kind: "number", key: "outside_utility", label: "Pull of not going at all", min: 0, default: 0 }] },
    { value: "minimize_cost", label: "Lowest cost of sites and travel", fields: [{ kind: "number", key: "impedance_cost", label: "Cost per unit of travel", min: 0, default: 1 }, transform, unserved] },
  ],
};

const fixedCount = (problem: Obj) => getPath(problem, "objective.type") !== "minimize_facilities" && getPath(problem, "objective.type") !== "minimize_cost";

export const problemSpecs: Spec[] = [
  objective,
  { kind: "number", key: "facilities", label: "Sites to choose", integer: true, min: 1, when: fixedCount, placeholder: "by budget" },
  { kind: "number", key: "budget", label: "Budget for fixed costs", min: 0, placeholder: "none" },
  { kind: "check", key: "capacitated", label: "Respect site capacities", default: false },
  {
    kind: "object",
    key: "curve",
    label: "Trade-off curve",
    optional: true,
    folded: true,
    init: () => ({ min: 1, max: 5 }),
    hint: "Solves for every number of sites in a range and reports the goal for each.",
    fields: [
      { kind: "number", key: "min", label: "From sites", integer: true, min: 1, required: true },
      { kind: "number", key: "max", label: "To sites", integer: true, min: 1, required: true },
    ],
    check: (curve) => (typeof curve.min === "number" && typeof curve.max === "number" && curve.max < curve.min ? [{ path: "max", message: "Below the start of the range" }] : []),
  },
];

function checkProblem(problem: Obj): Issue[] {
  const type = getPath(problem, "objective.type");
  if (type === undefined) return [];
  const counted = type !== "minimize_facilities" && type !== "minimize_cost";
  if (counted && problem.facilities === undefined && problem.budget === undefined && problem.curve === undefined) return [{ path: "facilities", message: "Give the number of sites, or a budget" }];
  return [];
}

export const sitingSpecs: Spec[] = [
  demand,
  candidates,
  existing,
  { kind: "object", key: "problem", label: "Problem", fields: problemSpecs, check: checkProblem },
  modes,
  {
    kind: "select",
    key: "direction",
    label: "Direction",
    default: "to_facility",
    wide: true,
    options: [
      { value: "to_facility", label: "demand travels to the site" },
      { value: "from_facility", label: "the site travels to the demand" },
    ],
  },
  combine,
  {
    kind: "table",
    key: "scenarios",
    label: "Scenarios",
    noun: "scenario",
    hint: "The same sites judged under other demand or another goal, next to the main run.",
    init: (_, rows) => ({ name: freshId("scenario", rows, "name") }),
    columns: [
      { kind: "text", key: "name", label: "Name", required: true },
      { kind: "text", key: "weight_field", label: "Demand weights from column", placeholder: "the main weights", hint: "A column of the demand layer, or a field of the demand points." },
    ],
    detail: [{ kind: "object", key: "problem", label: "Another problem for this scenario", optional: true, init: () => ({ objective: { type: "minimize_impedance" }, facilities: 2 }), fields: problemSpecs, check: checkProblem }],
    check: (rows) => uniqueIssues(rows, "name", "name"),
  },
  {
    kind: "object",
    key: "options",
    label: "Search",
    folded: true,
    fields: [
      { kind: "number", key: "seed", label: "Seed", integer: true, min: 0, default: 0 },
      { kind: "number", key: "restarts", label: "Restarts", integer: true, min: 1, placeholder: "default" },
      { kind: "check", key: "exact", label: "Prove the optimum where the problem is small enough", default: false },
      { kind: "number", key: "exact_node_limit", label: "Most search nodes", integer: true, min: 1, placeholder: "default", when: (options) => options.exact === true },
    ],
  },
  { kind: "number", key: "snap_max_distance_m", label: "Snap distance", unit: "m", min: 1, placeholder: "default" },
  { kind: "text", key: "analysis_id", label: "Label of the run", placeholder: "none" },
];

export function checkSiting(request: Obj): Issue[] {
  const issues: Issue[] = [];
  const names = new Set((Array.isArray(request.modes) ? request.modes : []).filter(isObj).map((mode) => mode.name));
  const shares = getPath(request, "combine.rule.shares");
  if (isObj(shares)) for (const name of Object.keys(shares)) if (!names.has(name)) issues.push({ path: "combine.rule.shares", message: `There is no mode "${name}"` });
  return issues;
}

export function sitingLists(request: unknown): Record<string, { value: string; label: string }[]> {
  const modeRows = isObj(request) && Array.isArray(request.modes) ? request.modes.filter(isObj) : [];
  return { modes: modeRows.map((mode) => String(mode.name ?? "")).filter(Boolean).map((name) => ({ value: name, label: name })) };
}

export function emptySiting(profileId: string | null): Obj {
  const mode: Obj = { type: "street", name: "street", cutoff_s: 1800 };
  if (profileId) mode.profile_id = profileId;
  return { demand: { type: "points", points: [] }, candidates: { type: "demand" }, modes: [mode], problem: { objective: { type: "minimize_impedance" }, facilities: 2 } };
}
