// Point tables that a panel reads from a file: CSV with a header row, or
// GeoJSON point features. The names of the position columns are those the
// API accepts.

export interface PointRow {
  lon: number;
  lat: number;
  /** The other columns or properties, as text or numbers. */
  fields: Record<string, string | number>;
}

export interface PointTable {
  kind: "csv" | "geojson";
  columns: string[];
  rows: PointRow[];
  /** Rows without a usable position. */
  skipped: number;
}

const LON_NAMES = ["lon", "lng", "longitude", "x"];
const LAT_NAMES = ["lat", "latitude", "y"];
const WKT_NAMES = ["wkt", "geometry", "geom"];

/** Splits one CSV line; quotes may hold the delimiter and doubled quotes. */
function splitLine(line: string, delimiter: string): string[] {
  const out: string[] = [];
  let cell = "";
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quoted) {
      if (ch === '"' && line[i + 1] === '"') {
        cell += '"';
        i += 1;
      } else if (ch === '"') quoted = false;
      else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === delimiter) {
      out.push(cell);
      cell = "";
    } else cell += ch;
  }
  out.push(cell);
  return out.map((c) => c.trim());
}

function delimiterOf(header: string): string {
  const counts = [",", ";", "\t"].map((d) => [d, header.split(d).length] as const);
  counts.sort((a, b) => b[1] - a[1]);
  return counts[0][0];
}

function scalar(text: string): string | number {
  if (text === "") return "";
  const n = Number(text);
  return Number.isFinite(n) ? n : text;
}

function parseCsv(text: string): PointTable {
  const lines = text.split(/\r?\n/).filter((line) => line.trim() !== "");
  if (lines.length < 2) throw new Error("The CSV file needs a header row and at least one data row");
  const delimiter = delimiterOf(lines[0]);
  const columns = splitLine(lines[0], delimiter);
  const lower = columns.map((c) => c.toLowerCase());
  const lonAt = lower.findIndex((c) => LON_NAMES.includes(c));
  const latAt = lower.findIndex((c) => LAT_NAMES.includes(c));
  const wktAt = lower.findIndex((c) => WKT_NAMES.includes(c));
  if ((lonAt < 0 || latAt < 0) && wktAt < 0) throw new Error("The CSV file needs lon and lat columns, or a wkt column of points");
  const rows: PointRow[] = [];
  let skipped = 0;
  for (const line of lines.slice(1)) {
    const cells = splitLine(line, delimiter);
    let lon = NaN;
    let lat = NaN;
    if (lonAt >= 0 && latAt >= 0) {
      lon = Number(cells[lonAt]);
      lat = Number(cells[latAt]);
    } else {
      const m = (cells[wktAt] ?? "").match(/POINT\s*(?:Z\s*)?\(\s*(-?[\d.eE+-]+)\s+(-?[\d.eE+-]+)/i);
      if (m) {
        lon = Number(m[1]);
        lat = Number(m[2]);
      }
    }
    if (!Number.isFinite(lon) || !Number.isFinite(lat) || cells[lonAt >= 0 ? lonAt : wktAt] === "") {
      skipped += 1;
      continue;
    }
    const fields: Record<string, string | number> = {};
    columns.forEach((column, i) => {
      if (i !== lonAt && i !== latAt && i !== wktAt) fields[column] = scalar(cells[i] ?? "");
    });
    rows.push({ lon, lat, fields });
  }
  return { kind: "csv", columns: columns.filter((_, i) => i !== lonAt && i !== latAt && i !== wktAt), rows, skipped };
}

function parseGeojson(value: unknown): PointTable {
  const root = value as { type?: string; features?: unknown[] } | null;
  const list = root?.type === "FeatureCollection" && Array.isArray(root.features) ? root.features : root?.type === "Feature" ? [root] : null;
  if (!list) throw new Error("The GeoJSON file needs a FeatureCollection of points");
  const rows: PointRow[] = [];
  const columns: string[] = [];
  const seen = new Set<string>();
  let skipped = 0;
  for (const item of list as { geometry?: { type?: string; coordinates?: unknown }; properties?: Record<string, unknown> | null; id?: unknown }[]) {
    const c = item?.geometry?.type === "Point" ? (item.geometry.coordinates as unknown[]) : null;
    if (!c || typeof c[0] !== "number" || typeof c[1] !== "number") {
      skipped += 1;
      continue;
    }
    const fields: Record<string, string | number> = {};
    if (typeof item.id === "string" || typeof item.id === "number") fields.id = item.id;
    for (const [key, v] of Object.entries(item.properties ?? {})) {
      if (typeof v === "number" || typeof v === "string") fields[key] = v;
      else if (typeof v === "boolean") fields[key] = String(v);
    }
    for (const key of Object.keys(fields)) if (!seen.has(key)) (seen.add(key), columns.push(key));
    rows.push({ lon: c[0], lat: c[1], fields });
  }
  return { kind: "geojson", columns, rows, skipped };
}

/** Reads a CSV or GeoJSON point table. The content decides the format. */
export function parsePointTable(text: string): PointTable {
  const trimmed = text.trimStart();
  if (trimmed.startsWith("{") || trimmed.startsWith("[")) {
    let value: unknown;
    try {
      value = JSON.parse(text);
    } catch {
      throw new Error("The file is not valid GeoJSON");
    }
    return parseGeojson(value);
  }
  return parseCsv(text);
}

function numberOf(fields: Record<string, string | number>, names: string[]): number | undefined {
  for (const name of names) {
    const v = fields[name];
    if (typeof v === "number") return v;
  }
  return undefined;
}

/** A row as a vehicle routing job: the columns that `analyze vrp --jobs` reads. */
export function jobFromRow(row: PointRow, fallbackId: string) {
  const f = row.fields;
  const id = f.id !== undefined && f.id !== "" ? String(f.id) : fallbackId;
  return {
    id,
    lon: row.lon,
    lat: row.lat,
    weight: numberOf(f, ["delivery", "demand", "weight", "amount"]),
    pickup: numberOf(f, ["pickup"]),
    service_s: numberOf(f, ["service_s"]),
    earliest_s: numberOf(f, ["earliest_s"]),
    latest_s: numberOf(f, ["latest_s"]),
  };
}
