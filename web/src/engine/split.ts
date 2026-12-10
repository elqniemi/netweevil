/**
 * One large request as several smaller ones, for the workers of the pool,
 * and the replies put back together. A request is split only along a list
 * whose items the engine answers independently of each other (the origins
 * of a matrix, the pairs of an OD batch), so the merged result has the rows
 * of the unsplit one in the same order.
 */

type Obj = Record<string, unknown>;

const isObj = (value: unknown): value is Obj => typeof value === "object" && value !== null && !Array.isArray(value);

export interface SplitPlan {
  /** Request bodies, in the order their replies are merged. */
  parts: unknown[];
  /** The reply of the whole request from the replies of the parts. */
  merge(replies: unknown[]): unknown;
}

interface Rule {
  /** Where the list to split is in the request body. */
  list: string[];
  /** Fewest items worth a part of its own. */
  minPerPart: number;
  /** Lists of the result that are joined end to end. */
  concat: string[];
  /** Counts of the result that are added up. Other members come from the first part. */
  sum: string[];
  /** False when this request cannot be split although its path can. */
  applies?(body: Obj): boolean;
}

const RULES: Record<string, Rule> = {
  "/v1/matrix": {
    list: ["request", "origins", "points"],
    minPerPart: 8,
    concat: ["cells", "diagnostics"],
    sum: ["origin_count", "cell_count", "succeeded_count", "failed_count", "ignored_count"],
  },
  "/v1/od": {
    list: ["request", "pairs"],
    minPerPart: 8,
    concat: ["pairs", "diagnostics"],
    sum: ["pair_count", "succeeded_count", "failed_count", "ignored_count"],
  },
  "/v1/accessibility": {
    list: ["request", "origins", "points"],
    minPerPart: 4,
    concat: ["rows", "diagnostics"],
    sum: ["origin_count", "row_count", "succeeded_count", "failed_count", "skipped_origin_count"],
  },
  "/v1/service-area": {
    list: ["request", "origins"],
    minPerPart: 1,
    concat: ["features", "summaries", "segments", "diagnostics"],
    sum: ["origin_count", "processed_origin_count", "skipped_origin_count", "fallback_origin_count"],
    // Merged and cut areas depend on every origin at once; overlapping ones are one area per origin.
    applies: (body) => isObj(body.request) && body.request.multi_origin_mode === "overlap",
  },
  "/v1/service-area-sequence": {
    list: ["request", "departure_times"],
    minPerPart: 1,
    concat: ["frames"],
    sum: ["frame_count"],
  },
};

function at(root: unknown, path: string[]): unknown {
  let current = root;
  for (const key of path) {
    if (!isObj(current)) return undefined;
    current = current[key];
  }
  return current;
}

function withAt(root: Obj, path: string[], value: unknown): Obj {
  if (path.length === 0) return root;
  const [head, ...rest] = path;
  return { ...root, [head]: rest.length ? withAt((root[head] ?? {}) as Obj, rest, value) : value };
}

/** The path of a request without its query. */
function bare(path: string): string {
  const cut = path.indexOf("?");
  return cut < 0 ? path : path.slice(0, cut);
}

/** Even contiguous ranges of `count` items: at most `parts`, none shorter than `minPerPart`. */
export function ranges(count: number, parts: number, minPerPart = 1): [number, number][] {
  const wanted = Math.max(1, Math.min(parts, Math.floor(count / Math.max(1, minPerPart))));
  const out: [number, number][] = [];
  for (let index = 0; index < wanted; index++) {
    const start = Math.floor((index * count) / wanted);
    const end = Math.floor(((index + 1) * count) / wanted);
    if (end > start) out.push([start, end]);
  }
  return out;
}

/**
 * Splits `body` for `parts` workers, or returns null when the request is
 * not one that can be split (the path has no rule, the reply is not JSON,
 * the list is too short).
 */
export function splitRequest(path: string, body: unknown, parts: number): SplitPlan | null {
  if (parts < 2 || !isObj(body)) return null;
  // Other formats (GeoJSON, Arrow) are whole documents that do not join end to end.
  if (path.includes("format=") && !/[?&]format=json(&|$)/.test(path)) return null;
  const rule = RULES[bare(path)];
  if (!rule || (rule.applies && !rule.applies(body))) return null;
  const list = at(body, rule.list);
  if (!Array.isArray(list)) return null;
  const cut = ranges(list.length, parts, rule.minPerPart);
  if (cut.length < 2) return null;
  return {
    parts: cut.map(([start, end]) => withAt(body, rule.list, list.slice(start, end))),
    merge: (replies) => mergeReplies(rule, replies),
  };
}

function mergeReplies(rule: Rule, replies: unknown[]): unknown {
  const first = replies[0];
  if (!isObj(first)) return first;
  // The result is under `result`; some replies are the result itself.
  const wrapped = isObj(first.result);
  const results = replies.map((reply) => (wrapped ? (reply as Obj).result : reply) as Obj);
  const merged: Obj = { ...results[0] };
  for (const key of rule.concat) {
    if (!results.some((result) => Array.isArray(result[key]))) continue;
    merged[key] = results.flatMap((result) => (Array.isArray(result[key]) ? (result[key] as unknown[]) : []));
  }
  for (const key of rule.sum) {
    if (!results.some((result) => typeof result[key] === "number")) continue;
    merged[key] = results.reduce((total, result) => total + (typeof result[key] === "number" ? (result[key] as number) : 0), 0);
  }
  // A warning that every part repeats is said once.
  if (results.some((result) => Array.isArray(result.warnings))) {
    merged.warnings = [...new Set(results.flatMap((result) => (Array.isArray(result.warnings) ? (result.warnings as string[]) : [])))];
  }
  return wrapped ? { ...first, result: merged } : merged;
}
