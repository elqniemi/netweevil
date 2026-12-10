/**
 * Running a simulation in slices, inside a worker.
 *
 * The module answers one call at a time and cannot be interrupted, so a
 * simulation that went to its end in one call could not be paused. The
 * engine keeps the run as a session instead, and each call advances it for
 * a short time (`crates/api/src/simulation_session.rs`). Between two slices
 * the worker handles the messages that arrived: a pause, a step, a change
 * of speed or a request for the edge statistics. The slices end when the
 * run pauses or finishes; the page asks for more after a command.
 */

import type { SimulationFrame, SimulationStatus } from "../api/types";

/** Wall time of one slice: the longest a command waits, except while one time step takes longer. */
export const SLICE_MS = 50;
/** Time between two live pictures of the run. Recorded frames are posted in any case. */
export const PICTURE_MS = 100;

/** What the engine answers to one slice. */
export interface SliceReply {
  status: SimulationStatus;
  finished: boolean;
  error?: string;
  /** Frames recorded since the last slice. */
  frames: SimulationFrame[];
  /** Positions at the end of the slice, when asked for or paused. */
  now?: SimulationFrame;
}

/** How a series of slices ended. */
export interface SliceEnd {
  finished: boolean;
  error: string | null;
}

export interface SliceOptions {
  simulationId: string;
  /** Recorded frames the page already has. */
  framesFrom: number;
  maxAgents: number;
}

/** What the loop needs of the worker. */
export interface SliceHost {
  /** One engine call; `body` is the parsed reply. */
  call(method: string, path: string, body: unknown): { status: number; body: unknown };
  post(slice: SliceReply): void;
  /** Answers the request that started the slices. */
  reply(status: number, body: unknown, engineMs: number): void;
  /** Adds work behind the requests that already wait. */
  enqueue(work: () => Promise<void>): void;
  /** Lets messages that arrived during the slice join the queue. */
  receive(): Promise<void>;
  clock(): number;
}

/** Advances a simulation until it pauses or finishes. */
export function runSlices(options: SliceOptions, host: SliceHost): void {
  const path = `/in-process/simulation/${encodeURIComponent(options.simulationId)}/advance`;
  let framesFrom = options.framesFrom;
  let engineMs = 0;
  let pictureAt = -Infinity;
  const slice = async () => {
    const started = host.clock();
    const picture = started - pictureAt >= PICTURE_MS;
    if (picture) pictureAt = started;
    const result = host.call("POST", path, { wall_ms: SLICE_MS, frames_from: framesFrom, now: picture, max_agents: options.maxAgents });
    engineMs += host.clock() - started;
    if (result.status !== 200) {
      host.reply(result.status, result.body, engineMs);
      return;
    }
    const reply = result.body as SliceReply;
    framesFrom += reply.frames.length;
    host.post(reply);
    if (reply.finished || reply.status.state === "paused") {
      const end: SliceEnd = { finished: reply.finished, error: reply.error ?? null };
      host.reply(200, end, engineMs);
      return;
    }
    await host.receive();
    host.enqueue(slice);
  };
  host.enqueue(slice);
}
