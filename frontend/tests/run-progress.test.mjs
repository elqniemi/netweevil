import assert from "node:assert/strict";
import test from "node:test";
import { PROGRESS_HEADER } from "../src/api/progress.ts";
import { getState, setState } from "../src/state/store.ts";
import { cancelRun, runTool } from "../src/state/run.ts";

// Lets pending promise callbacks run; setImmediate is not one of the mocked timers.
const flush = async (rounds = 10) => {
  for (let i = 0; i < rounds; i++) await new Promise((resolve) => setImmediate(resolve));
};

const json = (status, body) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

function deferred() {
  let resolve;
  const promise = new Promise((r) => (resolve = r));
  return { promise, resolve };
}

/** A fetch that records each call. `route` returns a Response or a promise of one; an abort rejects the call. */
function mockFetch(route) {
  const calls = [];
  const fetch = (url, init = {}) => {
    const call = { url: String(url), method: init.method ?? "GET", headers: new Headers(init.headers ?? {}), aborted: false };
    calls.push(call);
    return new Promise((resolve, reject) => {
      init.signal?.addEventListener("abort", () => {
        call.aborted = true;
        reject(new DOMException("The operation was aborted.", "AbortError"));
      }, { once: true });
      Promise.resolve(route(call)).then(resolve, reject);
    });
  };
  return { fetch, calls };
}

/** Runs `body` with a mocked fetch, mocked timers and a matrix of one origin and one destination. */
async function withMatrix(t, route, body) {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"] });
  const previous = getState();
  const previousWindow = globalThis.window;
  const previousFetch = globalThis.fetch;
  globalThis.window = { setTimeout, clearTimeout };
  const mock = mockFetch(route);
  globalThis.fetch = mock.fetch;
  try {
    setState({
      apiBase: "http://api", tool: "matrix", live: false, format: "json", form: {}, raw: {}, result: null, timings: [], running: false, runProgress: null,
      points: { origins: [{ id: "o", lon: 6.5, lat: 53.2 }], destinations: [{ id: "d", lon: 6.6, lat: 53.21 }] },
    });
    await body(mock);
  } finally {
    setState(previous);
    globalThis.fetch = previousFetch;
    globalThis.window = previousWindow;
  }
}

const isAnalysis = (call) => call.url === "http://api/v1/matrix" && call.method === "POST";
const isPoll = (call) => call.url.startsWith("http://api/v1/progress/") && call.method === "GET";
const isCancel = (call) => call.url.startsWith("http://api/v1/progress/") && call.method === "DELETE";
const running = { id: "x", state: "running", stage: "matrix rows", done: 3, total: 10, percent: 30, elapsed_s: 1, cancel_requested: false };

test("a long run shows the server's progress, and polls leave no entry in the performance log", async (t) => {
  const answer = deferred();
  await withMatrix(t, (call) => (isAnalysis(call) ? answer.promise : isPoll(call) ? json(200, running) : json(404, {})), async (mock) => {
    const run = runTool("matrix");
    await flush();
    assert.equal(getState().running, true);
    assert.equal(getState().runProgress?.percent, null, "nothing is known before the first poll");
    assert.equal(mock.calls.filter(isPoll).length, 0);
    t.mock.timers.tick(400);
    await flush();
    const progress = getState().runProgress;
    assert.deepEqual([progress.stage, progress.done, progress.total, progress.percent], ["matrix rows", 3, 10, 30]);
    const token = mock.calls.find(isAnalysis).headers.get(PROGRESS_HEADER);
    assert.equal(mock.calls.filter(isPoll)[0].url, `http://api/v1/progress/${token}`);
    t.mock.timers.tick(250);
    await flush();
    assert.equal(mock.calls.filter(isPoll).length, 2);

    answer.resolve(json(200, { result: { cells: [] } }));
    await run;
    assert.equal(getState().running, false);
    assert.equal(getState().runProgress, null);
    assert.equal(getState().result.cancelled, undefined);
    const polls = mock.calls.filter(isPoll).length;
    t.mock.timers.tick(30_000);
    await flush();
    assert.equal(mock.calls.filter(isPoll).length, polls, "polling stopped when the request settled");
    const timings = getState().timings;
    assert.equal(timings.length, 1);
    assert.equal(timings[0].path, "/v1/matrix");
  });
});

test("an older server answers 404: the run waits with an unknown share and does not fail", async (t) => {
  const answer = deferred();
  await withMatrix(t, (call) => (isAnalysis(call) ? answer.promise : json(404, { error: "Not found" })), async (mock) => {
    const run = runTool("matrix");
    await flush();
    for (let i = 0; i < 20; i++) {
      t.mock.timers.tick(250);
      await flush();
    }
    assert.equal(getState().running, true);
    assert.equal(getState().runProgress.percent, null);
    assert.ok(mock.calls.filter(isPoll).length <= 6, "after repeated 404s the polls slow down");
    answer.resolve(json(200, { result: { cells: [] } }));
    await run;
    assert.equal(getState().result.error, undefined);
    assert.equal(getState().result.runs[0].error, undefined);
    assert.equal(getState().timings.length, 1);
  });
});

test("Cancel asks the server to stop, aborts the request and shows the run as cancelled", async (t) => {
  await withMatrix(t, (call) => (isAnalysis(call) ? new Promise(() => {}) : isPoll(call) ? json(200, running) : json(200, { ...running, cancel_requested: true })), async (mock) => {
    const run = runTool("matrix");
    await flush();
    t.mock.timers.tick(400);
    await flush();
    const token = mock.calls.find(isAnalysis).headers.get(PROGRESS_HEADER);
    cancelRun();
    await run;
    const cancel = mock.calls.filter(isCancel);
    assert.equal(cancel.length, 1);
    assert.equal(cancel[0].url, `http://api/v1/progress/${token}`);
    assert.equal(mock.calls.find(isAnalysis).aborted, true);
    const result = getState().result;
    assert.equal(result.cancelled, true);
    assert.equal(result.error, undefined, "a cancelled run is not an error");
    assert.equal(getState().running, false);
    assert.equal(getState().runProgress, null);
  });
});

test("an answer of 409 'the analysis was cancelled' is shown as cancelled, not as an error", async (t) => {
  await withMatrix(t, (call) => (isAnalysis(call) ? json(409, { error: "the analysis was cancelled" }) : json(404, {})), async () => {
    await runTool("matrix");
    const result = getState().result;
    assert.equal(result.cancelled, true);
    assert.equal(result.error, undefined);
  });
});

test("other failures stay errors", async (t) => {
  await withMatrix(t, (call) => (isAnalysis(call) ? json(400, { error: "origin 'o' is 900 m from the network" }) : json(404, {})), async () => {
    await runTool("matrix");
    const result = getState().result;
    assert.equal(result.cancelled, undefined);
    assert.equal(result.runs[0].error, "origin 'o' is 900 m from the network");
  });
});
