/** The point editors use the same longitude-first order as GeoJSON and point files. */
export function readCoordinate(text: string) {
  const match = text.trim().match(/^([+-]?(?:\d+\.?\d*|\.\d+))(?:\s*[,;]\s*|\s+)([+-]?(?:\d+\.?\d*|\.\d+))$/);
  if (!match) return null;
  const lon = Number(match[1]);
  const lat = Number(match[2]);
  return Math.abs(lon) <= 180 && Math.abs(lat) <= 90 ? { lon, lat } : null;
}

type Location = { lon: number; lat: number; z?: number };

function location(value: unknown): Location | null {
  if (!value || typeof value !== "object") return null;
  const { lon, lat, z } = value as Partial<Location>;
  if (typeof lon !== "number" || typeof lat !== "number" || !(Math.abs(lon) <= 180 && Math.abs(lat) <= 90)) return null;
  return { lon, lat, ...(Number.isFinite(z) ? { z } : {}) };
}

/** Validate the whole paste before adding any routes to avoid silently dropping rows. */
export function readRoutes(text: string) {
  let records: unknown[];
  if (/^\s*[[{]/.test(text)) {
    const data = JSON.parse(text);
    records = Array.isArray(data) ? data : data.routes;
    if (!Array.isArray(records)) throw new Error("Provide an array of routes.");
    if (typeof records[0] === "number") records = [records];
  } else {
    records = text.split(/\r?\n/).filter((line) => line.trim()).map((line) => line.trim().split(/[ ,;\t]+/).map(Number));
  }
  if (!records.length) throw new Error("Paste at least one route.");
  return records.map((record, i) => {
    const row = record as { origin?: unknown; destination?: unknown } | null;
    const origin = location(Array.isArray(row) ? { lon: row[0], lat: row[1] } : row?.origin);
    const destination = location(Array.isArray(row) ? { lon: row[2], lat: row[3] } : row?.destination);
    if (!origin || !destination || (Array.isArray(row) && row.length !== 4)) {
      throw new Error(`Check route ${i + 1}. Enter two longitude, latitude pairs.`);
    }
    return { origin, destination };
  });
}

export function readPoints(text: string) {
  if (!/^\s*[[{]/.test(text)) {
    const lines = text.split(/\r?\n/).filter((line) => line.trim());
    if (!lines.length) throw new Error("Paste at least one point.");
    return lines.map((line, i) => {
      const pair = readCoordinate(line);
      if (!pair) throw new Error(`Check point ${i + 1}. Enter longitude, then latitude.`);
      return pair;
    });
  }
  const data = JSON.parse(text);
  const items: unknown[] = Array.isArray(data) ? data : data.points;
  if (!Array.isArray(items) || !items.length) throw new Error("Provide an array of points.");
  return items.map((item, index) => {
    const source = item as { id?: string; weight?: number };
    const position = location(Array.isArray(item) ? { lon: item[0], lat: item[1] } : item);
    if (!position) throw new Error(`Check the coordinates of point ${index + 1}.`);
    return {
      ...position,
      ...(source.id != null ? { id: String(source.id) } : {}),
      ...(Number.isFinite(source.weight) ? { weight: source.weight } : {}),
    };
  });
}
