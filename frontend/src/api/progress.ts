/**
 * Progress and cancellation of one analysis request.
 *
 * The console names a random token, sends it with the analysis request in
 * the `X-NetWeevil-Progress` header, and asks `GET /v1/progress/{token}`
 * while the request is pending. `DELETE /v1/progress/{token}` asks the
 * server to stop the analysis. A server that does not know the token (an
 * older server, or a request that has not arrived yet) answers 404; the
 * console then shows a bar without a share and keeps waiting.
 *
 * Polls use `fetch` directly: they are not timed requests of the
 * performance log, and they never fail a run.
 */

import { apiRequest, joinUrl, type ApiResponse, type RequestOptions } from "./client";

export const PROGRESS_HEADER = "X-NetWeevil-Progress";

/** The error text of a request that ended because it was cancelled (HTTP 409). */
export const CANCELLED_MESSAGE = "the analysis was cancelled";

/** The answer of `GET /v1/progress/{token}`. */
export interface ServerProgress {
  id: string;
  state: "running" | "done" | "failed" | "cancelled";
  /** Empty until the engine opens its first stage. */
  stage: string;
  done: number;
  /** 0 when the total is not known. */
  total: number;
  /** Null when the total is not known. */
  percent: number | null;
  elapsed_s: number;
  cancel_requested: boolean;
}

const TOKEN_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";

/** A random token of 24 characters of `[A-Za-z0-9_-]`. */
export function progressToken(): string {
  const bytes = new Uint8Array(24);
  globalThis.crypto.getRandomValues(bytes);
  let token = "";
  for (const byte of bytes) token += TOKEN_ALPHABET[byte & 63];
  return token;
}

/** Whether a token has the form the server accepts. */
export function validToken(token: string): boolean {
  return /^[A-Za-z0-9_-]{8,64}$/.test(token);
}

/** When to poll. Times in milliseconds. */
export interface PollTiming {
  /** Wait before the first poll, so quick requests send no poll at all. */
  firstMs: number;
  /** Time between polls, by time since the request started: the first entry whose `untilMs` is not passed applies. */
  steps: { untilMs: number; everyMs: number }[];
  /** After this many 404 answers in a row, poll only every `missingEveryMs`. */
  missingLimit: number;
  missingEveryMs: number;
}

export const POLL_TIMING: PollTiming = {
  firstMs: 400,
  steps: [
    { untilMs: 5_000, everyMs: 250 },
    { untilMs: 30_000, everyMs: 500 },
    { untilMs: 120_000, everyMs: 1_000 },
    { untilMs: Infinity, everyMs: 2_000 },
  ],
  missingLimit: 5,
  missingEveryMs: 5_000,
};

/** The wait before the next poll. */
export function nextPollDelay(elapsedMs: number, misses: number, timing: PollTiming = POLL_TIMING): number {
  if (misses >= timing.missingLimit) return timing.missingEveryMs;
  return (timing.steps.find((step) => elapsedMs < step.untilMs) ?? timing.steps[timing.steps.length - 1]).everyMs;
}

export interface WatchOptions {
  fetch?: typeof fetch;
  timing?: PollTiming;
  now?: () => number;
}

export interface ProgressWatch {
  readonly token: string;
  /** Ends polling. Call it when the request settles. */
  stop(): void;
  /** Asks the server to stop the analysis. Never throws. */
  cancel(): Promise<ServerProgress | null>;
}

function isProgress(value: unknown): value is ServerProgress {
  return typeof value === "object" && value !== null && typeof (value as ServerProgress).state === "string" && typeof (value as ServerProgress).done === "number";
}

/**
 * Polls the progress of `token` until `stop`. `onReport` gets every answer
 * the server knows; it is not called for 404 or a failed poll.
 */
export function watchProgress(base: string, token: string, onReport: (report: ServerProgress) => void, options: WatchOptions = {}): ProgressWatch {
  const fetcher = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
  const timing = options.timing ?? POLL_TIMING;
  const now = options.now ?? (() => Date.now());
  const url = joinUrl(base, `/v1/progress/${encodeURIComponent(token)}`);
  const started = now();
  let stopped = false;
  let misses = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let inFlight: AbortController | null = null;

  const schedule = (delay: number) => {
    if (stopped) return;
    timer = setTimeout(() => {
      timer = null;
      void poll();
    }, delay);
  };

  const poll = async () => {
    if (stopped) return;
    const controller = new AbortController();
    inFlight = controller;
    try {
      const response = await fetcher(url, { method: "GET", signal: controller.signal, cache: "no-store" });
      if (response.ok) {
        const body: unknown = await response.json();
        if (isProgress(body)) {
          misses = 0;
          if (!stopped) onReport(body);
        } else {
          misses += 1;
        }
      } else {
        misses += 1;
      }
    } catch {
      // A failed poll says nothing about the analysis: keep waiting.
      misses += 1;
    } finally {
      if (inFlight === controller) inFlight = null;
    }
    schedule(nextPollDelay(now() - started, misses, timing));
  };

  schedule(timing.firstMs);

  return {
    token,
    stop() {
      stopped = true;
      if (timer !== null) clearTimeout(timer);
      timer = null;
      inFlight?.abort();
      inFlight = null;
    },
    async cancel() {
      try {
        const response = await fetcher(url, { method: "DELETE" });
        if (!response.ok) return null;
        const body: unknown = await response.json();
        return isProgress(body) ? body : null;
      } catch {
        return null;
      }
    },
  };
}

/** Asks the server to stop the analysis of `token`. Never throws. */
export async function cancelProgress(base: string, token: string, fetcher: typeof fetch = (input, init) => globalThis.fetch(input, init)): Promise<void> {
  try {
    await fetcher(joinUrl(base, `/v1/progress/${encodeURIComponent(token)}`), { method: "DELETE" });
  } catch {
    // The request itself is aborted as well; nothing more to do.
  }
}

/** A sent analysis request, for Cancel. */
export interface AnalysisHandle {
  token: string;
  /** Asks the server to stop. The caller aborts the fetch itself. */
  cancel(): Promise<void>;
}

export interface AnalysisOptions extends RequestOptions {
  /** Poll the progress while the request is pending. Without it the token is still sent, so Cancel works. */
  watch?: boolean;
  onProgress?: (report: ServerProgress) => void;
  /** Gets the handle before the request is sent. */
  onStart?: (handle: AnalysisHandle) => void;
  watchOptions?: WatchOptions;
}

/**
 * `apiRequest` for an analysis: sends a progress token with it and, with
 * `watch`, polls the progress until the request settles.
 */
export async function analysisRequest<T = unknown>(base: string, path: string, options: AnalysisOptions): Promise<ApiResponse<T>> {
  const { watch, onProgress, onStart, watchOptions, ...request } = options;
  const token = progressToken();
  const watcher = watch ? watchProgress(base, token, (report) => onProgress?.(report), watchOptions) : null;
  onStart?.({ token, cancel: async () => void (watcher ? await watcher.cancel() : await cancelProgress(base, token, watchOptions?.fetch)) });
  try {
    return await apiRequest<T>(base, path, { ...request, headers: { ...(request.headers ?? {}), [PROGRESS_HEADER]: token } });
  } finally {
    watcher?.stop();
  }
}

/** Whether an error status and message say that the analysis was cancelled. */
export function isCancelledAnswer(status: number, message: string | null | undefined): boolean {
  return status === 409 && (message ?? "").trim().toLowerCase().replace(/\.$/, "") === CANCELLED_MESSAGE;
}
