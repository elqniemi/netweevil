/**
 * What the app does with the engine: starting it, importing files, loading
 * a dataset, and turning failures into a sentence and a list of steps.
 *
 * Every import is checked against the memory budget before it starts, runs
 * in a worker of its own, and can fail without taking the page with it.
 */

import type { ServiceInfo } from "../api/types";
import { WASM_LIMIT_BYTES, defaultBudget, estimateGtfsImport, estimateOsmImport, formatBytes, judge, type FeedScope, type FeedTimetable, type ImportEstimate, type MemoryBudget, type Verdict } from "../engine/budget";
import { automaticLimit, probeMemory, probeTarget, saveProbe, savedProbe, type ProbeResult } from "../engine/probe";
import { workerLimit } from "../engine/memory64";
import { EngineClient, EngineError, EngineFailure, type Activation, type Progress } from "../engine/client";
import { finishJob, getState, setState, startJob, updateJob, type AppState, type JobProblem, type PendingFile, type WorkspaceInfo } from "./store";
import { TRANSIT_ANALYSIS_TOOLS, datetimeInServiceWindow } from "./transitDefaults";

export interface ProfileTemplate {
  template_id: string;
  label: string;
  mode: string;
  description: string;
  yaml: string;
}

/** Whether the import dialog offers network compaction (`compaction.tolerance_m` of the import request). */
export const COMPACT_IMPORT_AVAILABLE = true;

/**
 * Compaction levels of the import dialog. The share is the memory a loaded
 * dataset holds against the same import without compaction, measured with
 * `api serve` on the Groningen extract (docs/guides/datasets.md); the
 * browser was not measured separately.
 */
export type CompactionMode = "tolerance" | "junction";

export const COMPACTION_LEVELS: { mode: CompactionMode; toleranceM: number; label: string; loadedShare: number }[] = [
  { mode: "tolerance", toleranceM: 1, label: "Compact (1 m): fewer nodes, line shapes within 1 m", loadedShare: 0.76 },
  { mode: "tolerance", toleranceM: 5, label: "Coarse (5 m): fewest shape nodes, line shapes within 5 m", loadedShare: 0.64 },
  { mode: "junction", toleranceM: 1, label: "Junctions only (1 m): nodes at junctions, line shapes within 1 m", loadedShare: 0.57 },
  { mode: "junction", toleranceM: 5, label: "Junctions only (5 m): nodes at junctions, line shapes within 5 m", loadedShare: 0.57 },
];

let client: EngineClient | null = null;
let templates: ProfileTemplate[] | null = null;
/** Files chosen and not yet imported, by name. */
const chosen = new Map<string, File>();

export function engine(): EngineClient {
  if (!client) throw new Error("the engine has not started");
  return client;
}

export function deviceMemoryGib(): number | null {
  const value = (navigator as Navigator & { deviceMemory?: number }).deviceMemory;
  return typeof value === "number" ? value : null;
}

let probe: ProbeResult | null = savedProbe(deviceMemoryGib());

/** What the memory probe found, when it has run. */
export function memoryProbe(): ProbeResult | null {
  return probe;
}

/** The limit used when the user has set none. */
export function automaticMemoryLimit(): number {
  return automaticLimit(deviceMemoryGib(), probe);
}

export function currentBudget(): MemoryBudget {
  return defaultBudget(deviceMemoryGib(), getState().memoryLimit, automaticMemoryLimit(), workerLimitBytes);
}

/** The most one worker can hold: above 4 GB when this browser can run the 64-bit engine and the site has it. */
let workerLimitBytes = WASM_LIMIT_BYTES;

export function largestWorkerBytes(): number {
  return workerLimitBytes;
}

/**
 * Measures how much memory the tab can get and makes the automatic limit
 * follow it. Runs once a week per browser, and when asked from Settings.
 */
export async function measureMemory(force = false): Promise<ProbeResult | null> {
  if (!force && probe) return probe;
  try {
    const device = deviceMemoryGib();
    // The test the user asks for goes as far as the limit they set, where one worker can have that much.
    const wanted = force ? Math.min(workerLimitBytes, getState().memoryLimit ?? 0) : 0;
    probe = await probeMemory(Math.max(probeTarget(device), wanted), device);
    saveProbe(probe);
    client?.setBudget(currentBudget());
    setState((prev) => ({ probeRevision: prev.probeRevision + 1 }));
    return probe;
  } catch {
    return null;
  }
}

/** A browser feature the app cannot run without, and what the app uses it for. */
export interface MissingFeature {
  name: string;
  use: string;
  /** What to do about it, when something can be done. */
  remedy?: string;
}

/**
 * What the browser lacks, or an empty list when the app can run. Private
 * storage is asked for and not only looked up: private windows of Safari
 * and Firefox have the function and refuse the call.
 */
export async function missingFeatures(): Promise<MissingFeature[]> {
  const missing: MissingFeature[] = [];
  if (typeof WebAssembly !== "object") missing.push({ name: "WebAssembly", use: "it runs the analysis engine" });
  if (typeof Worker !== "function") missing.push({ name: "Background workers", use: "the engine runs in them, away from the page" });
  const storage = { name: "Private file storage for web pages (the origin private file system)", use: "it holds imported networks, timetables and results on this computer" };
  if (typeof navigator.storage?.getDirectory !== "function") {
    missing.push(storage);
  } else {
    try {
      await navigator.storage.getDirectory();
    } catch {
      missing.push({ ...storage, remedy: "The browser has this storage and refused it for this window. Private windows do that: open the page in a normal window. If this is a normal window, allow the site to store data in the browser's privacy settings." });
    }
  }
  return missing;
}

/** The notice for a browser that cannot run the app: what is missing, then what works instead. One paragraph per line. */
export function describeMissing(missing: MissingFeature[]): string {
  const lines = missing.map((feature) => `${feature.name} is not available: ${feature.use}.`);
  for (const feature of missing) if (feature.remedy) lines.push(feature.remedy);
  if (missing.some((feature) => !feature.remedy)) lines.push("Use a current version of Chrome, Edge, Firefox or Safari.");
  lines.push("The command line program and the local web console of NetWeevil do the same analyses without these browser features.");
  return lines.join("\n");
}

export async function startEngine(): Promise<void> {
  const missing = await missingFeatures();
  if (missing.length > 0) {
    setState({ enginePhase: "unsupported", engineError: describeMissing(missing) });
    return;
  }
  const wasm64Url = new URL("engine/netweevil64.wasm", document.baseURI).toString();
  workerLimitBytes = await workerLimit(wasm64Url);
  client = new EngineClient(new URL("engine/netweevil.wasm", document.baseURI).toString(), currentBudget(), workerLimitBytes > WASM_LIMIT_BYTES ? wasm64Url : null);
  let scheduled = false;
  client.subscribe(() => {
    if (scheduled) return;
    scheduled = true;
    setTimeout(() => {
      scheduled = false;
      if (client) setState({ pool: client.status() });
    }, 200);
  });
  try {
    const workspace = await refreshWorkspace();
    setState((prev) => ({ enginePhase: "ready", engineVersion: client!.version, panel: workspace.datasets.length === 0 ? "data" : prev.panel }));
    void navigator.storage.persist?.();
    // Automated browsers skip the probe: it commits gigabytes for a moment on every fresh profile.
    if (!navigator.webdriver) void measureMemory();
    // Files an interrupted import left behind are removed before anything else writes.
    void cleanLeftovers().catch(() => undefined);
    const saved = workspace.saved;
    if (saved && workspace.datasets.some((dataset) => dataset.dataset_id === saved.dataset_id)) {
      await loadDataset({ dataset_id: saved.dataset_id, default_profile: saved.default_profile, profiles: saved.profiles, transit_feeds: saved.transit_feeds, traffic: saved.traffic ?? null }, { fit: false });
    }
  } catch (error) {
    setState({ enginePhase: "failed", engineError: describeStartFailure(error) });
  }
}

function describeStartFailure(error: unknown): string {
  if (error instanceof EngineFailure && error.kind === "out-of-memory") {
    return "The engine could not get the memory it needs to start. Close other tabs or programs and reload the page.";
  }
  const message = error instanceof Error ? error.message : String(error);
  return `The engine did not start: ${message}`;
}

export async function refreshWorkspace(): Promise<WorkspaceInfo> {
  const reply = await engine().call<WorkspaceInfo>("GET", "/v1/workspace");
  setState({ workspace: reply.data });
  return reply.data;
}

export async function refreshService(): Promise<ServiceInfo | null> {
  try {
    const reply = await engine().call<ServiceInfo>("GET", "/v1/service");
    const service = reply.data;
    setState((prev) => ({
      service,
      form: transitDates(prev.form, service),
      compareProfiles: prev.compareProfiles.filter((id) => service.loaded_profiles.some((profile) => profile.profile_id === id)),
      profileId: service.loaded_profiles.some((profile) => profile.profile_id === prev.profileId) ? prev.profileId : service.default_profile_id,
      feedId: service.loaded_transit_feeds.some((feed) => feed.feed_id === prev.feedId) ? prev.feedId : (service.loaded_transit_feeds[0]?.feed_id ?? null),
    }));
    return service;
  } catch {
    setState({ service: null });
    return null;
  }
}

/** Reads the stored cell layers, for forms that take a layer as a zone, as demand or as jobs. */
export async function refreshCellLayers(): Promise<void> {
  try {
    const reply = await engine().call<{ layers?: { layer_id: string; columns?: { name: string }[] }[] }>("GET", "/v1/h3/layers");
    setState({ cellLayers: (reply.data.layers ?? []).map((layer) => ({ layer_id: layer.layer_id, columns: (layer.columns ?? []).map((column) => column.name) })) });
  } catch {
    setState({ cellLayers: [] });
  }
}

/** The UTC offset of a time zone on a date, as `+02:00`. */
export function zoneOffset(timeZone: string, date: string): string {
  try {
    const noon = new Date(`${date}T12:00:00Z`);
    const parts = new Intl.DateTimeFormat("en-US", { timeZone, timeZoneName: "longOffset" }).formatToParts(noon);
    const name = parts.find((part) => part.type === "timeZoneName")?.value ?? "GMT";
    const match = /GMT([+-]\d{2}):?(\d{2})?/.exec(name);
    return match ? `${match[1]}:${match[2] ?? "00"}` : "+00:00";
  } catch {
    return "+00:00";
  }
}

/** Transit forms ask about a day the loaded timetable covers: its first service day at 08:30. */
function transitDates(form: AppState["form"], service: ServiceInfo): AppState["form"] {
  const feed = service.loaded_transit_feeds[0];
  if (!feed) return form;
  const next = { ...form };
  for (const tool of TRANSIT_ANALYSIS_TOOLS) {
    if (datetimeInServiceWindow(next[tool]?.datetime, feed)) continue;
    next[tool] = { ...(next[tool] ?? {}), datetime: `${feed.service_start_date}T08:30:00${zoneOffset(feed.agency_timezone, feed.service_start_date)}` };
  }
  return next;
}

export async function profileTemplates(): Promise<ProfileTemplate[]> {
  if (!templates) templates = (await engine().call<ProfileTemplate[]>("GET", "/v1/workspace/profile-templates")).data;
  return templates;
}

// --- Files --------------------------------------------------------------------

export function classifyFile(name: string): PendingFile["kind"] {
  const lower = name.toLowerCase();
  if (lower.endsWith(".pbf")) return "osm";
  if (lower.endsWith(".zip")) return "gtfs";
  if (lower.endsWith(".parquet")) return "overture";
  if (lower.endsWith(".gpkg")) return "geopackage";
  if (lower.endsWith(".csv") || lower.endsWith(".geojson") || lower.endsWith(".json")) return "points";
  return "unknown";
}

/** A dataset or feed id from a file name: lower case letters, digits, dashes. */
export function idFromFileName(name: string): string {
  const base = name
    .toLowerCase()
    .replace(/\.(osm\.pbf|pbf|zip|parquet|gpkg)$/, "")
    .replace(/-latest$/, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return base || "dataset";
}

/** Remembers files the user chose; dataset and feed files wait for the import dialog. */
export function chooseFiles(files: File[]): PendingFile[] {
  const pending: PendingFile[] = [];
  for (const file of files) {
    const kind = classifyFile(file.name);
    if (kind === "points") continue;
    chosen.set(file.name, file);
    pending.push({ name: file.name, size: file.size, kind });
  }
  if (pending.length) {
    setState((prev) => ({
      pendingFiles: [...prev.pendingFiles.filter((old) => !pending.some((fresh) => fresh.name === old.name)), ...pending],
      panel: "data",
      sidebarOpen: true,
    }));
  }
  return pending;
}

export function forgetFile(name: string): void {
  chosen.delete(name);
  setState((prev) => ({ pendingFiles: prev.pendingFiles.filter((file) => file.name !== name) }));
}

// --- Estimates ----------------------------------------------------------------

export interface ImportCheck {
  estimate: ImportEstimate;
  verdict: Verdict;
  /** The ceiling the estimate was judged against. */
  ceilingBytes: number;
  /** Whether the loaded dataset must be unloaded while the import runs. */
  unloadsDataset: boolean;
}

/** The share of a drawn rectangle's area in a file is unknown; assume data is spread evenly over the smaller of the two. */
export function checkImport(fileBytes: number, shareOfFile = 1, compactToleranceM: number | null = null, compactMode: CompactionMode = "tolerance"): ImportCheck {
  const scaled = Math.max(1, fileBytes * Math.min(1, Math.max(0.01, shareOfFile)));
  const estimate = estimateOsmImport(scaled);
  const level = COMPACTION_LEVELS.find((entry) => entry.toleranceM === compactToleranceM && entry.mode === compactMode);
  if (level) {
    // Compaction runs after the file is read, so the import peak stays as it is.
    estimate.loadedBytes = Math.round(estimate.loadedBytes * level.loadedShare);
    estimate.storedBytes = Math.round(estimate.storedBytes * level.loadedShare);
  }
  return checkEstimate(estimate);
}

/** The form and the import both call this with the same days and clipping, so what the form allows is what runs. */
export function checkFeedImport(fileBytes: number, scope: FeedScope): ImportCheck {
  return checkEstimate(estimateGtfsImport(fileBytes, scope));
}

function checkEstimate(estimate: ImportEstimate): ImportCheck {
  const budget = currentBudget();
  const ceilingBytes = Math.min(budget.workerBytes, budget.totalBytes);
  const used = client?.status().usedBytes ?? 0;
  return {
    estimate,
    verdict: judge(Math.max(estimate.peakBytes, estimate.loadedBytes), ceilingBytes),
    ceilingBytes,
    unloadsDataset: used > 0 && used + estimate.peakBytes > budget.totalBytes,
  };
}

// --- Failures -----------------------------------------------------------------

type Subject = "import" | "load" | "analysis";

const RAISE_LIMIT = "Raise the memory limit in Settings if this computer has memory to spare.";
const CLOSE_OTHERS = "Close other tabs and programs to free memory.";

const lowerLimit = (): boolean => {
  const budget = currentBudget();
  const device = budget.deviceGib ?? 4;
  // Browsers report at most 8 GB, so above that the device says nothing about what is left.
  return (budget.totalBytes < device * 0.75 * 1024 ** 3 || device >= 8) && budget.workerBytes < workerLimitBytes;
};

/**
 * Whether a job ran out of memory. Most often the worker stops; a read into a
 * buffer that cannot be made reports an error instead and the worker goes on.
 */
export function ranOutOfMemory(error: unknown): boolean {
  if (error instanceof EngineFailure) return error.kind === "out-of-memory";
  return error instanceof EngineError && error.status !== 507 && /\bout of memory\b/i.test(error.message);
}

/** Turns whatever a job threw into what the user reads. */
export function describeFailure(error: unknown, subject: Subject, context: { cells?: number } = {}): JobProblem {
  if (error instanceof EngineFailure && error.kind === "cancelled") return { kind: "cancelled", title: "Cancelled.", remedies: [] };
  if (ranOutOfMemory(error)) {
    const limit = formatBytes((error instanceof EngineFailure && error.ceilingBytes) || currentBudget().workerBytes);
    const remedies: string[] = [];
    if (subject === "import") {
      remedies.push("Import a smaller area: choose \"Only a drawn area\" and draw a rectangle on the map.");
      remedies.push("Use a smaller extract, such as a city or province instead of a country.");
    } else if (subject === "load") {
      remedies.push("Load fewer travel profiles with the dataset; each one adds to the memory it holds.");
      remedies.push("Import the file again with compact detail: the network has fewer nodes and holds less memory.");
      remedies.push("Import a smaller area of the same file.");
    } else {
      remedies.push("Use fewer origins or destinations, or a shorter time or distance limit.");
      if (context.cells) remedies.push("Large matrices are written to a file in parts; run it again and it will be split into smaller parts.");
    }
    if (lowerLimit()) remedies.push(RAISE_LIMIT);
    remedies.push(CLOSE_OTHERS);
    const what = subject === "import" ? "The import" : subject === "load" ? "Loading the dataset" : "The analysis";
    return {
      kind: "out-of-memory",
      title: `${what} needed more than the ${limit} of memory it may use, so it was stopped. Nothing else was affected.`,
      remedies,
      detail: (error as Error).message,
    };
  }
  if (error instanceof EngineFailure) {
    return {
      kind: error.kind,
      title: subject === "import" ? "The import stopped on an internal error." : subject === "load" ? "Loading the dataset stopped on an internal error." : "The analysis stopped on an internal error.",
      remedies: ["Run it again. If it stops the same way, the detail below helps in a bug report."],
      detail: error.message,
    };
  }
  if (error instanceof EngineError) {
    if (error.status === 507) {
      return {
        kind: "out-of-memory",
        title: "The request is larger than the memory the engine may use.",
        remedies: ["Send fewer points in one run.", "Raise the memory limit in Settings."],
        detail: error.message,
      };
    }
    return { kind: "error", title: sentence(error.message), remedies: [], detail: undefined };
  }
  return { kind: "error", title: sentence(error instanceof Error ? error.message : String(error)), remedies: [] };
}

function sentence(message: string): string {
  const trimmed = message.trim();
  if (!trimmed) return "Something went wrong.";
  const first = trimmed[0].toUpperCase() + trimmed.slice(1);
  return /[.!?]$/.test(first) ? first : `${first}.`;
}

function tooLarge(check: ImportCheck, subject: "import" | "load"): JobProblem {
  const need = formatBytes(check.estimate.peakBytes);
  const limit = formatBytes(check.ceilingBytes);
  const remedies =
    subject === "import"
      ? ["Import a smaller area: choose \"Only a drawn area\" and draw a rectangle on the map.", "Use a smaller extract, such as a city or province instead of a country."]
      : ["Import the file again with compact detail: the network has fewer nodes and holds less memory.", "Import a smaller area of the same file."];
  if (lowerLimit()) remedies.push(RAISE_LIMIT);
  if (check.ceilingBytes >= workerLimitBytes - 65536) remedies.push(`${formatBytes(workerLimitBytes)} is the most a single browser task can hold, whatever the computer has.`);
  return {
    kind: "too-large",
    title: `This ${subject === "import" ? "import" : "dataset"} is expected to need about ${need} of memory; the limit is ${limit}. It was not started.`,
    remedies,
  };
}

function trackProgress(jobId: number, ceilingBytes: number) {
  return (progress: Progress) => {
    updateJob(jobId, {
      stage: progress.stage,
      message: progress.message,
      percent: progress.percent,
      memoryBytes: progress.memoryBytes,
      ceilingBytes,
    });
  };
}

const jobControllers = new Map<number, AbortController>();

export function cancelJob(id: number): void {
  jobControllers.get(id)?.abort();
}

function failJob(jobId: number, problem: JobProblem): void {
  updateJob(jobId, {
    state: problem.kind === "cancelled" ? "cancelled" : "failed",
    finishedAt: Date.now(),
    cancellable: false,
    problem,
    percent: null,
  });
  if (problem.kind !== "cancelled") setState({ jobsOpen: true });
}

// --- Imports and what they leave behind ---------------------------------------------

const IMPORT_LOCK = "netweevil-import";

/**
 * Runs an import while holding a lock that other tabs of the app see. A
 * running import has written bundles that no manifest names yet, and the
 * cleanup below must not take them for leftovers.
 */
export async function whileImporting<T>(work: () => Promise<T>): Promise<T> {
  if (!navigator.locks) return work();
  return navigator.locks.request(IMPORT_LOCK, { mode: "shared" }, work);
}

/**
 * Removes the files of imports that did not finish: the page was closed or
 * reloaded, or the browser ended the tab. An import writes the manifest of
 * a dataset last, so until then nothing lists the dataset and its files are
 * only taking room. Skipped while any tab is importing.
 */
export async function cleanLeftovers(): Promise<{ removed_files: number; freed_bytes: number } | null> {
  const clean = async () => (await engine().op<{ removed_files: number; freed_bytes: number }>("storage_clean", {})).data;
  if (!navigator.locks) return clean();
  return navigator.locks.request(IMPORT_LOCK, { mode: "exclusive", ifAvailable: true }, async (lock) => (lock ? clean() : null));
}

// --- Loading a dataset ----------------------------------------------------------

/** Loads a dataset with profiles and feeds so analyses can run on it. */
export async function loadDataset(activation: Activation, options: { fit?: boolean } = {}): Promise<boolean> {
  const jobId = startJob({ label: `Load ${activation.dataset_id}`, kind: "load", cancellable: false });
  try {
    const result = await engine().activate(activation, trackProgress(jobId, currentBudget().workerBytes));
    void result;
    await refreshWorkspace();
    const service = await refreshService();
    void refreshCellLayers();
    finishJob(jobId, { message: service ? `${service.loaded_profiles.length} profile${service.loaded_profiles.length === 1 ? "" : "s"} ready` : "" });
    // A second worker loads the dataset now, when memory has room, so the first heavy analysis does not wait for it.
    engine().warm();
    const bounds = service?.dataset.topology_bounds;
    if (bounds && options.fit !== false) {
      setState((prev) => ({ fitBounds: { bbox: [bounds.min_lon, bounds.min_lat, bounds.max_lon, bounds.max_lat], n: (prev.fitBounds?.n ?? 0) + 1 } }));
    }
    return true;
  } catch (error) {
    const problem = describeFailure(error, "load");
    if (problem.kind === "out-of-memory" && activation.transit_feeds.length) problem.remedies.unshift("Load fewer timetables, or import the timetable again with fewer service days or only for the area.");
    failJob(jobId, problem);
    await refreshWorkspace().catch(() => undefined);
    await refreshService();
    return false;
  }
}

/** Writes the chosen templates as profile files and returns their file names. */
async function ensureProfiles(templateIds: string[]): Promise<string[]> {
  const all = await profileTemplates();
  const workspace = await refreshWorkspace();
  const names: string[] = [];
  for (const id of templateIds) {
    const template = all.find((entry) => entry.template_id === id);
    if (!template) continue;
    const existing = workspace.profiles.find((profile) => profile.source === "workspace" && profile.mode === template.mode && !profile.error);
    if (existing) {
      names.push(existing.path);
      continue;
    }
    const created = await engine().call<{ path: string; file_name: string }>("POST", "/v1/workspace/profiles", { yaml: template.yaml });
    names.push(created.data.path ?? created.data.file_name);
  }
  return names;
}

// --- Importing a street network ---------------------------------------------------

export interface DatasetImport {
  fileName: string;
  /** Dataset id: lower case letters, digits and dashes. */
  name: string;
  /** Profile templates to prepare (`car`, `bicycle`, `foot`, ...). The first is the default. */
  templates: string[];
  /** Import only this rectangle of the file (west, south, east, north). */
  clip: [number, number, number, number] | null;
  /** Compact the network to this tolerance in metres; null keeps every node. */
  compactToleranceM?: number | null;
  compactMode?: CompactionMode;
  /** Name of the chosen mapping file; a GeoPackage import needs one. */
  mappingFileName?: string | null;
  /** Name of a chosen elevation raster (GeoTIFF); the dataset then answers height requests. */
  demFileName?: string | null;
  /** Start even though the estimate says it will not fit. */
  force?: boolean;
}

/** Keeps a file chosen inside a form (a GeoPackage mapping) for the import that names it. */
export function attachFile(file: File): string {
  chosen.set(file.name, file);
  return file.name;
}

export async function importDataset(request: DatasetImport): Promise<boolean> {
  const file = chosen.get(request.fileName);
  if (!file) return false;
  const kind = classifyFile(file.name);
  const jobId = startJob({ label: `Import ${request.name}`, kind: "import", cancellable: true });
  const mapping = kind === "geopackage" ? chosen.get(request.mappingFileName ?? "") : undefined;
  if (kind === "geopackage" && !mapping) {
    failJob(jobId, { kind: "error", title: "A GeoPackage import needs a mapping file.", remedies: ["Choose the .yml file that names the tables and columns of the network. docs/guides/datasets.md describes it."] });
    return false;
  }
  const check = checkImport(file.size, request.clip ? 0.5 : 1, request.compactToleranceM ?? null, request.compactMode ?? "tolerance");
  if (check.verdict.kind === "too-large" && !request.force && !request.clip) {
    failJob(jobId, tooLarge(check, "import"));
    return false;
  }
  const controller = new AbortController();
  jobControllers.set(jobId, controller);
  // A mapping names its GeoPackage by file name, so that upload keeps its name.
  const upload = kind === "geopackage" ? file.name : `${request.name}${kind === "overture" ? ".parquet" : ".osm.pbf"}`;
  const mappingUpload = `${request.name}-mapping.yml`;
  const clipped = `${request.name}-area.osm.pbf`;
  const onProgress = trackProgress(jobId, check.ceilingBytes);
  const cutting = !!request.clip && kind === "osm";
  const phases = [...(cutting ? ["Cut the area out of the file"] : []), "Read the file and build the network", "Prepare the travel profiles"];
  updateJob(jobId, { phases, phase: 0 });
  const dem = request.demFileName ? chosen.get(request.demFileName) : undefined;
  const demUpload = dem ? `${request.name}-dem${/\.[a-z0-9]+$/i.exec(dem.name)?.[0] ?? ".tif"}` : null;
  let datasetId = request.name;
  try {
    await engine().mount(upload, file);
    if (mapping) await engine().mount(mappingUpload, mapping);
    if (dem && demUpload) await engine().mount(demUpload, dem);
    await whileImporting(() => engine().isolated(check.estimate.peakBytes, async (session) => {
      onProgress({ stage: "Read", message: "Starting", percent: null, memoryBytes: session.memoryBytes() });
      let source = upload;
      if (request.clip && kind === "osm") {
        const cut = await session.op<{ bytes: number; nodes: number; ways: number }>("clip_pbf", { source: upload, output: clipped, bbox: request.clip }, { onProgress, signal: controller.signal });
        source = clipped;
        const after = checkImport(cut.data.bytes);
        if (after.verdict.kind === "too-large" && !request.force) throw new TooLarge(after);
        updateJob(jobId, { phase: 1 });
      }
      const body: Record<string, unknown> = { sources: [source], name: request.name };
      if (kind === "geopackage") {
        body.format = "geo_package";
        body.mapping = mappingUpload;
      }
      if (request.compactToleranceM != null) {
        body.compaction = request.compactMode === "junction" ? { mode: "junction", tolerance_m: request.compactToleranceM } : { tolerance_m: request.compactToleranceM };
      }
      if (demUpload) body.dem = { source: demUpload };
      const record = await session.job("/v1/workspace/datasets/import", body, { onProgress, signal: controller.signal });
      datasetId = String(record.result?.dataset_id ?? request.name);
      if (source === clipped) await session.call("DELETE", `/v1/workspace/uploads/${encodeURIComponent(clipped)}`).catch(() => undefined);
    }));
    await engine().unmount(upload).catch(() => undefined);
    if (mapping) await engine().unmount(mappingUpload).catch(() => undefined);
    if (demUpload) await engine().unmount(demUpload).catch(() => undefined);
    forgetFile(request.fileName);
    updateJob(jobId, { phase: phases.length - 1, stage: "", message: "Preparing travel profiles", percent: null, cancellable: false });
    const profiles = await ensureProfiles(request.templates.length ? request.templates : ["car"]);
    const previous = engine().currentActivation();
    void previous;
    finishJob(jobId, { message: "Imported" });
    return await loadDataset({ dataset_id: datasetId, default_profile: profiles[0], profiles: profiles.slice(1), transit_feeds: [] });
  } catch (error) {
    failJob(jobId, error instanceof TooLarge ? tooLarge(error.check, "import") : describeFailure(error, "import"));
    await engine().unmount(upload).catch(() => undefined);
    if (mapping) await engine().unmount(mappingUpload).catch(() => undefined);
    if (demUpload) await engine().unmount(demUpload).catch(() => undefined);
    // What the stopped import wrote is of no use to anything.
    await cleanLeftovers().catch(() => undefined);
    await refreshWorkspace().catch(() => undefined);
    return false;
  } finally {
    jobControllers.delete(jobId);
  }
}

class TooLarge extends Error {
  constructor(readonly check: ImportCheck) {
    super("too large");
  }
}

// --- Importing a timetable ----------------------------------------------------------

export interface FeedImport {
  fileName: string;
  name: string;
  /** How the timetable is stored; default: `connections`. */
  timetable?: FeedTimetable;
  /** First service date, YYYY-MM-DD. Not used with `patterns`, which takes the whole calendar; nor are the days. */
  serviceStart: string;
  serviceDays: number;
  /** Keep only the trips that call in the area of this dataset. */
  clip?: { dataset: string; bufferM: number; trips: "touching" | "inside" | "whole" } | null;
  force?: boolean;
}

export async function importFeed(request: FeedImport): Promise<boolean> {
  const file = chosen.get(request.fileName);
  if (!file) return false;
  const jobId = startJob({ label: `Import timetable ${request.name}`, kind: "import", cancellable: true });
  const check = checkFeedImport(file.size, { timetable: request.timetable, serviceDays: request.serviceDays, clipped: !!request.clip });
  if (check.verdict.kind === "too-large" && !request.force) {
    failJob(jobId, {
      kind: "too-large",
      title: `This timetable is expected to need about ${formatBytes(Math.max(check.estimate.peakBytes, check.estimate.loadedBytes))} of memory; the limit is ${formatBytes(check.ceilingBytes)}. It was not started.`,
      remedies: feedRemedies(request),
    });
    return false;
  }
  const controller = new AbortController();
  jobControllers.set(jobId, controller);
  const upload = `${request.name}.zip`;
  let feedId = request.name;
  let importNote = "Imported";
  try {
    await engine().mount(upload, file);
    const body = feedImportBody(upload, request);
    let kept: { read: number; kept: number } | null = null;
    let ceiling = check.ceilingBytes;
    const run = (neededBytes: number) =>
      engine().isolated(neededBytes, async (session) => {
        ceiling = session.ceilingBytes;
        const record = await session.job("/v1/workspace/transit/import", body, { onProgress: trackProgress(jobId, session.ceilingBytes), signal: controller.signal });
        feedId = String(record.result?.feed_id ?? request.name);
        kept = clipSummary(record.result?.clip);
      });
    await whileImporting(async () => {
      try {
        await run(check.estimate.peakBytes);
      } catch (error) {
        // The loaded dataset left this import less than the limit, and the
        // estimate said that was enough. Set the dataset aside and give the
        // import the whole limit before telling the user it does not fit.
        if (!ranOutOfMemory(error) || ceiling >= check.ceilingBytes) throw error;
        updateJob(jobId, { stage: "", message: "Starting again with the loaded dataset set aside", percent: null });
        await run(check.ceilingBytes);
      }
    });
    const summary = kept as { read: number; kept: number } | null;
    if (summary) importNote = `Imported: ${summary.kept.toLocaleString("en-US")} of ${summary.read.toLocaleString("en-US")} stop times kept for the area`;
    await engine().unmount(upload).catch(() => undefined);
    forgetFile(request.fileName);
    finishJob(jobId, { message: importNote });
    const workspace = await refreshWorkspace();
    const active = workspace.active ?? workspace.saved;
    if (active) {
      if (await loadDataset({ ...active, transit_feeds: [...new Set([...active.transit_feeds, feedId])] }, { fit: false })) return true;
      // The timetable is stored but could not be loaded: go back to what was loaded before it.
      await loadDataset(active, { fit: false });
      return false;
    }
    return true;
  } catch (error) {
    const problem = describeFailure(error, "import");
    if (problem.kind === "out-of-memory") problem.remedies = [...feedRemedies(request), CLOSE_OTHERS];
    failJob(jobId, problem);
    await engine().unmount(upload).catch(() => undefined);
    await refreshWorkspace().catch(() => undefined);
    return false;
  } finally {
    jobControllers.delete(jobId);
  }
}

/** The body of `POST /v1/workspace/transit/import`. */
export function feedImportBody(source: string, request: FeedImport): Record<string, unknown> {
  return {
    source,
    name: request.name,
    ...(request.timetable === "patterns" ? { timetable: "patterns" } : { service_start: request.serviceStart, service_days: request.serviceDays }),
    ...(request.clip ? { clip: { dataset: request.clip.dataset, buffer_m: request.clip.bufferM, trips: request.clip.trips } } : {}),
  };
}

/** What makes a timetable import smaller, given what was asked for. */
export function feedRemedies(request: Pick<FeedImport, "timetable" | "serviceDays" | "clip">): string[] {
  const remedies: string[] = [];
  if (request.timetable !== "patterns") {
    if (request.serviceDays > 1) remedies.push(`Import fewer service days; ${request.serviceDays} were asked for.`);
    remedies.push("Under Service days, choose the whole calendar. It is stored in a smaller form, with fewer features.");
  }
  if (request.clip) {
    if (request.clip.trips === "whole") remedies.push("Under Advanced, choose to keep only the part of each trip in the area.");
    remedies.push(`Load a street network of a smaller area: the timetable is cut to the area of ${request.clip.dataset}.`);
  } else if (getState().workspace?.datasets.length) {
    remedies.push("Turn on \"Keep only the area of\" the street network, so the rest of the feed is left out.");
  } else {
    remedies.push("Import a street network first. The timetable can then be cut to its area.");
  }
  remedies.push("Use a feed of one region or operator instead of a national feed.");
  if (lowerLimit()) remedies.push(RAISE_LIMIT);
  return remedies;
}

/** Rows read and kept of `stop_times.txt`, from the clip report of a feed import. */
function clipSummary(report: unknown): { read: number; kept: number } | null {
  const tables = (report as { tables?: { file: string; rows: number; kept: number }[] } | undefined)?.tables;
  const stopTimes = Array.isArray(tables) ? tables.find((table) => table.file === "stop_times.txt") : undefined;
  return stopTimes ? { read: stopTimes.rows, kept: stopTimes.kept } : null;
}

// --- Managing what is stored ----------------------------------------------------------

/** Changes which profiles and feeds are loaded with the current dataset. */
export async function changeSelection(patch: Partial<Activation>): Promise<boolean> {
  const workspace = getState().workspace;
  const active = workspace?.active ?? workspace?.saved;
  if (!active) return false;
  return loadDataset({ ...active, ...patch }, { fit: false });
}

/** Adds a travel profile from a template and loads it with the dataset. */
export async function addProfile(templateId: string): Promise<boolean> {
  const [path] = await ensureProfiles([templateId]);
  const active = getState().workspace?.active;
  if (!active || !path) return false;
  if (active.default_profile === path || active.profiles.includes(path)) return true;
  return changeSelection({ profiles: [...active.profiles, path] });
}

export async function deleteDataset(datasetId: string): Promise<void> {
  const workspace = getState().workspace;
  if (workspace?.active?.dataset_id === datasetId) {
    engine().unload();
    setState({ service: null, result: null });
  }
  await engine().call("DELETE", `/v1/workspace/datasets/${encodeURIComponent(datasetId)}`);
  await refreshWorkspace();
}

export async function deleteFeed(feedId: string): Promise<void> {
  const active = getState().workspace?.active;
  if (active?.transit_feeds.includes(feedId)) {
    await changeSelection({ transit_feeds: active.transit_feeds.filter((id) => id !== feedId) });
  }
  await engine().call("DELETE", `/v1/workspace/transit-feeds/${encodeURIComponent(feedId)}`);
  await refreshWorkspace();
  await refreshService();
}

/** Storage the browser has given this page, and how much of it is used. */
export async function storageEstimate(): Promise<{ usedBytes: number; quotaBytes: number } | null> {
  try {
    const estimate = await navigator.storage.estimate();
    return { usedBytes: estimate.usage ?? 0, quotaBytes: estimate.quota ?? 0 };
  } catch {
    return null;
  }
}

/** Applies a memory limit from Settings; workers started from now on use it. */
export function setMemoryLimit(bytes: number | null): void {
  setState({ memoryLimit: bytes });
  client?.setBudget(currentBudget());
}

/** Fetches the sample extract shipped with the app and offers it for import. */
export async function chooseSample(): Promise<PendingFile | null> {
  const response = await fetch(new URL("sample/groningen-centre.osm.pbf", document.baseURI));
  if (!response.ok) throw new Error("The sample extract could not be downloaded.");
  const file = new File([await response.blob()], "groningen-centre.osm.pbf");
  return chooseFiles([file])[0] ?? null;
}

/** Reads a file of a finished result from storage, for download. */
export async function readExport(name: string): Promise<File> {
  const root = await navigator.storage.getDirectory();
  const state = await root.getDirectoryHandle("netweevil-state");
  const exports = await state.getDirectoryHandle("exports");
  return (await exports.getFileHandle(name)).getFile();
}
