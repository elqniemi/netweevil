// The profile creator's form model and YAML, as the console uses them. The
// same cases run in the browser app (`web/tests/profile-creator.test.ts`).
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { selectionWith, selectionWithout } from "../src/editors/profile/host.ts";
import { addRule, emptyProfile, findSimple, fromForm, mergeIssues, readExpression, setClassAllowed, setClassNumber, toForm, writeExpression } from "../src/editors/profile/model.ts";
import { SECTIONS, addSection, hasSection, removeSection, sectionHas, sectionValue } from "../src/editors/profile/sections.ts";
import { joinYaml, lineOfPath, patchYaml, readYaml, splitYaml, writeYaml } from "../src/editors/profile/yaml.ts";
import { EMPTY_CONTEXT, validate } from "../src/editors/schema.ts";

/** The few matchers of the browser app's tests, so the cases read the same in both. */
function expect(actual, note) {
  return {
    toEqual: (expected) => assert.deepEqual(actual, expected, note),
    toBe: (expected) => assert.equal(actual, expected, note),
    toBeUndefined: () => assert.equal(actual, undefined),
    toBeNull: () => assert.equal(actual, null),
    toBeTruthy: () => assert.ok(actual),
    toBeGreaterThanOrEqual: (least) => assert.ok(actual >= least),
    toContain: (part) => assert.ok(actual.includes(part), `${actual} does not contain ${part}`),
  };
}

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const folder = join(root, "examples", "profiles");
const examples = readdirSync(folder).filter((name) => name.endsWith(".yml"));

/** What the creator does when the form changes from `form` to `change(form)`. */
function edit(text, change) {
  const value = readYaml(text).value;
  const form = toForm(value);
  return patchYaml(text, value, fromForm(value, form, change(form)));
}

/** An absent flag in a written ferry section is off, which may also be written out. */
function meaning(form) {
  return { ...form, ferry: { infer_duration_when_missing: false, ...form.ferry } };
}

describe("every example profile", () => {
  for (const name of examples) it(`${name} keeps its meaning through the form`, () => {
    const text = readFileSync(join(folder, name), "utf8");
    const value = readYaml(text).value;
    expect(value).toBeTruthy();
    // Opening it changes nothing, not even the layout.
    expect(edit(text, (form) => ({ ...form }))).toBe(text);
    // Built up from an empty profile, section by section, it is the same document.
    const form = toForm(value);
    let built = writeYaml(emptyProfile("car", "x"));
    for (const key of new Set([...Object.keys(toForm(readYaml(built).value)), ...Object.keys(form)])) built = edit(built, (current) => ({ ...current, [key]: form[key] }));
    expect(meaning(toForm(readYaml(built).value))).toEqual(meaning(form));
    expect(readYaml(writeYaml(value)).value).toEqual(value);
    // The form finds nothing wrong with it.
    for (const section of SECTIONS.filter((entry) => hasSection(entry, value))) {
      expect(validate(section.specs.filter((spec) => spec.kind !== "custom"), sectionValue(section, form), EMPTY_CONTEXT, section.base)).toEqual([]);
    }
  });
});

describe("sections", () => {
  it("cover every field of the engine's schema", () => {
    const source = readFileSync(join(root, "crates", "profile", "src", "schema.rs"), "utf8") + readFileSync(join(root, "crates", "core", "src", "vehicle.rs"), "utf8");
    const fields = (name) => {
      const body = new RegExp(`pub struct ${name} \\{([\\s\\S]*?)\\n\\}`).exec(source)[1];
      return [...body.matchAll(/^ {4}pub (?:r#)?(\w+): (?:Option<)?(\w+)/gm)].map((match) => ({ key: match[1], type: match[2] }));
    };
    const missing = [];
    for (const { key, type } of fields("ProfileDocument")) {
      const inner = /(?:Config|Header|Params)$/.test(type) && type !== "SlopeModelConfig" ? fields(type).map((field) => `${key}.${field.key}`) : [key];
      for (const path of inner) if (!SECTIONS.some((section) => sectionHas(section, path))) missing.push(path);
    }
    expect(missing).toEqual([]);
  });

  it("are added and removed without a trace", () => {
    const text = readFileSync(join(folder, "car_research_v1.yml"), "utf8");
    const value = readYaml(text).value;
    for (const section of SECTIONS.filter((entry) => entry.addition && !hasSection(entry, value))) {
      const added = edit(text, (form) => addSection(section, form, "car"));
      const back = edit(added, (form) => removeSection(section, form));
      expect(toForm(readYaml(back).value), section.id).toEqual(toForm(value));
    }
  });
});

describe("YAML", () => {
  const text = "# My car\nprofile:\n  id: a # the id\n  label: A\n  mode: car\n  defaults_pack: x\nspeed_rules:\n  # inner city\n  - match: { highway: residential }\n    speed_kph: 30\n";

  it("keeps comments and layout when the form changes a value", () => {
    const next = edit(text, (form) => setClassNumber(form, "speed_rules", "highway", "residential", 25));
    expect(next).toBe(text.replace("speed_kph: 30", "speed_kph: 25"));
  });

  it("keeps quoted match values as text", () => {
    const quoted = text + 'exclude_rules:\n  - match: { bridge: "false" }\n';
    expect(edit(quoted, (form) => setClassAllowed(form, "highway", "track", false))).toContain('bridge: "false"');
    const fresh = writeYaml({ exclude_rules: [{ match: { bridge: "false" } }] });
    expect(readYaml(fresh).value.exclude_rules[0].match.bridge).toBe("false");
  });

  it("finds the line of a field and of a mistake", () => {
    expect(lineOfPath(text, "speed_rules.0.speed_kph")).toBe(10);
    expect(readYaml("profile:\n  id: [a\n").problem).toBeTruthy();
  });

  it("splits a file of several profiles", () => {
    expect(splitYaml(joinYaml([text, text])).map((part) => readYaml(part).value)).toEqual([readYaml(text).value, readYaml(text).value]);
  });
});

describe("the form model", () => {
  it("does not turn ferry durations off when another ferry value is set", () => {
    const text = writeYaml(emptyProfile("car", "a"));
    const next = edit(text, (form) => ({ ...form, ferry: { ...form.ferry, boarding_cost_s: 60 } }));
    expect(readYaml(next).value.ferry).toEqual({ infer_duration_when_missing: true, boarding_cost_s: 60 });
  });

  it("sets and clears what a road class does", () => {
    const start = toForm(emptyProfile("car", "a"));
    const off = setClassAllowed(start, "highway", "track", false);
    expect(off.exclude_rules).toEqual([{ match: { highway: "track" } }]);
    expect(toForm(setClassAllowed(off, "highway", "track", true)).exclude_rules).toBeUndefined();
    const slow = setClassNumber(addRule(start, "speed_rules"), "speed_rules", "highway", "track", 12);
    expect(findSimple(slow, "speed_rules", "highway", "track")).toBeGreaterThanOrEqual(0);
  });

  it("reads and writes cost expressions", () => {
    for (const text of ["distance * (highway == steps)", "travel_time * (surface != asphalt) * overlay:noise"]) expect(writeExpression(readExpression(text))).toBe(text);
    expect(readExpression("distance + 4")).toBeNull();
  });

  it("shows a problem once when the form and the engine both find it", () => {
    const merged = mergeIssues([{ path: "cost.time_weight", message: "must be 0 or more" }], [{ severity: "error", path: "cost.time_weight", message: "cost.time_weight must be >= 0" }, { severity: "warning", path: "factors[0].match.x", message: "unknown" }]);
    expect(merged.map((issue) => issue.path)).toEqual(["cost.time_weight", "factors.0.match.x"]);
  });

  it("changes the loaded selection", () => {
    const file = (path, profile_id) => ({ path, profile_id });
    const files = [file("a.yml", "a"), file("b.yml", "b"), file("a2.yml", "a")];
    expect(selectionWith({ default_profile: "a.yml", profiles: [] }, files, "b.yml", "b")).toEqual({ default_profile: "a.yml", profiles: ["b.yml"] });
    expect(selectionWith({ default_profile: "a.yml", profiles: ["b.yml"] }, files, "a2.yml", "a")).toEqual({ default_profile: "a2.yml", profiles: ["b.yml"] });
    expect(selectionWithout({ default_profile: "a.yml", profiles: ["b.yml"] }, "a.yml")).toEqual({ default_profile: "b.yml", profiles: [] });
    expect(selectionWithout({ default_profile: "a.yml", profiles: [] }, "a.yml")).toBeNull();
  });
});
