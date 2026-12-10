/**
 * A VRPLIB or Solomon problem file as a form. The rows are the vehicle types
 * and clients of the file, in its order; the engine applies the values to
 * the parsed problem by row. Positions are in the file's own units and the
 * distances are those the file defines, so there is nothing to place on the
 * map.
 */

import type { Spec } from "../schema";

export const vrpInstanceSpecs: Spec[] = [
  {
    kind: "table",
    key: "vehicle_types",
    label: "Vehicles",
    noun: "vehicle type",
    fixedRows: true,
    init: () => ({}),
    columns: [
      { kind: "number", key: "count", label: "Count", integer: true, min: 1, required: true },
      { kind: "number", key: "capacity", label: "Capacity", min: 0, placeholder: "unlimited" },
    ],
  },
  {
    kind: "table",
    key: "clients",
    label: "Clients",
    noun: "client",
    fixedRows: true,
    init: () => ({}),
    columns: [
      { kind: "number", key: "amount", label: "Amount", min: 0, placeholder: "0" },
      { kind: "number", key: "service_s", label: "Service", min: 0, placeholder: "0", hint: "In the time unit of the file." },
      { kind: "number", key: "earliest_s", label: "From", min: 0, placeholder: "any" },
      { kind: "number", key: "latest_s", label: "Until", min: 0, placeholder: "any" },
    ],
  },
  {
    kind: "select",
    key: "rounding",
    label: "Distances",
    default: "exact",
    wide: true,
    options: [
      { value: "exact", label: "exact" },
      { value: "nearest", label: "rounded to whole units (CVRPLIB X instances)" },
      { value: "one_decimal", label: "cut to one decimal (Solomon, Gehring-Homberger)" },
      { value: "three_decimals", label: "rounded to three decimals" },
    ],
  },
  {
    kind: "object",
    key: "options",
    label: "Search",
    fields: [
      { kind: "number", key: "time_limit_s", label: "Search time", unit: "s", min: 0, exclusiveMin: true, placeholder: "by iterations" },
      { kind: "number", key: "seed", label: "Seed", integer: true, min: 0, default: 0 },
      { kind: "number", key: "max_iterations", label: "Most iterations", integer: true, min: 1, placeholder: "by time" },
    ],
  },
];
