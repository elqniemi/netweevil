/**
 * The feed catalogue in the browser app: the catalogue file, downloads of
 * catalogue feeds into the browser's storage, their import, the user's keys,
 * and live data polled by the page.
 *
 * The engine decides every request (address, key, conditional headers,
 * redirects to follow) and the page makes it (`feedFetch.ts`). A download
 * runs in two steps: the writer fetches the file until the engine has it in
 * storage, then a job worker imports it and is ended, as with a file the
 * user chose.
 */

import catalogAsset from "../../../crates/feeds/data/catalog.json.gz?url";
import type { CatalogImportResult } from "../editors/transit/model";
import type { ImportProgress } from "../editors/transit/host";
import { EngineError } from "../engine/client";
import { formatBytes } from "../engine/budget";
import { FetchRefused, framed, opfsSink, pageFetch, proxyAddress, type WantedRequest } from "./feedFetch";
import { checkFeedImport, describeFailure, engine, loadDataset, refreshWorkspace, whileImporting } from "./engine";
import { finishJob, setState, startJob, updateJob } from "./store";

// --- The catalogue file ---

const CATALOG_KEY = "netweevil.catalogAsset";
let prepared: Promise<void> | null = null;

/** Puts the catalogue that came with this version of the app into storage, once. */
export function prepareCatalog(): Promise<void> {
  prepared ??= (async () => {
    const stored = (await engine().op<{ stored: boolean }>("catalog_stored", {})).data.stored;
    if (stored && localStorage.getItem(CATALOG_KEY) === catalogAsset) return;
    const response = await fetch(new URL(catalogAsset, document.baseURI));
    if (!response.ok) throw new Error(`The feed catalogue could not be read (HTTP ${response.status}).`);
    await engine().op("catalog_store", await response.arrayBuffer());
    localStorage.setItem(CATALOG_KEY, catalogAsset);
    await engine().rescan();
  })().catch((error) => {
    prepared = null;
    throw error;
  });
  return prepared;
}

// --- Keys ---

export const keyStore = {
  parts: async (catalogId: string) => (await engine().op<{ parts: { name: string; saved: boolean }[]; help?: string | null }>("feed_key_parts", { catalog_id: catalogId })).data,
  save: async (catalogId: string, values: Record<string, string>) => {
    await engine().op("feed_key_set", { catalog_id: catalogId, values });
    await engine().rescan();
  },
  remove: async (catalogId: string) => {
    await engine().op("feed_key_remove", { catalog_id: catalogId });
    await engine().rescan();
  },
};

// --- Downloads and imports ---

interface Wanted {
  done: boolean;
  size_bytes?: number;
  request?: WantedRequest;
}

let downloadCount = 0;

/**
 * Fetches what the engine asks for until it has the feed file. Returns the
 * first address and the size of the file.
 */
async function download(catalogId: string, request: Record<string, unknown>, progress: (step: ImportProgress) => void, file: File | undefined, uploads: string[], cleanups: (() => Promise<void>)[]): Promise<{ firstUrl: string | null; sizeBytes: number }> {
  const client = engine();
  let firstUrl: string | null = null;
  await client.op("http_clear", {});
  for (let round = 0; round < 12; round++) {
    const reply = await client.op<Wanted>("feed_wanted", { feed: catalogId, mirror: request.mirror === true, force: request.force === true });
    const wanted = reply.data;
    if (wanted.done || !wanted.request) return { firstUrl, sizeBytes: wanted.size_bytes ?? file?.size ?? 0 };
    const target = wanted.request;
    firstUrl ??= target.url;
    const upload = `feed-download-${Date.now().toString(36)}-${downloadCount++}.zip`;
    if (file) {
      // The user's own file stands for the answer of the publisher.
      await client.mount(upload, file);
      uploads.push(upload);
      await client.op("http_answer", await framed({ url: target.url, status: 200, headers: [], upload }, null));
      continue;
    }
    progress({ text: `Downloading ${catalogId} from ${target.public_url}`, percent: null });
    let answer;
    try {
      const sink = await opfsSink(upload).catch(() => undefined);
      if (sink) cleanups.push(sink.remove);
      answer = await pageFetch(target, {
        sink,
        onProgress: (received, total) => progress({ text: `Downloading ${catalogId}: ${formatBytes(received)}${total ? ` of ${formatBytes(total)}` : ""}`, percent: total ? (received / total) * 100 : null }),
      });
    } catch (error) {
      const text = error instanceof FetchRefused ? error.message : `The download from ${target.host} failed.`;
      await client.op("http_answer", await framed({ url: target.url, error: text }, null));
      continue;
    }
    if (answer.body) {
      await client.mount(upload, answer.body);
      uploads.push(upload);
    }
    await client.op("http_answer", await framed({ url: target.url, status: answer.status, headers: answer.headers, ...(answer.body ? { upload } : {}) }, null));
  }
  throw new Error(`${catalogId}: too many redirects or retries`);
}

/** The engine's message, as it is: it names the feed, the host and what to do. */
function engineMessage(error: unknown): string {
  if (error instanceof EngineError) return error.message;
  return error instanceof Error ? error.message : String(error);
}

/**
 * Downloads catalogue feeds straight from their publishers into the
 * browser's storage, imports them in a worker of their own, and loads them
 * with the street network. `files` are files that the user downloaded, by
 * catalogue id.
 */
export async function importCatalogFeeds(request: Record<string, unknown>, progress: (step: ImportProgress) => void, files: Record<string, File> = {}): Promise<CatalogImportResult> {
  const feeds = (request.feeds as string[]) ?? [];
  const jobId = startJob({ label: `Fetch and import ${feeds.map((id) => `catalog:${id}`).join(", ")}`, kind: "import", cancellable: false });
  const report = (step: ImportProgress) => {
    progress(step);
    updateJob(jobId, { stage: "Download", message: step.text, percent: step.percent });
  };
  const uploads: string[] = [];
  const cleanups: (() => Promise<void>)[] = [];
  const failed: CatalogImportResult["failed"] = [];
  try {
    await prepareCatalog();
    const fetched: { id: string; firstUrl: string | null; sizeBytes: number }[] = [];
    for (const id of feeds) {
      try {
        fetched.push({ id, ...(await download(id, request, report, files[id], uploads, cleanups)) });
      } catch (error) {
        failed.push({ catalog_id: id, error: engineMessage(error) });
      }
    }
    if (fetched.length === 0) {
      const message = failed.map((failure) => `${failure.catalog_id}: ${failure.error}`).join("\n");
      throw new Error(message || "Nothing to import.");
    }
    const days = Number(request.service_days ?? 7);
    const size = Math.max(...fetched.map((entry) => entry.sizeBytes), 1);
    const check = checkFeedImport(size, { serviceDays: days, clipped: request.clip != null });
    report({ text: "Importing", percent: null });
    // The files are in storage now; the job finds them current.
    const body = { ...request, feeds: fetched.map((entry) => entry.id), force: false };
    const record = await whileImporting(() =>
      engine().isolated(check.estimate.peakBytes, async (session) => {
        for (const entry of fetched) {
          if (entry.firstUrl) await session.op("http_answer", await framed({ url: entry.firstUrl, status: 304, headers: [] }, null));
        }
        return session.job("/v1/transit-catalog/import", body, {
          onProgress: (step) => {
            progress({ text: step.message || step.stage, percent: step.percent });
            updateJob(jobId, { stage: step.stage, message: step.message, percent: step.percent, memoryBytes: step.memoryBytes, ceilingBytes: session.ceilingBytes });
          },
        });
      }),
    );
    const result = (record.result ?? { feeds: [], failed: [] }) as unknown as CatalogImportResult;
    result.failed = [...failed, ...(result.failed ?? [])];
    const workspace = await refreshWorkspace();
    const active = workspace.active ?? workspace.saved;
    const added = result.feeds.map((feed) => feed.feed_id);
    if (active && added.length) {
      const loaded = await loadDataset({ ...active, transit_feeds: [...new Set([...active.transit_feeds, ...added])] }, { fit: false });
      for (const feed of result.feeds) feed.loaded = loaded;
      if (loaded) setState({ feedId: added[0] });
    }
    finishJob(jobId, { message: `Imported ${added.join(", ")}` });
    return result;
  } catch (error) {
    const problem = describeFailure(error, "import");
    if (problem.kind !== "out-of-memory") problem.title = engineMessage(error);
    updateJob(jobId, { state: "failed", finishedAt: Date.now(), problem, percent: null });
    throw new Error(problem.title);
  } finally {
    for (const upload of uploads) await engine().unmount(upload).catch(() => undefined);
    for (const cleanup of cleanups) await cleanup().catch(() => undefined);
    await engine().op("http_clear", {}).catch(() => undefined);
  }
}

// --- Live data polled by the page ---

interface DueSource {
  feed_id: string;
  index: number;
  request: WantedRequest;
}

const TICK_MS = 5000;

class LivePoller {
  private timer: ReturnType<typeof setInterval> | null = null;
  private interval = 60;
  private busy = false;
  private problems = new Map<string, string>();
  private listeners = new Set<() => void>();

  running(): boolean {
    return this.timer !== null;
  }

  intervalS(): number {
    return this.interval;
  }

  problem(): string | null {
    const texts = [...this.problems.values()];
    return texts.length ? [...new Set(texts)].join(" ") : null;
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private changed(): void {
    for (const listener of this.listeners) listener();
  }

  async start(intervalS: number): Promise<void> {
    this.interval = Math.max(30, Math.round(intervalS));
    await prepareCatalog();
    await engine().broadcastOp("live_start", { interval_s: this.interval }, { replayKey: "live:start" });
    if (!this.timer) this.timer = setInterval(() => void this.tick(), TICK_MS);
    this.changed();
    await this.tick();
  }

  stop(): void {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
    this.changed();
  }

  private async tick(): Promise<void> {
    if (this.busy || typeof document !== "undefined" && document.hidden) return;
    this.busy = true;
    try {
      const client = engine();
      const due = (await client.op<{ started: boolean; sources: DueSource[] }>("live_due", {})).data;
      if (!due.started) await client.broadcastOp("live_start", { interval_s: this.interval }, { replayKey: "live:start" });
      await Promise.all(due.sources.map((source) => this.fetchOne(source)));
    } catch {
      // The engine is restarting or loading; the next tick tries again.
    } finally {
      this.busy = false;
    }
  }

  private async fetchOne(source: DueSource): Promise<void> {
    const client = engine();
    const head = { feed_id: source.feed_id, index: source.index, interval_s: this.interval };
    const key = `${source.feed_id}#${source.index}`;
    try {
      const answer = await pageFetch(source.request, { proxy: proxyAddress() });
      this.problems.delete(key);
      // Every worker that holds the feed gets the same data; later readers get the last one.
      await client.broadcastOp("live_deliver", await framed({ ...head, status: answer.status, headers: answer.headers }, answer.body), { replayKey: `live:${key}` });
    } catch (error) {
      const text = error instanceof FetchRefused ? error.message : `Reading live data from ${source.request.host} failed.`;
      this.problems.set(key, `${source.feed_id}: ${text}`);
      await client.op("live_deliver", await framed({ ...head, error: text }, null)).catch(() => client.op("live_release", { feed_id: source.feed_id, index: source.index }));
    }
    this.changed();
  }
}

export const livePoller = new LivePoller();
