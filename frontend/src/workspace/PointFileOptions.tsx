/** The read options of a point file: the table of a GeoPackage, the id column and the coordinate system. */

export interface FileReadOptions {
  layer?: string;
  idColumn?: string;
  crs?: string;
}

/** Reads the points of a file, the way the app can: through the API, or in the page. */
export type PointFileReader = (file: File, options: FileReadOptions) => Promise<{ points: { id?: string; lon: number; lat: number; properties?: Record<string, unknown> }[]; warnings: string[]; format?: string }>;

const EXTENSIONS: [RegExp, string][] = [
  [/\.gpkg$/i, "gpkg"],
  [/\.(parquet|geoparquet)$/i, "parquet"],
  [/\.csv$/i, "csv"],
  [/\.(geojson|json)$/i, "geojson"],
];

function kindOf(name: string | null): string | null {
  if (!name) return null;
  return EXTENSIONS.find(([pattern]) => pattern.test(name))?.[1] ?? null;
}

/**
 * A closed group with the options that apply to the chosen file: the
 * layer for a GeoPackage, the coordinate system for a table without one, the
 * id column for all. Before a file is chosen it offers all three.
 */
export function PointFileOptions({ value, onChange, fileName, fields = ["layer", "idColumn", "crs"] }: {
  value: FileReadOptions;
  onChange: (next: FileReadOptions) => void;
  fileName: string | null;
  /** The options the app can apply. */
  fields?: (keyof FileReadOptions)[];
}) {
  const kind = kindOf(fileName);
  const shown = fields.filter((field) => kind === null || (field === "layer" ? kind === "gpkg" : field === "crs" ? kind !== "geojson" : true));
  if (!shown.length) return null;
  const set = (key: keyof FileReadOptions, text: string) => onChange({ ...value, [key]: text || undefined });
  const given = Object.values(value).filter(Boolean).length;
  return (
    <details className="point-file-options">
      <summary>File options{given ? ` (${given})` : ""}</summary>
      {shown.includes("layer") && (
        <label>Layer
          <input type="text" value={value.layer ?? ""} placeholder="The only table" spellCheck={false} onChange={(event) => set("layer", event.target.value)} />
        </label>
      )}
      {shown.includes("idColumn") && (
        <label>Id column
          <input type="text" value={value.idColumn ?? ""} placeholder="id" spellCheck={false} onChange={(event) => set("idColumn", event.target.value)} />
        </label>
      )}
      {shown.includes("crs") && (
        <label>Coordinate system
          <input type="text" value={value.crs ?? ""} placeholder="EPSG:4326" spellCheck={false} onChange={(event) => set("crs", event.target.value)} />
        </label>
      )}
    </details>
  );
}
