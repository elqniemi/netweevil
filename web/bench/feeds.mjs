/**
 * Imports GTFS feeds in Chromium and measures what they take: the peak memory
 * of the import worker, the memory the loaded feed adds, and the stored size.
 * The figures behind `estimateGtfsImport` (`web/src/engine/budget.ts`) come from it.
 *
 *   pnpm --dir web exec vite --port 5199       # in another terminal
 *   node web/bench/feeds.mjs <extract.osm.pbf> <start date> <feed.zip>:<days or "patterns">[:clip] ... [--profile dir]
 *     [--from lon,lat] [--to lon,lat] [--at 2026-12-15T08:15:00] [--limit 4] [--url http://localhost:5199/]
 *
 * The extract is imported first; `:clip` keeps the part of the feed in its
 * area, and `patterns` in place of the days takes the whole calendar in that
 * layout. Each feed is imported on its own, one route is asked between the two
 * places, and the feed is deleted. `--profile` keeps the browser profile, so
 * the next run finds the street network stored. `--limit` is the memory limit in GB.
 * `--engine` runs another engine module than the one the site serves, to compare two builds.
 */

import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { parseArgs } from "node:util";
import { chromium } from "@playwright/test";

const { values: options, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    profile: { type: "string" },
    from: { type: "string", default: "6.5640,53.2110" },
    to: { type: "string", default: "6.8560,53.3300" },
    at: { type: "string" },
    limit: { type: "string", default: "4" },
    engine: { type: "string" },
    url: { type: "string", default: "http://localhost:5199/" },
  },
});
const [extract, start, ...feeds] = positionals;
if (!extract || !start || !feeds.length) {
  console.error("usage: node web/bench/feeds.mjs <extract.osm.pbf> <start date> <feed.zip>:<days>[:clip] ... [--profile dir] [--from lon,lat] [--to lon,lat] [--at datetime] [--limit GB]");
  process.exit(2);
}
const place = (text, id) => {
  const [lon, lat] = text.split(",").map(Number);
  return { id, lon, lat };
};
const MB = 1e6;

/** Runs in the page: the import, the load that follows it, and one route. */
async function inPage({ fileName, name, start, days, clip, from, to, at }) {
  const handle = window.netweevil;
  const engine = handle.engine();
  const writer = () => engine.status().workers.find((worker) => worker.role === "writer");
  // The feed is compared with the same worker before it: load the dataset alone first.
  const active = handle.getState().workspace.active;
  engine.unload();
  await handle.loadDataset({ ...active, transit_feeds: [] }, { fit: false });
  const before = writer().memoryBytes;
  let peak = 0;
  let ended = 0;
  const timer = setInterval(() => {
    const job = engine.status().workers.find((worker) => worker.role === "job");
    if (job) {
      peak = Math.max(peak, job.memoryBytes);
      ended = performance.now();
    }
  }, 20);
  const started = performance.now();
  const ok = await handle.importFeed({ fileName, name, timetable: days ? "connections" : "patterns", serviceStart: start, serviceDays: days || 1, clip: clip ? { dataset: active.dataset_id, bufferM: 2000, trips: "touching" } : null, force: true });
  const loaded = performance.now();
  clearInterval(timer);
  const job = handle.getState().jobs.filter((job) => job.kind === "import").sort((a, b) => b.id - a.id)[0];
  if (!ok) return { peak, error: JSON.stringify(job?.problem ?? handle.getState().jobs.map((entry) => entry.problem)) };
  const held = writer().memoryBytes;
  const summary = (await engine.call("GET", "/v1/workspace")).data.transit_feeds.find((feed) => feed.feed_id === name);
  const request = { route_id: "r", origin: from, destination: to, time: { datetime: at }, returns: { include_geometry: false } };
  const asked = performance.now();
  const reply = await engine.call("POST", "/v1/transit-route", { feed_id: name, request }).catch((error) => ({ data: { error: String(error.message ?? error) } }));
  return { peak, importMs: ended - started, loadMs: loaded - ended, before, held, routed: writer().memoryBytes, routeMs: performance.now() - asked, reply: reply.data, summary, note: job?.message };
}

const profile = options.profile ?? (await mkdtemp(join(tmpdir(), "netweevil-bench-")));
const browser = await chromium.launchPersistentContext(profile);
try {
  const page = await browser.newPage();
  page.on("pageerror", (error) => console.error("page error:", error.message));
  if (options.engine) await page.route("**/engine/netweevil.wasm", (route) => route.fulfill({ path: options.engine, contentType: "application/wasm" }));
  await page.goto(options.url);
  await page.waitForFunction(() => window.netweevil?.getState().enginePhase === "ready");
  await page.evaluate((bytes) => window.netweevil.setMemoryLimit(bytes), Number(options.limit) * 1024 ** 3);
  // A file input of its own: the app's is only there while its panel is open.
  await page.evaluate(() => document.body.append(Object.assign(document.createElement("input"), { type: "file", id: "bench-file" })));
  const choose = async (path) => {
    await page.locator("#bench-file").setInputFiles(path);
    await page.evaluate(() => window.netweevil.chooseFiles([...document.getElementById("bench-file").files]));
  };
  const dataset = basename(extract).split(".")[0].toLowerCase();
  const stored = await page.evaluate(() => (window.netweevil.getState().workspace?.datasets ?? []).map((entry) => entry.dataset_id));
  if (!stored.includes(dataset)) {
    await choose(extract);
    const ok = await page.evaluate(({ fileName, name }) => window.netweevil.importDataset({ fileName, name, templates: ["car"], force: true }), { fileName: basename(extract), name: dataset });
    if (!ok) throw new Error("the street network was not imported");
  }
  await page.waitForFunction(() => window.netweevil.getState().workspace?.active, undefined, { timeout: 120_000 });
  for (const [index, entry] of feeds.entries()) {
    const [path, days, clip] = entry.split(":");
    await choose(path);
    const name = `feed-${index}-${Date.now() % 100000}`;
    const outcome = await page.evaluate(inPage, { fileName: basename(path), name, start, days: days === "patterns" ? 0 : Number(days), clip: clip === "clip", from: place(options.from, "from"), to: place(options.to, "to"), at: options.at ?? `${start}T08:15:00` });
    if (outcome.error) {
      console.log(`${entry}: failed at ${Math.round(outcome.peak / MB)} MB: ${outcome.error}`);
      continue;
    }
    const usage = await page.evaluate(async (feed) => {
      const root = await navigator.storage.getDirectory();
      let bytes = 0;
      const walk = async (folder, inside) => {
        for await (const [entryName, handle] of folder.entries()) {
          if (handle.kind === "directory") await walk(handle, inside || entryName.includes(feed));
          else if (inside || entryName.includes(feed)) bytes += (await handle.getFile()).size;
        }
      };
      await walk(root, false);
      return bytes;
    }, name);
    const result = outcome.reply.result ?? outcome.reply;
    console.log(
      [
        entry,
        `import ${(outcome.importMs / 1000).toFixed(1)} s, peak ${Math.round(outcome.peak / MB)} MB`,
        `load ${(outcome.loadMs / 1000).toFixed(1)} s, worker ${Math.round(outcome.before / MB)} -> ${Math.round(outcome.held / MB)} MB (after a route ${Math.round(outcome.routed / MB)} MB)`,
        `stored ${Math.round(usage / MB)} MB`,
        `route ${Math.round(outcome.routeMs)} ms: ${JSON.stringify(result).slice(0, 300)}`,
        outcome.note,
      ].join("\n  "),
    );
    await page.evaluate(async (feed) => {
      const handle = window.netweevil;
      const active = handle.getState().workspace.active;
      await handle.loadDataset({ ...active, transit_feeds: active.transit_feeds.filter((id) => id !== feed) }, { fit: false });
      await handle.engine().call("DELETE", `/v1/workspace/transit-feeds/${encodeURIComponent(feed)}`);
    }, name);
  }
} finally {
  await browser.close();
  if (!options.profile) await rm(profile, { recursive: true, force: true });
}
