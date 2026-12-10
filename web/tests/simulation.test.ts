import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SimulationFrame, SimulationStatus } from "../src/api/types";
import { defaultBudget } from "../src/engine/budget";
import { EngineClient, EngineFailure } from "../src/engine/client";
import { PICTURE_MS, runSlices, type SliceHost, type SliceReply } from "../src/engine/simulation";
import { frameFeatures, isUnderWay, progressLine, styleSimulationEdges } from "../src/state/simulation";

const MIB = 1024 ** 2;

function status(state: string, simTime = 0, frames = 0): SimulationStatus {
  return { state, sim_time_s: simTime, duration_s: 1800, tick_s: 1, agents_total: 10, agents_active: 4, agents_arrived: 3, agents_pending: 3, agents_failed: 0, frames_available: frames, frame_interval_s: 5, edge_bins_available: 0, edge_stats_interval_s: 60, global_speed_factor: 1, wall_time_ms: 0, message: "running", fleets: [] };
}

function frame(t: number): SimulationFrame {
  return { t, active_total: 1, agents: { id: [7], fleet: ["b"], lon: [6.5], lat: [53.2], speed_mps: [10], edge: [1] } };
}

/** An engine that simulates 5 s a slice and records a frame each time, and a worker queue around it. */
function fakeWorker(sliceTakesMs = 50) {
  let queue: Promise<void> = Promise.resolve();
  let state = "running";
  let simTime = 0;
  let clock = 0;
  const log: string[] = [];
  const requests: { frames_from: number; now: boolean }[] = [];
  const posted: SliceReply[] = [];
  const recorded: SimulationFrame[] = [];
  let waiting: (() => void)[] = [];
  let done: (value: { status: number; body: unknown; engineMs: number }) => void = () => {};
  const host: SliceHost = {
    call(_method, path, body) {
      const request = body as { frames_from: number; now: boolean };
      requests.push(request);
      log.push(`slice ${path.split("/")[3]}`);
      clock += sliceTakesMs;
      if (state === "removed") return { status: 404, body: { error: "unknown simulation" } };
      if (state === "running") {
        simTime += 5;
        recorded.push(frame(simTime));
      }
      const finished = simTime >= 1800;
      return { status: 200, body: { status: status(finished ? "completed" : state, simTime, recorded.length), finished, frames: recorded.slice(request.frames_from), ...(request.now || state === "paused" ? { now: frame(simTime) } : {}) } };
    },
    post: (slice) => posted.push(slice),
    reply: (code, body, engineMs) => done({ status: code, body, engineMs }),
    enqueue(work) {
      queue = queue.then(work);
    },
    async receive() {
      for (const message of waiting) queue = queue.then(message);
      waiting = [];
    },
    clock: () => clock,
  };
  return {
    log,
    requests,
    posted,
    /** A request that arrives while a slice runs. */
    send: (name: string, change: () => void) => waiting.push(() => void (log.push(name), change())),
    set: (next: string) => (state = next),
    run: (framesFrom = 0) =>
      new Promise<{ status: number; body: unknown; engineMs: number }>((resolve) => {
        done = resolve;
        runSlices({ simulationId: "sim 1", framesFrom, maxAgents: 3000 }, host);
      }),
  };
}

describe("running a simulation in slices", () => {
  it("handles a pause between two slices and goes on from there", async () => {
    const worker = fakeWorker();
    worker.send("pause", () => worker.set("paused"));
    const paused = await worker.run();
    expect(worker.log).toEqual(["slice sim%201", "pause", "slice sim%201"]);
    expect(paused).toMatchObject({ status: 200, body: { finished: false } });
    // A paused run shows where it stopped.
    expect(worker.posted[1].now?.t).toBe(5);

    worker.set("running");
    const finished = await worker.run(1);
    expect(finished).toMatchObject({ status: 200, body: { finished: true, error: null } });
    const frames = worker.posted.flatMap((slice) => slice.frames.map((entry) => entry.t));
    expect(frames).toEqual(Array.from({ length: 360 }, (_, index) => (index + 1) * 5));
    expect(finished.engineMs).toBe(359 * 50);
  });

  it("asks for a live picture at most every tenth of a second", async () => {
    const worker = fakeWorker(40);
    await worker.run();
    const pictures = worker.requests.filter((request) => request.now).length;
    const total = worker.requests.length * 40;
    expect(pictures).toBeGreaterThan(total / PICTURE_MS / 1.5);
    expect(pictures).toBeLessThanOrEqual(total / PICTURE_MS + 1);
  });

  it("ends when the simulation was removed", async () => {
    const worker = fakeWorker();
    worker.send("delete", () => worker.set("removed"));
    expect(await worker.run()).toMatchObject({ status: 404 });
    expect(worker.log).toHaveLength(3);
  });
});

describe("what a simulation shows", () => {
  it("says where the run stands", () => {
    expect(progressLine(status("dispatching"))).toEqual({ message: "running", percent: null });
    expect(progressLine(status("paused", 900)).message).toMatch(/^Paused at 15 min/);
    expect(progressLine(status("running", 900)).percent).toBe(50);
    expect(["pending", "dispatching", "running", "paused"].every(isUnderWay)).toBe(true);
    expect(["completed", "cancelled", "failed", undefined].some(isUnderWay)).toBe(false);
  });

  it("draws the agents of a frame in the colour of their fleet", () => {
    const features = frameFeatures(frame(5), ["a", "b"]).features;
    expect(features).toHaveLength(1);
    expect(features[0].properties).toMatchObject({ id: 7, fleet: "b", speed_kph: 36 });
    expect(features[0].properties._color).not.toBe(frameFeatures(frame(5), ["b"]).features[0].properties._color);
  });

  it("shades streets by the last interval while running and by the whole run at the end", () => {
    const line = (properties: Record<string, unknown>) => ({ type: "Feature" as const, geometry: { type: "LineString" as const, coordinates: [[6.5, 53.2], [6.6, 53.2]] as [number, number][] }, properties });
    const live = styleSimulationEdges({ type: "FeatureCollection", features: [line({ mean_occupancy_pcu: 0.1 }), line({ mean_occupancy_pcu: 0.4 })] });
    expect(live.features.map((feature) => feature.properties._t)).toEqual([0.5, 1]);
    expect(live.features[1].properties.mean_occupancy).toBe(0.4);
    const summary = styleSimulationEdges({ type: "FeatureCollection", features: [line({ traversals: 25 }), line({ traversals: 100 })] });
    expect(summary.features.map((feature) => feature.properties._t)).toEqual([0.5, 1]);
    expect(summary.features[0].properties.mean_occupancy).toBeUndefined();
  });
});

// --- The worker a simulation holds --------------------------------------------------

const encoder = new TextEncoder();

/** A worker that holds 100 MB once it has a dataset, and answers every request at once. */
class FakeWorker {
  static live: FakeWorker[] = [];
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror: unknown = null;
  received: string[] = [];
  bytes = 10 * MIB;

  constructor() {
    FakeWorker.live.push(this);
  }

  postMessage(message: { type: string; id: number; path?: string }): void {
    const answer = (data: unknown) => queueMicrotask(() => this.onmessage?.({ data }));
    if (message.type === "init") return answer({ type: "ready", version: "test", memoryBytes: this.bytes });
    this.received.push(message.path ?? message.type);
    if (message.path === "/v1/workspace/activate") this.bytes = 100 * MIB;
    const body = message.path === "/v1/workspace/activate" ? { job_id: "j" } : { state: "done", result: {} };
    answer({ type: "reply", id: message.id, status: 200, body: encoder.encode(JSON.stringify(body)).buffer, contentType: "application/json", hints: {}, memoryBytes: this.bytes, engineMs: 1 });
  }

  terminate(): void {
    FakeWorker.live = FakeWorker.live.filter((worker) => worker !== this);
  }
}

describe("the worker a simulation holds", () => {
  const activation = { dataset_id: "d", default_profile: "car", profiles: ["car"], transit_feeds: [] };
  const client = async (totalMib: number) => {
    const made = new EngineClient("engine.wasm", defaultBudget(8, totalMib * MIB));
    await made.activate(activation);
    return made;
  };
  const roles = (made: EngineClient) => made.status().workers.map((worker) => `${worker.role}${worker.held ? " held" : ""}`);

  beforeEach(() => {
    FakeWorker.live = [];
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "Date"] });
    vi.stubGlobal("Worker", FakeWorker);
    vi.stubGlobal("navigator", { hardwareConcurrency: 8 });
    vi.stubGlobal("fetch", () => Promise.resolve({}));
    vi.spyOn(WebAssembly, "compileStreaming").mockResolvedValue({} as WebAssembly.Module);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("is a reader of its own, which gets no other work and is not ended while the run is paused", async () => {
    const engine = await client(1000);
    const free = engine.parallelism();
    const held = await engine.hold();
    expect(held.role).toBe("reader");
    expect(engine.parallelism()).toBe(free - 1);
    const worker = FakeWorker.live[1];
    const before = worker.received.length;
    await engine.call("POST", "/v1/betweenness", {}, { heavy: true });
    await engine.callAll(Array.from({ length: 12 }, () => ({ method: "POST", path: "/v1/route", body: {} })));
    expect(worker.received.length).toBe(before);

    vi.advanceTimersByTime(3_600_000);
    expect(roles(engine)).toContain("reader held");
    held.release();
    vi.advanceTimersByTime(3_600_000);
    expect(roles(engine)).toEqual(["writer"]);
  });

  it("is the writer when memory has no room for a second copy of the dataset", async () => {
    const engine = await client(150);
    expect((await engine.hold()).role).toBe("writer");
    expect(roles(engine)).toEqual(["writer held"]);
  });

  it("keeps its memory when an import needs room, and refuses the import that does not fit beside it", async () => {
    const engine = await client(400);
    await engine.hold();
    await engine.isolated(250 * MIB, async () => {
      // The other workers were unloaded; the simulation was not.
      expect(roles(engine)).toEqual(["reader held", "job"]);
    });
    await expect(engine.isolated(350 * MIB, async () => undefined)).rejects.toThrow(/simulation under way holds 100 MB/);
    expect(roles(engine)).toContain("reader held");
  });

  it("ends with the dataset it belongs to", async () => {
    for (const budget of [1000, 150]) {
      const engine = await client(budget);
      const held = await engine.hold();
      await engine.activate({ ...activation, dataset_id: "other" });
      expect(roles(engine)).not.toContain(`${held.role} held`);
      expect((await held.ended).message).toMatch(/dataset/);
      await expect(held.call("GET", "/v1/simulation/x")).rejects.toBeInstanceOf(EngineFailure);
    }
  });
});
