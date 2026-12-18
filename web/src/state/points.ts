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

/** The point files the app reads: CSV and GeoJSON in the page, GeoPackage and GeoParquet in the engine. */
export const POINT_FILE_ACCEPT = ".csv,.geojson,.json,.gpkg,.parquet,.geoparquet";

const ENGINE_FILE = /\.(gpkg|parquet|geoparquet)$/i;

interface FeatureLike {
  geometry?: { type?: string; coordinates?: unknown } | null;
  properties?: Record<string, unknown> | null;
}

/** A point for each feature: a point as it is, an area at the mean of its outer ring. */
export function featurePoints(features: FeatureLike[], idColumn?: string): { points: { id?: string; lon: number; lat: number; properties?: Record<string, unknown> }[]; areas: number } {
  const points: { id?: string; lon: number; lat: number; properties?: Record<string, unknown> }[] = [];
  let areas = 0;
  for (const feature of features) {
    const properties = feature.properties ?? {};
    const rawId = idColumn ? properties[idColumn] : (properties.id ?? properties.name);
    const id = rawId === undefined || rawId === null ? undefined : String(rawId);
    const geometry = feature.geometry;
    if (geometry?.type === "Point" && Array.isArray(geometry.coordinates)) {
      const [lon, lat] = geometry.coordinates as number[];
      if (Number.isFinite(lon) && Number.isFinite(lat)) points.push({ id, lon, lat, properties });
    } else if ((geometry?.type === "Polygon" || geometry?.type === "MultiPolygon") && Array.isArray(geometry.coordinates)) {
      const ring = (geometry.type === "Polygon" ? geometry.coordinates[0] : (geometry.coordinates as unknown[][])[0]?.[0]) as number[][] | undefined;
      if (!ring?.length) continue;
      const closed = ring.length > 1 && ring[0][0] === ring[ring.length - 1][0] && ring[0][1] === ring[ring.length - 1][1];
      const corners = closed ? ring.slice(0, -1) : ring;
      const lon = corners.reduce((sum, corner) => sum + corner[0], 0) / corners.length;
      const lat = corners.reduce((sum, corner) => sum + corner[1], 0) / corners.length;
      if (Number.isFinite(lon) && Number.isFinite(lat)) {
        points.push({ id, lon, lat, properties });
        areas += 1;
      }
    }
  }
  return { points, areas };
}

/**
 * Reads the points of a file for a tool. CSV and GeoJSON are read in the
 * page; GeoPackage and GeoParquet are read by the engine (`features_read`),
 * which needs no new engine build. `layer` names the GeoPackage table.
 */
export async function readAnyPointFile(file: File, options: { layer?: string; idColumn?: string } = {}): Promise<{ points: { id?: string; lon: number; lat: number; properties?: Record<string, unknown> }[]; warnings: string[]; format: string }> {
  const warnings: string[] = [];
  if (ENGINE_FILE.test(file.name)) {
    // Loaded on demand: the engine client is not needed to read CSV or GeoJSON.
    const { readFeatureFile, readPointFile } = await import("./extras");
    const collection = options.layer ? await readFeatureFile(file, { table: options.layer }) : await readPointFile(file);
    const { points, areas } = featurePoints(collection.features as FeatureLike[], options.idColumn);
    if (areas) warnings.push(`${areas.toLocaleString("en-US")} ${areas === 1 ? "area was" : "areas were"} reduced to the centre of ${areas === 1 ? "its" : "their"} outline.`);
    const lines = (collection as { lines_skipped?: number }).lines_skipped ?? 0;
    if (lines) warnings.push(`${lines.toLocaleString("en-US")} ${lines === 1 ? "line was" : "lines were"} left out.`);
    if (!points.length) throw new Error(`${file.name} has no points or areas.`);
    return { points, warnings, format: /\.gpkg$/i.test(file.name) ? "GeoPackage" : "GeoParquet" };
  }
  if (!/\.(csv|geojson|json)$/i.test(file.name)) throw new Error(`${file.name} is not a point file. Use CSV, GeoJSON, GeoPackage or GeoParquet.`);
  const read = await readPointsFile(file, "p");
  if (read.length >= MAX_FILE_POINTS) warnings.push(`The first ${MAX_FILE_POINTS.toLocaleString("en-US")} points of the file are used.`);
  return {
    points: read.map((point) => ({ id: point.id, lon: point.lon, lat: point.lat, properties: point.weight === undefined ? undefined : { weight: point.weight } })),
    warnings,
    format: /\.csv$/i.test(file.name) ? "CSV" : "GeoJSON",
  };
}
