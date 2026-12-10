/**
 * A simulation under way: starting it, the live picture on the map, the
 * commands (pause, resume, step, cancel and the changes to the network),
 * and the playback of the recorded frames.
 *
 * The run is a session in the memory of one engine worker, which holds the
 * dataset for as long as the run lasts (`EngineClient.hold`). It is removed
 * from that worker when it finishes or is given up.
 */

import type { SimulationFrame, SimulationInfo, SimulationStatus } from "../api/types";
import { EngineError, EngineFailure, type HeldWorker, type Progress } from "../engine/client";
import type { SliceReply } from "../engine/simulation";
import { extractFeatures, ramp, routeColor, type Feature, type FeatureCollection } from "../geo/features";
import { DRAW_BASE, scalarOnly } from "../geo/properties";
import { fmtDuration } from "../ui/format";
import { engine } from "./engine";
import { getPoints, getState, setState, type SimulationView } from "./store";

const EMPTY: FeatureCollection = { type: "FeatureCollection", features: [] };

/** Agents drawn of one frame. */
const MAX_AGENTS = 3000;
/** Time between two live pictures of the edge statistics. */
const EDGES_EVERY_MS = 2000;

/** The commands of `/v1/simulation/{simulation_id}/control` this app sends. */
export type SimulationCommand =
  | { command: "pause" | "resume" | "cancel" }
  | { command: "step"; seconds: number }
  | { command: "set_global_speed_factor"; factor: number }
  | { command: "add_zone"; zone: { zone_id: string; label: string; polygon: [number, number][]; effect: { kind: "no_access"; modes: string[] } } }
  | { command: "remove_zone"; zone_id: string };

// --- Frames ----------------------------------------------------------------------------

let frames: SimulationFrame[] = [];
let fleets: string[] = [];
let playTimer: ReturnType<typeof setInterval> | null = null;

function patch(view: Partial<SimulationView>): void {
  setState((prev) => ({ simulation: { ...prev.simulation, ...view } }));
}

export function frameFeatures(frame: SimulationFrame, fleetIds: string[]): FeatureCollection {
  const features: Feature[] = [];
  const agents = frame.agents;
  for (let index = 0; index < agents.id.length; index++) {
    features.push({
      type: "Feature",
      id: index,
      geometry: { type: "Point", coordinates: [agents.lon[index], agents.lat[index]] },
      properties: { id: agents.id[index], fleet: agents.fleet[index], speed_kph: Math.round(agents.speed_mps[index] * 3.6), _color: routeColor(Math.max(0, fleetIds.indexOf(agents.fleet[index])) + 1) },
    });
  }
  return { type: "FeatureCollection", features };
}

/** Shows one recorded moment of the simulation on the map. */
export function showSimulationFrame(index: number): void {
  if (!frames.length) return;
  const clamped = Math.max(0, Math.min(index, frames.length - 1));
  const frame = frames[clamped];
  patch({ frameIndex: clamped, timeS: frame.t, agents: frameFeatures(frame, fleets) });
}

export function playSimulation(playing: boolean): void {
  if (playTimer) clearInterval(playTimer);
  playTimer = null;
  patch({ playing });
  if (!playing) return;
  playTimer = setInterval(() => {
    const view = getState().simulation;
    if (!view.playing || !frames.length) return;
    showSimulationFrame(view.frameIndex + 1 >= frames.length ? 0 : view.frameIndex + 1);
  }, 120);
}

/** Streets shaded by the vehicles on them: those of the whole run, or of the last interval while it runs. */
export function styleSimulationEdges(collection: FeatureCollection): FeatureCollection {
  const load = (feature: Feature) => Number(feature.properties.traversals ?? feature.properties.mean_occupancy_pcu ?? 0);
  const max = Math.max(...collection.features.map(load), collection.features.some((feature) => feature.properties.traversals !== undefined) ? 1 : 1e-6);
  return {
    type: "FeatureCollection",
    features: collection.features.map((feature) => {
      const value = load(feature);
      const share = Math.sqrt(value / max);
      const occupancy = feature.properties.mean_occupancy_pcu;
      return {
        ...feature,
        properties: { ...scalarOnly(feature.properties), ...(occupancy !== undefined ? { mean_occupancy: occupancy } : {}), ...DRAW_BASE, _kind: "edges", _synthetic: true, _color: ramp(share), _t: share, _width: 1 + 4 * share, _opacity: 0.85, _sort: value },
      };
    }),
  };
}

// --- The run under way ------------------------------------------------------------------

interface Session {
  id: string;
  path: string;
  worker: HeldWorker;
  /** Commands were sent that the run has not seen. */
  pending: boolean;
  /** Ends the wait of a paused run. */
  wake: (() => void) | null;
}

let session: Session | null = null;
/** Settles when the last run has given its worker back. */
let released: Promise<void> = Promise.resolve();

export function isUnderWay(state: string | undefined): boolean {
  return state === "pending" || state === "dispatching" || state === "running" || state === "paused";
}

/**
 * Sends a command to the simulation under way. It takes effect between two
 * slices. A paused run takes one more turn, so its status shows the change.
 */
export async function controlSimulation(command: SimulationCommand): Promise<void> {
  const target = session;
  if (!target) throw new Error("no simulation is under way");
  await target.worker.call("POST", `${target.path}/control`, command);
  target.pending = true;
  target.wake?.();
}

/** Ends the simulation under way and keeps what it has computed so far. False when there is none. */
export function cancelSimulation(): boolean {
  if (!session) return false;
  controlSimulation({ command: "cancel" }).catch(() => undefined);
  return true;
}

/** Closes the area of the zone corners on the map to all traffic. Returns the zone's id. */
export async function closeZoneFromMap(): Promise<string> {
  const corners = getPoints("zone");
  if (corners.length < 3) throw new Error("Place at least 3 zone corners on the map first, under Zone corners.");
  const zoneId = `closed_${Date.now().toString(36)}`;
  await controlSimulation({ command: "add_zone", zone: { zone_id: zoneId, label: "Closed while running", polygon: corners.map((point) => [point.lon, point.lat]), effect: { kind: "no_access", modes: [] } } });
  return zoneId;
}

/** One line on where a run stands. */
export function progressLine(status: SimulationStatus): { message: string; percent: number | null } {
  if (status.state === "pending" || status.state === "dispatching") return { message: status.message || "Preparing the simulation", percent: null };
  const time = `${fmtDuration(status.sim_time_s)} of ${fmtDuration(status.duration_s)}`;
  return { message: status.state === "paused" ? `Paused at ${time}` : `Simulated ${time}`, percent: (status.sim_time_s / Math.max(1, status.duration_s)) * 100 };
}

export interface SimulationOutcome {
  response: { result: Record<string, unknown>; simulation: SimulationInfo };
  edges: FeatureCollection;
  engineMs: number;
  bytes: number;
  error?: string;
}

/**
 * Runs a simulation and shows it while it runs. Resolves when it finishes
 * or is cancelled by command; an abort gives it up without a result.
 */
export async function simulate(body: unknown, signal: AbortSignal, onProgress: (progress: Progress) => void): Promise<SimulationOutcome> {
  playSimulation(false);
  frames = [];
  fleets = [];
  patch({ id: null, frameIndex: 0, frameCount: 0, timeS: 0, agents: null, edges: null, status: null });
  const report = (status: SimulationStatus) => onProgress({ stage: "Simulation", ...progressLine(status), memoryBytes: 0 });
  onProgress({ stage: "Simulation", message: "Preparing the simulation", percent: null, memoryBytes: 0 });

  // The run that this one replaces still holds a worker for a moment.
  const before = released;
  let release = () => {};
  released = new Promise((resolve) => {
    release = resolve;
  });
  await before;
  const stopped = () => new EngineFailure("cancelled", "cancelled", 0, 0);
  let worker: HeldWorker | null = null;
  let current: Session | null = null;
  let removed = false;
  /** Frees the run in the worker, also between two slices. */
  const remove = async () => {
    if (!current || removed) return;
    removed = true;
    await current.worker.call("DELETE", current.path).catch(() => undefined);
  };
  const giveUp = () => {
    void remove();
    current?.wake?.();
  };
  signal.addEventListener("abort", giveUp);
  try {
    if (signal.aborted) throw stopped();
    worker = await engine().hold();
    const held = worker;
    let gone: Error | null = null;
    void held.ended.then((reason) => {
      gone = reason;
      current?.wake?.();
    });
    const created = await held.call<{ simulation_id: string; status: SimulationStatus }>("POST", "/in-process/simulation", body);
    const id = created.data.simulation_id;
    const path = `/v1/simulation/${encodeURIComponent(id)}`;
    const own: Session = { id, path, worker: held, pending: false, wake: null };
    current = own;
    if (signal.aborted) throw stopped();
    session = own;
    patch({ id, status: created.data.status });

    let edgesShown = 0;
    let edgesAt = 0;
    let edgesAsked = false;
    const showEdges = (status: SimulationStatus) => {
      const due = status.state === "paused" || performance.now() - edgesAt >= EDGES_EVERY_MS;
      if (edgesAsked || !due || status.edge_bins_available === edgesShown) return;
      edgesAsked = true;
      edgesAt = performance.now();
      edgesShown = status.edge_bins_available;
      // From the middle of the last whole interval on: that interval alone.
      const from = (status.edge_bins_available - 0.5) * status.edge_stats_interval_s;
      held
        .call("GET", `${path}/edges?mode=bins&min_occupancy=0.05&start_s=${from}`)
        .then((reply) => {
          if (session === own) patch({ edges: styleSimulationEdges(extractFeatures(reply.data)) });
        })
        .catch(() => undefined)
        .finally(() => {
          edgesAsked = false;
        });
    };
    const onSlice = (slice: SliceReply) => {
      if (session !== own || signal.aborted) return;
      fleets = slice.status.fleets.map((fleet) => fleet.fleet_id);
      frames.push(...slice.frames);
      const picture = slice.now ?? slice.frames[slice.frames.length - 1];
      patch({
        status: slice.status,
        frameCount: frames.length,
        ...(picture ? { agents: frameFeatures(picture, fleets), timeS: picture.t, frameIndex: Math.max(0, frames.length - 1) } : {}),
      });
      report(slice.status);
      if (!slice.finished) showEdges(slice.status);
    };

    let engineMs = created.engineMs;
    for (;;) {
      if (signal.aborted) throw stopped();
      if (gone) throw gone as Error;
      own.pending = false;
      const reply = await held.simulate({ simulationId: id, framesFrom: frames.length, maxAgents: MAX_AGENTS }, onSlice);
      engineMs += reply.engineMs;
      if (reply.data.finished) break;
      // Paused. A command that arrived in the meantime has not been seen yet.
      if (!own.pending && !signal.aborted && !gone) {
        await new Promise<void>((resolve) => {
          own.wake = resolve;
        });
        own.wake = null;
      }
    }

    // Both at once: the page is busy drawing, so each wait for a reply costs time.
    const [info, summary] = await Promise.all([
      held.call<SimulationInfo>("GET", path),
      held.call("GET", `${path}/edges?mode=summary&min_traversals=2&format=geojson`).catch(() => null),
    ]);
    const edges = summary ? styleSimulationEdges(extractFeatures(summary.data)) : EMPTY;
    const bytes = info.bytes + (summary?.bytes ?? 0);
    if (signal.aborted) throw stopped();
    const status = info.data.status;
    session = null;
    patch({ frameCount: frames.length, edges, agents: null, timeS: 0, frameIndex: 0 });
    if (frames.length) {
      showSimulationFrame(0);
      playSimulation(true);
    }
    const result = {
      summary: {
        state: status.state,
        simulated_s: status.sim_time_s,
        agents: status.agents_total,
        arrived: status.agents_arrived,
        still_travelling: status.agents_active,
        not_departed: status.agents_pending,
        failed: status.agents_failed,
        moments_recorded: frames.length,
      },
      fleets: status.fleets,
    };
    return { response: { result, simulation: info.data }, edges, engineMs, bytes, error: info.data.error };
  } catch (error) {
    // The worker was taken away: the dataset was replaced or the engine restarted.
    if (!signal.aborted && error instanceof EngineFailure && error.kind === "cancelled") {
      throw new Error("The simulation ended because the dataset it ran on was unloaded");
    }
    // The next slice of a removed run is refused.
    if (signal.aborted && error instanceof EngineError) throw stopped();
    throw error;
  } finally {
    signal.removeEventListener("abort", giveUp);
    if (session === current) session = null;
    if (session === null) patch({ status: null });
    // The result does not wait for this; the next run does.
    void remove().then(() => {
      worker?.release();
      release();
    });
  }
}
