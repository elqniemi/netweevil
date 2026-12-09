// The cost model of a request: rates per kilometre and per minute, a start
// fee, toll rates and zones. The form keeps the numbers as typed; the body
// has only the fields that are set.

/** The cost model as the form holds it. An empty object means no model. */
export interface CostModelForm {
  optimize?: string;
  start_fee?: number;
  per_km?: number;
  per_minute?: number;
  toll_per_km?: number;
  value_of_time_per_hour?: number;
  currency?: string;
  breakdown?: boolean;
  /** JSON text of the `zones` list. */
  zones?: string;
}

export const COST_OBJECTIVES = [
  { value: "fastest", label: "fastest route, report its money" },
  { value: "cheapest", label: "cheapest route" },
  { value: "generalized", label: "time cost plus money" },
];

const RATES = ["start_fee", "per_km", "per_minute", "toll_per_km"] as const;

function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

export function asCostModelForm(value: unknown): CostModelForm {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as CostModelForm) : {};
}

/** Whether the form has a rate or a zone, so that a model is sent. */
export function hasCostModel(value: unknown): boolean {
  const form = asCostModelForm(value);
  return RATES.some((key) => finite(form[key]) && form[key] !== 0) || !!form.zones?.trim();
}

/**
 * The `cost_model` of a request, or undefined when the form has no rate and
 * no zone. Throws when a value cannot be sent.
 */
export function costModelBody(value: unknown): Record<string, unknown> | undefined {
  const form = asCostModelForm(value);
  if (!hasCostModel(form)) return undefined;
  const out: Record<string, unknown> = {};
  const optimize = form.optimize ?? "fastest";
  if (optimize !== "fastest") out.optimize = optimize;
  for (const key of RATES) {
    const rate = form[key];
    if (!finite(rate) || rate === 0) continue;
    if (rate < 0) throw new Error(`Cost model: ${key.replace(/_/g, " ")} must not be negative`);
    out[key] = rate;
  }
  if (finite(form.value_of_time_per_hour)) {
    if (form.value_of_time_per_hour <= 0) throw new Error("Cost model: the value of time must be above 0");
    out.value_of_time_per_hour = form.value_of_time_per_hour;
  } else if (optimize === "generalized") {
    throw new Error("Cost model: set a value of time for the objective time cost plus money");
  }
  const currency = form.currency?.trim();
  if (currency) out.currency = currency;
  if (form.breakdown === true) out.breakdown = true;
  const zones = form.zones?.trim();
  if (zones) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(zones);
    } catch {
      throw new Error("Cost model: zones is not valid JSON");
    }
    if (!Array.isArray(parsed)) throw new Error("Cost model: zones must be a list");
    out.zones = parsed;
  }
  return out;
}
