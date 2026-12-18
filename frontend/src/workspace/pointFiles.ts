/**
 * Turns the points of a file into the inputs of a tool: a point slot, the
 * stops of one route, or start and end pairs. Shared by the console and the
 * browser app; each reads the file its own way.
 */

export interface ReadPoint {
  id?: string;
  lon: number;
  lat: number;
  properties?: Record<string, unknown>;
}

export interface SlotPoint {
  id: string;
  lon: number;
  lat: number;
  weight?: number;
}

/** Most stops one route takes from a file: the start, the destination and the stops between. */
export const MAX_FILE_STOPS = 100;

const WEIGHT_KEYS = ["weight", "demand", "population", "count", "value"];

function weightOf(properties: Record<string, unknown> | undefined): number | undefined {
  if (!properties) return undefined;
  for (const key of WEIGHT_KEYS) {
    const value = properties[key];
    const number = typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : NaN;
    if (Number.isFinite(number)) return number;
  }
  return undefined;
}

function plural(count: number, one: string, many = `${one}s`): string {
  return `${count.toLocaleString("en-US")} ${count === 1 ? one : many}`;
}

/** Gives every point an id that no other point has: its own when it has one, else `<prefix>_<n>`. */
function uniqueIds(points: ReadPoint[], nextId: (prefix: string) => string, prefix: string): { ids: string[]; renamed: number } {
  const seen = new Set<string>();
  let renamed = 0;
  const ids = points.map((point) => {
    let id = (point.id ?? "").trim();
    if (id && seen.has(id)) renamed += 1;
    if (!id || seen.has(id)) id = nextId(prefix);
    seen.add(id);
    return id;
  });
  return { ids, renamed };
}

/**
 * The points of a slot. A slot with `max` keeps the first `max` points and
 * a note says how many were left out. A weighted slot takes the weight from
 * a `weight`, `demand` or `population` property.
 */
export function slotPoints(points: ReadPoint[], options: { prefix: string; max?: number; weighted?: boolean; label: string; nextId: (prefix: string) => string }): { points: SlotPoint[]; notes: string[] } {
  const notes: string[] = [];
  let kept = points;
  if (options.max !== undefined && points.length > options.max) {
    kept = points.slice(0, options.max);
    notes.push(options.max === 1
      ? `The file has ${plural(points.length, "point")}. ${options.label} takes one: the first is used.`
      : `The file has ${plural(points.length, "point")}. ${options.label} takes at most ${options.max.toLocaleString("en-US")}: the first ${options.max.toLocaleString("en-US")} are used.`);
  }
  const { ids, renamed } = uniqueIds(kept, options.nextId, options.prefix);
  if (renamed) notes.push(`New ids for ${plural(renamed, "point")} whose id came earlier in the file.`);
  return {
    points: kept.map((point, index) => {
      const out: SlotPoint = { id: ids[index], lon: point.lon, lat: point.lat };
      if (options.weighted) {
        const weight = weightOf(point.properties);
        if (weight !== undefined) out.weight = weight;
      }
      return out;
    }),
    notes,
  };
}

/**
 * One route through the points of a file, in file order: the first point is
 * the start, the last the destination, the others are stops between. At
 * most `max` points are used.
 */
export function routeStops(points: ReadPoint[], nextId: (prefix: string) => string, max = MAX_FILE_STOPS): { origin: SlotPoint; destination: SlotPoint; vias: SlotPoint[]; notes: string[] } {
  if (points.length < 2) throw new Error("A route needs at least two points: the file has " + plural(points.length, "point") + ".");
  const notes: string[] = [];
  let kept = points;
  if (points.length > max) {
    kept = points.slice(0, max);
    notes.push(`The file has ${plural(points.length, "point")}. A route takes at most ${max} stops: the first ${max} are used, the last of them is the destination.`);
  }
  const { ids } = uniqueIds(kept, nextId, "stop");
  const at = (index: number): SlotPoint => ({ id: ids[index], lon: kept[index].lon, lat: kept[index].lat });
  return { origin: at(0), destination: at(kept.length - 1), vias: kept.slice(1, -1).map((_, index) => at(index + 1)), notes };
}

export type PairBy = "id" | "order";

/**
 * Start and end pairs from a file of origins and a file of destinations.
 * By id, an origin goes with the destination of the same id; by order, the
 * first with the first. Points without a partner are left out and counted
 * in the notes. At most `max` pairs are kept.
 */
export function pairPoints(origins: ReadPoint[], destinations: ReadPoint[], by: PairBy, max = Infinity): { pairs: { origin: ReadPoint; destination: ReadPoint }[]; notes: string[] } {
  const notes: string[] = [];
  let pairs: { origin: ReadPoint; destination: ReadPoint }[] = [];
  if (by === "order") {
    const count = Math.min(origins.length, destinations.length);
    for (let i = 0; i < count; i++) pairs.push({ origin: origins[i], destination: destinations[i] });
    if (origins.length !== destinations.length) {
      notes.push(`${plural(origins.length, "origin")} and ${plural(destinations.length, "destination")}. Left out: the last ${plural(Math.abs(origins.length - destinations.length), origins.length > destinations.length ? "origin" : "destination")}, without a partner.`);
    }
  } else {
    const byId = new Map<string, ReadPoint>();
    let duplicate = 0;
    for (const destination of destinations) {
      const id = (destination.id ?? "").trim();
      if (!id) continue;
      if (byId.has(id)) duplicate += 1;
      else byId.set(id, destination);
    }
    let unmatched = 0;
    for (const origin of origins) {
      const match = byId.get((origin.id ?? "").trim());
      if (match) pairs.push({ origin, destination: match });
      else unmatched += 1;
    }
    if (!pairs.length) throw new Error("No origin has a destination with the same id. Match them by order, or set the id column.");
    if (unmatched) notes.push(`Left out: ${plural(unmatched, "origin")} without a destination of the same id.`);
    const unused = destinations.length - new Set(pairs.map((pair) => pair.destination)).size - duplicate;
    if (unused > 0) notes.push(`Not used: ${plural(unused, "destination")} without an origin of the same id.`);
    if (duplicate) notes.push(`Not used: ${plural(duplicate, "destination")} whose id came earlier in the file.`);
  }
  if (pairs.length > max) {
    notes.push(`${plural(pairs.length, "pair")}: this tool takes at most ${max.toLocaleString("en-US")}, so the first ${max.toLocaleString("en-US")} are used.`);
    pairs = pairs.slice(0, max);
  }
  if (!pairs.length) throw new Error("The files give no pairs.");
  return { pairs, notes };
}
