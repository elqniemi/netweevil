// Readers of form values, shared by the request builders. A blank field is
// undefined, so that the builder leaves it out of the request.

export function num(form: Record<string, unknown>, key: string): number | undefined {
  const v = form[key];
  if (v === undefined || v === null || v === "") return undefined;
  const n = Number(v);
  return Number.isFinite(n) ? n : undefined;
}

export function str(form: Record<string, unknown>, key: string): string | undefined {
  const v = form[key];
  if (v === undefined || v === null) return undefined;
  const s = String(v).trim();
  return s === "" ? undefined : s;
}

export function bool(form: Record<string, unknown>, key: string): boolean {
  return form[key] === true || form[key] === "true";
}

/**
 * The document of a form field. Form editors store the document itself; text
 * comes from sessions saved before the editors. An empty document is nothing.
 */
export function parseJson(form: Record<string, unknown>, key: string): unknown {
  const stored = form[key];
  if (typeof stored === "object" && stored !== null) return Array.isArray(stored) ? (stored.length ? stored : undefined) : Object.keys(stored).length ? stored : undefined;
  const s = str(form, key);
  if (!s) return undefined;
  try {
    return JSON.parse(s);
  } catch {
    throw new Error(`${key} is not valid JSON`);
  }
}

/** A scenario overlay of the form: nothing when it names no road, and with an id when the form gave none. */
export function scenarioDocument(form: Record<string, unknown>, key: string): unknown {
  const value = parseJson(form, key);
  if (!value || typeof value !== "object" || Array.isArray(value)) return value;
  const record = value as Record<string, unknown>;
  if (Array.isArray(record.features) && record.features.length === 0) return undefined;
  if (!("features" in record) && Object.keys(record).every((name) => name === "id")) return undefined;
  return { id: "scenario", ...record };
}

export function list(form: Record<string, unknown>, key: string): string[] {
  const s = str(form, key);
  if (!s) return [];
  return s
    .split(",")
    .map((x) => x.trim())
    .filter(Boolean);
}

export function numberList(form: Record<string, unknown>, key: string): number[] {
  return list(form, key)
    .map(Number)
    .filter((n) => Number.isFinite(n));
}

export function round(v: number) {
  return Math.round(v * 1e6) / 1e6;
}
