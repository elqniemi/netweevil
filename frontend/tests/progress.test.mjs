import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { POLL_TIMING, PROGRESS_HEADER, analysisRequest, isCancelledAnswer, nextPollDelay, progressToken, validToken, watchProgress } from "../src/api/progress.ts";
import { ProgressBar, RunProgress, progressParts } from "../src/ui/ProgressBar.tsx";

// Lets pending promise callbacks run; setImmediate is not one of the mocked timers.
const flush = async (rounds = 5) => {
  for (let i = 0; i < rounds; i++) await new Promise((resolve) => setImmediate(resolve));
};

const json = (status, body) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const report = (patch = {}) => ({ id: "t", state: "running", stage: "matrix rows", done: 120, total: 5000, percent: 2.4, elapsed_s: 3.2, cancel_requested: false, ...patch });

/** A fetch that records each call and answers from `route(call)`. A pending answer waits until the call is aborted. */
function mockFetch(route) {
  const calls = [];
  const fetch = (url, init = {}) => {
    const headers = new Headers(init.headers ?? {});
    const call = { url: String(url), method: init.method ?? "GET", headers, body: init.body, signal: init.signal };
    calls.push(call);
    const answer = route(call);
    if (answer !== "pending") return Promise.resolve(answer);
    return new Promise((_, reject) => {
      init.signal?.addEventListener("abort", () => reject(new DOMException("The operation was aborted.", "AbortError")), { once: true });
    });
  };
  return { fetch, calls, polls: () => calls.filter((c) => c.url.includes("/v1/progress/") && c.method === "GET") };
}

test("progress tokens have the form the server accepts and differ", () => {
  const tokens = new Set(Array.from({ length: 200 }, () => progressToken()));
  assert.equal(tokens.size, 200);
  for (const token of tokens) assert.ok(validToken(token), token);
  assert.equal(validToken("short"), false);
  assert.equal(validToken("has space in it"), false);
  assert.equal(validToken("a".repeat(65)), false);
});

test("polls come a few times a second at first and less often on long runs and after repeated 404s", () => {
  assert.equal(POLL_TIMING.firstMs, 400);
  assert.equal(nextPollDelay(1_000, 0), 250);
  assert.equal(nextPollDelay(10_000, 0), 500);
  assert.equal(nextPollDelay(60_000, 0), 1_000);
  assert.equal(nextPollDelay(600_000, 0), 2_000);
  assert.equal(nextPollDelay(1_000, POLL_TIMING.missingLimit - 1), 250);
  assert.equal(nextPollDelay(1_000, POLL_TIMING.missingLimit), POLL_TIMING.missingEveryMs);
});

test("the first poll waits, 404 is no progress, and polling stops when the request settles", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  let answer = json(404, { error: "unknown progress token" });
  const mock = mockFetch(() => answer.clone());
  const reports = [];
  const watch = watchProgress("http://api", "abcdefgh12", (r) => reports.push(r), { fetch: mock.fetch });

  t.mock.timers.tick(399);
  await flush();
  assert.equal(mock.polls().length, 0, "no poll before 400 ms");
  t.mock.timers.tick(1);
  await flush();
  assert.equal(mock.polls().length, 1);
  assert.equal(mock.polls()[0].url, "http://api/v1/progress/abcdefgh12");
  assert.deepEqual(reports, [], "a 404 reports nothing");

  // Four more 404s at the fast rate, then the slow rate.
  for (let i = 0; i < 4; i++) {
    t.mock.timers.tick(250);
    await flush();
  }
  assert.equal(mock.polls().length, 5);
  t.mock.timers.tick(250);
  await flush();
  assert.equal(mock.polls().length, 5, "after five 404s in a row the next poll waits longer");
  t.mock.timers.tick(POLL_TIMING.missingEveryMs);
  await flush();
  assert.equal(mock.polls().length, 6);

  // The server now knows the token: reports arrive and the fast rate is back.
  answer = json(200, report());
  t.mock.timers.tick(POLL_TIMING.missingEveryMs);
  await flush();
  assert.equal(reports.length, 1);
  assert.equal(reports[0].stage, "matrix rows");
  t.mock.timers.tick(500);
  await flush();
  assert.equal(reports.length, 2);

  watch.stop();
  const before = mock.calls.length;
  t.mock.timers.tick(60_000);
  await flush();
  assert.equal(mock.calls.length, before, "no poll after stop");
});

test("a failing poll never throws and polling goes on", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const fetch = () => Promise.reject(new TypeError("Failed to fetch"));
  let calls = 0;
  const watch = watchProgress("", "abcdefgh12", () => assert.fail("no report"), { fetch: (...args) => (calls++, fetch(...args)) });
  t.mock.timers.tick(400);
  await flush();
  t.mock.timers.tick(250);
  await flush();
  assert.equal(calls, 2);
  watch.stop();
});

test("an analysis request sends its token and a quick one sends no poll", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const mock = mockFetch((call) => (call.url.endsWith("/v1/matrix") ? json(200, { result: { cells: [] } }) : json(404, {})));
  const original = globalThis.fetch;
  globalThis.fetch = mock.fetch;
  try {
    let handle = null;
    const response = await analysisRequest("http://api", "/v1/matrix", { tool: "matrix", body: { request: {} }, watch: true, onStart: (h) => (handle = h), watchOptions: { fetch: mock.fetch } });
    assert.deepEqual(response.data, { result: { cells: [] } });
    const sent = mock.calls.find((c) => c.url.endsWith("/v1/matrix"));
    assert.equal(sent.headers.get(PROGRESS_HEADER), handle.token);
    assert.ok(validToken(handle.token));
    assert.equal(sent.headers.get("content-type"), "application/json");
    t.mock.timers.tick(10_000);
    await flush();
    assert.equal(mock.polls().length, 0, "the request settled before the first poll was due");
  } finally {
    globalThis.fetch = original;
  }
});

test("a 409 with the cancellation message is a cancelled analysis, other errors are not", () => {
  assert.equal(isCancelledAnswer(409, "the analysis was cancelled"), true);
  assert.equal(isCancelledAnswer(409, "The analysis was cancelled."), true);
  assert.equal(isCancelledAnswer(409, "conflict"), false);
  assert.equal(isCancelledAnswer(400, "the analysis was cancelled"), false);
});

test("the progress bar is a progressbar with its values, and Cancel is a button", () => {
  const known = renderToStaticMarkup(createElement(ProgressBar, { label: "Matrix", percent: 42.4 }));
  assert.match(known, /role="progressbar"/);
  assert.match(known, /aria-valuenow="42"/);
  assert.match(known, /aria-valuemin="0"/);
  assert.match(known, /aria-valuemax="100"/);
  assert.doesNotMatch(known, /is-indeterminate/);
  const unknown = renderToStaticMarkup(createElement(ProgressBar, { label: "Matrix", percent: null }));
  assert.match(unknown, /is-indeterminate/);
  assert.doesNotMatch(unknown, /aria-valuenow/);

  const progress = { startedAt: Date.now(), label: "", stage: "matrix rows", message: "", done: 120, total: 5000, percent: 2.4, cancelling: false };
  const html = renderToStaticMarkup(createElement(RunProgress, { progress, onCancel: () => {}, delayMs: 0 }));
  assert.match(html, /<button type="button" class="btn btn-small">Cancel<\/button>/);
  assert.match(html, /Matrix rows/);
  assert.match(html, /120 of 5,000/);
});

test("the line under the bar has the stage, the count, the share and the elapsed time", () => {
  const base = { label: "", stage: "", message: "", done: 0, total: 0, percent: null, cancelling: false };
  assert.deepEqual(progressParts(base, 3.2), ["Running", "3 s"]);
  assert.deepEqual(progressParts({ ...base, stage: "matrix rows", done: 120, total: 5000, percent: 2.4 }, 65), ["Matrix rows", "120 of 5,000", "2.4 %", "1 min 5 s"]);
  assert.deepEqual(progressParts({ ...base, stage: "matrix rows", cancelling: true }, 4), ["Cancelling", "4 s"]);
  assert.deepEqual(progressParts({ ...base, label: "Plan routes", message: "Solving", percent: 50 }, 1), ["Solving", "50 %", "1 s"]);
});
