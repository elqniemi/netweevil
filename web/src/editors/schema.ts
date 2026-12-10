/**
 * Form descriptions for JSON documents of the API (cost models, vehicle
 * routing problems, location-allocation requests, scenario overlays).
 *
 * A form is a view of the JSON value: every control reads and writes one
 * path of it, keys the form does not know are kept, and a value equal to
 * the API's default is left out. The JSON text and the form therefore
 * cannot disagree, whichever of the two is edited.
 */

export type Obj = Record<string, unknown>;

export interface Option {
  value: string;
  label: string;
}

/** What the forms need to know about the loaded data. */
export interface EditorContext {
  profiles: string[];
  feeds: string[];
  /** Stored cell layers with their columns. */
  layers: { layer_id: string; columns: string[] }[];
  /** Lists taken from the document being edited (its depots, its modes), for fields that refer to them. */
  lists?: Record<string, Option[]>;
}

export const EMPTY_CONTEXT: EditorContext = { profiles: [], feeds: [], layers: [] };

interface Base {
  /** Path below the object the spec belongs to; dots descend (`shift.latest_s`, `time_windows.0.earliest_s`). */
  key: string;
  label: string;
  hint?: string;
  /** Shown only while this holds for the object the spec belongs to. */
  when?: (parent: Obj) => boolean;
  /** Takes the full width of the form. */
  wide?: boolean;
  /** Other header names a pasted or loaded table may use for this column. */
  aliases?: string[];
}

export interface NumberSpec extends Base {
  kind: "number";
  min?: number;
  max?: number;
  /** The value must be above `min`, not equal to it. */
  exclusiveMin?: boolean;
  integer?: boolean;
  step?: number;
  /** The API's value when the key is absent; shown as the placeholder and never written. */
  default?: number;
  placeholder?: string;
  required?: boolean;
  unit?: string;
}

export interface TextSpec extends Base {
  kind: "text";
  pattern?: RegExp;
  /** What a value must look like, for the message when `pattern` fails. */
  patternHint?: string;
  default?: string;
  placeholder?: string;
  required?: boolean;
}

export interface SelectSpec extends Base {
  kind: "select";
  options: Option[] | ((context: EditorContext) => Option[]);
  /** The API's value when the key is absent. Without one the control has an empty first choice. */
  default?: string;
  /** Label of the empty choice. */
  emptyLabel?: string;
  required?: boolean;
}

export interface CheckSpec extends Base {
  kind: "check";
  default: boolean;
}

/** Seconds from midnight, typed as HH:MM. */
export interface ClockSpec extends Base {
  kind: "clock";
  required?: boolean;
  placeholder?: string;
}

/** A list of numbers or words, typed with commas. */
export interface ListSpec extends Base {
  kind: "numbers" | "strings";
  placeholder?: string;
  /** For `strings`: the values to choose from, when they are known. */
  options?: (context: EditorContext) => Option[];
}

/** A map from names to numbers (`{"car": 0.6, "transit": 0.4}`), or to text (`{"surface": "paved"}`). */
export interface PairsSpec extends Base {
  kind: "pairs";
  nameLabel: string;
  valueLabel: string;
  /** What a value is. Default "number". */
  values?: "number" | "text";
}

export interface ObjectSpec extends Base {
  kind: "object";
  fields: Spec[] | (() => Spec[]);
  /** The object may be absent; a switch adds it as `init()`. */
  optional?: boolean;
  init?: () => Obj;
  /** Rules that involve several fields. Paths are relative to the object. */
  check?: (value: Obj) => Issue[];
  /** Starts folded. */
  folded?: boolean;
}

/** An object whose `tag` key selects which other keys it has. */
export interface VariantSpec extends Base {
  kind: "variant";
  tag: string;
  options: { value: string; label: string; fields: Spec[]; init?: () => Obj }[];
  optional?: boolean;
  default?: string;
  /** Further values of the tag that are valid but have no fields here; such an object is edited as JSON. */
  other?: string[];
}

/** Where the rows of a table are on the map. */
export interface PointBinding {
  lon: string;
  lat: string;
  /** Marker text; without one rows are numbered. */
  mark?: string;
  /** What a click places, for the instruction on the map. */
  noun?: string;
  /** Marker colour by role, so depots, stops and sites can be told apart. */
  color?: "primary" | "secondary" | "fixed";
}

export interface TableSpec extends Base {
  kind: "table";
  /** Columns shown in the grid. */
  columns: ScalarSpec[];
  /** Further fields of a row, shown when the row is opened. */
  detail?: Spec[];
  init: (index: number, rows: Obj[]) => Obj;
  /** What one row is called: "job", "zone". */
  noun: string;
  /** Rows with a position can be added and moved on the map. Two bindings make a row of two points. */
  points?: PointBinding[];
  minRows?: number;
  maxRows?: number;
  /** The rows are given (by a file); none are added or removed. */
  fixedRows?: boolean;
  /** Rows can be added by clicking a road on the map; its OpenStreetMap way id goes to `key`. */
  pick?: { key: string };
  /** Keys of the rows that no column names are shown as further number columns, and columns can be added. */
  extraColumns?: boolean;
  /** Rows of a single value (`[1, 2]`) rather than objects: the key of the one column. */
  scalar?: string;
  check?: (rows: Obj[]) => Issue[];
}

/** A place for a control that is not a field: drawing a polygon, picking cells. */
export interface CustomSpec extends Base {
  kind: "custom";
  /** Name of the control; the form asks its host to render it. */
  control: string;
  validate?: (parent: Obj) => string | null;
}

export type ScalarSpec = NumberSpec | TextSpec | SelectSpec | CheckSpec | ClockSpec | ListSpec;
export type Spec = ScalarSpec | PairsSpec | ObjectSpec | VariantSpec | TableSpec | CustomSpec;

export interface Issue {
  /** Path of the value, from the root of the document. */
  path: string;
  message: string;
}

// --- Paths --------------------------------------------------------------------

export function isObj(value: unknown): value is Obj {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function segments(path: string): string[] {
  return path === "" ? [] : path.split(".");
}

export function getPath(root: unknown, path: string): unknown {
  let current = root;
  for (const segment of segments(path)) {
    if (Array.isArray(current)) current = current[Number(segment)];
    else if (isObj(current)) current = current[segment];
    else return undefined;
  }
  return current;
}

function isEmpty(value: unknown): boolean {
  if (value === undefined) return true;
  if (Array.isArray(value)) return value.length === 0;
  return isObj(value) && Object.keys(value).length === 0;
}

/**
 * A copy of `root` with `value` at `path`. `undefined` removes the key, and
 * with it every container on the way that the removal leaves empty, so an
 * emptied form writes no leftovers (`"shift": {}`).
 */
export function setPath<T>(root: T, path: string, value: unknown): T {
  const keys = segments(path);
  if (!keys.length) return value as T;
  const write = (node: unknown, depth: number): unknown => {
    const key = keys[depth];
    const last = depth === keys.length - 1;
    const numeric = /^\d+$/.test(key);
    if (Array.isArray(node) || (node === undefined && numeric)) {
      const list = Array.isArray(node) ? node.slice() : [];
      const index = Number(key);
      const next = last ? value : write(list[index], depth + 1);
      if (isEmpty(next) && (last || !Array.isArray(next))) {
        // Only the last element can go without moving the others.
        if (index >= list.length - 1) list.length = Math.min(list.length, index);
        else list[index] = last ? null : {};
      } else {
        while (list.length < index) list.push({});
        list[index] = next;
      }
      return list;
    }
    const object: Obj = isObj(node) ? { ...node } : {};
    const next = last ? value : write(object[key], depth + 1);
    if (next === undefined || (!last && isEmpty(next))) delete object[key];
    else object[key] = next;
    return object;
  };
  return write(root, 0) as T;
}

export function joinPath(base: string, key: string | number): string {
  return base === "" ? String(key) : `${base}.${key}`;
}

// --- Values -------------------------------------------------------------------

export function optionsOf(spec: SelectSpec | ListSpec, context: EditorContext): Option[] {
  if (!spec.options) return [];
  return typeof spec.options === "function" ? spec.options(context) : spec.options;
}

export function fieldsOf(spec: ObjectSpec): Spec[] {
  return typeof spec.fields === "function" ? spec.fields() : spec.fields;
}

/** `HH:MM` or `HH:MM:SS` of seconds from midnight; hours may pass 24 for a shift that ends the next day. */
export function formatSeconds(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "";
  const total = Math.round(value);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const head = `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}`;
  return seconds ? `${head}:${String(seconds).padStart(2, "0")}` : head;
}

/** Seconds of `HH:MM`, `HH:MM:SS`, `H.MM` or a plain number of seconds; `undefined` for an empty text; throws on anything else. */
export function parseSeconds(text: string): number | undefined {
  const trimmed = text.trim();
  if (trimmed === "") return undefined;
  const clock = /^(\d{1,3})[:.](\d{2})(?::(\d{2}))?$/.exec(trimmed);
  if (clock) {
    const minutes = Number(clock[2]);
    const seconds = Number(clock[3] ?? 0);
    if (minutes > 59 || seconds > 59) throw new Error("Minutes and seconds go up to 59");
    return Number(clock[1]) * 3600 + minutes * 60 + seconds;
  }
  if (/^\d+(\.\d+)?$/.test(trimmed)) return Number(trimmed);
  throw new Error("Write a time as HH:MM");
}

/** The text a control shows for a stored value. */
export function toText(spec: ScalarSpec, value: unknown): string {
  if (value === undefined || value === null) return "";
  if (spec.kind === "clock") return formatSeconds(value);
  if (spec.kind === "numbers" || spec.kind === "strings") return Array.isArray(value) ? value.join(", ") : String(value);
  return String(value);
}

/**
 * The value to store for what was typed, or `undefined` to leave the key
 * out. Text that is not a value of the kind (letters in a number) is kept
 * as typed so that it is neither lost nor silently changed; `validate`
 * reports it.
 */
export function fromText(spec: ScalarSpec, text: string): unknown {
  const trimmed = text.trim();
  switch (spec.kind) {
    case "number": {
      if (trimmed === "") return undefined;
      const value = Number(trimmed.replace(",", "."));
      return Number.isFinite(value) ? value : trimmed;
    }
    case "clock":
      try {
        return parseSeconds(trimmed);
      } catch {
        return trimmed;
      }
    case "numbers": {
      if (trimmed === "") return undefined;
      const parts = trimmed.split(/[,;\s]+/).filter(Boolean);
      const numbers = parts.map((part) => Number(part));
      return numbers.every(Number.isFinite) ? numbers : trimmed;
    }
    case "strings": {
      const parts = trimmed.split(/[,;]+/).map((part) => part.trim()).filter(Boolean);
      return parts.length ? parts : undefined;
    }
    case "check":
      return /^(true|yes|y|1|x)$/i.test(trimmed) ? true : /^(false|no|n|0|)$/i.test(trimmed) ? false : trimmed;
    case "select":
    case "text":
      return trimmed === "" ? undefined : trimmed;
  }
}

/** The value to store, with the API's default left out. */
export function normalise(spec: ScalarSpec, value: unknown): unknown {
  if (value === undefined || value === null || value === "") return undefined;
  if ((spec.kind === "number" || spec.kind === "text" || spec.kind === "select" || spec.kind === "check") && spec.default !== undefined && value === spec.default && !("required" in spec && spec.required)) return undefined;
  return value;
}

// --- Validation -----------------------------------------------------------------

function scalarIssue(spec: ScalarSpec, value: unknown, context: EditorContext): string | null {
  const missing = value === undefined || value === null || value === "";
  if (missing) return "required" in spec && spec.required ? "Needed" : null;
  switch (spec.kind) {
    case "number": {
      if (typeof value !== "number" || !Number.isFinite(value)) return "Must be a number";
      if (spec.integer && !Number.isInteger(value)) return "Must be a whole number";
      if (spec.min !== undefined && (spec.exclusiveMin ? value <= spec.min : value < spec.min)) return spec.exclusiveMin ? `Must be above ${spec.min}` : `Must be ${spec.min} or more`;
      if (spec.max !== undefined && value > spec.max) return `Must be ${spec.max} or less`;
      return null;
    }
    case "clock":
      return typeof value === "number" && Number.isFinite(value) && value >= 0 ? null : "Write a time as HH:MM";
    case "text":
      if (typeof value !== "string") return "Must be text";
      return spec.pattern && !spec.pattern.test(value) ? (spec.patternHint ?? "Not in the expected form") : null;
    case "select": {
      const options = optionsOf(spec, context);
      // A list that depends on loaded data may be empty before the data is; do not call the value wrong then.
      if (typeof spec.options === "function" && !options.length) return null;
      return options.some((option) => option.value === String(value)) ? null : `"${String(value)}" is not one of the choices`;
    }
    case "check":
      return typeof value === "boolean" ? null : "Must be yes or no";
    case "numbers":
      return Array.isArray(value) && value.every((entry) => typeof entry === "number" && Number.isFinite(entry)) ? null : "Numbers separated by commas";
    case "strings":
      return Array.isArray(value) && value.every((entry) => typeof entry === "string") ? null : "Words separated by commas";
  }
}

/** Every problem of `value` under `specs`, with the path of the value it concerns. */
function article(label: string): string {
  const word = label.toLowerCase();
  return `${/^[aeiou]/.test(word) ? "an" : "a"} ${word}`;
}

export function validate(specs: Spec[], value: unknown, context: EditorContext = EMPTY_CONTEXT, base = ""): Issue[] {
  const issues: Issue[] = [];
  const parent: Obj = isObj(value) ? value : {};
  for (const spec of specs) {
    if (spec.when && !spec.when(parent)) continue;
    const path = joinPath(base, spec.key);
    const current = getPath(parent, spec.key);
    switch (spec.kind) {
      case "object": {
        if (current === undefined && (spec.optional || !fieldsOf(spec).length)) break;
        if (current !== undefined && !isObj(current)) {
          issues.push({ path, message: "Must be an object" });
          break;
        }
        issues.push(...validate(fieldsOf(spec), current ?? {}, context, path));
        if (spec.check) for (const issue of spec.check((current ?? {}) as Obj)) issues.push({ path: joinPath(path, issue.path), message: issue.message });
        break;
      }
      case "variant": {
        if (current === undefined) {
          if (!spec.optional && spec.default === undefined) issues.push({ path, message: "Needed" });
          break;
        }
        const tag = isObj(current) ? current[spec.tag] : undefined;
        const option = spec.options.find((entry) => entry.value === tag);
        if (!option) {
          if (!spec.other?.includes(String(tag))) issues.push({ path, message: `"${String(tag)}" is not one of the choices` });
        } else issues.push(...validate(option.fields, current, context, path));
        break;
      }
      case "table": {
        if (current === undefined) {
          if (spec.minRows) issues.push({ path, message: `Add at least ${spec.minRows === 1 ? `one ${spec.noun}` : `${spec.minRows} ${spec.noun}s`}` });
          break;
        }
        if (!Array.isArray(current)) {
          issues.push({ path, message: "Must be a list" });
          break;
        }
        if (spec.minRows && current.length < spec.minRows) issues.push({ path, message: `Add at least ${spec.minRows === 1 ? `one ${spec.noun}` : `${spec.minRows} ${spec.noun}s`}` });
        if (spec.maxRows && current.length > spec.maxRows) issues.push({ path, message: `At most ${spec.maxRows} ${spec.noun}s` });
        const rows = tableRows(spec, current);
        rows.forEach((row, index) => {
          const found = validate([...spec.columns, ...(spec.detail ?? [])], row, context, joinPath(path, index));
          // A row of one plain value has no key of its own in the document.
          for (const issue of found) issues.push(spec.scalar ? { ...issue, path: joinPath(path, index) } : issue);
        });
        if (spec.check) for (const issue of spec.check(rows)) issues.push({ path: joinPath(path, issue.path), message: issue.message });
        break;
      }
      case "pairs": {
        if (current === undefined) break;
        if (spec.values === "text") {
          if (!isObj(current) || Object.values(current).some((entry) => typeof entry !== "string")) issues.push({ path, message: `Every ${spec.valueLabel.toLowerCase()} is text; in JSON a number is written in quotes` });
          else if (Object.entries(current).some(([name, entry]) => !name.trim() || entry === "")) issues.push({ path, message: `Every row needs ${article(spec.nameLabel)} and ${article(spec.valueLabel)}` });
        } else if (!isObj(current) || Object.values(current).some((entry) => typeof entry !== "number")) issues.push({ path, message: "Every name needs a number" });
        break;
      }
      case "custom": {
        const message = spec.validate?.(parent);
        if (message) issues.push({ path, message });
        break;
      }
      default: {
        const message = scalarIssue(spec, current, context);
        if (message) issues.push({ path, message });
      }
    }
  }
  return issues;
}

/** Rows of a table as objects; a list of plain values becomes one-column rows. */
export function tableRows(spec: TableSpec, value: unknown): Obj[] {
  if (!Array.isArray(value)) return [];
  if (spec.scalar) return value.map((entry) => ({ [spec.scalar!]: entry }));
  return value.map((entry) => (isObj(entry) ? entry : {}));
}

/** What a table stores for its rows. */
export function tableValue(spec: TableSpec, rows: Obj[]): unknown {
  if (!rows.length) return undefined;
  return spec.scalar ? rows.map((row) => row[spec.scalar!]) : rows;
}

/** Keys of `value` that no field of `specs` edits. They stay in the document. */
export function unknownKeys(specs: Spec[], value: unknown): string[] {
  if (!isObj(value)) return [];
  const known = new Set(specs.map((spec) => spec.key.split(".")[0]));
  return Object.keys(value).filter((key) => !known.has(key));
}

/** The message for one path, when there is one. */
export function issueAt(issues: Issue[], path: string): string | null {
  return issues.find((issue) => issue.path === path)?.message ?? null;
}

/** Where a problem is, in the words of the form: "Jobs, row 3, Latest". */
export function describePath(specs: Spec[], path: string): string {
  const parts: string[] = [];
  let current = specs;
  let rest = path;
  while (rest !== "") {
    const spec = current.filter((entry) => rest === entry.key || rest.startsWith(`${entry.key}.`)).sort((a, b) => b.key.length - a.key.length)[0];
    if (!spec) break;
    parts.push(spec.label);
    rest = rest.slice(spec.key.length).replace(/^\./, "");
    if (spec.kind === "object") current = fieldsOf(spec);
    else if (spec.kind === "variant") current = spec.options.flatMap((option) => option.fields);
    else if (spec.kind === "table") {
      const match = /^(\d+)\.?/.exec(rest);
      if (!match) break;
      parts.push(`row ${Number(match[1]) + 1}`);
      rest = rest.slice(match[0].length);
      current = [...spec.columns, ...(spec.detail ?? [])];
    } else break;
  }
  return parts.join(", ");
}

// --- Rows from text and files ---------------------------------------------------------

/** Splits one line of delimited text, with double quotes around cells that hold the delimiter. */
export function splitLine(line: string, delimiter: string): string[] {
  const cells: string[] = [];
  let cell = "";
  let quoted = false;
  for (let index = 0; index < line.length; index++) {
    const char = line[index];
    if (quoted) {
      if (char === '"' && line[index + 1] === '"') {
        cell += '"';
        index++;
      } else if (char === '"') quoted = false;
      else cell += char;
    } else if (char === '"' && cell === "") quoted = true;
    else if (char === delimiter) {
      cells.push(cell);
      cell = "";
    } else cell += char;
  }
  cells.push(cell);
  return cells.map((entry) => entry.trim());
}

function slug(text: string): string {
  return text.toLowerCase().replace(/\([^)]*\)/g, "").replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "");
}

/** The column a header cell names: by key, last part of the key, label or alias. */
function columnFor(columns: ScalarSpec[], header: string): ScalarSpec | undefined {
  const wanted = slug(header);
  if (!wanted) return undefined;
  return columns.find((column) => [column.key, column.key.split(".").slice(-1)[0], column.label, ...(column.aliases ?? [])].some((name) => slug(name) === wanted));
}

export interface ParsedRows {
  rows: Obj[];
  /** Header cells that matched no column. */
  ignored: string[];
  /** Whether the first line was read as a header. */
  header: boolean;
}

/**
 * Rows of text copied from a spreadsheet or a CSV file. A first line that
 * names columns decides the order; without one the cells are taken in the
 * order of the table's columns. Every row starts from `init`, so pasted rows
 * get the same defaults as added ones.
 */
export function parseRows(text: string, columns: ScalarSpec[], init: (index: number) => Obj): ParsedRows {
  const lines = text.split(/\r?\n/).filter((line) => line.trim() !== "");
  if (!lines.length) return { rows: [], ignored: [], header: false };
  const delimiter = lines[0].includes("\t") ? "\t" : lines[0].includes(";") && !lines[0].includes(",") ? ";" : ",";
  const first = splitLine(lines[0], delimiter);
  const matched = first.map((cell) => columnFor(columns, cell));
  const header = matched.some(Boolean) && first.every((cell) => cell === "" || !/^-?\d+([.,]\d+)?$/.test(cell));
  const order = header ? matched : columns.slice(0, first.length);
  const rows: Obj[] = [];
  for (const line of lines.slice(header ? 1 : 0)) {
    const cells = splitLine(line, delimiter);
    let row = init(rows.length);
    cells.forEach((cell, index) => {
      const column = order[index];
      if (!column || cell === "") return;
      row = setPath(row, column.key, normalise(column, fromText(column, cell)));
    });
    rows.push(row);
  }
  return { rows, ignored: header ? first.filter((cell, index) => cell !== "" && !matched[index]) : [], header };
}

/** Rows from the point features of a GeoJSON document; properties fill the columns they name. */
export function rowsFromGeojson(text: string, columns: ScalarSpec[], binding: PointBinding, init: (index: number) => Obj): Obj[] {
  const root = JSON.parse(text) as { type?: string; features?: unknown[] };
  const features = (root.type === "FeatureCollection" ? (root.features ?? []) : root.type === "Feature" ? [root] : []) as { geometry?: { type?: string; coordinates?: unknown }; properties?: Obj | null; id?: unknown }[];
  const rows: Obj[] = [];
  for (const feature of features) {
    const coordinates = feature.geometry?.type === "Point" ? (feature.geometry.coordinates as number[]) : null;
    if (!coordinates || !Number.isFinite(coordinates[0]) || !Number.isFinite(coordinates[1])) continue;
    let row = init(rows.length);
    const properties: Obj = { ...(feature.properties ?? {}) };
    if (properties.id === undefined && feature.id !== undefined) properties.id = feature.id;
    for (const [name, value] of Object.entries(properties)) {
      const column = columnFor(columns, name);
      if (!column || value === null || value === undefined || typeof value === "object") continue;
      row = setPath(row, column.key, normalise(column, column.kind === "text" ? String(value) : fromText(column, String(value))));
    }
    row = setPath(setPath(row, binding.lon, round6(coordinates[0])), binding.lat, round6(coordinates[1]));
    rows.push(row);
  }
  return rows;
}

export function round6(value: number): number {
  return Math.round(value * 1e6) / 1e6;
}

/** The rows as tab-separated text with a header line, for copying to a spreadsheet. */
export function rowsToText(columns: ScalarSpec[], rows: Obj[]): string {
  const lines = [columns.map((column) => column.key).join("\t")];
  for (const row of rows) lines.push(columns.map((column) => toText(column, getPath(row, column.key))).join("\t"));
  return lines.join("\n");
}

/** An id not yet used by `rows`: `prefix1`, `prefix2`, … */
export function freshId(prefix: string, rows: Obj[], key = "id"): string {
  const used = new Set(rows.map((row) => String(row[key] ?? "")));
  for (let index = rows.length + 1; ; index++) {
    const candidate = `${prefix}${index}`;
    if (!used.has(candidate)) return candidate;
  }
}

/** Issues for rows that share a value of `key`. */
export function uniqueIssues(rows: Obj[], key: string, noun: string): Issue[] {
  const seen = new Map<string, number>();
  const issues: Issue[] = [];
  rows.forEach((row, index) => {
    const value = row[key];
    if (value === undefined || value === "") return;
    const first = seen.get(String(value));
    if (first !== undefined) issues.push({ path: `${index}.${key}`, message: `Row ${first + 1} already uses this ${noun}` });
    else seen.set(String(value), index);
  });
  return issues;
}
