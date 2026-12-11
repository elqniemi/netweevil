/**
 * How much memory the engine may use, and what a job is expected to need.
 * The numbers decide whether a job starts, is split, or is refused with a
 * way to make it smaller, so the page is not the place that finds out.
 */

export const PAGE_BYTES = 65536;
/** A 32-bit WebAssembly memory cannot grow past this. */
export const WASM_LIMIT_BYTES = 4 * 1024 ** 3;
/** The largest maximum browsers accept for a 64-bit memory. The 64-bit engine module is linked for it too. */
export const WASM64_LIMIT_BYTES = 16 * 1024 ** 3;
const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

export interface MemoryBudget {
  /** Device memory the browser reports, in GiB; null when it does not say. */
  deviceGib: number | null;
  /** Bytes all engine workers together may hold. */
  totalBytes: number;
  /** Ceiling of one worker. */
  workerBytes: number;
}

/**
 * The default budget: half of the device memory, because the browser, the
 * map and the rest of the system need the other half. Browsers report at
 * most 8 GiB, and some report nothing; those get the 8 GiB assumption's
 * smaller sibling so an older laptop is not overcommitted. `automaticBytes`
 * is the limit the memory probe arrived at (`probe.ts`); it replaces the
 * rule when the probe has run. A limit the user set wins over both and has
 * no upper bound: above what one worker can hold it is spread over several.
 * `workerLimitBytes` is what one worker can hold here: 4 GB, or more when
 * the 64-bit engine can run (`memory64.ts`).
 */
export function defaultBudget(
  deviceGib: number | null | undefined,
  overrideBytes?: number | null,
  automaticBytes?: number | null,
  workerLimitBytes: number = WASM_LIMIT_BYTES,
): MemoryBudget {
  const device = deviceGib ?? null;
  const total = overrideBytes ?? automaticBytes ?? Math.max(GIB, (device ?? 4) * GIB * 0.5);
  return {
    deviceGib: device,
    totalBytes: total,
    workerBytes: Math.min(total, workerLimitBytes),
  };
}

/** The ceiling of a worker in pages, for a module with a 32-bit or a 64-bit memory. */
export function pagesFor(bytes: number, memory64 = false): number {
  const largest = (memory64 ? WASM64_LIMIT_BYTES : WASM_LIMIT_BYTES) / PAGE_BYTES;
  return Math.max(256, Math.min(largest, Math.floor(bytes / PAGE_BYTES)));
}

export interface ImportEstimate {
  /** Peak memory of the import worker. */
  peakBytes: number;
  /** Memory the loaded dataset holds afterwards, with one profile. */
  loadedBytes: number;
  /** Storage the imported dataset takes. */
  storedBytes: number;
}

/**
 * Peak memory of an OpenStreetMap import, from the size of the extract.
 * Measured in Chromium on six regional Geofabrik extracts. The peak grows
 * close to linearly with the file; the share of the file that is routable
 * network differs by region. The figures carry a margin: an estimate that is
 * too low is the expensive mistake.
 */
export function estimateOsmImport(fileBytes: number): ImportEstimate {
  return {
    peakBytes: Math.round(96 * MIB + fileBytes * IMPORT_PEAK_PER_BYTE),
    loadedBytes: Math.round(64 * MIB + fileBytes * LOADED_PER_BYTE),
    storedBytes: Math.round(fileBytes * STORED_PER_BYTE),
  };
}

/**
 * Measured import peaks per extract byte: 2.9 (Zuid-Holland), 3.1
 * (Groningen), 4.0 (Drenthe), 4.8 (Bremen), 5.5 (Berlin) and 5.9
 * (Luxembourg). With the fixed part this leaves a margin of a quarter or
 * more on each; docs/guides/browser-app.md says how to measure another.
 */
export const IMPORT_PEAK_PER_BYTE = 6;
/**
 * Calibrated against the Groningen extract (56.8 MB) alone: the loaded
 * dataset with one car profile held 483 MB.
 */
export const LOADED_PER_BYTE = 10;
export const STORED_PER_BYTE = 2.2;

/** A GTFS feed expands to roughly this many bytes of memory per zipped byte. */
export function estimateGtfsImport(fileBytes: number): ImportEstimate {
  return {
    peakBytes: Math.round(64 * MIB + fileBytes * 30),
    loadedBytes: Math.round(32 * MIB + fileBytes * 8),
    storedBytes: Math.round(fileBytes * 4),
  };
}

export type Verdict =
  | { kind: "fits" }
  /** Runs, but close to the ceiling. */
  | { kind: "tight"; shareOfCeiling: number }
  /** Would not fit; the job is not started. */
  | { kind: "too-large"; neededBytes: number; ceilingBytes: number };

export function judge(neededBytes: number, ceilingBytes: number): Verdict {
  if (neededBytes > ceilingBytes) return { kind: "too-large", neededBytes, ceilingBytes };
  const share = neededBytes / ceilingBytes;
  return share > 0.7 ? { kind: "tight", shareOfCeiling: share } : { kind: "fits" };
}

/** Bytes of JSON one matrix cell takes in a result, measured. */
export const MATRIX_CELL_JSON_BYTES = 420;
/** Largest matrix returned as one in-memory result and drawn in the table. */
export const MATRIX_INLINE_CELLS = 40_000;
/** Reply size one chunk of a streamed matrix aims for. */
const MATRIX_CHUNK_BYTES = 24 * MIB;

export interface MatrixPlan {
  cells: number;
  /** Whether the cells go to a file instead of the page. */
  streamed: boolean;
  rowsPerChunk: number;
  chunks: number;
  /** Size of the CSV file a streamed matrix writes. */
  fileBytes: number;
}

/** Splits a matrix so no single reply is larger than a chunk. */
export function planMatrix(origins: number, destinations: number): MatrixPlan {
  const cells = origins * destinations;
  const streamed = cells > MATRIX_INLINE_CELLS;
  const rowsPerChunk = streamed
    ? Math.max(1, Math.min(origins, Math.floor(MATRIX_CHUNK_BYTES / (Math.max(1, destinations) * MATRIX_CELL_JSON_BYTES))))
    : origins;
  return {
    cells,
    streamed,
    rowsPerChunk,
    chunks: Math.ceil(origins / Math.max(1, rowsPerChunk)),
    fileBytes: cells * 48,
  };
}

export function formatBytes(bytes: number): string {
  if (bytes >= GIB) return `${(bytes / GIB).toFixed(bytes >= 10 * GIB ? 0 : 1)} GB`;
  if (bytes >= MIB) return `${Math.round(bytes / MIB)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}
