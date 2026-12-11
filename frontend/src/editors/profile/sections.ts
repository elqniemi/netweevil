/**
 * The sections of the profile form. The first ones are always shown; the
 * others are additions that a profile may have, each with a sentence on
 * what it does. Together they name every key of the profile schema
 * (`crates/profile/src/schema.rs`); a test compares the two.
 */

import { isObj, type NumberSpec, type Obj, type Option, type SelectSpec, type Spec, type TextSpec } from "../schema";

export const MODES: Option[] = [
  { value: "car", label: "Car" },
  { value: "bicycle", label: "Bicycle" },
  { value: "foot", label: "Walking" },
  { value: "bus", label: "Bus" },
  { value: "hgv", label: "Truck (HGV)" },
  { value: "taxi", label: "Taxi" },
  { value: "motorcycle", label: "Motorcycle" },
  { value: "moped", label: "Moped" },
];

/** What a class table shows for a class without a speed rule: the engine's speed for it (`default_speed_kph`). */
export interface ClassRow {
  value: string;
  label: string;
  speed?: number;
}

export const ROAD_CLASSES: ClassRow[] = [
  { value: "motorway", label: "Motorway", speed: 110 },
  { value: "motorway_link", label: "Motorway ramp", speed: 110 },
  { value: "trunk", label: "Trunk road", speed: 90 },
  { value: "trunk_link", label: "Trunk ramp", speed: 90 },
  { value: "primary", label: "Primary road", speed: 70 },
  { value: "primary_link", label: "Primary link", speed: 70 },
  { value: "secondary", label: "Secondary road", speed: 60 },
  { value: "secondary_link", label: "Secondary link", speed: 60 },
  { value: "tertiary", label: "Tertiary road", speed: 50 },
  { value: "tertiary_link", label: "Tertiary link", speed: 50 },
  { value: "residential", label: "Residential street", speed: 30 },
  { value: "unclassified", label: "Minor road", speed: 30 },
  { value: "living_street", label: "Living street", speed: 30 },
  { value: "service", label: "Service road", speed: 20 },
  { value: "busway", label: "Busway", speed: 20 },
  { value: "track", label: "Track", speed: 15 },
  { value: "path", label: "Path", speed: 5 },
  { value: "cycleway", label: "Cycle path", speed: 5 },
  { value: "footway", label: "Footway", speed: 5 },
  { value: "pedestrian", label: "Pedestrian street", speed: 5 },
  { value: "steps", label: "Steps", speed: 5 },
  { value: "bridleway", label: "Bridleway", speed: 5 },
];

export const SURFACES: ClassRow[] = [
  { value: "asphalt", label: "Asphalt" },
  { value: "paved", label: "Paved, concrete" },
  { value: "gravel", label: "Gravel" },
  { value: "cobblestone", label: "Cobblestone, sett" },
  { value: "ground", label: "Ground, grass, mud" },
  { value: "dirt", label: "Dirt, compacted" },
  { value: "sand", label: "Sand" },
];

export const SMOOTHNESS: ClassRow[] = [
  { value: "excellent", label: "Excellent" },
  { value: "good", label: "Good" },
  { value: "intermediate", label: "Intermediate" },
  { value: "bad", label: "Bad" },
  { value: "very_bad", label: "Very bad" },
  { value: "horrible", label: "Horrible" },
  { value: "very_horrible", label: "Very horrible" },
  { value: "impassable", label: "Impassable" },
];

export const TOLLS: ClassRow[] = [{ value: "yes", label: "Toll roads" }];

/** Keys every dataset can match, with the values they take. */
export const BUILT_IN_KEYS: { key: string; values: string[] }[] = [
  { key: "highway", values: ROAD_CLASSES.map((row) => row.value) },
  { key: "road_class", values: ["motorway", "trunk", "primary", "secondary", "tertiary", "residential", "service", "track", "path"] },
  { key: "surface", values: SURFACES.map((row) => row.value) },
  { key: "smoothness", values: SMOOTHNESS.map((row) => row.value) },
  { key: "toll", values: ["yes", "no"] },
  { key: "route", values: ["ferry"] },
  { key: "country", values: [] },
  { key: "state", values: [] },
];

export interface Section {
  id: string;
  title: string;
  /** What the section does, in a sentence. */
  text: string;
  /** The key of the document the section's fields are under. */
  base: string;
  /** The keys under `base` that belong to the section. */
  keys: string[];
  specs: Spec[];
  /** Offered under "Add to this profile" until the profile has it. */
  addition?: boolean;
  /** What adding writes. */
  init?: (mode: string) => Obj;
  /** The section does something only for these modes. */
  modes?: string[];
}

const seconds = (key: string, label: string, hint?: string, value = 0): NumberSpec => ({ kind: "number", key, label, unit: "s", min: 0, default: value, hint });
const factor = (key: string, label: string, value: number, hint?: string): NumberSpec => ({ kind: "number", key, label, min: 0, exclusiveMin: true, default: value, hint });
const speed = (key: string, label: string, value: number, hint?: string): NumberSpec => ({ kind: "number", key, label, unit: "m/s", min: 0, exclusiveMin: true, default: value, hint });
const preference = (key: string, label: string): NumberSpec => ({ kind: "number", key, label, default: 0.5 });
const size = (key: string, label: string, unit: string): NumberSpec => ({ kind: "number", key, label, unit, min: 0, exclusiveMin: true, placeholder: "not checked" });
const check = (key: string, label: string, value = false, hint?: string): Spec => ({ kind: "check", key, label, default: value, hint });

const tobler: Spec[] = [
  factor("exponent", "Steepness of the response", 3.5, "Higher values slow down more on slopes."),
  { kind: "number", key: "optimal_gradient", label: "Fastest downhill grade", default: 0.05, hint: "Rise over run: 0.05 is 5 % downhill." },
  factor("min_speed_factor", "Lowest speed factor", 0.1),
  factor("max_speed_factor", "Highest speed factor", 2),
];

const piecewise: Spec[] = [
  {
    kind: "table",
    key: "points",
    label: "Speed by grade",
    noun: "point",
    minRows: 1,
    hint: "Grades in rising order; speeds between two points are interpolated.",
    init: (index, rows) => ({ gradient: index === 0 ? 0 : Math.round((Number(rows[rows.length - 1]?.gradient ?? 0) + 0.05) * 100) / 100, speed_factor: 1 }),
    columns: [
      { kind: "number", key: "gradient", label: "Grade (rise over run)", required: true, hint: "0.10 is 10 % uphill, -0.10 is 10 % downhill." },
      { kind: "number", key: "speed_factor", label: "Speed ×", min: 0, exclusiveMin: true, required: true },
    ],
    check: (rows) => rows.flatMap((row, index) => (index > 0 && typeof row.gradient === "number" && typeof rows[index - 1].gradient === "number" && row.gradient <= (rows[index - 1].gradient as number) ? [{ path: `${index}.gradient`, message: "Must be higher than the row above" }] : [])),
  },
];

/** The traversal models of a facility class, by `kind`. */
export const FACILITY_KINDS: { value: string; label: string; fields: Spec[] }[] = [
  {
    value: "stairs",
    label: "Stairs",
    fields: [
      speed("vertical_speed_mps", "Climbing speed", 0.35, "Height per second, up and down."),
      seconds("boarding_penalty_s", "Time added per flight"),
      { kind: "number", key: "burden_per_vertical_m", label: "Burden per metre of height", min: 0, default: 0, hint: "Counted in the component below." },
      { kind: "text", key: "burden_component", label: "Component of the burden", default: "stair_burden" },
    ],
  },
  { value: "escalator", label: "Escalator", fields: [speed("conveyor_speed_mps", "Belt speed", 0.5), { ...speed("walking_speed_mps", "Walking speed on it", 0), exclusiveMin: false }, seconds("boarding_penalty_s", "Time added per ride")] },
  {
    value: "lift",
    label: "Lift",
    fields: [seconds("wait_s", "Wait per ride"), speed("vertical_speed_mps", "Speed", 1.5), { kind: "text", key: "wait_component", label: "Component of the wait", default: "lift_wait" }],
  },
  { value: "travelator", label: "Moving walkway", fields: [speed("conveyor_speed_mps", "Belt speed", 0.75), { ...speed("walking_speed_mps", "Walking speed on it", 0), exclusiveMin: false }, seconds("boarding_penalty_s", "Time added per ride")] },
  { value: "ramp", label: "Ramp", fields: [factor("speed_factor", "Speed ×", 0.8), seconds("boarding_penalty_s", "Time added per ramp")] },
];

const mode: SelectSpec = { kind: "select", key: "mode", label: "Travel mode", options: MODES, required: true, hint: "Decides which roads the map data allows." };
const label: TextSpec = { kind: "text", key: "label", label: "Name", required: true };

export const SECTIONS: Section[] = [
  {
    id: "basics",
    title: "Name and mode",
    text: "",
    base: "profile",
    keys: ["id", "label", "mode", "defaults_pack", "extends"],
    specs: [
      label,
      { kind: "text", key: "id", label: "Id", required: true, pattern: /^[A-Za-z0-9_.-]+$/, patternHint: "Letters, digits, _, . and - only", hint: "The name requests and the file use." },
      mode,
      { kind: "text", key: "defaults_pack", label: "Defaults label", required: true, hint: "Recorded with results; it changes nothing." },
      { kind: "text", key: "extends", label: "Based on", hint: "Recorded with results; it changes nothing." },
    ],
  },
  {
    id: "cost",
    title: "What the best route is",
    text: "A route minimises travel time × time weight + metres × distance weight, plus the penalties and preferences below.",
    base: "cost",
    keys: ["objective", "distance_weight", "time_weight"],
    specs: [
      { kind: "number", key: "time_weight", label: "Time weight", min: 0, default: 1, hint: "Per second of travel." },
      { kind: "number", key: "distance_weight", label: "Distance weight", min: 0, default: 0, hint: "Per metre. 0.05 makes a kilometre weigh as 50 seconds." },
      {
        kind: "select",
        key: "objective",
        label: "Objective label",
        default: "fastest",
        options: [
          { value: "fastest", label: "fastest" },
          { value: "shortest", label: "shortest" },
          { value: "generalized", label: "generalized cost" },
        ],
        hint: "Recorded with results. The two weights decide the route.",
      },
    ],
  },
  { id: "roads", title: "Roads", text: "Speed per road class. An empty speed uses the grey one. Clear the first box to keep the profile off a class.", base: "", keys: ["speed_rules", "exclude_rules", "factors"], specs: [] },
  {
    id: "limits",
    title: "Posted speed limits",
    text: "How the speed limits in the map data combine with the speeds above. Walking and cycling do not use them.",
    base: "speeds",
    keys: ["posted_limits"],
    modes: ["car", "bus", "hgv", "taxi", "motorcycle", "moped"],
    specs: [
      {
        kind: "select",
        key: "posted_limits",
        label: "Posted limit",
        default: "cap",
        wide: true,
        options: [
          { value: "cap", label: "never faster than the limit" },
          { value: "prefer", label: "drive the limit where there is one" },
          { value: "ignore", label: "ignore limits" },
        ],
      },
    ],
  },
  { id: "surfaces", title: "Surfaces, smoothness and tolls", text: "The speed of a road is multiplied by the factor of its surface and of its smoothness. 0.7 is 30 % slower.", base: "", keys: ["speed_rules", "exclude_rules", "factors"], specs: [] },
  { id: "rules", title: "Special rules", text: "Rules with several conditions or on other attributes, such as gravel tracks or one country.", base: "", keys: ["speed_rules", "exclude_rules", "factors"], specs: [] },
  {
    id: "turns",
    title: "Turns and signals",
    text: "Seconds added to the cost of turning, of passing traffic signals and of entering roundabouts.",
    base: "turns",
    keys: ["left_penalty_s", "right_penalty_s", "uturn_penalty_s", "traffic_signal_penalty_s", "roundabout_entry_penalty_s"],
    addition: true,
    init: () => ({ left_penalty_s: 4, right_penalty_s: 1, uturn_penalty_s: 25, traffic_signal_penalty_s: 6, roundabout_entry_penalty_s: 2 }),
    specs: [seconds("left_penalty_s", "Left turn"), seconds("right_penalty_s", "Right turn"), seconds("uturn_penalty_s", "U-turn"), seconds("traffic_signal_penalty_s", "Traffic signal"), seconds("roundabout_entry_penalty_s", "Roundabout entry")],
  },
  {
    id: "preferences",
    title: "Road preferences",
    text: "Makes routes favour or avoid main roads, toll roads and tracks, and keeps through traffic out of access-only streets.",
    base: "preferences",
    keys: ["use_highways", "use_tolls", "use_tracks", "service_penalty_s", "destination_only_penalty_s"],
    addition: true,
    init: () => ({ use_highways: 0.8 }),
    specs: [
      { ...preference("use_highways", "Main roads"), hint: "0 avoids, 0.5 is neutral, 1 favours. Motorway, trunk and primary." },
      { ...preference("use_tolls", "Toll roads"), hint: "The same scale." },
      { ...preference("use_tracks", "Tracks"), hint: "The same scale." },
      seconds("service_penalty_s", "Each service road segment", "Added to the cost, not to the time."),
      seconds("destination_only_penalty_s", "Entering an access-only street", "Streets for residents, customers or deliveries.", 600),
    ],
  },
  {
    id: "ferry",
    title: "Ferries",
    text: "Whether routes take ferries, what boarding costs, and how long a crossing without a known duration takes.",
    base: "ferry",
    keys: ["allow", "use_ferry", "boarding_cost_s", "infer_duration_when_missing", "default_speed_kph"],
    addition: true,
    init: () => ({ boarding_cost_s: 300, infer_duration_when_missing: true }),
    specs: [
      check("allow", "Use ferries", true),
      check("infer_duration_when_missing", "Estimate the duration when the map data has none", false, "Without it such ferries are not used."),
      { ...preference("use_ferry", "Preference"), hint: "0 avoids, 0.5 is neutral, 1 favours." },
      seconds("boarding_cost_s", "Boarding time"),
      { kind: "number", key: "default_speed_kph", label: "Speed for the estimate", unit: "km/h", default: 20 },
    ],
  },
  {
    id: "direction",
    title: "One-way streets",
    text: "Lets pedestrians or cyclists go against one-way streets for cars.",
    base: "direction",
    keys: ["ignore_plain_oneway_for_foot", "allow_bicycle_contraflow_on_roads"],
    addition: true,
    modes: ["foot", "bicycle"],
    init: (travel) => (travel === "bicycle" ? { allow_bicycle_contraflow_on_roads: true } : { ignore_plain_oneway_for_foot: true }),
    specs: [check("ignore_plain_oneway_for_foot", "Walk both ways in one-way streets", false, "Walking profiles only."), check("allow_bicycle_contraflow_on_roads", "Cycle against one-way streets", false, "Bicycle profiles only.")],
  },
  {
    id: "vehicle",
    title: "Vehicle size and load",
    text: "Keeps the vehicle off roads with a lower height, width, length, weight or axle limit, and off roads closed to its load.",
    base: "vehicle",
    keys: ["height_m", "width_m", "length_m", "weight_t", "axle_load_t", "hazmat", "hazmat_water", "adr_tunnel_code", "trailers"],
    addition: true,
    init: (travel) => (travel === "hgv" ? { height_m: 4, width_m: 2.55, length_m: 16.5, weight_t: 40, axle_load_t: 11.5, trailers: 1 } : travel === "bus" ? { height_m: 3.2, width_m: 2.55, length_m: 12, weight_t: 19 } : { height_m: 2.2 }),
    specs: [
      size("height_m", "Height", "m"),
      size("width_m", "Width", "m"),
      size("length_m", "Length", "m"),
      size("weight_t", "Total weight", "t"),
      size("axle_load_t", "Heaviest axle", "t"),
      { kind: "number", key: "trailers", label: "Trailers", min: 0, max: 255, integer: true, placeholder: "not checked" },
      {
        kind: "select",
        key: "adr_tunnel_code",
        label: "ADR tunnel code",
        emptyLabel: "none",
        options: ["B", "C", "D", "E"].map((value) => ({ value, label: value })),
        hint: "Implies dangerous goods.",
      },
      check("hazmat", "Carries dangerous goods"),
      check("hazmat_water", "Carries goods that pollute water"),
    ],
  },
  {
    id: "grade",
    title: "Steepest grade",
    text: "Leaves out roads steeper than a limit. Needs a street network imported with elevation; without it nothing is left out.",
    base: "preferences",
    keys: ["max_grade"],
    addition: true,
    init: () => ({ max_grade: 0.08 }),
    specs: [{ kind: "custom", key: "max_grade", label: "Steepest grade", control: "max_grade" }],
  },
  {
    id: "slope",
    title: "Speed on slopes",
    text: "Changes the speed with the grade of the road, uphill and downhill. Made for walking. Needs elevation in the street network.",
    base: "",
    keys: ["slope_model"],
    addition: true,
    init: () => ({ slope_model: { kind: "tobler" } }),
    specs: [
      {
        kind: "variant",
        key: "slope_model",
        label: "Model",
        tag: "kind",
        options: [
          { value: "tobler", label: "Tobler's hiking function", fields: tobler },
          { value: "piecewise", label: "own table of grades and speeds", fields: piecewise, init: () => ({ points: [{ gradient: -0.1, speed_factor: 0.9 }, { gradient: 0, speed_factor: 1 }, { gradient: 0.1, speed_factor: 0.7 }] }) },
        ],
      },
    ],
  },
  {
    id: "borders",
    title: "Country borders",
    text: "Avoids border crossings, or adds time and cost to each. Needs a street network imported with admin boundaries.",
    base: "preferences",
    keys: ["avoid_border_crossings", "border_crossing_penalty_s", "border_crossing_time_s"],
    addition: true,
    init: () => ({ border_crossing_time_s: 600 }),
    specs: [check("avoid_border_crossings", "Never cross a border"), seconds("border_crossing_time_s", "Time per crossing", "Added to the travel time."), seconds("border_crossing_penalty_s", "Extra cost per crossing", "Added to the cost only.")],
  },
  {
    id: "facilities",
    title: "Stairs, lifts and escalators",
    text: "Own travel times for stairs, lifts, escalators, moving walkways and ramps in pedestrian networks with several levels.",
    base: "facilities",
    keys: ["attribute", "classes"],
    addition: true,
    init: () => ({ classes: { stairs: { kind: "stairs" } } }),
    specs: [
      { kind: "text", key: "attribute", label: "Attribute that names the kind", default: "feature_type", wide: true, hint: "Each class below is a value of this attribute." },
      { kind: "custom", key: "classes", label: "Classes", control: "facility_classes" },
    ],
  },
  {
    id: "components",
    title: "Cost components",
    text: "Counts a quantity along the route, such as metres climbed or uncovered time, reports it, and adds it to the cost with a weight.",
    base: "",
    keys: ["components"],
    addition: true,
    init: () => ({ components: { ascent_m: { expression: "ascent", weight: 1 } } }),
    specs: [{ kind: "custom", key: "components", label: "Components", control: "components" }],
  },
  {
    id: "temporal",
    title: "Waiting",
    text: "Lets a route with a departure time wait where a road is closed for now, instead of going round it.",
    base: "temporal",
    keys: ["allow_wait", "max_wait_s"],
    addition: true,
    init: () => ({ allow_wait: true }),
    specs: [check("allow_wait", "Wait for closed roads to open"), seconds("max_wait_s", "Longest wait", undefined, 3600)],
  },
  {
    id: "returns",
    title: "Results by default",
    text: "What a route reports when the request does not say. The analyses here send their own choice.",
    base: "returns",
    keys: ["geometry", "segment_rows", "road_type_breakdown", "surface_breakdown", "penalty_breakdown", "explain_cost_derivation", "admin_areas", "elevation"],
    addition: true,
    init: () => ({ geometry: "full" }),
    specs: [
      {
        kind: "select",
        key: "geometry",
        label: "Line on the map",
        default: "none",
        options: [
          { value: "none", label: "none" },
          { value: "full", label: "one line" },
          { value: "segments", label: "a line per road segment" },
        ],
      },
      { kind: "custom", key: "road_type_breakdown", label: "By road class", control: "road_breakdown" },
      { kind: "custom", key: "surface_breakdown", label: "By surface", control: "surface_breakdown" },
      check("segment_rows", "A row per road segment"),
      check("penalty_breakdown", "Penalties by kind"),
      check("explain_cost_derivation", "How the cost was made up"),
      check("admin_areas", "Countries, states and time zones"),
      check("elevation", "Elevation profile"),
    ],
  },
];

/** The object a section's fields read and write. */
export function sectionValue(section: Section, form: Obj): Obj {
  if (section.base === "") return form;
  const value = form[section.base];
  return isObj(value) ? value : {};
}

/** Whether the document has anything of an addition. */
export function hasSection(section: Section, document: Obj): boolean {
  const value = sectionValue(section, document);
  return section.keys.some((key) => value[key] !== undefined && value[key] !== null);
}

export function addSection(section: Section, form: Obj, mode: string): Obj {
  const value = { ...sectionValue(section, form), ...(section.init?.(mode) ?? {}) };
  return section.base === "" ? value : { ...form, [section.base]: value };
}

export function removeSection(section: Section, form: Obj): Obj {
  const value = { ...sectionValue(section, form) };
  for (const key of section.keys) delete value[key];
  if (section.base === "") return value;
  const next: Obj = { ...form, [section.base]: value };
  // Without the section the engine estimates ferry durations.
  if (section.id === "ferry") next.ferry = { infer_duration_when_missing: true };
  else if (!Object.keys(value).length) delete next[section.base];
  return next;
}

/** Whether a problem at `path` belongs to the section. */
export function sectionHas(section: Section, path: string): boolean {
  const own = (key: string) => {
    const full = section.base === "" ? key : `${section.base}.${key}`;
    return path === full || path.startsWith(`${full}.`);
  };
  return section.keys.some(own);
}
