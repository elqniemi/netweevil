import { useEffect, useMemo, useState } from "react";
import { copyText, downloadJson, downloadText, timestampSlug, toCsv, type TableData } from "../geo/export";
import { PALETTE, routeColor } from "../geo/features";
import { exportRequest, exportResponse, fetchServerGeojson, mapGeojson } from "../state/run";
import { clearMap, requestFit, setState, useStore, type ResultRecord, type RunRecord } from "../state/store";
import { TOOL_BY_ID } from "../tools/registry";
import { FigurePair, ResultTabs, RouteComparison, splitFigures } from "../workspace/Outcomes";
import * as display from "./format";
import { DataTable } from "./DataTable";
import { chooseRun, DirectionsList } from "./DirectionsList";
import { TransitDirectionsList } from "./TransitDirectionsList";
import { TransitAnswerNotes } from "../editors/transit/TransitAnswerNotes";
import { HeightSummary, RouteExtras, TripSummary } from "./RouteExtras";
import { SitingSummary, VrpSummary } from "./PlanSummaries";
import { fieldLabel, fmtBytes, fmtMs, fmtValue } from "./format";
import { Icon } from "./icons";
import { Menu, type MenuItem } from "./Menu";
import { transitTimeContext, type TransitTimeContext } from "../api/time";

const SUMMARY_KEYS = [
  "outcome",
  "status",
  "total_distance_m",
  "total_travel_time_s",
  "total_generalized_cost",
  "network_distance_m",
  "network_travel_time_s",
  "waiting_time_s",
  "departure_time",
  "arrival_time",
  "departure_s",
  "arrival_s",
  "catchment_mode",
  "segment_count",
  "violation_count",
  "fallback_used",
  "pair_count",
  "cell_count",
  "row_count",
  "origin_count",
  "destination_count",
  "processed_origin_count",
  "skipped_origin_count",
  "succeeded_count",
  "failed_count",
  "ignored_count",
  "threshold_count",
  "frame_count",
  "routed_pair_count",
  "unreachable_pair_count",
  "requested_pair_count",
  "routed_demand",
  "optimization_method",
  "transit_time_s",
  "access_egress_time_s",
  "transfer_time_s",
  "wait_time_s",
  "boarding_count",
  "max_travel_time_s",
  "language",
  "total_wait_s",
  "total_service_s",
  "total_lateness_s",
  "time_windows_met",
  "version",
  "update_count",
  "entry_count",
  "active_entry_count",
  "swap_ms",
  "accepted",
];

/** Columns of the per-route comparison table, in display order (only those present are shown). */
const RUN_COLUMNS = [
  "outcome",
  "status",
  "total_distance_m",
  "total_travel_time_s",
  "total_generalized_cost",
  "departure_time",
  "arrival_time",
  "departure_s",
  "arrival_s",
  "transit_time_s",
  "boarding_count",
  "segment_count",
  "violation_count",
  "fallback_used",
  "alternatives",
  "legs",
  "maneuvers",
];

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Collects key figures from the top of the result and its summary. */
function summaryEntries(response: unknown): [string, unknown][] {
  const root = isPlainObject(response) ? response : {};
  const result = isPlainObject(root.result) ? root.result : isPlainObject(root.metadata) ? root.metadata : root;
  const candidates: Record<string, unknown> = {};
  const merge = (obj: unknown, prefix = "") => {
    if (!isPlainObject(obj)) return;
    for (const [k, v] of Object.entries(obj)) {
      if (typeof v !== "object" || v === null) candidates[prefix + k] = v;
    }
  };
  merge(result);
  merge(result.summary);
  if (isPlainObject(result.route)) {
    merge(result.route);
    merge(result.route.summary);
  }
  merge(result.time_context);
  const entries: [string, unknown][] = [];
  for (const key of SUMMARY_KEYS) if (key in candidates) entries.push([key, candidates[key]]);
  if (isPlainObject(result.summary) && isPlainObject(result.summary.components)) {
    for (const [k, v] of Object.entries(result.summary.components)) entries.push([`component ${k}`, v]);
  }
  if (Array.isArray(result.alternatives)) entries.push(["alternatives", result.alternatives.length]);
  if (Array.isArray(result.legs)) entries.push(["legs", result.legs.length]);
  if (Array.isArray(result.maneuvers)) entries.push(["maneuvers", result.maneuvers.length]);
  if (Array.isArray(result.features)) entries.push(["features", result.features.length]);
  if (Array.isArray(result.edges)) entries.push(["edges", result.edges.length]);
  if (Array.isArray(result.stops)) entries.push(["stops", result.stops.length]);
  if (Array.isArray(result.warnings) && result.warnings.length) entries.push(["warnings", result.warnings.join("; ")]);
  if (Array.isArray(result.diagnostics) && result.diagnostics.length) entries.push(["diagnostics", result.diagnostics.map((d) => (typeof d === "string" ? d : JSON.stringify(d))).join("; ")]);
  return entries;
}

/** One comparison row per run: headline figures plus request timing. */
function runRows(runs: RunRecord[]): TableData {
  const rows = runs.map((run, index) => {
    const figures = Object.fromEntries(summaryEntries(run.response));
    const row: Record<string, unknown> = { "#": index + 1, route: run.profile ? `Route ${(run.routeIndex ?? 0) + 1}` : run.label };
    if (run.profile) row.profile = run.profile;
    if (run.error) row.error = run.error;
    for (const key of RUN_COLUMNS) if (key in figures) row[key] = figures[key];
    row.wall_ms = Math.round(run.timing.totalMs * 10) / 10;
    row.bytes = run.timing.responseBytes;
    row.http = run.timing.status;
    return row;
  });
  const columns: string[] = [];
  const seen = new Set<string>();
  for (const row of rows) for (const key of Object.keys(row)) if (!seen.has(key)) (seen.add(key), columns.push(key));
  // Keep a stable order: id columns, then figures, then timing.
  const order = ["#", "route", "profile", "error", ...RUN_COLUMNS, "wall_ms", "bytes", "http"];
  columns.sort((a, b) => order.indexOf(a) - order.indexOf(b));
  return { columns, rows };
}

interface TableCandidate {
  path: string;
  rows: Record<string, unknown>[];
  timeContexts?: (TransitTimeContext | undefined)[];
}

/** Finds arrays of objects anywhere in the response (depth-limited). */
function findTables(response: unknown): TableCandidate[] {
  const out: TableCandidate[] = [];
  const walk = (value: unknown, path: string, depth: number, inherited?: TransitTimeContext) => {
    if (depth > 5 || value === null || typeof value !== "object") return;
    const context = transitTimeContext(value) ?? inherited;
    if (Array.isArray(value)) {
      if (value.length && value.every(isPlainObject)) {
        out.push({ path, rows: value as Record<string, unknown>[], timeContexts: value.map((row) => transitTimeContext(row) ?? context) });
      }
      // Also descend into nested arrays for things like locate candidates.
      value.slice(0, 50).forEach((item, i) => walk(item, `${path}[${i}]`, depth + 1, context));
      return;
    }
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) walk(v, path ? `${path}.${k}` : k, depth + 1, context);
  };
  walk(response, "", 0);
  // Prefer larger tables and shallower paths.
  return out.sort((a, b) => b.rows.length - a.rows.length || a.path.length - b.path.length).slice(0, 25);
}

/** Row sets for a whole multi-run result: the comparison table, then same-path arrays merged with a `route` column. */
function mergedTables(runs: RunRecord[]): TableCandidate[] {
  const byPath = new Map<string, Record<string, unknown>[]>();
  const contexts = new Map<string, (TransitTimeContext | undefined)[]>();
  const order: string[] = [];
  runs.forEach((run) => {
    for (const table of findTables(run.response)) {
      if (!byPath.has(table.path)) {
        byPath.set(table.path, []);
        contexts.set(table.path, []);
        order.push(table.path);
      }
      const rows = byPath.get(table.path)!;
      for (const row of table.rows) rows.push({ ...row, run_label: run.label });
      const times = contexts.get(table.path)!;
      for (let i = 0; i < table.rows.length; i++) times.push(table.timeContexts?.[i]);
    }
  });
  const out: TableCandidate[] = [{ path: "routes", rows: runRows(runs).rows, timeContexts: runs.map((run) => transitTimeContext(run.response)) }];
  for (const path of order) out.push({ path, rows: byPath.get(path)!, timeContexts: contexts.get(path) });
  return out;
}

function flattenRow(row: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(row)) {
    if (v === null || typeof v !== "object") out[k] = v;
    else if (Array.isArray(v)) {
      if (v.length && v.every((x) => typeof x !== "object")) out[k] = v.join(", ");
      else out[k] = `${v.length} items`;
    } else {
      const obj = v as Record<string, unknown>;
      for (const [ik, iv] of Object.entries(obj)) {
        if (iv === null || typeof iv !== "object") {
          out[`${k}.${ik}`] = iv;
        }
      }
    }
  }
  return out;
}

function toTable(candidate: TableCandidate): TableData {
  const rows = candidate.rows.map(flattenRow);
  const columns: string[] = [];
  const seen = new Set<string>();
  for (const row of rows) for (const key of Object.keys(row)) if (!seen.has(key)) (seen.add(key), columns.push(key));
  return { columns, rows };
}

/** Index of the candidate matching the tool's preferred row set, else the first. */
function preferredIndex(tables: TableCandidate[], key: string | undefined): number {
  if (!key) return 0;
  const index = tables.findIndex((t) => t.path === key || t.path.endsWith(`.${key}`) || t.path === `result.${key}`);
  return index >= 0 ? index : 0;
}

export function ResultsPanel() {
  const result = useStore((s) => s.result);
  const tab = useStore((s) => s.resultsTab);
  const running = useStore((s) => s.running);
  const job = useStore((s) => s.jobProgress);
  // The time a request takes is not known in advance, so the bar shows a share only when a job reports one.
  const share = job && job.percent !== null ? Math.max(0, Math.min(100, job.percent)) : null;
  const progress = running ? (
    <>
      <div className={`progress${share === null ? " is-indeterminate" : ""}`} role="progressbar" aria-label={job?.label || "Running"} aria-valuemin={share === null ? undefined : 0} aria-valuemax={share === null ? undefined : 100} aria-valuenow={share === null ? undefined : Math.round(share)}>
        <div className="progress-bar" style={share === null ? undefined : { width: `${share}%` }} />
      </div>
      {job && (
        <p className="results-job" aria-live="polite">
          {job.message || job.stage || job.label}
          {share !== null && <span className="muted">{Math.round(share)} %</span>}
        </p>
      )}
    </>
  ) : null;
  if (!result) {
    return (
      <section className="results results-empty" aria-label="Results">
        {progress}
        {running && !job && <p role="status">Running…</p>}
      </section>
    );
  }
  const hasSteps = result.tool === "directions";
  const shown = tab === "steps" && !hasSteps ? "summary" : tab;
  // A run that was not sent, or whose every request failed, has nothing for the tabs: the header carries the error.
  if (resultFailed(result)) {
    return (
      <section className="results results-failed" aria-label="Results">
        {progress}
        <ResultHeader result={result} />
        <FailureDetails result={result} />
      </section>
    );
  }
  return (
    <section className="results" aria-label="Results">
      {progress}
      <ResultHeader result={result} />
      <ResultTabs current={shown} hasSteps={hasSteps} onPick={(resultsTab) => setState({ resultsTab })} />
      {shown === "steps" && <DirectionsList result={result} />}
      {shown === "summary" && <SummaryTab result={result} />}
      {shown === "table" && <TableTab result={result} />}
      {shown === "json" && <JsonTab result={result} />}
    </section>
  );
}

/** Whether a result holds only an error: the request was not sent, or every request of the run failed. */
export function resultFailed(result: Pick<ResultRecord, "error" | "runs">): boolean {
  return !!result.error || (result.runs.length > 0 && result.runs.every((run) => !!run.error));
}

/** The distinct errors of a failed run with their counts, and the diagnostics the API sent with them. */
export function failureLines(result: Pick<ResultRecord, "runs">): string[] {
  const counts = new Map<string, number>();
  const diagnostics = new Set<string>();
  for (const run of result.runs) {
    if (!run.error) continue;
    counts.set(run.error, (counts.get(run.error) ?? 0) + 1);
    const body = run.response;
    if (isPlainObject(body) && Array.isArray(body.diagnostics)) for (const entry of body.diagnostics) diagnostics.add(typeof entry === "string" ? entry : isPlainObject(entry) && typeof entry.message === "string" ? entry.message : JSON.stringify(entry));
  }
  // One failed request has its message in the header already.
  const errors = result.runs.length > 1 ? [...counts].map(([message, count]) => (count > 1 ? `${message} (${count} requests)` : message)) : [];
  return [...errors, ...diagnostics];
}

function FailureDetails({ result }: { result: ResultRecord }) {
  const lines = failureLines(result);
  if (!lines.length) return null;
  return (
    <ul className="failure-list">
      {lines.slice(0, 8).map((line) => (
        <li key={line}>{line}</li>
      ))}
      {lines.length > 8 && <li className="muted">and {lines.length - 8} more</li>}
    </ul>
  );
}

const VRP_EXPORT_FILES: Record<string, { label: string; extension: string; mime: string }> = {
  geojson: { label: "Plan (GeoJSON)", extension: "geojson", mime: "application/geo+json" },
  csv: { label: "Stops (CSV)", extension: "csv", mime: "text/csv" },
  vroom: { label: "Plan (VROOM JSON)", extension: "vroom.json", mime: "application/json" },
  sol: { label: "Routes (CVRPLIB .sol)", extension: "sol", mime: "text/plain" },
};

const SITING_TABLE_LABELS: Record<string, string> = { sites: "Sites", allocation: "Allocation", demand: "Demand", candidates: "Candidates" };

/** Downloads of the formats that the run returned with its result, so that no file needs a second solve. */
function exportItems(result: ResultRecord, slug: string): MenuItem[] {
  const response = result.runs[0]?.response;
  const exports = isPlainObject(response) ? response.exports : null;
  const save = (name: string, content: unknown, mime: string) => (typeof content === "string" ? downloadText(name, content, mime) : downloadJson(name, content));
  if (result.tool === "vrp" && isPlainObject(exports)) {
    return Object.entries(VRP_EXPORT_FILES).flatMap(([format, file]) =>
      format in exports ? [{ id: `export-${format}`, label: file.label, onSelect: () => save(`${slug}.${file.extension}`, exports[format], file.mime) }] : [],
    );
  }
  if (result.tool === "location_allocation" && Array.isArray(exports)) {
    return exports.filter(isPlainObject).map((entry, i) => {
      const table = typeof entry.table === "string" ? entry.table : null;
      const csv = entry.format === "csv";
      const what = table ? (SITING_TABLE_LABELS[table] ?? table) : "Sites and allocation";
      return {
        id: `export-${i}`,
        label: `${what} (${csv ? "CSV" : "GeoJSON"})`,
        onSelect: () => save(`${slug}${table ? `.${table}` : ""}.${csv ? "csv" : "geojson"}`, entry.content, csv ? "text/csv" : "application/geo+json"),
      };
    });
  }
  return [];
}

function ResultHeader({ result }: { result: ResultRecord }) {
  const tool = TOOL_BY_ID[result.tool];
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const slug = `${result.tool}_${timestampSlug()}`;
  const runs = result.runs;
  const failed = runs.filter((r) => r.error).length;
  const selected = useStore((s) => s.selectedRun);
  const single = runs.length === 1 ? runs[0] : null;
  const featureCount = result.features.features.length;

  const exportServerGeojson = async () => {
    setBusy("server");
    setMessage(null);
    try {
      const out = await fetchServerGeojson();
      if (out) {
        downloadText(`${slug}.server.geojson`, out.text, "application/geo+json");
        setMessage(`Server GeoJSON fetched in ${fmtMs(out.timing.totalMs)}`);
      }
    } catch (error) {
      setMessage((error as Error).message);
    } finally {
      setBusy(null);
    }
  };

  const downloads: MenuItem[] = [
    ...(runs.length > 1 ? [{ id: "comparison", label: "Route comparison (CSV)", onSelect: () => downloadText(`${slug}.routes.csv`, toCsv(runRows(runs)), "text/csv") }] : []),
    { id: "response", label: "Response (JSON)", onSelect: () => downloadJson(`${slug}.json`, exportResponse(result)) },
    { id: "map", label: "Map features (GeoJSON)", disabled: !featureCount, title: "The features as drawn on the map", onSelect: () => downloadJson(`${slug}.map.geojson`, mapGeojson()) },
    ...exportItems(result, slug),
    ...(tool.supportsGeojson ? [{ id: "server", label: "Recalculate as GeoJSON", disabled: busy !== null, title: "Sends the request again with format=geojson", onSelect: () => void exportServerGeojson() }] : []),
    { id: "request", label: "Request (JSON)", onSelect: () => downloadJson(`${slug}.request.json`, exportRequest(result)) },
  ];

  return (
    <div className="results-head">
      <div className="results-title">
        <h2>{tool.label} result</h2>
        {/* Only failures get a status label; success is the normal case. */}
        {result.error ? (
          <span className="pill pill-error">Not sent</span>
        ) : single?.error ? (
          <span className="pill pill-error">{single.timing.status ? `HTTP ${single.timing.status}` : "Failed"}</span>
        ) : (
          !single && failed > 0 && <span className="pill pill-error">{failed} of {runs.length} failed</span>
        )}
        <div className="results-actions">
          {!result.error && <>
            <button type="button" className="icon-btn" onClick={() => requestFit(selected)} disabled={!featureCount} title="Zoom the map to the result" aria-label="Zoom the map to the result">
              <Icon name="fit" />
            </button>
            <Menu items={downloads} align="right" label="Export the result" title="Export the result">
              <Icon name="download" />
              {busy === "server" ? "Fetching…" : "Export"}
            </Menu>
          </>}
          <button type="button" className="icon-btn" onClick={clearMap} title="Remove the result" aria-label="Remove the result">
            <Icon name="close" />
          </button>
        </div>
      </div>
      {message && <p role="status">{message}</p>}
      {result.error && <p className="error-text">{result.error}</p>}
      {single?.error && <p className="error-text">{single.error}</p>}
    </div>
  );
}

/** The per-route comparison table; clicking a row highlights that route on the map and zooms to it. */
function RunsTable({ result }: { result: ResultRecord }) {
  const selected = useStore((s) => s.selectedRun);
  const table = useMemo(() => runRows(result.runs), [result.runs]);
  // Swatches use the map's colours, which follow the basemap tone.
  useStore((s) => s.mapTone);
  const multi = result.runs.length > 1;
  const select = (index: number) => {
    const next = selected === index ? null : index;
    chooseRun(result.runs, next);
  };
  return (
    <DataTable
      table={table}
      timeContexts={result.runs.map((run) => transitTimeContext(run.response))}
      activeRow={selected}
      onRowClick={select}
      rowColor={(index) => {
        const run = result.runs[index];
        if (run.error) return PALETTE.grey;
        return multi ? routeColor(run.colorIndex) : PALETTE.crimson;
      }}
    />
  );
}

/** Execution context entries; nested blocks such as `traffic` are flattened one level. */
function serviceEntries(service: Record<string, unknown>): [string, string][] {
  const out: [string, string][] = [];
  for (const [k, v] of Object.entries(service)) {
    if (isPlainObject(v)) {
      for (const [ik, iv] of Object.entries(v)) out.push([`${k} ${ik}`, isPlainObject(iv) ? String(iv.label ?? JSON.stringify(iv)) : String(iv)]);
    } else out.push([k, String(v)]);
  }
  return out;
}

function SummaryTab({ result }: { result: ResultRecord }) {
  const selected = useStore((s) => s.selectedRun);
  const multi = result.runs.length > 1;
  const run = result.runs[selected ?? 0] ?? null;
  const entries = useMemo(() => (run ? summaryEntries(run.response) : []), [run]);
  const { lead, rest } = splitFigures(entries);
  useStore((s) => s.mapTone);
  const service = run && isPlainObject(run.response) && isPlainObject(run.response.service) ? run.response.service : null;
  const hints = run ? Object.entries(run.timing.serverHints) : [];
  // The planning tools draw their own summary.
  const planned = result.tool === "vrp" || result.tool === "location_allocation";
  return (
    <div className="summary">
      <RouteComparison runs={result.runs} figures={summaryEntries} selected={selected} onSelect={(index) => chooseRun(result.runs, index)} color={routeColor} display={display} />
      {multi && run?.error && <p className="error-text">{run.error}</p>}
      {run && entries.length === 0 && !run.error && result.tool !== "height" && !planned && <p className="empty-state">Open Table or JSON to inspect this result.</p>}
      {!planned && <FigurePair entries={lead} display={display} />}
      {rest.length > 0 && !planned && (
        <dl className="outcome-details">
          {rest.map(([k, v]) => {
            const text = fmtValue(k, v, transitTimeContext(run?.response));
            // A sentence (a warning, a reason) reads as text and takes the full row.
            return (
              <div key={k} className={text.length > 28 ? "is-text" : undefined}>
                <dt>{fieldLabel(k)}</dt>
                <dd>{text}</dd>
              </div>
            );
          })}
        </dl>
      )}
      {run && result.tool === "transit_directions" && <TransitDirectionsList run={run} />}
      {run && !run.error && result.tool === "trip" && <TripSummary run={run} />}
      {run && !run.error && result.tool === "height" && <HeightSummary run={run} />}
      {run && !run.error && result.tool === "vrp" && <VrpSummary run={run} />}
      {run && !run.error && result.tool === "location_allocation" && <SitingSummary run={run} />}
      {run && !run.error && <RouteExtras run={run} />}
      {run && !run.error && isPlainObject(run.response) && <TransitAnswerNotes service={run.response.service} result={run.response.result} />}
      {run && (
        <details className="service-context">
          <summary>Run details</summary>
          <dl className="kv">
            <div><dt>Elapsed time</dt><dd>{fmtMs(result.wallMs)}</dd></div>
            {multi && <div><dt>Combined time</dt><dd>{fmtMs(result.runs.reduce((sum, item) => sum + item.timing.totalMs, 0))}</dd></div>}
            <div><dt>Response size</dt><dd>{fmtBytes(run.timing.responseBytes)}</dd></div>
            <div><dt>Map features</dt><dd>{run.features.features.length.toLocaleString()}</dd></div>
            {result.live && <div><dt>Trigger</dt><dd>Run on change</dd></div>}
            {service &&
              serviceEntries(service).map(([k, v]) => (
                <div key={k}>
                  <dt>{fieldLabel(k)}</dt>
                  <dd>{v}</dd>
                </div>
              ))}
            {hints.map(([k, v]) => (
              <div key={k}>
                <dt>{fieldLabel(k)}</dt>
                <dd>{v}</dd>
              </div>
            ))}
          </dl>
        </details>
      )}
    </div>
  );
}

function TableTab({ result }: { result: ResultRecord }) {
  const tool = TOOL_BY_ID[result.tool];
  const multi = result.runs.length > 1;
  // -1 = all routes (merged), otherwise one run.
  const selectedRun = useStore((s) => s.selectedRun);
  const [scope, setScope] = useState<number>(selectedRun ?? -1);
  const effectiveScope = multi ? (scope < result.runs.length ? scope : -1) : 0;
  const tables = useMemo(
    () => (effectiveScope === -1 ? mergedTables(result.runs) : findTables(result.runs[effectiveScope]?.response ?? null)),
    [result.runs, effectiveScope],
  );
  const [selected, setSelected] = useState(() => preferredIndex(tables, tool.tableKey));
  useEffect(() => setSelected(preferredIndex(tables, tool.tableKey)), [tables, tool.tableKey]);
  const candidate = tables[Math.min(selected, tables.length - 1)];
  const table = useMemo(() => (candidate ? toTable(candidate) : null), [candidate]);
  const isRoutes = effectiveScope === -1 && candidate?.path === "routes";
  return (
    <div className="table-tab">
      <div className="table-toolbar">
        {multi && (
          <select value={effectiveScope} onChange={(e) => {
            const index = Number(e.target.value);
            setScope(index);
            chooseRun(result.runs, index === -1 ? null : index);
          }} aria-label="Route scope">
            <option value={-1}>All routes</option>
            {result.runs.map((run, i) => (
              <option key={i} value={i}>
                {run.label}
              </option>
            ))}
          </select>
        )}
        {candidate && table && (
          <>
            <select value={Math.min(selected, tables.length - 1)} onChange={(e) => setSelected(Number(e.target.value))} aria-label="Row set">
              {tables.map((t, i) => (
                <option key={t.path} value={i}>
                  {fieldLabel(t.path.replace(/^result\./, "")) || "Rows"} ({t.rows.length})
                </option>
              ))}
            </select>
            <button type="button" className="btn btn-small" onClick={() => downloadText(`${result.tool}_${candidate.path.replace(/[^a-z0-9]+/gi, "_")}_${timestampSlug()}.csv`, toCsv(table), "text/csv")} title="Download these rows as CSV">
              <Icon name="download" />
              CSV
            </button>
            <span className="muted">
              {table.rows.length.toLocaleString("en-US")} {table.rows.length === 1 ? "row" : "rows"} · {table.columns.length} columns
            </span>
          </>
        )}
      </div>
      {!table || !candidate ? <p className="empty-state">No rows for this result. See Summary or JSON.</p> : isRoutes ? <RunsTable result={result} /> : <DataTable key={`${effectiveScope}:${candidate.path}`} table={table} timeContexts={candidate.timeContexts} />}
    </div>
  );
}

function JsonTab({ result }: { result: ResultRecord }) {
  const selectedRun = useStore((s) => s.selectedRun);
  const multi = result.runs.length > 1;
  const [request, setRequest] = useState(false);
  const [notice, setNotice] = useState("");
  const index = selectedRun ?? 0;
  const run = result.runs[index] ?? null;
  const full = useMemo(() => JSON.stringify(request ? run?.requestBody : run?.response ?? { error: run?.error }, null, 2) ?? "", [run, request]);
  const text = full.length > 200_000 ? `${full.slice(0, 200_000)}\n… Copy or export to read the full JSON.` : full;
  useEffect(() => setNotice(""), [full]);
  return (
    <div className="table-tab">
      <div className="table-toolbar">
        {multi && (
          <select value={index} onChange={(e) => chooseRun(result.runs, Number(e.target.value))} aria-label="Route">
            {result.runs.map((r, i) => <option key={i} value={i}>{r.label}</option>)}
          </select>
        )}
        <select aria-label="JSON content" value={request ? "request" : "reply"} onChange={(e) => setRequest(e.target.value === "request")}>
          <option value="reply">Response</option>
          <option value="request">Request</option>
        </select>
        <button type="button" className="btn btn-small" onClick={async () => setNotice(await copyText(full) ? "Copied" : "Clipboard unavailable")}>
          <Icon name="copy" /> Copy
        </button>
        <span role="status">{notice}</span>
      </div>
      <pre className="json-view">{text}</pre>
    </div>
  );
}
