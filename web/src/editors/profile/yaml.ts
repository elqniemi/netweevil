/**
 * The YAML side of a profile: reading the text, and writing a change of the
 * form into it. A change touches only the values that differ, so comments,
 * blank lines, quotes and the order of the file stay as the user wrote them.
 */

import { Document, LineCounter, Pair, isAlias, isMap, isNode, isScalar, isSeq, parseDocument, visit, type Node, type ParsedNode, type YAMLMap, type YAMLSeq } from "yaml";
import { isObj, type Obj } from "../schema";

/** The order new sections are written in: the order of the schema. */
export const SECTION_ORDER = ["profile", "cost", "speeds", "speed_rules", "exclude_rules", "factors", "slope_model", "facilities", "components", "temporal", "direction", "turns", "ferry", "preferences", "vehicle", "returns"];

export interface YamlProblem {
  message: string;
  /** Line of the text, from 1. */
  line: number | null;
}

export type ReadYaml = { value: Obj; problem: null } | { value: null; problem: YamlProblem };

const same = (a: unknown, b: unknown) => a === b || JSON.stringify(a) === JSON.stringify(b);

export function readYaml(text: string): ReadYaml {
  const lines = new LineCounter();
  const doc = parseDocument(text, { lineCounter: lines, prettyErrors: false });
  const error = doc.errors[0];
  if (error) return { value: null, problem: { message: error.message, line: lines.linePos(error.pos[0]).line } };
  try {
    const value = doc.toJS() as unknown;
    if (isObj(value)) return { value, problem: null };
    return { value: null, problem: { message: value === null ? "The document is empty" : "A profile is a list of sections such as `profile:` and `speed_rules:`", line: 1 } };
  } catch (cause) {
    return { value: null, problem: { message: (cause as Error).message, line: null } };
  }
}

/** A new document with the sections in the order of the schema. */
export function writeYaml(value: Obj): string {
  const keys = Object.keys(value).sort((a, b) => order(a) - order(b));
  const doc = new Document(Object.fromEntries(keys.map((key) => [key, value[key]])));
  if (isMap(doc.contents)) {
    doc.contents.items.forEach((pair, index) => {
      if (index > 0 && isNode(pair.key)) pair.key.spaceBefore = true;
    });
  }
  return doc.toString({ lineWidth: 0 });
}

function order(key: string): number {
  const index = SECTION_ORDER.indexOf(key);
  return index < 0 ? SECTION_ORDER.length : index;
}

/** `text`, which means `before`, changed so that it means `after`. */
export function patchYaml(text: string, before: Obj, after: Obj): string {
  if (same(before, after)) return text;
  const doc = parseDocument(text);
  let shared = false;
  visit(doc, {
    Alias() {
      shared = true;
      return visit.BREAK;
    },
  });
  // Values used in more than one place (anchors) cannot be changed in one of them; write the document anew.
  if (shared || doc.errors.length || !isMap(doc.contents)) return writeYaml(after);
  patchMap(doc, doc.contents as YAMLMap, before, after, true);
  return doc.toString({ lineWidth: 0, indentSeq: !/^[A-Za-z_]+:[^\S\n]*(#[^\n]*)?\n-/m.test(text) });
}

type AnyDocument = Document<ParsedNode> | Document;

function patchMap(doc: AnyDocument, map: YAMLMap, before: Obj, after: Obj, root = false): void {
  for (const key of Object.keys(before)) if (!(key in after)) map.delete(key);
  for (const [key, value] of Object.entries(after)) {
    if (key in before && same(before[key], value)) continue;
    const current = map.get(key, true) as Node | undefined;
    const next = patchNode(doc, current, before[key], value);
    if (map.has(key)) {
      if (next !== current) map.set(key, next);
      continue;
    }
    const pair = doc.createPair(key, value) as Pair<never, never>;
    const at = root ? map.items.findIndex((item) => order(String(isScalar(item.key) ? item.key.value : item.key)) > order(key)) : -1;
    if (root && at !== 0 && isNode(pair.key)) (pair.key as Node & { spaceBefore?: boolean }).spaceBefore = true;
    if (at < 0) map.items.push(pair);
    else map.items.splice(at, 0, pair);
  }
}

function patchNode(doc: AnyDocument, node: Node | undefined, before: unknown, after: unknown): Node {
  if (isMap(node) && isObj(before) && isObj(after)) {
    patchMap(doc, node as YAMLMap, before, after);
    return node;
  }
  if (isSeq(node) && Array.isArray(before) && Array.isArray(after) && node.items.length === before.length) {
    patchSeq(doc, node as YAMLSeq, before, after);
    return node;
  }
  if (isScalar(node) && !isObj(after) && !Array.isArray(after)) {
    node.value = after;
    // How the old number was written ("0.0") says nothing about the new one.
    delete node.source;
    delete node.format;
    delete node.minFractionDigits;
    return node;
  }
  return doc.createNode(after) as Node;
}

/** Rows that moved keep their node, and with it their comments; a changed row is patched. */
function patchSeq(doc: AnyDocument, seq: YAMLSeq, before: unknown[], after: unknown[]): void {
  const nodes = seq.items as Node[];
  const left = before.map((_, index) => index);
  const items: (Node | undefined)[] = after.map((value, index) => {
    const exact = left.findIndex((old) => old === index && same(before[old], value));
    const at = exact >= 0 ? exact : left.findIndex((old) => same(before[old], value) && !(old < after.length && same(after[old], value)));
    return at < 0 ? undefined : nodes[left.splice(at, 1)[0]];
  });
  const patchable = before.length === after.length;
  seq.items = items.map((node, index) => {
    if (node) return node;
    const old = patchable ? left.shift() : undefined;
    return old === undefined ? (doc.createNode(after[index]) as Node) : patchNode(doc, nodes[old], before[old], after[index]);
  });
}

/** The line (from 1) where the value of a path is written, or of the nearest value above it. */
export function lineOfPath(text: string, path: string): number | null {
  const lines = new LineCounter();
  const doc = parseDocument(text, { lineCounter: lines });
  let node: unknown = doc.contents;
  let start: number | null = null;
  for (const segment of path.split(".").filter(Boolean)) {
    if (isAlias(node)) node = node.resolve(doc);
    if (isMap(node)) {
      const pair: Pair | undefined = node.items.find((item) => String(isScalar(item.key) ? item.key.value : item.key) === segment);
      if (!pair) break;
      start = (isNode(pair.key) ? pair.key.range?.[0] : undefined) ?? start;
      node = pair.value;
    } else if (isSeq(node)) {
      const item = node.items[Number(segment)];
      if (!isNode(item)) break;
      start = item.range?.[0] ?? start;
      node = item;
    } else break;
  }
  return start === null ? null : lines.linePos(start).line;
}

/** The documents of a file that holds several, separated by `---` lines. */
export function splitYaml(text: string): string[] {
  return text
    .split(/^---[^\S\n]*(?:#[^\n]*)?$/m)
    .map((part) => part.replace(/^\s*\n/, ""))
    .filter((part) => part.split("\n").some((line) => line.trim() !== "" && !line.trim().startsWith("#")))
    .map((part) => (part.endsWith("\n") ? part : `${part}\n`));
}

/** Several profiles as one file. */
export function joinYaml(parts: string[]): string {
  return parts.map((part) => part.trimEnd()).join("\n---\n") + "\n";
}
