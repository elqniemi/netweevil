/**
 * Compares the 64-bit engine module with the default one in Chromium:
 * the same import and the same requests on one worker of each, the times,
 * and whether the replies are equal.
 *
 *   pnpm --dir web build
 *   pnpm --dir web preview --port 5199          # in another terminal
 *   node web/bench/memory64.mjs <extract.osm.pbf> [--rounds 3] [--only 64] [--progress]
 *     [--bbox west,south,east,north] [--clip west,south,east,north] [--url http://localhost:5199/]
 *
 * `--bbox` is where the places of the requests lie; the default is in the
 * province of Groningen. `--clip` imports only that area. `--only 64` runs an extract that 4 GB cannot hold.
 * A development server also works, but a saved source file reloads its pages
 * and ends the run. Both modules must be in web/public/engine (`scripts/build_web.sh --engine
 * --wasm64`). A round runs one module after the other, each in a new
 * browser profile, so both see the same load of the machine.
 */

import { createHash } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { parseArgs } from "node:util";
import { chromium } from "@playwright/test";

const { values: options, positionals } = parseArgs({
  allowPositionals: true,
  options: { rounds: { type: "string", default: "3" }, only: { type: "string" }, progress: { type: "boolean" }, clip: { type: "string" }, bbox: { type: "string", default: "6.35,53.12,6.75,53.32" }, url: { type: "string", default: "http://localhost:5199/" } },
});
const [extract] = positionals;
const url = options.url;
if (!extract) {
  console.error("usage: node web/bench/memory64.mjs <extract.osm.pbf> [--rounds 3] [--only 64] [--bbox w,s,e,n] [--clip w,s,e,n] [--url ...]");
  process.exit(2);
}
const GIB = 1024 ** 3;

/** The same points in every run, from a small generator with a fixed seed. */
function points(count, prefix, [west, south, east, north], seed) {
  let state = seed;
  const next = () => (state = (state * 1103515245 + 12345) % 2147483648) / 2147483648;
  return Array.from({ length: count }, (_, index) => ({ id: `${prefix}${index}`, lon: west + next() * (east - west), lat: south + next() * (north - south) }));
}

/** Requests of the kinds the app sends, over places spread across `bbox`. */
function requests(bbox) {
  const snap = { max_distance_m: 5000 };
  const [a, b] = [points(40, "a", bbox, 11), points(40, "b", bbox, 29)];
  const many = points(200, "d", bbox, 47);
  const route = (index) => ({ name: "route", path: "/v1/route", body: { request: { route_id: `r${index}`, origin: a[index], destination: b[index], snap, returns: { geometry: "full" } } } });
  // Five different requests of a kind, so no reply can come from a cache.
  const five = (name, path, request) => Array.from({ length: 5 }, (_, index) => ({ name, path, body: { request: request(index) } }));
  return [
    ...a.map((_, index) => route(index)),
    ...five("matrix 30 x 30", "/v1/matrix", (index) => ({ origins: { points: a.slice(index, index + 30), snap }, destinations: { points: b.slice(index, index + 30), snap } })),
    ...five("matrix 200 x 200", "/v1/matrix", (index) => ({ origins: { points: many, snap }, destinations: { points: points(200, "e", bbox, 61 + index), snap } })),
    ...five("service area", "/v1/service-area", (index) => ({ analysis_id: "area", origins: [a[index]], snap, thresholds: [300, 600, 900].map((limit) => ({ id: `t${limit}`, limit, metric: "travel_time_s" })) })),
    ...five("accessibility 10 x 200", "/v1/accessibility", (index) => ({
      origins: { points: a.slice(index, index + 10), snap },
      categories: [{ category_id: "places", destinations: { points: many, snap } }],
      max_travel_time_s: 1800,
      thresholds_s: [300, 600, 900, 1800],
    })),
    ...five("waypoints", "/v1/waypoints", (index) => ({ route_id: "w", waypoints: a.slice(index, index + 4).map((point) => ({ point })), snap })),
  ];
}

/** Work done in the page: the import, the load, then each request on the same worker. */
async function inPage({ fileName, name, work, clip }) {
  const handle = window.netweevil;
  const engine = handle.engine();
  const peak = { import: 0, load: 0 };
  let memory64 = null;
  let importEnded = 0;
  const timer = setInterval(() => {
    const workers = engine.status().workers;
    const job = workers.find((worker) => worker.role === "job");
    if (job) {
      peak.import = Math.max(peak.import, job.memoryBytes);
      memory64 = job.memory64;
      importEnded = performance.now();
    }
  }, 20);
  const started = performance.now();
  const ok = await handle.importDataset({ fileName, name, templates: ["car"], force: true, ...(clip ? { clip } : {}) });
  const loaded = performance.now();
  clearInterval(timer);
  if (!ok) return { error: JSON.stringify(handle.getState().jobs.map((job) => [job.label, job.state, job.problem])) };
  const writer = () => engine.status().workers.find((worker) => worker.role === "writer");
  peak.load = writer().memoryBytes;
  // A second worker loads the dataset now; wait so it does not disturb the timings.
  for (let wait = 0; wait < 600 && engine.status().workers.length < 2; wait++) await new Promise((resolve) => setTimeout(resolve, 100));
  await new Promise((resolve) => setTimeout(resolve, 1000));
  const times = {};
  const replies = [];
  const strip = (value) => JSON.stringify(value, (key, entry) => (key.endsWith("_ms") || key === "timings" ? undefined : entry));
  for (const item of work) {
    const reply = await engine.call("POST", item.path, item.body).catch((error) => ({ engineMs: null, data: { error: String(error.message ?? error) } }));
    (times[item.name] ??= []).push(reply.engineMs);
    replies.push(`${item.name} ${strip(reply.data.result ?? reply.data)}`);
  }
  return { memory64, peak, importMs: importEnded - started, loadMs: loaded - importEnded, times, replies, errors: [...new Map(replies.filter((reply) => reply.includes('{"error"')).map((reply) => [reply.split(" {")[0], reply])).values()], held: writer().memoryBytes };
}

async function run(memory64, bbox) {
  // A profile folder, because a private window keeps its files in memory and
  // refuses one above 2 GB. TMPDIR decides where it is.
  const profile = await mkdtemp(join(tmpdir(), "netweevil-bench-"));
  const browser = await chromium.launchPersistentContext(profile);
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(60_000);
    page.on("pageerror", (error) => console.error("page error:", error.message));
    await page.goto(url);
    await page.waitForFunction(() => window.netweevil?.getState().enginePhase === "ready");
    // Above 4 GB for one worker the page takes the 64-bit module.
    await page.evaluate((bytes) => {
      window.netweevil.setMemoryLimit(bytes);
      window.netweevil.engine().restart();
    }, (memory64 ? 16 : 4) * GIB);
    await page.locator('input[type="file"][accept*=".pbf"]').first().setInputFiles(extract);
    const name = basename(extract).split(".")[0].toLowerCase();
    if (options.progress) {
      let last = "";
      const watch = setInterval(async () => {
        const line = await page
          .evaluate(() => {
            const job = window.netweevil.getState().jobs.find((job) => job.state === "running");
            return `${job?.stage ?? ""} ${job?.message ?? ""}`.slice(0, 140) + ` | ${Math.round(window.netweevil.engine().status().usedBytes / 1e6)} MB`;
          })
          .catch(() => null);
        if (line === null) clearInterval(watch);
        else if (line !== last) console.log(new Date().toISOString().slice(11, 19), (last = line));
      }, 5000);
    }
    const outcome = await page.evaluate(inPage, { fileName: basename(extract), name, work: requests(bbox), clip: options.clip?.split(",").map(Number) });
    if (outcome.error) throw new Error(outcome.error);
    if (outcome.memory64 !== memory64) throw new Error(`the ${memory64 ? "64" : "32"}-bit module was asked for and the other one ran`);
    return outcome;
  } finally {
    await browser.close();
    await rm(profile, { recursive: true, force: true });
  }
}

const median = (values) => [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)];
const bbox = options.bbox.split(",").map(Number);
const all = { 32: [], 64: [] };
for (let round = 0; round < Number(options.rounds); round++) {
  for (const width of round % 2 ? [64, 32] : [32, 64]) {
    if (options.only && options.only !== String(width)) continue;
    const outcome = await run(width === 64, bbox);
    all[width].push(outcome);
    const digest = createHash("sha256").update(outcome.replies.join("\n")).digest("hex").slice(0, 12);
    console.log(`round ${round + 1}, ${width}-bit: import ${(outcome.importMs / 1000).toFixed(1)} s, load ${(outcome.loadMs / 1000).toFixed(1)} s, peak ${Math.round(outcome.peak.import / 1e6)} MB, held ${Math.round(outcome.held / 1e6)} MB, replies ${digest}`);
    for (const error of outcome.errors) console.log("  failed:", error.slice(0, 300));
  }
}

const widths = [32, 64].filter((width) => all[width].length > 0);
if (widths.length === 2) {
  const first = all[32][0].replies;
  const different = all[64][0].replies.filter((reply, index) => reply !== first[index]);
  console.log(`replies equal: ${first.length - different.length} of ${first.length}`);
  if (different.length) console.log("  first difference:", different[0].slice(0, 300));
}
console.log(`| | ${widths.map((width) => `${width}-bit`).join(" | ")} |${widths.length === 2 ? " ratio |" : ""}\n|${" --- |".repeat(widths.length === 2 ? 4 : 2)}`);
const row = (name, pick, digits = 1) => {
  const medians = widths.map((width) => median(all[width].flatMap(pick).filter((value) => value !== null)));
  if (medians.includes(undefined)) return console.log(`| ${name} | every request failed |`);
  console.log(`| ${name} | ${medians.map((value) => value.toFixed(digits)).join(" | ")} |${medians.length === 2 ? ` ${(medians[1] / medians[0]).toFixed(2)} |` : ""}`);
};
row("import, s", (outcome) => [outcome.importMs / 1000]);
row("load, s", (outcome) => [outcome.loadMs / 1000]);
row("import peak, MB", (outcome) => [outcome.peak.import / 1e6], 0);
row("held after loading, MB", (outcome) => [outcome.peak.load / 1e6], 0);
for (const name of Object.keys(all[widths[0]][0].times)) row(`${name}, ms`, (outcome) => outcome.times[name], 2);
