/**
 * Points of an analysis from a file: `POST /v1/points/read`. The console
 * sends the bytes of the file as they are; the server reads GeoJSON, CSV,
 * GeoPackage and GeoParquet and answers with points in WGS84.
 */

import { ApiError, apiRequest, type Timing } from "./client";

/** File name endings the server reads, and the format each one selects. */
export const POINT_FILE_TYPES: { ext: string; format: string }[] = [
  { ext: ".geojson", format: "GeoJSON" },
  { ext: ".json", format: "GeoJSON" },
  { ext: ".csv", format: "CSV" },
  { ext: ".gpkg", format: "GeoPackage" },
  { ext: ".parquet", format: "GeoParquet" },
  { ext: ".geoparquet", format: "GeoParquet" },
];

export const POINT_FILE_ACCEPT = POINT_FILE_TYPES.map((type) => type.ext).join(",");

/** The format a file name selects, or null when the server does not read it. */
export function pointFileFormat(name: string): string | null {
  const lower = name.toLowerCase();
  return POINT_FILE_TYPES.find((type) => lower.endsWith(type.ext))?.format ?? null;
}

/** Which of the read options apply to a format: the layer of a GeoPackage, the id column and the CRS of a table. */
export function pointFileOptionsFor(format: string | null): { layer: boolean; idColumn: boolean; crs: boolean } {
  return {
    layer: format === "GeoPackage",
    idColumn: format !== null,
    crs: format === "CSV" || format === "GeoPackage" || format === "GeoParquet",
  };
}

export interface PointFileOptions {
  /** Table of a GeoPackage. */
  layer?: string;
  /** Column that holds the id of each point. */
  idColumn?: string;
  /** Coordinate system of the file, as `EPSG:<code>`, when the file does not say it. */
  crs?: string;
}

export interface FilePoint {
  id: string;
  lon: number;
  lat: number;
  properties?: Record<string, unknown>;
}

export interface PointFileAnswer {
  format: string;
  count: number;
  points: FilePoint[];
  warnings: string[];
}

/** The path with its query string. Empty options are left out. */
export function pointFilePath(filename: string, options: PointFileOptions = {}): string {
  const query = new URLSearchParams({ filename });
  if (options.layer?.trim()) query.set("layer", options.layer.trim());
  if (options.idColumn?.trim()) query.set("id_column", options.idColumn.trim());
  if (options.crs?.trim()) query.set("crs", options.crs.trim());
  return `/v1/points/read?${query.toString()}`;
}

/** An error of the point file reader, with the message to show. */
export class PointFileError extends Error {
  timing: Timing | null;
  constructor(message: string, timing: Timing | null) {
    super(message);
    this.timing = timing;
  }
}

function asAnswer(data: unknown): PointFileAnswer {
  const body = (typeof data === "object" && data !== null ? data : {}) as Partial<PointFileAnswer>;
  if (!Array.isArray(body.points)) throw new Error("The answer has no points.");
  const points: FilePoint[] = [];
  for (const point of body.points as Partial<FilePoint>[]) {
    if (typeof point?.lon !== "number" || typeof point.lat !== "number" || !Number.isFinite(point.lon) || !Number.isFinite(point.lat)) continue;
    points.push({ id: point.id === undefined || point.id === null ? "" : String(point.id), lon: point.lon, lat: point.lat, properties: point.properties ?? undefined });
  }
  return {
    format: typeof body.format === "string" ? body.format : "",
    count: typeof body.count === "number" ? body.count : points.length,
    points,
    warnings: Array.isArray(body.warnings) ? body.warnings.map(String) : [],
  };
}

/**
 * Sends a file to the server and returns its points. The error of a failed
 * read is the server's message; a server without the endpoint gets a
 * message that says so.
 */
export async function readPointFile(base: string, file: Blob & { name: string }, options: PointFileOptions = {}, signal?: AbortSignal): Promise<{ answer: PointFileAnswer; timing: Timing }> {
  if (!pointFileFormat(file.name)) {
    throw new PointFileError(`${file.name} is not a point file the server reads. Use ${POINT_FILE_TYPES.map((type) => type.ext).join(", ")}.`, null);
  }
  try {
    const response = await apiRequest(base, pointFilePath(file.name, options), { tool: "points", method: "POST", rawBody: file, signal });
    return { answer: asAnswer(response.data), timing: response.timing };
  } catch (error) {
    if (error instanceof ApiError) {
      const message = error.status === 404 || error.status === 405
        ? "This server cannot read point files (POST /v1/points/read). It is older than the console."
        : error.status === 413
          ? `${file.name} is larger than the server accepts.`
          : error.message;
      throw new PointFileError(message, error.timing);
    }
    throw new PointFileError((error as Error).message, null);
  }
}

/** Points as GeoJSON, for the tables of the request forms. */
export function pointsAsGeojson(points: { id?: string; lon: number; lat: number; properties?: Record<string, unknown> }[]): { type: "FeatureCollection"; features: unknown[] } {
  return {
    type: "FeatureCollection",
    features: points.map((point) => ({ type: "Feature", geometry: { type: "Point", coordinates: [point.lon, point.lat] }, properties: { ...(point.id ? { id: point.id } : {}), ...(point.properties ?? {}) } })),
  };
}
