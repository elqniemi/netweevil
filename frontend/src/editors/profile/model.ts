/**
 * What the profile form edits: the profile document as it is in the YAML,
 * with the few places made plain where leaving a key out means something
 * that depends on other keys. Nothing here draws anything.
 */

import { isObj, setPath, type Issue, type Obj } from "../schema";

/**
 * The form's view of a document. Sections written as null are absent. A
 * `ferry` section without `infer_duration_when_missing` turns the estimate
 * off, while a profile without the section has it on; the form always shows
 * the value that counts.
 */
export function toForm(value: Obj): Obj {
  const form: Obj = {};
  for (const [key, entry] of Object.entries(value)) if (entry !== null && entry !== undefined) form[key] = entry;
  if (form.ferry === undefined) form.ferry = { infer_duration_when_missing: true };
  return form;
}

/** The document after the form changed from `before` to `after`. What the form did not change stays as written. */
export function fromForm(value: Obj, before: Obj, after: Obj): Obj {
  const next: Obj = { ...value };
  for (const key of new Set([...Object.keys(before), ...Object.keys(after)])) {
    if (JSON.stringify(before[key]) === JSON.stringify(after[key])) continue;
    if (key === "ferry") {
      const { infer_duration_when_missing: infer = false, ...rest } = isObj(after.ferry) ? after.ferry : {};
      const left = Object.keys(rest).length > 0;
      const written = isObj(value.ferry) && !("infer_duration_when_missing" in value.ferry);
      if (infer === true && !left) delete next.ferry;
      else next.ferry = infer === false && written && left ? rest : { ...rest, infer_duration_when_missing: infer };
    } else if (after[key] === undefined) delete next[key];
    else next[key] = after[key];
  }
  return next;
}

/** `speed_rules[0].speed_kph` as the form writes paths: `speed_rules.0.speed_kph`. */
export function formPath(path: string): string {
  return path.replace(/\[(\d+)\]/g, ".$1").replace(/^\./, "");
}

export interface EngineIssue {
  severity: "error" | "warning";
  path: string;
  message: string;
  line?: number;
  column?: number;
}

export interface ProfileProblem extends Issue {
  severity: "error" | "warning";
  line?: number;
}

/** The form's own findings and the engine's, one per place; the form's words win because they are there at once. */
export function mergeIssues(own: Issue[], engine: EngineIssue[]): ProfileProblem[] {
  const out: ProfileProblem[] = own.map((issue) => ({ ...issue, severity: "error" }));
  const seen = new Set(out.map((issue) => issue.path));
  for (const issue of engine) {
    const path = formPath(issue.path);
    if (path !== "" && seen.has(path)) continue;
    seen.add(path);
    out.push({ path, message: issue.message, severity: issue.severity, line: issue.line });
  }
  return out;
}

// --- Rules ---------------------------------------------------------------------

export type RuleList = "speed_rules" | "exclude_rules" | "factors";

export function matchOf(rule: unknown): Obj {
  return isObj(rule) && isObj(rule.match) ? rule.match : {};
}

export function rulesOf(form: Obj, list: RuleList): Obj[] {
  const rules = form[list];
  return Array.isArray(rules) ? rules.map((rule) => (isObj(rule) ? rule : {})) : [];
}

const equal = (a: unknown, b: string) => typeof a === "string" && a.toLowerCase() === b.toLowerCase();

/** Whether the rule is about one value of one key and nothing else: a cell of the class tables. */
export function isSimple(rule: unknown, key: string, value?: string): boolean {
  const entries = Object.entries(matchOf(rule));
  return entries.length === 1 && entries[0][0] === key && (value === undefined || equal(entries[0][1], value));
}

/** The first simple rule for a class. For speeds the first match counts, so later ones have no effect. */
export function findSimple(form: Obj, list: RuleList, key: string, value: string): number {
  return rulesOf(form, list).findIndex((rule) => isSimple(rule, key, value));
}

function withRules(form: Obj, list: RuleList, rules: Obj[]): Obj {
  return setPath(form, list, rules.length ? rules : undefined);
}

/**
 * Sets the number of a class (`speed_kph`, `speed_factor`), or removes its
 * rule. A new rule goes to the end of the list: rules with more conditions
 * come before it and keep their effect, because the first matching speed
 * rule counts.
 */
export function setClassNumber(form: Obj, list: "speed_rules" | "factors", key: string, value: string, number: unknown): Obj {
  const field = list === "speed_rules" ? "speed_kph" : "speed_factor";
  const rules = rulesOf(form, list);
  const index = findSimple(form, list, key, value);
  if (number === undefined) return withRules(form, list, index < 0 ? rules : rules.filter((_, i) => i !== index));
  if (index < 0) return withRules(form, list, [...rules, { match: { [key]: value }, [field]: number }]);
  return withRules(
    form,
    list,
    rules.map((rule, i) => (i === index ? { ...rule, [field]: number } : rule)),
  );
}

/** Lets the profile use a class, or excludes it. */
export function setClassAllowed(form: Obj, key: string, value: string, allowed: boolean): Obj {
  const rules = rulesOf(form, "exclude_rules");
  if (allowed) return withRules(form, "exclude_rules", rules.filter((rule) => !isSimple(rule, key, value)));
  if (findSimple(form, "exclude_rules", key, value) >= 0) return form;
  return withRules(form, "exclude_rules", [...rules, { match: { [key]: value } }]);
}

export function setRule(form: Obj, list: RuleList, index: number, rule: Obj | null): Obj {
  const rules = rulesOf(form, list);
  return withRules(form, list, rule ? rules.map((old, i) => (i === index ? rule : old)) : rules.filter((_, i) => i !== index));
}

export function addRule(form: Obj, list: RuleList): Obj {
  const rule: Obj = { match: { highway: "" } };
  if (list === "speed_rules") rule.speed_kph = 30;
  if (list === "factors") rule.speed_factor = 0.8;
  // A speed rule for a special case has to come before the rules it is an exception to.
  const rules = rulesOf(form, list);
  return withRules(form, list, list === "speed_rules" ? [rule, ...rules] : [...rules, rule]);
}

export function moveRule(form: Obj, list: RuleList, from: number, to: number): Obj {
  const rules = rulesOf(form, list);
  if (to < 0 || to >= rules.length || from === to) return form;
  const [rule] = rules.splice(from, 1);
  rules.splice(to, 0, rule);
  return withRules(form, list, rules);
}

/** How many rules with more conditions also name this class. */
export function otherRules(form: Obj, key: string, value: string): number {
  return (["speed_rules", "exclude_rules", "factors"] as const).reduce((sum, list) => sum + rulesOf(form, list).filter((rule) => !isSimple(rule, key) && equal(matchOf(rule)[key], value)).length, 0);
}

/** Classes the document has simple rules for that the table does not list. */
export function extraClasses(form: Obj, key: string, known: string[]): string[] {
  const found = new Set<string>();
  for (const list of ["speed_rules", "exclude_rules", "factors"] as const) {
    for (const rule of rulesOf(form, list)) {
      const value = matchOf(rule)[key];
      if (isSimple(rule, key) && typeof value === "string" && value !== "" && !known.some((entry) => equal(value, entry))) found.add(value);
    }
  }
  return [...found];
}

// --- Component expressions ----------------------------------------------------------

export interface Condition {
  key: string;
  value: string;
  negated: boolean;
}

export interface Expression {
  quantity: string;
  conditions: Condition[];
  overlay: string;
  inverted: boolean;
}

/** The parts of an expression, or null when it is not of the plain form that the builder writes. The engine decides what is valid. */
export function readExpression(text: string): Expression | null {
  const out: Expression = { quantity: "", conditions: [], overlay: "", inverted: false };
  const factors = text.replace(/×/g, "*").replace(/−/g, "-").split("*");
  for (const raw of factors) {
    let factor = raw.trim();
    if (factor.startsWith("(") && factor.endsWith(")")) factor = factor.slice(1, -1).trim();
    if (/[()]/.test(factor)) return null;
    const overlay = /^(1\s*-\s*)?overlay:\s*(\S+)$/i.exec(factor);
    const condition = /^([^=!]+?)\s*(==|!=)\s*["']?([^=!"']+?)["']?$/.exec(factor);
    if (/^(travel_time|distance|ascent|descent|zero)$/i.test(factor)) {
      if (out.quantity) return null;
      out.quantity = factor.toLowerCase();
    } else if (overlay) {
      if (out.overlay) return null;
      out.overlay = overlay[2];
      out.inverted = !!overlay[1];
    } else if (condition) out.conditions.push({ key: condition[1].trim(), value: condition[3].trim(), negated: condition[2] === "!=" });
    else return null;
  }
  return out.quantity ? out : null;
}

export function writeExpression(expression: Expression): string {
  const parts = [expression.quantity];
  for (const condition of expression.conditions) parts.push(`(${condition.key} ${condition.negated ? "!=" : "=="} ${condition.value})`);
  if (expression.overlay) parts.push(expression.inverted ? `(1 - overlay:${expression.overlay})` : `overlay:${expression.overlay}`);
  return parts.join(" * ");
}

// --- Names -----------------------------------------------------------------------

/** An id that no profile uses: the wanted one, else with a number after it. */
export function freeId(wanted: string, used: Iterable<string>): string {
  const taken = new Set(used);
  if (!taken.has(wanted)) return wanted;
  for (let n = 2; ; n++) if (!taken.has(`${wanted}_${n}`)) return `${wanted}_${n}`;
}

/** The file a profile is saved in. */
export function fileNameOf(id: string): string {
  return `${id.trim().replace(/[^A-Za-z0-9._-]+/g, "_")}.yml`;
}

export function emptyProfile(mode: string, id: string): Obj {
  return { profile: { id, label: "New profile", mode, defaults_pack: "custom" }, cost: { objective: "fastest" }, returns: { geometry: "full" } };
}
