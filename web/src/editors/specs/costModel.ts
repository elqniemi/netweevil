/** The form of a cost model (`CostModel` in docs/api/openapi.yaml). */

import { freshId, isObj, uniqueIssues, type Issue, type NumberSpec, type Obj, type Spec } from "../schema";

const MAX_RATE = 1e6;

function rate(key: string, label: string, hint?: string): NumberSpec {
  return { kind: "number", key, label, min: 0, max: MAX_RATE, default: 0, hint };
}

const ID = /^[A-Za-z0-9_-]+$/;

/** The one way a zone states its area, or what is wrong. */
export function zoneAreaProblem(zone: Obj): string | null {
  const given = [zone.polygon !== undefined, Array.isArray(zone.cells) && zone.cells.length > 0, zone.layer !== undefined, zone.surge !== undefined].filter(Boolean).length;
  if (given === 0) return "Draw the area on the map, load it from a file, or choose a cell layer";
  if (given > 1) return "The area is given in more than one way; keep one";
  if (zone.polygon !== undefined) {
    const outer = Array.isArray(zone.polygon) ? zone.polygon[0] : null;
    if (!Array.isArray(outer) || outer.length < 4) return "A polygon needs at least three corners";
  }
  if (isObj(zone.layer) && !zone.layer.layer_id) return "Choose the cell layer";
  if (isObj(zone.layer) && zone.layer.column && !zone.value_as) return "Choose what the values of the column are";
  return null;
}

const zoneFields: Spec[] = [
  { kind: "custom", key: "polygon", label: "Area", control: "zone_area", validate: zoneAreaProblem },
  {
    kind: "select",
    key: "value_as",
    label: "A value per cell is the zone's",
    emptyLabel: "not used",
    wide: true,
    when: (zone) => (Array.isArray(zone.cells) && zone.cells.length > 0) || zone.layer !== undefined || zone.surge !== undefined || zone.value_as !== undefined,
    options: [
      { value: "fare_factor", label: "fare factor" },
      { value: "cost_factor", label: "routing factor" },
      { value: "per_km", label: "money per km" },
      { value: "per_minute", label: "money per minute" },
      { value: "entry_charge", label: "entry charge" },
    ],
    hint: "With it, each cell's own value replaces that field of the zone.",
  },
];

export const costModelSpecs: Spec[] = [
  {
    kind: "select",
    key: "optimize",
    label: "Choose routes by",
    default: "fastest",
    wide: true,
    options: [
      { value: "fastest", label: "the profile's cost (time); money is only reported" },
      { value: "cheapest", label: "money" },
      { value: "generalized", label: "time and money, at the value of time" },
    ],
  },
  rate("start_fee", "Start fee", "Once per trip."),
  rate("per_km", "Per km"),
  rate("per_minute", "Per minute"),
  rate("toll_per_km", "Toll per km", "Added on toll roads."),
  { kind: "number", key: "value_of_time_per_hour", label: "Value of time per hour", min: 0, exclusiveMin: true, max: MAX_RATE, placeholder: "none", hint: "Money one hour of travel is worth." },
  { kind: "text", key: "currency", label: "Currency", placeholder: "EUR", hint: "A label; not converted." },
  { kind: "check", key: "breakdown", label: "Report money per part (distance, time, tolls, each zone)", default: false },
  {
    kind: "table",
    key: "zones",
    label: "Zones",
    noun: "zone",
    maxRows: 256,
    hint: "Areas with their own charges: a congestion charge, a low-emission zone, a fare zone.",
    init: (_, rows) => ({ id: freshId("zone", rows) }),
    columns: [
      { kind: "text", key: "id", label: "Id", required: true, pattern: ID, patternHint: "Letters, digits, _ and - only" },
      { ...rate("entry_charge", "Entry charge", "Due each time a route crosses into the zone."), aliases: ["charge", "entry"] },
      rate("per_km", "Per km", "Added to the model's rate inside the zone."),
      rate("per_minute", "Per minute", "Added to the model's rate inside the zone."),
      { kind: "number", key: "fare_factor", label: "Fare ×", min: 0.001, max: 1000, default: 1, hint: "Multiplies the model's per-km and per-minute money in the zone." },
      { kind: "number", key: "cost_factor", label: "Routing ×", min: 0.001, max: 1000, default: 1, hint: "Multiplies what routes are chosen by in the zone; above 1 routes avoid it. Reported time and money stay." },
    ],
    detail: zoneFields,
    check: (rows) => uniqueIssues(rows, "id", "id"),
  },
];

export function checkCostModel(model: Obj): Issue[] {
  const issues: Issue[] = [];
  if (model.optimize === "generalized" && model.value_of_time_per_hour === undefined) issues.push({ path: "value_of_time_per_hour", message: "Needed to weigh time against money" });
  return issues;
}

/** Whether the model would change or report anything. */
export function costModelIsEmpty(model: unknown): boolean {
  return !isObj(model) || Object.keys(model).length === 0;
}

/** One line for a folded cost model: "0.35 per km, 0.45 per min, 1 zone". */
export function describeCostModel(model: unknown): string {
  if (costModelIsEmpty(model)) return "none";
  const m = model as Obj;
  const unit = typeof m.currency === "string" && m.currency ? ` ${m.currency}` : "";
  const parts: string[] = [];
  if (typeof m.start_fee === "number" && m.start_fee) parts.push(`${m.start_fee}${unit} start`);
  if (typeof m.per_km === "number" && m.per_km) parts.push(`${m.per_km}${unit}/km`);
  if (typeof m.per_minute === "number" && m.per_minute) parts.push(`${m.per_minute}${unit}/min`);
  if (typeof m.toll_per_km === "number" && m.toll_per_km) parts.push(`${m.toll_per_km}${unit}/km toll`);
  const zones = Array.isArray(m.zones) ? m.zones.length : 0;
  if (zones) parts.push(`${zones} ${zones === 1 ? "zone" : "zones"}`);
  if (m.optimize === "cheapest") parts.push("cheapest route");
  if (m.optimize === "generalized") parts.push("time and money");
  return parts.length ? parts.join(", ") : "set";
}
