/** Controls of the profile form that plain fields cannot be: class tables, rule lists, facility classes, components. */

import { useId, useState } from "react";
import { Icon } from "../../ui/icons";
import { isObj, issueAt, round6, type EditorContext, type Issue, type NumberSpec, type Obj, type Option, type ScalarSpec } from "../schema";
import { ScalarInput, SchemaForm, type CustomControls } from "../SchemaForm";
import { addRule, extraClasses, findSimple, isSimple, matchOf, moveRule, otherRules, readExpression, rulesOf, setClassAllowed, setClassNumber, setRule, writeExpression, type Condition, type Expression, type RuleList } from "./model";
import { BUILT_IN_KEYS, FACILITY_KINDS, type ClassRow } from "./sections";

interface FormProps {
  form: Obj;
  onForm: (next: Obj) => void;
  issues: Issue[];
}

const SPEED: NumberSpec = { kind: "number", key: "speed_kph", label: "Speed", unit: "km/h", min: 0, exclusiveMin: true };
const FACTOR: NumberSpec = { kind: "number", key: "speed_factor", label: "Speed ×", min: 0, exclusiveMin: true, placeholder: "1" };

/** One row per class: whether the profile uses it, its speed, and a factor on the speed. */
export function ClassTable({ form, onForm, issues, matchKey, rows, title }: FormProps & { matchKey: string; rows: ClassRow[]; title: string }) {
  const all: ClassRow[] = [...rows, ...extraClasses(form, matchKey, rows.map((row) => row.value)).map((value) => ({ value, label: value }))];
  const cell = (list: "speed_rules" | "factors", row: ClassRow) => {
    const spec = list === "speed_rules" ? { ...SPEED, placeholder: row.speed === undefined ? "" : String(row.speed) } : FACTOR;
    const index = findSimple(form, list, matchKey, row.value);
    const value = index < 0 ? undefined : rulesOf(form, list)[index][spec.key];
    const message = index < 0 ? null : issueAt(issues, `${list}.${index}.${spec.key}`);
    return (
      <td className="ed-col-number" title={message ?? undefined}>
        <ScalarInput compact spec={spec} value={value} invalid={!!message} label={`${spec.label} of ${row.label}`} onChange={(next) => onForm(setClassNumber(form, list, matchKey, row.value, next))} />
      </td>
    );
  };
  return (
    <div className="ed-table field-wide">
      <div className="ed-grid-wrap">
        <table className="ed-grid pc-classes">
          <thead>
            <tr>
              <th className="pc-use">Use</th>
              <th>{title}</th>
              <th className="ed-col-number">Speed (km/h)</th>
              <th className="ed-col-number">Speed ×</th>
            </tr>
          </thead>
          <tbody>
            {all.map((row) => {
              const allowed = findSimple(form, "exclude_rules", matchKey, row.value) < 0;
              const more = otherRules(form, matchKey, row.value);
              return (
                <tr key={row.value} className={allowed ? undefined : "pc-off"}>
                  <td className="pc-use">
                    <input type="checkbox" aria-label={`Use ${row.label}`} checked={allowed} onChange={(event) => onForm(setClassAllowed(form, matchKey, row.value, event.target.checked))} />
                  </td>
                  <td className="pc-class" title={`${matchKey}: ${row.value}`}>
                    {row.label}
                    {more > 0 && <span className="pc-more">{more === 1 ? "+1 special rule" : `+${more} special rules`}</span>}
                  </td>
                  {cell("speed_rules", row)}
                  {cell("factors", row)}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

// --- Rules -------------------------------------------------------------------------

function Values({ id, options }: { id: string; options: string[] }) {
  return (
    <datalist id={id}>
      {options.map((option) => (
        <option key={option} value={option} />
      ))}
    </datalist>
  );
}

/** The conditions of a rule: attribute and value, all of which must hold. */
function Conditions({ match, onMatch, attributes, label, invalid }: { match: Obj; onMatch: (next: Obj) => void; attributes: string[]; label: string; invalid: (key: string) => string | null }) {
  const id = useId();
  const entries = Object.entries(match);
  const keys = [...new Set([...BUILT_IN_KEYS.map((entry) => entry.key), ...attributes])];
  const write = (next: [string, unknown][]) => onMatch(Object.fromEntries(next));
  const spare = keys.find((key) => !(key in match)) ?? "attribute";
  return (
    <div className="pc-conditions">
      <Values id={`${id}-keys`} options={keys} />
      {entries.map(([key, value], index) => {
        const known = BUILT_IN_KEYS.find((entry) => entry.key === key)?.values ?? [];
        const message = invalid(key);
        return (
          <div className="pc-condition" key={index} title={message ?? undefined}>
            <input type="text" list={`${id}-keys`} aria-label={`${label}, attribute ${index + 1}`} aria-invalid={!!message} value={key} placeholder="attribute" spellCheck={false} onChange={(event) => !(event.target.value in match) && write(entries.map((entry, i) => (i === index ? [event.target.value, entry[1]] : entry)))} />
            <span aria-hidden="true">is</span>
            <input type="text" list={`${id}-${index}`} aria-label={`${label}, value ${index + 1}`} value={String(value ?? "")} placeholder="value" spellCheck={false} onChange={(event) => write(entries.map((entry, i) => (i === index ? [entry[0], event.target.value] : entry)))} />
            <Values id={`${id}-${index}`} options={known} />
            {entries.length > 1 && (
              <button type="button" className="icon-btn" aria-label={`Remove the condition on ${key || "this attribute"}`} onClick={() => write(entries.filter((_, i) => i !== index))}>
                <Icon name="close" size={14} />
              </button>
            )}
          </div>
        );
      })}
      <button type="button" className="btn btn-quiet btn-small" onClick={() => write([...entries, [spare, ""]])}>
        <Icon name="plus" size={14} />
        {entries.length ? "And" : "Condition"}
      </button>
    </div>
  );
}

const LISTS: { list: RuleList; title: string; noun: string; text: string; number?: NumberSpec }[] = [
  { list: "speed_rules", title: "Speeds", noun: "speed rule", text: "The first rule that matches a road sets its speed, so exceptions come first.", number: SPEED },
  { list: "factors", title: "Speed factors", noun: "factor", text: "Every factor that matches a road multiplies its speed.", number: FACTOR },
  { list: "exclude_rules", title: "Roads left out", noun: "exclusion", text: "Roads that match are not used." },
];

/** Whether one of the class tables already shows the rule. */
function tabled(rule: Obj): boolean {
  return ["highway", "surface", "smoothness"].some((key) => isSimple(rule, key) && matchOf(rule)[key] !== "") || isSimple(rule, "toll", "yes");
}

/** The rules in their order. Those the class tables show are hidden until asked for. */
export function RuleLists({ form, onForm, issues, attributes }: FormProps & { attributes: string[] }) {
  const [all, setAll] = useState(false);
  const hidden = LISTS.reduce((sum, entry) => sum + rulesOf(form, entry.list).filter(tabled).length, 0);
  return (
    <>
      {LISTS.map(({ list, title, noun, text, number }) => {
        const rules = rulesOf(form, list);
        // A new rule starts as `highway: ""` and stays in the list while its value is typed.
        const shown = rules.map((rule, index) => ({ rule, index })).filter(({ rule }) => all || !tabled(rule));
        return (
          <div className="ed-table field-wide pc-rules" key={list}>
            <div className="ed-table-head">
              <span className="ed-table-title">{title}</span>
              <span className="count">{shown.length || ""}</span>
              <span className="spacer" />
              <button type="button" className="btn btn-quiet btn-small" onClick={() => onForm(addRule(form, list))}>
                <Icon name="plus" size={14} />
                Add {noun}
              </button>
            </div>
            {shown.length > 0 && <p className="hint">{text}</p>}
            {shown.map(({ rule, index }, position) => {
              const base = `${list}.${index}`;
              const message = issues.find((issue) => issue.path === base || issue.path.startsWith(`${base}.`))?.message;
              const label = `${title}, rule ${index + 1}`;
              return (
                <div className="pc-rule" key={index}>
                  <span className="ed-num">{index + 1}</span>
                  <Conditions match={matchOf(rule)} attributes={attributes} label={label} invalid={(key) => issueAt(issues, `${base}.match.${key}`)} onMatch={(match) => onForm(setRule(form, list, index, { ...rule, match }))} />
                  {number && (
                    <label className="pc-rule-number">
                      <span>{number.unit ?? number.label}</span>
                      <ScalarInput compact spec={number} value={rule[number.key]} invalid={!!issueAt(issues, `${base}.${number.key}`)} label={`${label}, ${number.label}`} onChange={(next) => onForm(setRule(form, list, index, { ...rule, [number.key]: next }))} />
                    </label>
                  )}
                  <span className="pc-rule-actions">
                    {list === "speed_rules" && (
                      <>
                        <button type="button" className="icon-btn" aria-label={`Move rule ${index + 1} up`} disabled={position === 0} onClick={() => onForm(moveRule(form, list, index, shown[position - 1].index))}>
                          <Icon name="chevron-up" size={14} />
                        </button>
                        <button type="button" className="icon-btn" aria-label={`Move rule ${index + 1} down`} disabled={position === shown.length - 1} onClick={() => onForm(moveRule(form, list, index, shown[position + 1].index))}>
                          <Icon name="chevron-down" size={14} />
                        </button>
                      </>
                    )}
                    <button type="button" className="icon-btn" aria-label={`Remove rule ${index + 1}`} onClick={() => onForm(setRule(form, list, index, null))}>
                      <Icon name="close" size={14} />
                    </button>
                  </span>
                  {message && <p className="hint hint-error pc-rule-issue">{message}</p>}
                </div>
              );
            })}
          </div>
        );
      })}
      {hidden > 0 && (
        <label className="check field-wide">
          <input type="checkbox" checked={all} onChange={(event) => setAll(event.target.checked)} />
          <span>Also list the {hidden} rules of the tables above, to see and change the order</span>
        </label>
      )}
    </>
  );
}

// --- Steepest grade -------------------------------------------------------------------

const percent = (key: string, label: string): ScalarSpec => ({ kind: "number", key, label, min: 0, placeholder: "no limit" });

function MaxGrade({ parent, onParent, issue }: { parent: Obj; onParent: (next: Obj) => void; issue: string | null }) {
  const value = parent.max_grade;
  const split = isObj(value);
  const write = (next: unknown) => onParent({ ...parent, max_grade: next });
  const shown = (grade: unknown) => (typeof grade === "number" ? round6(grade * 100) : grade);
  const stored = (typed: unknown) => (typeof typed === "number" ? round6(typed / 100) : typed);
  const field = (label: string, grade: unknown, onGrade: (next: unknown) => void) => (
    <label className="field">
      <span>{label}</span>
      <ScalarInput spec={percent("grade", label)} value={shown(grade)} invalid={!!issue} label={label} onChange={(next) => onGrade(stored(next))} />
    </label>
  );
  return (
    <>
      <label className="check">
        <input type="checkbox" checked={split} onChange={(event) => write(event.target.checked ? { uphill: typeof value === "number" ? value : 0.08, downhill: typeof value === "number" ? value : 0.08 } : ((isObj(value) ? (value.uphill ?? value.downhill) : undefined) ?? 0.08))} />
        <span>Own limits for uphill and downhill</span>
      </label>
      <div className="fields">
        {split ? (
          <>
            {field("Uphill (%)", value.uphill, (next) => write(prune({ ...value, uphill: next })))}
            {field("Downhill (%)", value.downhill, (next) => write(prune({ ...value, downhill: next })))}
          </>
        ) : (
          // An emptied field keeps a value that is not a number, so the engine's message shows.
          field("Steepest grade (%)", value, (next) => write(next ?? ""))
        )}
      </div>
      {issue && <p className="hint hint-error">{issue}</p>}
    </>
  );
}

function prune(value: Obj): Obj {
  return Object.fromEntries(Object.entries(value).filter(([, entry]) => entry !== undefined));
}

// --- Breakdowns -------------------------------------------------------------------------

function Breakdown({ parent, onParent, name, title }: { parent: Obj; onParent: (next: Obj) => void; name: string; title: string }) {
  const metrics = Array.isArray(parent[name]) ? (parent[name] as unknown[]) : [];
  const toggle = (metric: string, on: boolean) => {
    const next = ["time_s", "distance_m"].filter((entry) => (entry === metric ? on : metrics.includes(entry)));
    const { [name]: _old, ...rest } = parent;
    onParent(next.length ? { ...rest, [name]: next } : rest);
  };
  return (
    <div className="pc-breakdown">
      <span>{title}</span>
      {[
        ["time_s", "time"],
        ["distance_m", "distance"],
      ].map(([metric, label]) => (
        <label className="check" key={metric}>
          <input type="checkbox" checked={metrics.includes(metric)} aria-label={`${title}: ${label}`} onChange={(event) => toggle(metric, event.target.checked)} />
          <span>{label}</span>
        </label>
      ))}
    </div>
  );
}

// --- Maps from a name to an object --------------------------------------------------------

/** A name in a map. The new name is written when the field is left, so that names typed on the way do not replace others. */
function NameField({ name, taken, label, onRename }: { name: string; taken: string[]; label: string; onRename: (next: string) => void }) {
  const [text, setText] = useState<string | null>(null);
  const wanted = (text ?? name).trim();
  const clash = wanted !== name && taken.includes(wanted);
  const commit = () => {
    if (wanted !== name && wanted !== "" && !clash) onRename(wanted);
    setText(null);
  };
  return (
    <label className="field">
      <span>{label}</span>
      <input type="text" value={text ?? name} spellCheck={false} aria-invalid={clash} onChange={(event) => setText(event.target.value)} onBlur={commit} onKeyDown={(event) => event.key === "Enter" && commit()} />
      {clash && <small className="hint hint-error">Already used</small>}
    </label>
  );
}

function rename(map: Obj, from: string, to: string): Obj {
  return Object.fromEntries(Object.entries(map).map(([key, value]) => [key === from ? to : key, value]));
}

function freeName(map: Obj, wanted: string): string {
  if (!(wanted in map)) return wanted;
  for (let n = 2; ; n++) if (!(`${wanted}_${n}` in map)) return `${wanted}_${n}`;
}

const NONE: ReadonlySet<string> = new Set(["kind"]);

function FacilityClasses({ parent, onParent, issues, context, scope }: { parent: Obj; onParent: (next: Obj) => void; issues: Issue[]; context: EditorContext; scope: string }) {
  const classes = isObj(parent.classes) ? parent.classes : {};
  const write = (next: Obj) => onParent({ ...parent, classes: next });
  return (
    <div className="pc-items">
      {Object.entries(classes).map(([name, raw]) => {
        const cost = isObj(raw) ? raw : {};
        const kind = FACILITY_KINDS.find((entry) => entry.value === cost.kind);
        const base = `facilities.classes.${name}`;
        return (
          <div className="pc-item" key={name}>
            <div className="fields">
              <NameField name={name} taken={Object.keys(classes)} label="Value of the attribute" onRename={(next) => write(rename(classes, name, next))} />
              <label className="field">
                <span>Moves like</span>
                <select value={String(cost.kind ?? "")} aria-invalid={!kind} onChange={(event) => write({ ...classes, [name]: { kind: event.target.value } })}>
                  {!kind && <option value={String(cost.kind ?? "")}>{String(cost.kind ?? "")}</option>}
                  {FACILITY_KINDS.map((entry) => (
                    <option key={entry.value} value={entry.value}>
                      {entry.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            {kind && <SchemaForm specs={kind.fields} value={cost} onChange={(next) => write({ ...classes, [name]: next })} context={context} issues={issues} scope={`${scope}:${name}`} base={base} elsewhere={NONE} />}
            <button type="button" className="icon-btn pc-item-remove" aria-label={`Remove ${name}`} onClick={() => write(Object.fromEntries(Object.entries(classes).filter(([key]) => key !== name)))}>
              <Icon name="close" size={14} />
            </button>
          </div>
        );
      })}
      <div className="row-actions">
        {FACILITY_KINDS.map((entry) => (
          <button key={entry.value} type="button" className="btn btn-quiet btn-small" onClick={() => write({ ...classes, [freeName(classes, entry.value)]: { kind: entry.value } })}>
            <Icon name="plus" size={14} />
            {entry.label}
          </button>
        ))}
      </div>
    </div>
  );
}

const QUANTITIES: Option[] = [
  { value: "travel_time", label: "travel time (s)" },
  { value: "distance", label: "distance (m)" },
  { value: "ascent", label: "metres climbed" },
  { value: "descent", label: "metres descended" },
  { value: "zero", label: "nothing (filled by stairs and lifts)" },
];

const WEIGHT: NumberSpec = { kind: "number", key: "weight", label: "Weight in the cost", min: 0, default: 0 };

function ExpressionBuilder({ expression, onExpression, attributes }: { expression: Expression; onExpression: (next: Expression) => void; attributes: string[] }) {
  const id = useId();
  const setCondition = (index: number, patch: Partial<Condition>) => onExpression({ ...expression, conditions: expression.conditions.map((entry, i) => (i === index ? { ...entry, ...patch } : entry)) });
  return (
    <div className="pc-expression">
      <label className="field">
        <span>Count</span>
        <select value={expression.quantity} onChange={(event) => onExpression({ ...expression, quantity: event.target.value })}>
          {QUANTITIES.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>
      </label>
      <Values id={`${id}-keys`} options={attributes} />
      {expression.conditions.map((condition, index) => (
        <div className="pc-condition" key={index}>
          <input type="text" list={`${id}-keys`} aria-label={`Attribute of condition ${index + 1}`} value={condition.key} spellCheck={false} onChange={(event) => event.target.value.trim() && setCondition(index, { key: event.target.value.trim() })} />
          <select aria-label={`Comparison of condition ${index + 1}`} value={condition.negated ? "!=" : "=="} onChange={(event) => setCondition(index, { negated: event.target.value === "!=" })}>
            <option value="==">is</option>
            <option value="!=">is not</option>
          </select>
          <input type="text" aria-label={`Value of condition ${index + 1}`} value={condition.value} spellCheck={false} onChange={(event) => event.target.value.trim() && setCondition(index, { value: event.target.value.trim() })} />
          <button type="button" className="icon-btn" aria-label={`Remove condition ${index + 1}`} onClick={() => onExpression({ ...expression, conditions: expression.conditions.filter((_, i) => i !== index) })}>
            <Icon name="close" size={14} />
          </button>
        </div>
      ))}
      {expression.overlay && (
        <div className="pc-condition">
          <select aria-label="How the timed value counts" value={expression.inverted ? "1-" : ""} onChange={(event) => onExpression({ ...expression, inverted: event.target.value === "1-" })}>
            <option value="">times the timed value</option>
            <option value="1-">times 1 minus the timed value</option>
          </select>
          <input type="text" aria-label="Name of the timed value" value={expression.overlay} spellCheck={false} onChange={(event) => /^\S+$/.test(event.target.value) && onExpression({ ...expression, overlay: event.target.value.toLowerCase() })} />
          <button type="button" className="icon-btn" aria-label="Remove the timed value" onClick={() => onExpression({ ...expression, overlay: "", inverted: false })}>
            <Icon name="close" size={14} />
          </button>
        </div>
      )}
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" onClick={() => onExpression({ ...expression, conditions: [...expression.conditions, { key: attributes[0] ?? "covered", value: "yes", negated: false }] })}>
          <Icon name="plus" size={14} />
          Only where
        </button>
        {!expression.overlay && (
          <button type="button" className="btn btn-quiet btn-small" title="A value per road and time that a request sends, such as shade_fraction" onClick={() => onExpression({ ...expression, overlay: "shade_fraction" })}>
            <Icon name="plus" size={14} />
            Timed value
          </button>
        )}
      </div>
    </div>
  );
}

function Components({ parent, onParent, issues, attributes }: { parent: Obj; onParent: (next: Obj) => void; issues: Issue[]; attributes: string[] }) {
  const components = isObj(parent.components) ? parent.components : {};
  const { components: _components, ...rest } = parent;
  const write = (next: Obj) => onParent(Object.keys(next).length ? { ...rest, components: next } : rest);
  return (
    <div className="pc-items">
      {Object.entries(components).map(([name, raw]) => {
        const component = isObj(raw) ? raw : {};
        const text = typeof component.expression === "string" ? component.expression : "";
        const expression = readExpression(text);
        const set = (patch: Obj) => write({ ...components, [name]: prune({ ...component, ...patch }) });
        const problem = issueAt(issues, `components.${name}.expression`) ?? issueAt(issues, `components.${name}`);
        const weightIssue = issueAt(issues, `components.${name}.weight`);
        return (
          <div className="pc-item" key={name}>
            <div className="fields">
              <NameField name={name} taken={Object.keys(components)} label="Name in results" onRename={(next) => write(rename(components, name, next))} />
              <label className="field">
                <span>{WEIGHT.label}</span>
                <ScalarInput spec={WEIGHT} value={component.weight} invalid={!!weightIssue} label={WEIGHT.label} onChange={(next) => set({ weight: next })} />
                {weightIssue ? <small className="hint hint-error">{weightIssue}</small> : <small className="hint">0 only reports it.</small>}
              </label>
            </div>
            {expression && <ExpressionBuilder expression={expression} attributes={attributes} onExpression={(next) => set({ expression: writeExpression(next) })} />}
            <label className="field field-wide">
              <span>Expression</span>
              <input type="text" className="code" value={text} aria-invalid={!!problem} spellCheck={false} onChange={(event) => set({ expression: event.target.value })} />
              {problem && <small className="hint hint-error">{problem}</small>}
            </label>
            <button type="button" className="icon-btn pc-item-remove" aria-label={`Remove ${name}`} onClick={() => write(Object.fromEntries(Object.entries(components).filter(([key]) => key !== name)))}>
              <Icon name="close" size={14} />
            </button>
          </div>
        );
      })}
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" onClick={() => write({ ...components, [freeName(components, "component")]: { expression: "distance", weight: 0 } })}>
          <Icon name="plus" size={14} />
          Add component
        </button>
      </div>
    </div>
  );
}

/** The custom controls of the sections, with what they need besides their own object. */
export function sectionControls(issues: Issue[], attributes: string[]): CustomControls {
  return {
    max_grade: ({ parent, onParent, issue }) => <MaxGrade parent={parent} onParent={onParent} issue={issue} />,
    facility_classes: ({ parent, onParent, context, scope }) => <FacilityClasses parent={parent} onParent={onParent} issues={issues} context={context} scope={scope} />,
    road_breakdown: ({ parent, onParent }) => <Breakdown parent={parent} onParent={onParent} name="road_type_breakdown" title="Totals by road class" />,
    surface_breakdown: ({ parent, onParent }) => <Breakdown parent={parent} onParent={onParent} name="surface_breakdown" title="Totals by surface" />,
    components: ({ parent, onParent }) => <Components parent={parent} onParent={onParent} issues={issues} attributes={attributes} />,
  };
}
