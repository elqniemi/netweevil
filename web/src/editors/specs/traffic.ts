/** The body of `POST /v1/traffic/live`: roads that are closed, slowed or cleared for a while. */

import { isObj, type Issue, type Obj, type Spec } from "../schema";

export const trafficUpdateSpecs: Spec[] = [
  {
    kind: "table",
    key: "updates",
    label: "Roads",
    noun: "road",
    hint: "Choose Map and click roads, or type OpenStreetMap way ids.",
    pick: { key: "feature_id" },
    minRows: 1,
    init: () => ({ closed: true, ttl_s: 1800 }),
    columns: [
      { kind: "number", key: "feature_id", label: "Way id", integer: true, min: 1, required: true, aliases: ["way_id", "way", "id"] },
      { kind: "check", key: "closed", label: "Closed", default: false },
      { kind: "number", key: "speed_kph", label: "Speed", unit: "km/h", min: 0, exclusiveMin: true, placeholder: "as usual", when: (row) => row.closed !== true && row.clear !== true, aliases: ["speed"] },
      {
        kind: "select",
        key: "direction",
        label: "Direction",
        emptyLabel: "both",
        options: [
          { value: "forward", label: "forward (along the way)" },
          { value: "backward", label: "backward" },
        ],
      },
      { kind: "number", key: "ttl_s", label: "Valid for", unit: "s", min: 0, exclusiveMin: true, placeholder: "until cleared", when: (row) => row.clear !== true, aliases: ["ttl", "valid"] },
      { kind: "check", key: "clear", label: "Clear", default: false, hint: "Removes the live entry of this road." },
    ],
  },
  { kind: "check", key: "replace", label: "Replace all live entries", default: false, hint: "Otherwise the rows are merged into the current live state." },
];

export function checkTraffic(form: Obj): Issue[] {
  const issues: Issue[] = [];
  const updates = Array.isArray(form.updates) ? form.updates : [];
  updates.forEach((row, index) => {
    if (!isObj(row)) return;
    const said = [row.closed === true, row.speed_kph !== undefined, row.clear === true].filter(Boolean).length;
    if (said === 0) issues.push({ path: `updates.${index}.speed_kph`, message: "Close the road, give a speed, or clear it" });
    if (row.clear === true && row.closed === true) issues.push({ path: `updates.${index}.clear`, message: "A road is either closed or cleared" });
  });
  return issues;
}
