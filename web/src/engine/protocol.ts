/** Messages between the page and an engine worker. */

import type { SliceOptions, SliceReply } from "./simulation";

export type WorkerRole =
  /** Owns the stored state: imports, activation and anything that writes. */
  | "writer"
  /** Loads the stored state read-only and answers analyses. */
  | "reader";

export interface InitMessage {
  type: "init";
  workerId: string;
  role: WorkerRole;
  module: WebAssembly.Module;
  /** Whether `module` is the one with a 64-bit memory. */
  memory64: boolean;
  /** Ceiling of this worker's memory, in 64 KiB pages. */
  maxPages: number;
  /** Remove files an interrupted session left in storage. */
  cleanUp: boolean;
}

export interface CallMessage {
  type: "call";
  id: number;
  method: string;
  path: string;
  /** JSON text or raw bytes. */
  body?: string | ArrayBuffer;
  contentType?: string;
}

export interface OpMessage {
  type: "op";
  id: number;
  name: string;
  /** JSON text, or raw bytes for the operations that take them. */
  body: string | ArrayBuffer;
}

/** Makes a file the user chose readable by the engine as an upload. */
export interface MountMessage {
  type: "mount";
  id: number;
  name: string;
  file: Blob;
}

export interface UnmountMessage {
  type: "unmount";
  id: number;
  name: string;
}

/** Re-reads storage after another worker changed it. */
export interface RescanMessage {
  type: "rescan";
  id: number;
}

/** Runs a matrix in row chunks and writes the cells to a CSV file in storage. */
export interface MatrixStreamMessage {
  type: "matrix-stream";
  id: number;
  /** The `/v1/matrix` request; its origins are split into chunks. */
  request: unknown;
  rowsPerChunk: number;
  /** File name under the exports directory. */
  fileName: string;
  /** Only these origins, `[start, end)`; all of them when absent. */
  rows?: [number, number];
  /** Leave out the header line: the file is a later part of a matrix. */
  noHeader?: boolean;
}

/** Joins part files of the exports directory into one and removes the parts. */
export interface JoinFilesMessage {
  type: "join-files";
  id: number;
  parts: string[];
  fileName: string;
}

/** Advances a started simulation until it pauses or finishes (`simulation.ts`). Other requests are handled between its slices. */
export interface SimulationRunMessage extends SliceOptions {
  type: "simulation-run";
  id: number;
}

export type WorkerRequest = InitMessage | CallMessage | OpMessage | MountMessage | UnmountMessage | RescanMessage | MatrixStreamMessage | JoinFilesMessage | SimulationRunMessage;

export interface ReadyMessage {
  type: "ready";
  version: string;
  memoryBytes: number;
}

export interface ReplyMessage {
  type: "reply";
  id: number;
  status: number;
  body: ArrayBuffer;
  contentType: string | null;
  hints: Record<string, string>;
  /** Linear memory the worker holds after the call. */
  memoryBytes: number;
  /** Time inside the engine. */
  engineMs: number;
}

export interface ProgressMessage {
  type: "progress";
  /** Request the progress belongs to. */
  id: number;
  stage: string;
  message: string;
  percent: number | null;
  memoryBytes: number;
  /** The slice a running simulation finished. */
  slice?: SliceReply;
}

export type FatalKind =
  /** An allocation failed: the worker reached its memory ceiling. */
  | "out-of-memory"
  /** The engine stopped on an internal error. */
  | "crash"
  /** The worker could not start (storage unavailable, module rejected). */
  | "startup";

export interface FatalMessage {
  type: "fatal";
  /** Request that was running, if any. */
  id: number | null;
  kind: FatalKind;
  message: string;
  /** Last lines the engine printed before it stopped. */
  output: string[];
  memoryBytes: number;
}

export type WorkerResponse = ReadyMessage | ReplyMessage | ProgressMessage | FatalMessage;

/** Directory, inside the stored state, of files written for download. */
export const EXPORTS_PATH = ".netweevil/exports";
/** Directory where mounted uploads appear to the engine. */
export const UPLOADS_PATH = ".netweevil/uploads";
