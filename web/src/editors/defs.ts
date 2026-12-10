/**
 * The documents that have a form: which fields, which rules across fields,
 * and how the form's object relates to the document (a list is edited as
 * `{items: [...]}`).
 */

import { EMPTY_CONTEXT, isObj, validate, type EditorContext, type Issue, type Obj, type Option, type Spec } from "./schema";
import { checkCostModel, costModelSpecs } from "./specs/costModel";
import { checkSiting, sitingLists, sitingSpecs } from "./specs/siting";
import { attributeFilterSpecs, avoidSpecs, constraintsSpecs, overlaysSpecs, paretoSpecs, profileOverrideSpecs, profileOverridesFromForm, profileOverridesToForm, rankingSpecs, scenarioSpecs } from "./specs/small";
import { checkVrp, vrpLists, vrpSpecs } from "./specs/vrp";
import { checkTraffic, trafficUpdateSpecs } from "./specs/traffic";
import { vrpInstanceSpecs } from "./specs/vrpInstance";
import { checkGtfsScenario, gtfsScenarioFromForm, gtfsScenarioSpecs, gtfsScenarioToForm } from "./specs/gtfsScenario";

export type EditorId = "cost_model" | "vrp" | "siting" | "scenario" | "avoid" | "overlays" | "constraints" | "pareto" | "attribute_filters" | "ranking" | "profile_overrides" | "vrp_instance" | "traffic_updates" | "gtfs_scenario";

export interface EditorDef {
  id: EditorId;
  specs: Spec[];
  /** The document is a list (or a plain map) edited under this key of the form's object. */
  wrap?: string;
  check?: (form: Obj) => Issue[];
  lists?: (doc: unknown) => Record<string, Option[]>;
  toForm?: (doc: unknown) => Obj;
  fromForm?: (form: Obj) => unknown;
}

export const EDITORS: Record<EditorId, EditorDef> = {
  cost_model: { id: "cost_model", specs: costModelSpecs, check: checkCostModel },
  vrp: { id: "vrp", specs: vrpSpecs, check: checkVrp, lists: vrpLists },
  vrp_instance: { id: "vrp_instance", specs: vrpInstanceSpecs },
  traffic_updates: { id: "traffic_updates", specs: trafficUpdateSpecs, check: checkTraffic },
  gtfs_scenario: { id: "gtfs_scenario", specs: gtfsScenarioSpecs, check: checkGtfsScenario, toForm: gtfsScenarioToForm, fromForm: gtfsScenarioFromForm },
  siting: { id: "siting", specs: sitingSpecs, check: checkSiting, lists: sitingLists },
  scenario: { id: "scenario", specs: scenarioSpecs },
  avoid: { id: "avoid", specs: avoidSpecs },
  overlays: { id: "overlays", specs: overlaysSpecs, wrap: "items" },
  constraints: { id: "constraints", specs: constraintsSpecs, wrap: "items" },
  pareto: { id: "pareto", specs: paretoSpecs },
  attribute_filters: { id: "attribute_filters", specs: attributeFilterSpecs, wrap: "items" },
  ranking: { id: "ranking", specs: rankingSpecs, wrap: "items" },
  profile_overrides: { id: "profile_overrides", specs: profileOverrideSpecs, toForm: profileOverridesToForm, fromForm: profileOverridesFromForm },
};

/** The object the form edits for a document. */
export function toForm(def: EditorDef, doc: unknown): Obj {
  if (def.toForm) return def.toForm(doc);
  if (def.wrap) return doc === undefined || doc === null ? {} : { [def.wrap]: doc };
  return isObj(doc) ? doc : {};
}

/** The document of a form's object; `undefined` when nothing is set. */
export function fromForm(def: EditorDef, form: Obj): unknown {
  const doc = def.fromForm ? def.fromForm(form) : def.wrap ? form[def.wrap] : form;
  if (doc === undefined || doc === null) return undefined;
  if (Array.isArray(doc)) return doc.length ? doc : undefined;
  return isObj(doc) && Object.keys(doc).length === 0 ? undefined : doc;
}

/**
 * The document of a stored form value. Values written by earlier versions of
 * the app, and by shared links, are JSON text.
 */
export function readDocument(value: unknown): { doc: unknown; error: string | null } {
  if (value === undefined || value === null) return { doc: undefined, error: null };
  if (typeof value !== "string") return { doc: value, error: null };
  if (value.trim() === "") return { doc: undefined, error: null };
  try {
    return { doc: JSON.parse(value), error: null };
  } catch (error) {
    return { doc: undefined, error: (error as Error).message };
  }
}

/** Every problem of a document, with paths in the form's object. */
export function validateDocument(def: EditorDef, doc: unknown, context: EditorContext = EMPTY_CONTEXT): Issue[] {
  if (doc === undefined) return [];
  if (def.wrap ? false : !isObj(doc)) return [{ path: "", message: "Must be a JSON object" }];
  const form = toForm(def, doc);
  const withLists = def.lists ? { ...context, lists: def.lists(doc) } : context;
  return [...validate(def.specs, form, withLists), ...(def.check?.(form) ?? [])];
}

/** The context a document's own lists are added to. */
export function contextFor(def: EditorDef, doc: unknown, context: EditorContext): EditorContext {
  return def.lists ? { ...context, lists: def.lists(doc) } : context;
}
