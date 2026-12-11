/**
 * The page's side of the engine: a small pool of workers.
 *
 * - The *writer* owns the stored state. It imports nothing itself but
 *   activates datasets, compiles profiles and answers ordinary analyses.
 * - *Readers* load the same dataset read-only. They run long analyses, so
 *   cancelling one costs a reader and not the loaded dataset, and they take
 *   shares of a batch so every core works on it. Readers are only started
 *   while the memory budget has room for them.
 * - A simulation under way *holds* one worker, a reader when memory has
 *   room for one. Its state is in that worker's memory, so the worker
 *   keeps the dataset and gets no other heavy work until it is released.
 * - A *job worker* does one import and is then ended, which is the only way
 *   to give its peak memory back: a WebAssembly memory never shrinks.
 *
 * A worker that runs out of memory or stops on an error ends alone. Its
 * requests fail with an `EngineFailure` that says which of the two it was;
 * the pool starts a replacement and loads the dataset again.
 */

import { PAGE_BYTES, WASM_LIMIT_BYTES, formatBytes, pagesFor, type MemoryBudget } from "./budget";
import type { SliceEnd, SliceOptions, SliceReply } from "./simulation";
import { ranges, splitRequest } from "./split";
import type { FatalKind, WorkerRequest, WorkerResponse, WorkerRole } from "./protocol";

export interface Progress {
  stage: string;
  message: string;
  percent: number | null;
  memoryBytes: number;
  /** The slice a running simulation finished. */
  slice?: SliceReply;
}

export interface CallOptions {
  onProgress?: (progress: Progress) => void;
  signal?: AbortSignal;
  /** Run on a reader when one can be had, so a cancel is cheap. */
  heavy?: boolean;
  contentType?: string;
}

export interface EngineReply<T = unknown> {
  status: number;
  data: T;
  /** Size of the reply body. */
  bytes: number;
  /** Time inside the engine. */
  engineMs: number;
  /** Time the page waited, including the queue. */
  totalMs: number;
  hints: Record<string, string>;
  contentType: string | null;
  /** Raw reply, for results that are not JSON (GTFS archives, tiles). */
  raw: ArrayBuffer;
}

/** The engine answered with an error status. */
export class EngineError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly body: unknown,
  ) {
    super(message);
  }
}

/** A worker ended while the request ran. */
export class EngineFailure extends Error {
  constructor(
    readonly kind: FatalKind | "cancelled",
    message: string,
    readonly memoryBytes: number,
    readonly ceilingBytes: number,
  ) {
    super(message);
  }
}

/** A job needs memory that a simulation under way holds. */
export class SimulationInTheWay extends Error {
  constructor(heldBytes: number) {
    super(`A simulation under way holds ${formatBytes(heldBytes)} of memory that this needs. Finish or cancel the simulation, then start again.`);
    this.name = "SimulationInTheWay";
  }
}

export interface Activation {
  dataset_id: string;
  default_profile: string;
  profiles: string[];
  transit_feeds: string[];
  /** Historical traffic set loaded with the dataset. */
  traffic?: string | null;
}

interface Pending {
  resolve(message: Extract<WorkerResponse, { type: "reply" }>): void;
  reject(error: Error): void;
  onProgress?: (progress: Progress) => void;
}

type DistributiveOmit<T, K extends PropertyKey> = T extends unknown ? Omit<T, K> : never;
type Outgoing = DistributiveOmit<Exclude<WorkerRequest, { type: "init" }>, "id">;

let workerSequence = 0;

/** A reader with nothing to do for this long is ended. */
const READER_IDLE_MS = 45_000;
/** The last reader is kept longer: starting one again costs a dataset load. */
const LAST_READER_IDLE_MS = 300_000;

class EngineWorker {
  readonly id = `w${Date.now().toString(36)}${workerSequence++}`;
  readonly worker: Worker;
  readonly ready: Promise<string>;
  memoryBytes = 0;
  alive = true;
  /** Requests sent and not yet answered. */
  load = 0;
  /** When the worker last had a request. */
  lastBusy = Date.now();
  /** The dataset selection this worker has loaded, as JSON. */
  loaded: string | null = null;
  /** A simulation keeps its state in this worker. */
  held = false;
  /** Called with the reason when the worker ends. */
  onEnd: ((reason: Error) => void) | null = null;
  private pending = new Map<number, Pending>();
  private nextId = 1;

  constructor(
    readonly role: WorkerRole,
    module: WebAssembly.Module,
    /** Whether the module has a 64-bit memory. */
    readonly memory64: boolean,
    readonly ceilingBytes: number,
    cleanUp: boolean,
    private readonly onChange: () => void,
  ) {
    this.worker = new Worker(new URL("./worker.ts", import.meta.url), { type: "module", name: `netweevil-${role}` });
    let settle: { resolve(version: string): void; reject(error: Error): void };
    this.ready = new Promise<string>((resolve, reject) => {
      settle = { resolve, reject };
    });
    // A failed start is reported to whoever waits; nobody may be waiting yet.
    this.ready.catch(() => undefined);
    this.worker.onmessage = (event: MessageEvent<WorkerResponse>) => {
      const message = event.data;
      if (message.type === "ready") {
        this.memoryBytes = message.memoryBytes;
        settle.resolve(message.version);
      } else if (message.type === "reply") {
        this.memoryBytes = message.memoryBytes;
        const pending = this.pending.get(message.id);
        this.pending.delete(message.id);
        this.load = this.pending.size;
        this.lastBusy = Date.now();
        pending?.resolve(message);
      } else if (message.type === "progress") {
        this.memoryBytes = message.memoryBytes;
        this.pending.get(message.id)?.onProgress?.(message);
      } else {
        this.memoryBytes = message.memoryBytes;
        this.end(new EngineFailure(message.kind, message.message, message.memoryBytes, this.ceilingBytes));
        settle.reject(new EngineFailure(message.kind, message.message, message.memoryBytes, this.ceilingBytes));
      }
      this.onChange();
    };
    this.worker.onerror = (event) => {
      const failure = new EngineFailure("crash", event.message || "the engine worker stopped", this.memoryBytes, this.ceilingBytes);
      this.end(failure);
      settle.reject(failure);
      this.onChange();
    };
    const init: WorkerRequest = { type: "init", workerId: this.id, role, module, memory64, maxPages: pagesFor(ceilingBytes, memory64), cleanUp };
    this.worker.postMessage(init);
  }

  /** Ends the worker and fails whatever it was doing. */
  end(reason: Error): void {
    if (!this.alive) return;
    this.alive = false;
    this.worker.terminate();
    for (const pending of this.pending.values()) pending.reject(reason);
    this.pending.clear();
    this.load = 0;
    this.memoryBytes = 0;
    this.onEnd?.(reason);
  }

  send(message: Outgoing, onProgress?: (progress: Progress) => void, transfer: Transferable[] = []): Promise<Extract<WorkerResponse, { type: "reply" }>> {
    if (!this.alive) return Promise.reject(new EngineFailure("crash", "the engine worker is not running", 0, this.ceilingBytes));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject, onProgress });
      this.load = this.pending.size;
      this.lastBusy = Date.now();
      this.worker.postMessage({ ...message, id } as WorkerRequest, transfer);
    });
  }
}

export interface PoolStatus {
  /** Bytes all live workers hold. */
  usedBytes: number;
  budgetBytes: number;
  workers: { role: WorkerRole | "job"; memoryBytes: number; ceilingBytes: number; memory64: boolean; busy: boolean; held?: boolean }[];
  /** Whether the page is cross-origin isolated (finer memory readings). */
  isolated: boolean;
}

const decoder = new TextDecoder();

function decode<T>(message: Extract<WorkerResponse, { type: "reply" }>, started: number): EngineReply<T> {
  const isJson = message.contentType?.includes("json") ?? false;
  let data: unknown = null;
  if (isJson && message.body.byteLength > 0) data = JSON.parse(decoder.decode(message.body));
  const reply: EngineReply<T> = {
    status: message.status,
    data: data as T,
    bytes: message.body.byteLength,
    engineMs: message.engineMs,
    totalMs: performance.now() - started,
    hints: message.hints,
    contentType: message.contentType,
    raw: message.body,
  };
  if (message.status >= 400) {
    const text = isJson ? ((data as { error?: string } | null)?.error ?? `engine error ${message.status}`) : decoder.decode(message.body) || `engine error ${message.status}`;
    throw new EngineError(text, message.status, data);
  }
  return reply;
}

function compile(url: string): Promise<WebAssembly.Module> {
  return WebAssembly.compileStreaming(fetch(url)).catch(async () => {
    // Hosts that do not label .wasm files: compile from the bytes.
    const response = await fetch(url);
    if (!response.ok) throw new Error(`could not load the engine (${response.status})`);
    return WebAssembly.compile(await response.arrayBuffer());
  });
}

export class EngineClient {
  private module: Promise<WebAssembly.Module>;
  private writer: EngineWorker | null = null;
  private readers: EngineWorker[] = [];
  private jobs = new Set<EngineWorker>();
  private activation: Activation | null = null;
  private listeners = new Set<() => void>();
  private uploads = new Map<string, Blob>();
  private first = true;
  version: string | null = null;

  /** The module with a 64-bit memory, loaded when the first worker needs it. */
  private module64: Promise<WebAssembly.Module> | null = null;

  constructor(
    wasmUrl: string,
    public budget: MemoryBudget,
    /** Address of the 64-bit module; only used for a worker whose ceiling is above 4 GB. */
    private readonly wasm64Url: string | null = null,
  ) {
    this.module = compile(wasmUrl);
    this.module.catch(() => undefined);
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private changed = () => {
    for (const listener of this.listeners) listener();
  };

  status(): PoolStatus {
    const describe = (role: WorkerRole | "job", worker: EngineWorker) => ({
      role,
      memoryBytes: worker.memoryBytes,
      ceilingBytes: worker.ceilingBytes,
      memory64: worker.memory64,
      busy: worker.load > 0,
    });
    const workers = [
      ...(this.writer?.alive ? [{ ...describe("writer", this.writer), held: this.writer.held }] : []),
      ...this.readers.filter((reader) => reader.alive).map((reader) => ({ ...describe("reader", reader), held: reader.held })),
      ...[...this.jobs].filter((job) => job.alive).map((job) => ({ ...describe("job", job), busy: true })),
    ];
    return {
      usedBytes: workers.reduce((sum, worker) => sum + worker.memoryBytes, 0),
      budgetBytes: this.budget.totalBytes,
      workers,
      isolated: globalThis.crossOriginIsolated === true,
    };
  }

  /** Changes the budget. Live workers keep the ceiling they started with. */
  setBudget(budget: MemoryBudget): void {
    this.budget = budget;
    this.changed();
  }

  private usedBytes(): number {
    return this.status().usedBytes;
  }

  private async spawn(role: WorkerRole, ceilingBytes: number): Promise<EngineWorker> {
    const memory64 = ceilingBytes > WASM_LIMIT_BYTES && this.wasm64Url !== null;
    if (memory64) this.module64 ??= compile(this.wasm64Url!);
    const module = await (memory64 ? this.module64! : this.module);
    const worker = new EngineWorker(role, module, memory64, memory64 ? ceilingBytes : Math.min(ceilingBytes, WASM_LIMIT_BYTES), this.first && role === "writer", this.changed);
    this.first = false;
    this.version = await worker.ready;
    for (const [name, file] of this.uploads) await worker.send({ type: "mount", name, file });
    return worker;
  }

  private writerStarting: Promise<EngineWorker> | null = null;

  /** Requests that changed state in memory since the dataset was loaded, for workers that start later. */
  private replay: { method: string; path: string; body: string | undefined }[] = [];

  /** The live writer, started (and the dataset loaded again) when needed. */
  private async getWriter(): Promise<EngineWorker> {
    if (this.writer?.alive) return this.writer;
    this.writerStarting ??= (async () => {
      try {
        const worker = await this.spawn("writer", Math.min(this.budget.workerBytes, Math.max(PAGE_BYTES * 256, this.budget.totalBytes - this.jobBytes())));
        this.writer = worker;
        if (this.activation) {
          await this.activateOn(worker, this.activation).catch(() => undefined);
          for (const request of this.replay) await worker.send({ type: "call", method: request.method, path: request.path, body: request.body }).catch(() => undefined);
          await this.replayOps(worker);
        }
        return worker;
      } finally {
        this.writerStarting = null;
      }
    })();
    return this.writerStarting;
  }

  private jobBytes(): number {
    let bytes = 0;
    for (const job of this.jobs) if (job.alive) bytes += job.ceilingBytes;
    return bytes;
  }

  private async activateOn(worker: EngineWorker, activation: Activation, onProgress?: (progress: Progress) => void): Promise<unknown> {
    const key = JSON.stringify(activation);
    const started = performance.now();
    const reply = decode<{ job_id: string }>(await worker.send({ type: "call", method: "POST", path: "/v1/workspace/activate", body: key }, onProgress), started);
    const job = decode<JobRecord>(await worker.send({ type: "call", method: "GET", path: `/v1/workspace/jobs/${reply.data.job_id}` }), started);
    if (job.data.state !== "done") throw new EngineError(job.data.error ?? "loading the dataset failed", 500, job.data);
    worker.loaded = key;
    return job.data.result;
  }

  /** Loads a dataset with its profiles and feeds; later calls use it. */
  async activate(activation: Activation, onProgress?: (progress: Progress) => void): Promise<unknown> {
    this.dropReaders();
    // A worker that already holds a dataset would hold both while it swaps,
    // and its memory never shrinks afterwards: start from an empty one.
    // A simulation in it belongs to the dataset that is being replaced.
    if (this.writer?.alive && this.writer.loaded && (this.writer.load === 0 || this.writer.held)) {
      this.writer.end(new EngineFailure("cancelled", "the dataset is being loaded again", 0, 0));
      this.writer = null;
      this.activation = null;
    }
    const writer = await this.getWriter();
    this.replay = [];
    const result = await this.activateOn(writer, activation, onProgress);
    this.activation = activation;
    this.changed();
    return result;
  }

  /**
   * Starts a reader ahead of a heavy analysis, when memory has room, so the
   * first run does not wait for the dataset to load a second time.
   */
  warm(): void {
    if (this.activation && this.writer?.loaded) void this.getReader(true).catch(() => null);
  }

  currentActivation(): Activation | null {
    return this.activation;
  }

  private reaper: ReturnType<typeof setInterval> | null = null;

  /** Ends readers that have had nothing to do for a while, so their memory goes back to the system. */
  private watchIdleReaders(): void {
    if (this.reaper !== null) return;
    this.reaper = setInterval(() => {
      const now = Date.now();
      const before = this.readers.length;
      let kept = 0;
      this.readers = this.readers.filter((reader) => {
        if (!reader.alive) return false;
        // A paused simulation sends no requests but is not idle.
        if (reader.held) return true;
        if (reader.load > 0) reader.lastBusy = now;
        if (now - reader.lastBusy < (kept === 0 ? LAST_READER_IDLE_MS : READER_IDLE_MS)) {
          kept++;
          return true;
        }
        reader.end(new EngineFailure("cancelled", "idle", 0, 0));
        return false;
      });
      if (this.readers.length !== before) this.changed();
      if (!this.readers.length && this.reaper !== null) {
        clearInterval(this.reaper);
        this.reaper = null;
      }
    }, 5000);
  }

  private dropReaders(keepHeld = false): void {
    const kept = this.readers.filter((reader) => keepHeld && reader.alive && reader.held);
    for (const reader of this.readers) if (!kept.includes(reader)) reader.end(new EngineFailure("cancelled", "the dataset changed", 0, 0));
    this.readers = kept;
  }

  private heldReaders(): EngineWorker[] {
    return this.readers.filter((reader) => reader.alive && reader.held);
  }

  /** How many readers the budget has room for beside the writer. */
  readerCapacity(): number {
    const writerBytes = this.writer?.memoryBytes ?? 0;
    if (!this.activation || writerBytes === 0) return 0;
    // A reader holds what the writer holds, plus working room.
    const each = writerBytes * 1.25;
    // A simulation can grow past that share; the rest of its memory is not free either.
    const extra = this.heldReaders().reduce((sum, reader) => sum + Math.max(0, reader.memoryBytes - each), 0);
    const free = this.budget.totalBytes - writerBytes - this.jobBytes() - extra;
    const cores = Math.max(1, (navigator.hardwareConcurrency || 2) - 1);
    return Math.max(0, Math.min(cores - 1, Math.floor(free / each)));
  }

  private readerStarting: Promise<EngineWorker | null> | null = null;

  /** A reader with the dataset loaded, or null when memory has no room. */
  private async getReader(grow: boolean): Promise<EngineWorker | null> {
    this.readers = this.readers.filter((reader) => reader.alive);
    const open = this.readers.filter((reader) => !reader.held);
    const idle = open.find((reader) => reader.load === 0 && reader.loaded);
    if (idle) return idle;
    if (!this.activation || (this.readers.length >= this.readerCapacity() && !(grow && this.readers.length === 0 && this.readerCapacity() > 0))) {
      return open.length ? open.reduce((a, b) => (a.load <= b.load ? a : b)) : null;
    }
    if (this.readers.length >= this.readerCapacity()) return open[0] ?? null;
    this.readerStarting ??= (async () => {
      try {
        const writerBytes = this.writer?.memoryBytes ?? 0;
        const ceiling = Math.min(this.budget.workerBytes, Math.max(writerBytes * 2, this.budget.totalBytes - writerBytes));
        const reader = await this.spawn("reader", ceiling);
        await this.activateOn(reader, this.activation!);
        for (const request of this.replay) await reader.send({ type: "call", method: request.method, path: request.path, body: request.body });
        await this.replayOps(reader);
        this.readers.push(reader);
        this.watchIdleReaders();
        this.changed();
        return reader;
      } catch {
        return null;
      } finally {
        this.readerStarting = null;
      }
    })();
    return this.readerStarting;
  }

  private async dispatch<T>(worker: EngineWorker, message: Outgoing, options: CallOptions, transfer: Transferable[] = []): Promise<EngineReply<T>> {
    const started = performance.now();
    const signal = options.signal;
    if (signal?.aborted) throw new EngineFailure("cancelled", "cancelled", 0, 0);
    const abort = () => {
      // The engine cannot be interrupted; ending the worker is the cancel.
      worker.end(new EngineFailure("cancelled", "cancelled", 0, 0));
      this.changed();
    };
    signal?.addEventListener("abort", abort, { once: true });
    try {
      return decode<T>(await worker.send(message, options.onProgress, transfer), started);
    } finally {
      signal?.removeEventListener("abort", abort);
    }
  }

  /** One API request: the paths and bodies of `docs/api/openapi.yaml`. */
  async call<T = unknown>(method: string, path: string, body?: unknown, options: CallOptions = {}): Promise<EngineReply<T>> {
    const worker = (options.heavy ? await this.getReader(true) : null) ?? (await this.getWriter());
    const encoded = body === undefined ? undefined : body instanceof ArrayBuffer ? body : typeof body === "string" ? body : JSON.stringify(body);
    return this.dispatch<T>(worker, { type: "call", method, path, body: encoded, contentType: options.contentType }, options);
  }

  /** An operation outside the HTTP API (`vrp`, `memory`). An `ArrayBuffer` body goes as it is. */
  async op<T = unknown>(name: string, body: unknown, options: CallOptions = {}): Promise<EngineReply<T>> {
    const worker = (options.heavy ? await this.getReader(true) : null) ?? (await this.getWriter());
    return this.dispatch<T>(worker, { type: "op", name, body: body instanceof ArrayBuffer ? body : JSON.stringify(body) }, options);
  }

  /** Operations that later workers repeat after loading the dataset, by key; the last one of a key counts. */
  private opReplay = new Map<string, { name: string; body: string | ArrayBuffer }>();

  /**
   * Sends one operation to every worker that holds the dataset, as
   * `broadcast` does for a request. With `replayKey` the last operation of
   * that key is repeated in workers that start later.
   */
  async broadcastOp<T = unknown>(name: string, body: unknown, options: { replayKey?: string } = {}): Promise<EngineReply<T>> {
    const writer = await this.getWriter();
    const encoded = body instanceof ArrayBuffer ? body : JSON.stringify(body);
    const reply = await this.dispatch<T>(writer, { type: "op", name, body: encoded.slice(0) }, {});
    if (options.replayKey) this.opReplay.set(options.replayKey, { name, body: encoded });
    await Promise.all(
      this.readers
        .filter((reader) => reader.alive && reader.loaded)
        .map((reader) => this.dispatch(reader, { type: "op", name, body: encoded.slice(0) }, {}).catch(() => undefined)),
    );
    return reply;
  }

  private async replayOps(worker: EngineWorker): Promise<void> {
    for (const { name, body } of this.opReplay.values()) await worker.send({ type: "op", name, body: body.slice(0) }).catch(() => undefined);
  }

  /** How many workers a job that can be split may use: the writer and the readers memory has room for. */
  parallelism(): number {
    return 1 + Math.max(0, this.readerCapacity() - this.heldReaders().length);
  }

  /** The writer and up to `wanted - 1` readers, started as memory allows. */
  private async team(wanted: number): Promise<EngineWorker[]> {
    const writer = await this.getWriter();
    const workers: EngineWorker[] = [writer];
    if (wanted > 1) {
      const readers = Math.min(wanted, this.parallelism()) - 1;
      for (let index = this.readers.filter((reader) => reader.alive && !reader.held).length; index < readers; index++) {
        if (!(await this.getReader(true))) break;
      }
      workers.push(...this.readers.filter((reader) => reader.alive && reader.loaded && !reader.held).slice(0, Math.max(0, wanted - 1)));
    }
    return workers;
  }

  /** Runs the requests on every worker that has the dataset, in order of results. */
  async callAll<T = unknown>(requests: { method: string; path: string; body: unknown }[], options: CallOptions & { skipFailed?: boolean } = {}): Promise<EngineReply<T>[]> {
    const workers = await this.team(requests.length);
    const results: EngineReply<T>[] = new Array(requests.length);
    let next = 0;
    let done = 0;
    const run = async (worker: EngineWorker) => {
      while (next < requests.length) {
        const index = next++;
        const request = requests[index];
        const target = worker.alive ? worker : await this.getWriter();
        const sent = this.dispatch<T>(target, { type: "call", method: request.method, path: request.path, body: JSON.stringify(request.body) }, { signal: options.signal });
        // With `skipFailed` a request the engine refuses leaves a hole; the rest still run.
        results[index] = options.skipFailed
          ? await sent.catch((error) => {
              if (error instanceof EngineError && error.status >= 400 && error.status < 500) return undefined as unknown as EngineReply<T>;
              throw error;
            })
          : await sent;
        done++;
        options.onProgress?.({ stage: "Running", message: `${done} of ${requests.length}`, percent: (done / requests.length) * 100, memoryBytes: this.usedBytes() });
      }
    };
    await Promise.all(workers.map(run));
    return results;
  }

  /**
   * One request, split across the workers when it is one that can be
   * (`split.ts`) and more than one worker has room. The reply is the merged
   * one; `parts` says how many workers answered.
   */
  async callSplit<T = unknown>(method: string, path: string, body: unknown, options: CallOptions & { maxParts?: number } = {}): Promise<EngineReply<T> & { parts: number }> {
    const wanted = Math.min(options.maxParts ?? Infinity, this.parallelism());
    const plan = method === "POST" ? splitRequest(path, body, wanted) : null;
    if (!plan) return { ...(await this.call<T>(method, path, body, options)), parts: 1 };
    const started = performance.now();
    const replies = await this.callAll<unknown>(
      plan.parts.map((part) => ({ method, path, body: part })),
      { signal: options.signal, onProgress: options.onProgress },
    );
    const merged = plan.merge(replies.map((reply) => reply.data)) as T;
    return {
      ...replies[0],
      data: merged,
      bytes: replies.reduce((sum, reply) => sum + reply.bytes, 0),
      // Time inside the engine, added over the workers; the wall time is what the page waited.
      engineMs: replies.reduce((sum, reply) => sum + reply.engineMs, 0),
      totalMs: performance.now() - started,
      parts: plan.parts.length,
    };
  }

  /**
   * Sends one request to every worker that holds the dataset. State that
   * lives in a worker's memory (live traffic) has to reach all of them, and
   * `replay` keeps the request for readers that start later.
   */
  async broadcast<T = unknown>(method: string, path: string, body: unknown, options: { replay?: "keep" | "reset"; reset?: boolean } = {}): Promise<EngineReply<T>> {
    const writer = await this.getWriter();
    const encoded = body === undefined ? undefined : JSON.stringify(body);
    const reply = await this.dispatch<T>(writer, { type: "call", method, path, body: encoded }, {});
    // A request that replaces the whole state makes the earlier ones moot.
    if (options.replay === "reset" || options.reset) this.replay = [];
    if (options.replay === "keep") this.replay.push({ method, path, body: encoded });
    await Promise.all(
      this.readers
        .filter((reader) => reader.alive && reader.loaded)
        .map((reader) => this.dispatch(reader, { type: "call", method, path, body: encoded }, {}).catch(() => reader.end(new EngineFailure("cancelled", "out of step with the writer", 0, 0)))),
    );
    return reply;
  }

  /**
   * A matrix written to a CSV file in storage chunk by chunk. With several
   * workers each takes a run of the origins and writes a part; the parts are
   * joined in the order of the origins, so the file is the same as one
   * worker writes.
   */
  async matrixToFile<T = unknown>(request: unknown, rowsPerChunk: number, fileName: string, options: CallOptions & { maxParts?: number } = {}): Promise<EngineReply<T> & { parts: number }> {
    const origins = (request as { request?: { origins?: { points?: unknown[] } } }).request?.origins?.points?.length ?? 0;
    const cut = ranges(origins, Math.min(options.maxParts ?? Infinity, this.parallelism()), Math.max(1, rowsPerChunk));
    const workers = cut.length > 1 ? await this.team(cut.length) : [];
    if (workers.length < 2) {
      const worker = (await this.getReader(true)) ?? (await this.getWriter());
      return { ...(await this.dispatch<T>(worker, { type: "matrix-stream", request, rowsPerChunk, fileName }, options)), parts: 1 };
    }
    const started = performance.now();
    const shares = ranges(origins, workers.length, Math.max(1, rowsPerChunk));
    const done = shares.map(() => 0);
    const names = shares.map((_, index) => `${fileName}.part-${index}`);
    interface Part {
      bytes: number;
      cells: number;
      succeeded: number;
      failed: number;
      preview: unknown[];
    }
    const replies = await Promise.all(
      shares.map(([start, end], index) =>
        this.dispatch<Part>(
          workers[index],
          { type: "matrix-stream", request, rowsPerChunk, fileName: names[index], rows: [start, end], noHeader: index > 0 },
          {
            signal: options.signal,
            onProgress: (progress) => {
              done[index] = ((progress.percent ?? 0) / 100) * (end - start);
              const total = done.reduce((sum, value) => sum + value, 0);
              options.onProgress?.({ stage: "Matrix", message: `${Math.round(total)} of ${origins} origins, ${workers.length} workers`, percent: (total / origins) * 100, memoryBytes: this.usedBytes() });
            },
          },
        ),
      ),
    );
    const writer = await this.getWriter();
    const joined = await this.dispatch<{ file_name: string; bytes: number }>(writer, { type: "join-files", parts: names, fileName }, {});
    const sum = (key: "cells" | "succeeded" | "failed") => replies.reduce((total, reply) => total + reply.data[key], 0);
    const data = { file_name: fileName, bytes: joined.data.bytes, cells: sum("cells"), succeeded: sum("succeeded"), failed: sum("failed"), preview: replies[0].data.preview };
    return { ...joined, data: data as T, engineMs: replies.reduce((total, reply) => total + reply.engineMs, 0), totalMs: performance.now() - started, parts: workers.length };
  }

  /** Memory of the worker a simulation holds. */
  private heldBytes(): number {
    return this.status().workers.reduce((sum, worker) => sum + (worker.held ? worker.memoryBytes : 0), 0);
  }

  /**
   * Takes a worker for a simulation: a reader when memory has room for one,
   * so other analyses keep the writer, and the writer otherwise. The worker
   * keeps the dataset until it is released.
   */
  async hold(): Promise<HeldWorker> {
    const worker = (await this.getReader(true)) ?? (await this.getWriter());
    worker.held = true;
    const ended = new Promise<Error>((resolve) => {
      worker.onEnd = resolve;
    });
    this.changed();
    return {
      role: worker.role,
      ended,
      call: (method, path, body, options = {}) => this.dispatch(worker, { type: "call", method, path, body: body === undefined ? undefined : JSON.stringify(body) }, options),
      simulate: (slices, onSlice) =>
        this.dispatch<SliceEnd>(worker, { type: "simulation-run", ...slices }, { onProgress: (progress) => progress.slice && onSlice(progress.slice) }),
      release: () => {
        worker.held = false;
        worker.onEnd = null;
        worker.lastBusy = Date.now();
        this.changed();
      },
    };
  }

  /** Makes a file the user chose available to imports under `name`. */
  async mount(name: string, file: Blob): Promise<void> {
    this.uploads.set(name, file);
    if (this.writer?.alive) await this.writer.send({ type: "mount", name, file });
  }

  async unmount(name: string): Promise<void> {
    this.uploads.delete(name);
    if (this.writer?.alive) await this.writer.send({ type: "unmount", name });
  }

  /**
   * Runs work (an import) in a worker of its own and ends that worker
   * afterwards. When the budget cannot hold the loaded dataset and the job
   * at once, the dataset is unloaded for the duration and loaded again by
   * the next call.
   */
  async isolated<T>(neededBytes: number, work: (session: JobSession) => Promise<T>): Promise<T> {
    let unloaded = false;
    if (this.usedBytes() + neededBytes > this.budget.totalBytes) {
      // A simulation cannot be unloaded and loaded again: make room around it or say that it is in the way.
      const held = this.heldBytes();
      if (held > 0 && held + neededBytes > this.budget.totalBytes) throw new SimulationInTheWay(held);
      this.dropReaders(true);
      if (this.writer?.alive && !this.writer.held && this.writer.load === 0 && this.writer.memoryBytes + held + neededBytes > this.budget.totalBytes) {
        this.writer.end(new EngineFailure("cancelled", "unloaded to make room for an import", 0, 0));
        this.writer = null;
        unloaded = true;
      }
    }
    const ceiling = Math.min(this.budget.workerBytes, Math.max(PAGE_BYTES * 512, this.budget.totalBytes - this.usedBytes()));
    const worker = await this.spawn("writer", ceiling);
    this.jobs.add(worker);
    this.changed();
    const session: JobSession = {
      ceilingBytes: ceiling,
      unloadedDataset: unloaded,
      memoryBytes: () => worker.memoryBytes,
      call: (method, path, body, options = {}) =>
        this.dispatch(worker, { type: "call", method, path, body: body === undefined ? undefined : JSON.stringify(body) }, options),
      op: (name, body, options = {}) => this.dispatch(worker, { type: "op", name, body: body instanceof ArrayBuffer ? body : JSON.stringify(body) }, options),
      job: async (path, body, options = {}) => {
        const started = await this.dispatch<{ job_id: string }>(worker, { type: "call", method: "POST", path, body: JSON.stringify(body) }, options);
        const job = await this.dispatch<JobRecord>(worker, { type: "call", method: "GET", path: `/v1/workspace/jobs/${started.data.job_id}` }, {});
        if (job.data.state !== "done") throw new EngineError(job.data.error ?? job.data.message ?? "the job failed", 500, job.data);
        return job.data;
      },
    };
    try {
      return await work(session);
    } finally {
      worker.end(new EngineFailure("cancelled", "the job ended", 0, 0));
      this.jobs.delete(worker);
      if (this.writer?.alive) await this.writer.send({ type: "rescan" }).catch(() => undefined);
      for (const reader of this.readers) if (reader.alive) void reader.send({ type: "rescan" }).catch(() => undefined);
      this.changed();
    }
  }

  /** Tells the readers that files in storage changed, so they read the directory again. */
  async rescan(): Promise<void> {
    await Promise.all(this.readers.filter((reader) => reader.alive).map((reader) => reader.send({ type: "rescan" }).catch(() => undefined)));
  }

  /** Ends every worker; the next call starts fresh ones. */
  restart(): void {
    const reason = new EngineFailure("cancelled", "the engine was restarted", 0, 0);
    this.writer?.end(reason);
    this.writer = null;
    this.dropReaders();
    for (const job of this.jobs) job.end(reason);
    this.jobs.clear();
    this.changed();
  }

  /** Forgets the loaded dataset without ending the writer's storage role. */
  unload(): void {
    this.activation = null;
    this.restart();
  }
}

/** A worker that keeps the state of one simulation. */
export interface HeldWorker {
  role: WorkerRole;
  /** Settles with the reason when the worker ends while it is held; a paused run has no request that would fail. */
  ended: Promise<Error>;
  call<T = unknown>(method: string, path: string, body?: unknown, options?: CallOptions): Promise<EngineReply<T>>;
  /** Advances the simulation until it pauses or finishes. */
  simulate(slices: SliceOptions, onSlice: (slice: SliceReply) => void): Promise<EngineReply<SliceEnd>>;
  /** Gives the worker back. The caller has removed the simulation from it. */
  release(): void;
}

/** A worker that exists for one job. */
export interface JobSession {
  ceilingBytes: number;
  /** Whether the loaded dataset was unloaded to make room. */
  unloadedDataset: boolean;
  memoryBytes(): number;
  call<T = unknown>(method: string, path: string, body?: unknown, options?: CallOptions): Promise<EngineReply<T>>;
  op<T = unknown>(name: string, body: unknown, options?: CallOptions): Promise<EngineReply<T>>;
  /** Starts a workspace job and returns its record once it has finished. */
  job(path: string, body: unknown, options?: CallOptions): Promise<JobRecord>;
}

export interface JobRecord {
  job_id: string;
  kind: string;
  label: string;
  state: "running" | "done" | "failed";
  stage: string;
  message: string;
  percent?: number;
  error?: string;
  result?: Record<string, unknown>;
}
