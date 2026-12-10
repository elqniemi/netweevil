// The cost model of a request: rates per kilometre and per minute, a start
// fee, toll rates and zones. The form editor (`editors/specs/costModel.ts`)
// stores the document as the API takes it.

import { EDITORS, readDocument, validateDocument } from "../editors/defs";
import { describePath, isObj, type Obj } from "../editors/schema";

/**
 * The stored cost model as a document. Sessions saved before the form editor
 * kept the zones as JSON text; they are read once more here.
 */
export function costModelDocument(value: unknown): Obj | undefined {
  const { doc, error } = readDocument(value);
  if (error) throw new Error(`Cost model: not valid JSON (${error})`);
  if (!isObj(doc)) return undefined;
  let model = doc;
  if (typeof model.zones === "string") {
    const text = model.zones.trim();
    const { zones: _zones, ...rest } = model;
    if (!text) model = rest;
    else {
      try {
        model = { ...rest, zones: JSON.parse(text) as unknown };
      } catch {
        throw new Error("Cost model: zones is not valid JSON");
      }
    }
  }
  return Object.keys(model).length ? model : undefined;
}

const RATES = ["start_fee", "per_km", "per_minute", "toll_per_km"];

/** A model prices something when it has a rate or a zone; a currency or an objective alone does not. */
function prices(model: Obj): boolean {
  return RATES.some((key) => model[key] !== undefined && model[key] !== 0) || (Array.isArray(model.zones) && model.zones.length > 0);
}

/** Whether the form has a rate or a zone, so that a model is sent. */
export function hasCostModel(value: unknown): boolean {
  try {
    const model = costModelDocument(value);
    return model !== undefined && prices(model);
  } catch {
    return true;
  }
}

/** The first problem of a document in the words of its form: "Zones, row 2, Id: Needed". */
export function firstIssue(editor: keyof typeof EDITORS, doc: unknown): string | null {
  const def = EDITORS[editor];
  const issue = validateDocument(def, doc)[0];
  if (!issue) return null;
  const where = describePath(def.specs, issue.path);
  return where ? `${where}: ${issue.message}` : issue.message;
}

/**
 * The `cost_model` of a request, or undefined when the form has no rate and
 * no zone. Throws
 * when a value cannot be sent.
 */
export function costModelBody(value: unknown): Obj | undefined {
  const model = costModelDocument(value);
  if (!model || !prices(model)) return undefined;
  const issue = firstIssue("cost_model", model);
  if (issue) throw new Error(`Cost model: ${issue}`);
  return model;
}
