/** Reading point files (CSV or GeoJSON) into a tool's point list. */

import { splitCsvLine } from "../geo/cells";
import { nextPointId, type InputPoint } from "./store";

const LON = ["lon", "lng", "long", "longitude", "x"];
const LAT = ["lat", "latitude", "y"];
const ID = ["id", "name", "label"];
const WEIGHT = ["weight", "demand", "value", "count", "population"];

/** Most points a tool takes from a file; more would not be usable on the map. */
export const MAX_FILE_POINTS = 50_000;

function column(header: string[], names: string[]): number {
  return header.findIndex((cell) => names.includes(cell.trim().toLowerCase()));
}

export function parsePointsCsv(text: string, prefix: string): InputPoint[] {
  const lines = text.split(/\r?\n/).filter((line) => line.trim() !== "");
  if (lines.length < 2) throw new Error("The file has no rows under its header line.");
  const delimiter = lines[0].includes(";") && !lines[0].includes(",") ? ";" : ",";
  const split = (line: string) => (delimiter === "," ? splitCsvLine(line) : line.split(";"));
  const header = split(lines[0]);
  const lon = column(header, LON);
  const lat = column(header, LAT);
  if (lon < 0 || lat < 0) throw new Error("The file needs a header line with lon and lat columns (longitude/latitude or x/y also work).");
  const id = column(header, ID);
  const weight = column(header, WEIGHT);
  const points: InputPoint[] = [];
  const seen = new Set<string>();
  for (const line of lines.slice(1)) {
    const cells = split(line);
    const x = Number(cells[lon]);
    const y = Number(cells[lat]);
    if (!Number.isFinite(x) || !Number.isFinite(y) || Math.abs(x) > 180 || Math.abs(y) > 90) continue;
    let name = id >= 0 ? (cells[id] ?? "").trim() : "";
    if (!name || seen.has(name)) name = nextPointId(prefix);
    seen.add(name);
    const point: InputPoint = { id: name, lon: x, lat: y };
    if (weight >= 0 && cells[weight] !== undefined && cells[weight].trim() !== "" && Number.isFinite(Number(cells[weight]))) point.weight = Number(cells[weight]);
    points.push(point);
    if (points.length >= MAX_FILE_POINTS) break;
  }
  if (!points.length) throw new Error("No row of the file has usable coordinates.");
  return points;
}

export function parsePointsGeojson(text: string, prefix: string): InputPoint[] {
  const root = JSON.parse(text) as { type?: string; features?: { geometry?: { type?: string; coordinates?: number[] }; properties?: Record<string, unknown>; id?: unknown }[] };
  const features = root.type === "FeatureCollection" ? (root.features ?? []) : root.type === "Feature" ? [root as never] : [];
  const points: InputPoint[] = [];
  const seen = new Set<string>();
  for (const feature of features as NonNullable<typeof root.features>) {
    if (feature.geometry?.type !== "Point" || !Array.isArray(feature.geometry.coordinates)) continue;
    const [lon, lat] = feature.geometry.coordinates;
    if (!Number.isFinite(lon) || !Number.isFinite(lat)) continue;
    const properties = feature.properties ?? {};
    let name = String(properties.id ?? properties.name ?? feature.id ?? "").trim();
    if (!name || seen.has(name)) name = nextPointId(prefix);
    seen.add(name);
    const point: InputPoint = { id: name, lon, lat };
    const weight = Number(properties.weight ?? properties.demand ?? properties.population);
    if (Number.isFinite(weight)) point.weight = weight;
    points.push(point);
    if (points.length >= MAX_FILE_POINTS) break;
  }
  if (!points.length) throw new Error("The file has no point features.");
  return points;
}

export async function readPointsFile(file: File, prefix: string): Promise<InputPoint[]> {
  const text = await file.text();
  return file.name.toLowerCase().endsWith(".csv") ? parsePointsCsv(text, prefix) : parsePointsGeojson(text, prefix);
}
