/// <reference lib="webworker" />
/**
 * One engine instance in a Web Worker. The page never runs the engine on
 * its own thread; it posts requests here and gets replies back. When the
 * engine runs out of memory or stops on an internal error, the worker says
 * so and ends, and the page starts another.
 */

import { ABI32, ABI64, createMemory, fromModule, hostFunctions, readReply, type Abi } from "./abi";
import type {
  CallMessage,
  FatalKind,
  InitMessage,
  MatrixStreamMessage,
  JoinFilesMessage,
  OpMessage,
  SimulationRunMessage,
  WorkerRequest,
  WorkerResponse,
} from "./protocol";
import { EXPORTS_PATH, UPLOADS_PATH } from "./protocol";
import { runSlices } from "./simulation";
import { STATE_DIR, STATE_PATH, Storage } from "./storage";
import { BlobBacking, Vfs, type SyncHandle } from "./vfs";
import { PREOPEN_PATH, WasiExit, createWasi } from "./wasi";

/** A pointer or a size: a number from the 32-bit module, a `bigint` from the 64-bit one. */
type Word = number | bigint;

interface EngineExports {
  memory?: WebAssembly.Memory;
  _initialize(): void;
  nw_alloc(length: Word): Word;
  nw_free(pointer: Word, length: Word): void;
  nw_open(pointer: Word, length: Word): Word;
  nw_call(
    method: Word,
    methodLength: Word,
    path: Word,
    pathLength: Word,
    contentType: Word,
    contentTypeLength: Word,
    body: Word,
    bodyLength: Word,
  ): Word;
  nw_op(name: Word, nameLength: Word, body: Word, bodyLength: Word): Word;
  nw_reply_free(reply: Word): void;
}

interface Reply {
  status: number;
  body: Uint8Array;
  contentType: string | null;
  hints: Record<string, string>;
}

/** Scratch files kept open for files the engine creates during one call. */
const SCRATCH_FILES = 12;
const OUTPUT_LINES = 40;

const scope = self as unknown as DedicatedWorkerGlobalScope;
const encoder = new TextEncoder();
const decoder = new TextDecoder();

let memory: WebAssembly.Memory;
let engine: EngineExports;
let abi: Abi = ABI32;
let storage: Storage;
let role: InitMessage["role"];
const vfs = new Vfs();
const output: string[] = [];
let activeRequest: number | null = null;
let stale = false;

function post(message: WorkerResponse, transfer: Transferable[] = []): void {
  scope.postMessage(message, transfer);
}

function memoryBytes(): number {
  return memory ? memory.buffer.byteLength : 0;
}

class OutOfMemory extends Error {}

function put(data: Uint8Array | null): [Word, Word] {
  if (data === null) return [abi.toModule(0), abi.toModule(0)];
  const length = abi.toModule(data.length);
  const pointer = fromModule(engine.nw_alloc(length));
  if (pointer === 0) throw new OutOfMemory(`the request (${data.length} bytes) does not fit in memory`);
  new Uint8Array(memory.buffer, pointer, data.length).set(data);
  return [abi.toModule(pointer), length];
}

function putText(text: string | null): [Word, Word] {
  return put(text === null ? null : encoder.encode(text));
}

function takeReply(reply: Word): Reply {
  const { status, bodyPointer, bodyLength, metaPointer, metaLength } = readReply(new DataView(memory.buffer), fromModule(reply), abi);
  const body = new Uint8Array(memory.buffer, bodyPointer, bodyLength).slice();
  const meta = JSON.parse(decoder.decode(new Uint8Array(memory.buffer, metaPointer, metaLength))) as {
    content_type?: string | null;
    hints?: Record<string, string>;
  };
  engine.nw_reply_free(reply);
  return { status, body, contentType: meta.content_type ?? null, hints: meta.hints ?? {} };
}

function callEngine(method: string, path: string, body: Uint8Array | null, contentType: string | null): Reply {
  return takeReply(engine.nw_call(...putText(method), ...putText(path), ...putText(contentType), ...put(body)));
}

function fatalKind(error: unknown): FatalKind {
  if (error instanceof OutOfMemory) return "out-of-memory";
  const text = `${String(error)}\n${output.join("\n")}`;
  // Rust prints the first when an allocation fails; the others are what
  // growing past the worker's memory ceiling looks like from each side.
  if (/memory allocation of \d+ bytes failed|capacity overflow|out of memory|not enough memory|Out of memory/i.test(text)) {
    return "out-of-memory";
  }
  return "crash";
}

function describe(error: unknown): string {
  const panic = output.find((line) => line.includes("panicked at"));
  if (panic) {
    const index = output.indexOf(panic);
    return [panic, output[index + 1] ?? ""].join(" ").trim();
  }
  if (error instanceof WasiExit) return error.message;
  return error instanceof Error ? error.message : String(error);
}

function fail(error: unknown, kind: FatalKind = fatalKind(error)): void {
  post({ type: "fatal", id: activeRequest, kind, message: describe(error), output: [...output], memoryBytes: memoryBytes() });
  scope.close();
}

async function instantiate(init: InitMessage): Promise<void> {
  abi = init.memory64 ? ABI64 : ABI32;
  const host = {
    abi,
    get memory() {
      return memory;
    },
    onOutput(line: string) {
      output.push(line);
      if (output.length > OUTPUT_LINES) output.shift();
    },
  };
  const imports: WebAssembly.Imports = {
    wasi_snapshot_preview1: createWasi(vfs, host),
    nw: hostFunctions({
      progress(pointer: number, length: number) {
        if (activeRequest === null) return;
        const report = JSON.parse(decoder.decode(new Uint8Array(memory.buffer, pointer, length))) as {
          stage: string;
          message: string;
          percent: number | null;
        };
        post({
          type: "progress",
          id: activeRequest,
          stage: report.stage,
          message: report.message,
          percent: report.percent ?? null,
          memoryBytes: memoryBytes(),
        });
      },
    }, abi),
  };
  const importsMemory = WebAssembly.Module.imports(init.module).find((entry) => entry.kind === "memory");
  let instance: WebAssembly.Instance | null = null;
  if (importsMemory) {
    // The module states its smallest memory but the page cannot read that
    // number, so start small and double until the module accepts it.
    for (let initial = 256; instance === null; initial *= 2) {
      try {
        memory = createMemory(Math.min(initial, init.maxPages), init.maxPages, abi);
        imports[importsMemory.module] = { ...(imports[importsMemory.module] ?? {}), [importsMemory.name]: memory };
        instance = await WebAssembly.instantiate(init.module, imports);
      } catch (error) {
        if (!(error instanceof WebAssembly.LinkError) || initial >= init.maxPages) throw error;
      }
    }
  } else {
    instance = await WebAssembly.instantiate(init.module, imports);
    memory = (instance.exports as unknown as EngineExports).memory!;
  }
  engine = instance.exports as unknown as EngineExports;
  engine._initialize();
}

async function start(init: InitMessage): Promise<void> {
  role = init.role;
  try {
    storage = await Storage.open(init.workerId);
    if (init.cleanUp) await storage.cleanUp();
    await storage.load(vfs);
    vfs.writable = role === "writer";
    if (role === "writer") await storage.prepareScratch(vfs, SCRATCH_FILES);
    await instantiate(init);
    const opened = takeReply(engine.nw_open(...putText(PREOPEN_PATH)));
    if (opened.status !== 200) throw new Error(decoder.decode(opened.body));
    if (role === "writer") await settle();
    const version = (JSON.parse(decoder.decode(opened.body)) as { version: string }).version;
    post({ type: "ready", version, memoryBytes: memoryBytes() });
  } catch (error) {
    fail(error, "startup");
  }
}

/** Carries the engine's file changes to storage and readies the next call. */
async function settle(): Promise<void> {
  if (role !== "writer") return;
  await storage.flush(vfs);
  await storage.prepareScratch(vfs, SCRATCH_FILES);
}

async function refresh(): Promise<void> {
  if (!stale) return;
  stale = false;
  await storage.load(vfs);
}

function reply(id: number, result: Reply, engineMs: number): void {
  const body = result.body.buffer as ArrayBuffer;
  post(
    {
      type: "reply",
      id,
      status: result.status,
      body,
      contentType: result.contentType,
      hints: result.hints,
      memoryBytes: memoryBytes(),
      engineMs,
    },
    [body],
  );
}

function jsonReply(id: number, status: number, value: unknown, engineMs = 0): void {
  reply(id, { status, body: encoder.encode(JSON.stringify(value)), contentType: "application/json", hints: {} }, engineMs);
}

async function handleCall(message: CallMessage | OpMessage): Promise<void> {
  await refresh();
  const started = performance.now();
  let result: Reply;
  if (message.type === "call") {
    const body = message.body === undefined ? null : typeof message.body === "string" ? encoder.encode(message.body) : new Uint8Array(message.body);
    result = callEngine(message.method, message.path, body, body === null ? null : (message.contentType ?? "application/json"));
  } else {
    const body = typeof message.body === "string" ? encoder.encode(message.body) : new Uint8Array(message.body);
    result = takeReply(engine.nw_op(...putText(message.name), ...put(body)));
  }
  const engineMs = performance.now() - started;
  await settle();
  reply(message.id, result, engineMs);
}

interface MatrixCell {
  origin_id: string;
  destination_id: string;
  status: string;
  total_distance_m?: number | null;
  total_travel_time_s?: number | null;
  total_generalized_cost?: number | null;
  error?: string | null;
}

function csvField(value: string): string {
  return /[",\n]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
}

/**
 * A matrix too large to hold as one result: the origins are run in chunks
 * and each chunk's cells are appended to a CSV file in storage, so memory
 * use stays at one chunk whatever the size of the matrix.
 */
async function handleMatrixStream(message: MatrixStreamMessage): Promise<void> {
  await refresh();
  const started = performance.now();
  const envelope = message.request as { request: { origins: { points: unknown[] } } } & Record<string, unknown>;
  const [first, last] = message.rows ?? [0, envelope.request.origins.points.length];
  const origins = envelope.request.origins.points.slice(first, last);
  const root = await navigator.storage.getDirectory();
  const state = await root.getDirectoryHandle(STATE_DIR, { create: true });
  const exportsDir = await state.getDirectoryHandle(EXPORTS_PATH.slice(STATE_PATH.length + 1), { create: true });
  const file = await exportsDir.getFileHandle(message.fileName, { create: true });
  const handle = await (file as unknown as { createSyncAccessHandle(): Promise<SyncHandle> }).createSyncAccessHandle();
  let offset = 0;
  const append = (text: string) => {
    const data = encoder.encode(text);
    handle.write(data, { at: offset });
    offset += data.length;
  };
  let succeeded = 0;
  let failed = 0;
  let cells = 0;
  const preview: MatrixCell[] = [];
  let failure: { status: number; body: unknown } | null = null;
  try {
    handle.truncate(0);
    if (!message.noHeader) append("origin_id,destination_id,status,distance_m,travel_time_s,generalized_cost\n");
    for (let start = 0; start < origins.length; start += message.rowsPerChunk) {
      const chunk = {
        ...envelope,
        request: { ...envelope.request, origins: { ...envelope.request.origins, points: origins.slice(start, start + message.rowsPerChunk) } },
      };
      const result = callEngine("POST", "/v1/matrix", encoder.encode(JSON.stringify(chunk)), "application/json");
      const parsed = JSON.parse(decoder.decode(result.body)) as { result?: { cells: MatrixCell[] } };
      if (result.status !== 200 || !parsed.result) {
        failure = { status: result.status, body: parsed };
        break;
      }
      let lines = "";
      for (const cell of parsed.result.cells) {
        cells++;
        if (cell.status === "ok" || cell.status === "succeeded") succeeded++;
        else if (cell.total_travel_time_s == null) failed++;
        else succeeded++;
        if (preview.length < 500) preview.push(cell);
        lines += `${csvField(cell.origin_id)},${csvField(cell.destination_id)},${cell.status},${cell.total_distance_m ?? ""},${cell.total_travel_time_s ?? ""},${cell.total_generalized_cost ?? ""}\n`;
      }
      append(lines);
      const done = Math.min(origins.length, start + message.rowsPerChunk);
      post({
        type: "progress",
        id: message.id,
        stage: "Matrix",
        message: `${done} of ${origins.length} origins`,
        percent: (done / origins.length) * 100,
        memoryBytes: memoryBytes(),
      });
      // Lets a queued cancel reach the worker between chunks.
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
    handle.flush();
  } finally {
    handle.close();
  }
  const engineMs = performance.now() - started;
  if (failure) {
    await exportsDir.removeEntry(message.fileName).catch(() => undefined);
    jsonReply(message.id, failure.status, failure.body, engineMs);
    return;
  }
  jsonReply(message.id, 200, { file_name: message.fileName, bytes: offset, cells, succeeded, failed, preview }, engineMs);
}

/** Appends the part files to one file, in order, and removes them. */
async function handleJoinFiles(message: JoinFilesMessage): Promise<void> {
  const root = await navigator.storage.getDirectory();
  const state = await root.getDirectoryHandle(STATE_DIR, { create: true });
  const exportsDir = await state.getDirectoryHandle(EXPORTS_PATH.slice(STATE_PATH.length + 1), { create: true });
  const open = async (name: string, create: boolean) => {
    const file = await exportsDir.getFileHandle(name, { create });
    return (file as unknown as { createSyncAccessHandle(): Promise<SyncHandle> }).createSyncAccessHandle();
  };
  const target = await open(message.fileName, true);
  let offset = 0;
  try {
    target.truncate(0);
    const buffer = new Uint8Array(4 * 1024 * 1024);
    for (const part of message.parts) {
      const source = await open(part, false);
      try {
        const size = source.getSize();
        for (let at = 0; at < size; ) {
          const read = source.read(buffer, { at });
          if (read <= 0) break;
          target.write(buffer.subarray(0, read), { at: offset });
          offset += read;
          at += read;
        }
      } finally {
        source.close();
      }
      await exportsDir.removeEntry(part).catch(() => undefined);
    }
    target.flush();
  } finally {
    target.close();
  }
  stale = true;
  jsonReply(message.id, 200, { file_name: message.fileName, bytes: offset });
}

/** One slice of a simulation. It waits in the queue like a request, so requests run between slices. */
interface SliceWork {
  type: "slice";
  id: number;
  work(): Promise<void>;
}

const gap = new MessageChannel();

function handleSimulationRun(message: SimulationRunMessage): void {
  runSlices(message, {
    call(method, path, body) {
      const result = callEngine(method, path, encoder.encode(JSON.stringify(body)), "application/json");
      return { status: result.status, body: JSON.parse(decoder.decode(result.body)) as unknown };
    },
    post: (slice) => post({ type: "progress", id: message.id, stage: "Simulation", message: slice.status.message, percent: null, memoryBytes: memoryBytes(), slice }),
    reply: (status, body, engineMs) => jsonReply(message.id, status, body, engineMs),
    enqueue(work) {
      queue = queue.then(() => handle({ type: "slice", id: message.id, work }));
    },
    // A message event, not a timer: timers that follow one another are held back for 4 ms.
    receive: () =>
      new Promise((resolve) => {
        gap.port1.onmessage = () => resolve();
        gap.port2.postMessage(null);
      }),
    clock: () => performance.now(),
  });
}

async function handle(message: WorkerRequest | SliceWork): Promise<void> {
  if (message.type === "init") {
    await start(message);
    return;
  }
  activeRequest = message.id;
  try {
    switch (message.type) {
      case "call":
      case "op":
        await handleCall(message);
        break;
      case "matrix-stream":
        await handleMatrixStream(message);
        break;
      case "join-files":
        await handleJoinFiles(message);
        break;
      case "mount":
        vfs.mount(`${UPLOADS_PATH}/${message.name}`, new BlobBacking(message.file), { persist: false });
        jsonReply(message.id, 200, { name: message.name, size_bytes: message.file.size });
        break;
      case "unmount": {
        const dir = vfs.lookup(UPLOADS_PATH);
        if (dir?.kind === "dir") dir.children.delete(message.name);
        jsonReply(message.id, 200, {});
        break;
      }
      case "simulation-run":
        handleSimulationRun(message);
        break;
      case "slice":
        await message.work();
        break;
      case "rescan":
        stale = true;
        jsonReply(message.id, 200, {});
        break;
    }
  } catch (error) {
    if (error instanceof OutOfMemory) {
      // The request never reached the engine; the instance is intact.
      jsonReply(message.id, 507, { error: error.message, out_of_memory: true });
    } else {
      fail(error);
    }
  } finally {
    activeRequest = null;
  }
}

// Requests are handled one at a time, in the order they arrive.
let queue: Promise<void> = Promise.resolve();
scope.onmessage = (event: MessageEvent<WorkerRequest>) => {
  queue = queue.then(() => handle(event.data));
};
