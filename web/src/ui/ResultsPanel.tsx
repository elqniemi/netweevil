import { useEffect, useMemo, useState } from "react";
import { transitTimeContext } from "../api/time";
import { TransitAnswerNotes } from "../editors/transit/TransitAnswerNotes";
import { formatBytes } from "../engine/budget";
import { copyText, downloadJson, downloadText, timestampSlug, toCsv, type TableData } from "../geo/export";
import { routeColor } from "../geo/features";
import { readExport } from "../state/engine";
import { arrowTable, canExportArrow, planExport, type PlanFormat, canExportTable, canReport, engineGeojson, exportRequest, exportResponse, exportTable, runReport, mapGeojson } from "../state/run";
import { playSimulation, showSimulationFrame } from "../state/simulation";
import { clearMap, requestFit, setState, startJob, updateJob, useStore, type ResultRecord, type RunRecord } from "../state/store";
import { TOOL_BY_ID } from "../tools/catalog";
import { fieldLabel, fmtDistance, fmtDuration, fmtMs, fmtNumber, fmtTransitTime, fmtValue } from "./format";
import { Icon } from "./icons";
import { SimulationRun } from "./SimulationRun";

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function resultOf(response: unknown): Record<string, unknown> | null {
  if (!isObject(response)) return null;
  return isObject(response.result) ? response.result : response;
}

/** Key figures of a reply: its summary and the scalar values beside it. */
function summaryEntries(response: unknown): [string, unknown][] {
  const result = resultOf(response);
  if (!result) return [];
  const entries = new Map<string, unknown>();
  const merge = (value: unknown) => {
    if (!isObject(value)) return;
    for (const [key, entry] of Object.entries(value)) if (entry === null || typeof entry !== "object") entries.set(key, entry);
  };
  merge(result.summary);
  if (isObject(result.route)) merge(result.route.summary);
  if (!entries.size) merge(result);
  if (isObject(result.summary) && isObject(result.summary.components)) {
    for (const [key, value] of Object.entries(result.summary.components)) entries.set(`component ${key}`, value);
  }
  // Settings the form already shows are not findings.
  for (const key of [...entries.keys()]) if (/_mode$/.test(key) || key === "direction" || key === "threshold_count") entries.delete(key);
  for (const key of ["route_id", "trip_id", "request_id", "dataset_id", "analysis_id", "batch_id", "scenario_id", "file"]) entries.delete(key);
  return [...entries.entries()].slice(0, 24);
}

interface Candidate {
  key: string;
  rows: Record<string, unknown>[];
}

/** Arrays of records anywhere near the top of a reply. */
function findTables(response: unknown): Candidate[] {
  const out: Candidate[] = [];
  const visit = (value: unknown, key: string, depth: number) => {
    if (depth > 3 || value === null || typeof value !== "object") return;
    if (Array.isArray(value)) {
      if (value.length && value.every(isObject) && !out.some((entry) => entry.key === key)) out.push({ key, rows: value as Record<string, unknown>[] });
      return;
    }
    for (const [child, entry] of Object.entries(value)) visit(entry, child, depth + 1);
  };
  visit(resultOf(response), "result", 0);
  return out;
}

function flatten(row: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(row)) {
    if (value === null || typeof value !== "object") out[key] = value;
    else if (isObject(value) && !("coordinates" in value)) {
      for (const [inner, entry] of Object.entries(value)) if (entry === null || typeof entry !== "object") out[`${key}.${inner}`] = entry;
    } else if (Array.isArray(value) && value.length <= 6 && value.every((entry) => typeof entry !== "object")) out[key] = value.join(", ");
  }
  return out;
}

/** GeoJSON features tabulate as their properties. */
function unwrapFeature(row: Record<string, unknown>): Record<string, unknown> {
  return row.type === "Feature" && isObject(row.properties) ? row.properties : row;
}

function toTable(rows: Record<string, unknown>[]): TableData {
  const flat = rows.map((row) => flatten(unwrapFeature(row)));
  const columns: string[] = [];
  for (const row of flat.slice(0, 200)) for (const key of Object.keys(row)) if (!columns.includes(key)) columns.push(key);
  return { columns, rows: flat };
}

const ROW_LIMIT = 300;

function DataTable({ table, context }: { table: TableData; context: ReturnType<typeof transitTimeContext> }) {
  const [sort, setSort] = useState<{ column: string; descending: boolean } | null>(null);
  const rows = useMemo(() => {
    if (!sort) return table.rows;
    const sorted = table.rows.slice().sort((a, b) => {
      const x = a[sort.column];
      const y = b[sort.column];
      if (typeof x === "number" && typeof y === "number") return x - y;
      return String(x ?? "").localeCompare(String(y ?? ""), undefined, { numeric: true });
    });
    return sort.descending ? sorted.reverse() : sorted;
  }, [table, sort]);
  const numeric = (column: string) => typeof table.rows.find((row) => row[column] !== null && row[column] !== undefined)?.[column] === "number";
  return (
    <div className="table-wrap">
      <table className="table">
        <thead>
          <tr>
            {table.columns.map((column) => (
              <th key={column} className={numeric(column) ? "num" : undefined} aria-sort={sort?.column === column ? (sort.descending ? "descending" : "ascending") : undefined}>
                <button type="button" onClick={() => setSort((current) => (current?.column === column ? (current.descending ? null : { column, descending: true }) : { column, descending: false }))}>
                  {fieldLabel(column)}
                  {sort?.column === column && <Icon name={sort.descending ? "chevron-down" : "chevron-up"} size={12} />}
                </button>
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.slice(0, ROW_LIMIT).map((row, index) => (
            <tr key={index}>
              {table.columns.map((column) => (
                <td key={column} className={typeof row[column] === "number" ? "num" : undefined}>
                  {fmtValue(column, row[column], context)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {rows.length > ROW_LIMIT && (
        <p className="hint table-more">
          Showing {ROW_LIMIT} of {fmtNumber(rows.length)} rows. The CSV export has all of them.
        </p>
      )}
    </div>
  );
}

/** The figures a reader looks for first; the others follow in a compact list. */
const LEAD = [/^(total_)?distance_m$/, /^(total_)?travel_time_s$/, /^(total_)?duration_s$/, /^(total_)?generalized_cost$/, /^cost$/, /^feasible$/, /^vehicles_used$/, /^unassigned$/, /^cells$/, /^succeeded$/, /^failed$/, /^agents$/, /^arrived$/, /^state$/, /^simulated_s$/, /^objective/];

function splitFigures(entries: [string, unknown][]): { lead: [string, unknown][]; rest: [string, unknown][] } {
  const lead = entries.filter(([key]) => LEAD.some((pattern) => pattern.test(key))).slice(0, 6);
  if (!lead.length) return { lead: [], rest: entries };
  return { lead, rest: entries.filter((entry) => !lead.includes(entry)) };
}

function plainValue(key: string, value: unknown, context: ReturnType<typeof transitTimeContext>): string {
  if (typeof value === "boolean") return value ? "yes" : "no";
  // The summary shows durations as durations; the table and the JSON have the seconds.
  if (typeof value === "number" && /_s$/.test(key) && !/(departure|arrival|start|end)_s$/.test(key)) return fmtDuration(value);
  return fmtValue(key, value, context);
}

/** Tables short enough to read at a glance go in the summary itself. */
const INLINE_TABLES: Record<string, string[]> = {
  summaries: ["origin_id", "threshold_limit", "reachable_network_length_m", "reachable_edge_count", "reachable_node_count", "area_m2"],
  routes: ["vehicle", "stops", "distance_m", "duration_s", "order"],
  sites: ["id", "lon", "lat"],
};

function inlineTable(run: RunRecord): TableData | null {
  if (run.error) return null;
  for (const candidate of findTables(run.response)) {
    const wanted = INLINE_TABLES[candidate.key];
    if (!wanted || candidate.rows.length > 8) continue;
    const table = toTable(candidate.rows);
    const columns = wanted.filter((column) => table.rows.some((row) => row[column] !== undefined && row[column] !== null));
    if (columns.length < 2) continue;
    if (candidate.key !== "summaries") return { columns, rows: table.rows };
    // A threshold reads as "10 min" or "2 km", as in the legend.
    const rows = table.rows.map((row) => {
      const limit = Number(row.threshold_limit);
      const metric = String(row.threshold_metric ?? "");
      return { ...row, threshold: /distance/.test(metric) ? fmtDistance(limit) : /time/.test(metric) ? fmtDuration(limit) : fmtNumber(limit) };
    });
    const single = new Set(rows.map((row) => (row as Record<string, unknown>).origin_id)).size <= 1;
    return { columns: columns.map((column) => (column === "threshold_limit" ? "threshold" : column)).filter((column) => !(single && column === "origin_id")), rows };
  }
  return null;
}

function keyFigures(run: RunRecord): { distance?: number; time?: number } {
  const entries = new Map(summaryEntries(run.response));
  const pick = (...keys: string[]) => keys.map((key) => entries.get(key)).find((value): value is number => typeof value === "number");
  return { distance: pick("total_distance_m", "distance_m"), time: pick("total_travel_time_s", "travel_time_s", "duration_s") };
}

function SummaryTab({ result, run }: { result: ResultRecord; run: RunRecord }) {
  const selected = useStore((s) => s.selectedRun);
  const entries = summaryEntries(run.response);
  const context = transitTimeContext(run.response);
  const { lead, rest } = splitFigures(entries);
  const inline = useMemo(() => inlineTable(run), [run]);
  return (
    <div className="summary">
      {result.runs.length > 1 && (
        <ul className="runs" aria-label="Routes">
          {result.runs.map((entry, index) => {
            const figures = keyFigures(entry);
            return (
              <li key={index}>
                <button type="button" className={`run${selected === index ? " run-selected" : ""}`} aria-pressed={selected === index} onClick={() => setState({ selectedRun: selected === index ? null : index })}>
                  <span className="swatch" style={{ background: routeColor(entry.colorIndex) }} />
                  <span className="run-label">{entry.label}</span>
                  {entry.error ? <span className="run-error">{entry.error}</span> : <span className="run-figures">{[figures.time !== undefined ? fmtDuration(figures.time) : null, figures.distance !== undefined ? fmtDistance(figures.distance) : null].filter(Boolean).join(" · ")}</span>}
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {run.error && <p className="problem-title">{run.error}</p>}
      {result.file && (
        <div className="file-result">
          <Icon name="file" />
          <div>
            <strong>{result.file.name}</strong>
            <span className="meta">
              {fmtNumber(result.file.rows)} rows · {formatBytes(result.file.bytes)} · the table shows the first {fmtNumber(Math.min(500, result.file.rows))}
            </span>
          </div>
          <button type="button" className="btn btn-small" onClick={() => void downloadStored(result.file!.name)}>
            <Icon name="download" size={14} />
            Download CSV
          </button>
        </div>
      )}
      {lead.length > 0 && (
        <dl className="figures">
          {lead.map(([key, value]) => (
            <div key={key} className="figure">
              <dt>{fieldLabel(key)}</dt>
              <dd>{plainValue(key, value, context)}</dd>
            </div>
          ))}
        </dl>
      )}
      {inline && <DataTable table={inline} context={context} />}
      {rest.length > 0 && (
        <dl className="pairs details">
          {rest.map(([key, value]) => (
            <div key={key} className="pair">
              <dt>{fieldLabel(key)}</dt>
              <dd>{plainValue(key, value, context)}</dd>
            </div>
          ))}
        </dl>
      )}
      {isObject(run.response) && <TransitAnswerNotes service={run.response.service} result={run.response.result} />}
      {!entries.length && !inline && !run.error && !result.file && <p className="placeholder">The reply has no summary figures. See the table or the JSON.</p>}
    </div>
  );
}

/** An export the engine refused: say why where the user is looking. */
function failed(error: unknown): null {
  const id = startJob({ label: "Export", kind: "analysis", cancellable: false });
  updateJob(id, { state: "failed", finishedAt: Date.now(), problem: { kind: "error", title: "The export could not be written.", remedies: ["Export the reply as JSON instead, which always works."], detail: error instanceof Error ? error.message : String(error) } });
  setState({ jobsOpen: true });
  return null;
}

function downloadBytes(name: string, bytes: ArrayBuffer) {
  const url = URL.createObjectURL(new Blob([bytes]));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

async function downloadStored(name: string) {
  const file = await readExport(name);
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

function TableTab({ run, preferred, onTable }: { run: RunRecord; preferred?: string; onTable: (table: TableData | null) => void }) {
  const tables = useMemo(() => findTables(run.response), [run]);
  const [key, setKey] = useState<string | null>(null);
  const current = tables.find((entry) => entry.key === key) ?? tables.find((entry) => entry.key === preferred) ?? tables[0];
  const table = useMemo(() => (current ? toTable(current.rows) : null), [current]);
  useEffect(() => onTable(table), [table]);
  if (!current || !table) return <p className="placeholder">The reply has no rows to tabulate.</p>;
  return (
    <>
      {tables.length > 1 && (
        <div className="table-pick">
          <label className="field">
            <span className="sr-only">Rows</span>
            <select value={current.key} onChange={(event) => setKey(event.target.value)}>
              {tables.map((entry) => (
                <option key={entry.key} value={entry.key}>
                  {fieldLabel(entry.key)} ({fmtNumber(entry.rows.length)})
                </option>
              ))}
            </select>
          </label>
        </div>
      )}
      <DataTable table={table} context={transitTimeContext(run.response)} />
    </>
  );
}

interface Step {
  instruction: string;
  detail: string;
  location: number[] | null;
}

function stepsOf(run: RunRecord): Step[] {
  const response = run.response;
  if (!isObject(response)) return [];
  const context = transitTimeContext(response);
  if (Array.isArray(response.directions)) {
    return (response.directions as Record<string, unknown>[]).map((step) => ({
      instruction: String(step.instruction ?? ""),
      detail: [
        typeof step.departure_s === "number" ? fmtTransitTime(step.departure_s, context) : null,
        step.route_short_name ? String(step.route_short_name) : null,
        step.headsign ? `towards ${String(step.headsign)}` : null,
        typeof step.duration_s === "number" && step.duration_s > 0 ? fmtDuration(step.duration_s) : null,
      ]
        .filter(Boolean)
        .join(" · "),
      location: Array.isArray(step.location) ? (step.location as number[]) : null,
    }));
  }
  const result = resultOf(response);
  if (result && Array.isArray(result.maneuvers)) {
    return (result.maneuvers as Record<string, unknown>[]).map((step) => ({
      instruction: String(step.instruction ?? ""),
      detail: [typeof step.distance_m === "number" && step.distance_m > 0 ? fmtDistance(step.distance_m) : null, typeof step.edge_time_s === "number" && step.edge_time_s > 0 ? fmtDuration(step.edge_time_s) : null].filter(Boolean).join(" · "),
      location: Array.isArray(step.location) ? (step.location as number[]) : null,
    }));
  }
  return [];
}

function StepsTab({ run }: { run: RunRecord }) {
  const steps = stepsOf(run);
  if (run.error) return <p className="problem-title">{run.error}</p>;
  if (!steps.length) return <p className="placeholder">No directions were returned for these points and options.</p>;
  return (
    <ol className="steps">
      {steps.map((step, index) => (
        <li key={index}>
          <button
            type="button"
            className="step"
            disabled={!step.location}
            title={step.location ? "Show on the map" : undefined}
            onClick={() => step.location && setState((prev) => ({ flyRequest: { lon: step.location![0], lat: step.location![1], zoom: 16.5, n: (prev.flyRequest?.n ?? 0) + 1 } }))}
          >
            <span className="step-number">{index + 1}</span>
            <span className="step-text">{step.instruction}</span>
            <span className="step-detail">{step.detail}</span>
          </button>
        </li>
      ))}
    </ol>
  );
}

const JSON_LIMIT = 200_000;

function JsonTab({ result, run }: { result: ResultRecord; run: RunRecord }) {
  const [side, setSide] = useState<"reply" | "request">("reply");
  const text = useMemo(() => JSON.stringify(side === "reply" ? run.response : run.requestBody, null, 2) ?? "", [run, side]);
  return (
    <div className="json">
      <div className="json-bar">
        <div className="segmented" role="tablist" aria-label="Which JSON">
          <button type="button" role="tab" aria-selected={side === "reply"} onClick={() => setSide("reply")}>
            Reply
          </button>
          <button type="button" role="tab" aria-selected={side === "request"} onClick={() => setSide("request")}>
            Request
          </button>
        </div>
        <button type="button" className="btn btn-quiet btn-small" onClick={() => void copyText(text)}>
          <Icon name="copy" size={14} />
          Copy
        </button>
        <span className="hint">{result.path}</span>
      </div>
      <pre className="code-block">{text.length > JSON_LIMIT ? `${text.slice(0, JSON_LIMIT)}\n… ${formatBytes(text.length - JSON_LIMIT)} more; export the JSON to see all of it.` : text}</pre>
    </div>
  );
}

function ExportMenu({ result, table }: { result: ResultRecord; table: TableData | null }) {
  const [open, setOpen] = useState(false);
  const tool = TOOL_BY_ID[result.tool];
  const base = `netweevil-${result.tool}-${timestampSlug()}`;
  const hasFeatures = result.features.features.length > 0;
  const item = (label: string, action: () => void | Promise<void>, disabled = false) => (
    <button
      type="button"
      role="menuitem"
      disabled={disabled}
      onClick={() => {
        setOpen(false);
        void action();
      }}
    >
      {label}
    </button>
  );
  return (
    <div className="menu-anchor" onBlur={(event) => !event.currentTarget.contains(event.relatedTarget) && setOpen(false)}>
      <button type="button" className="btn btn-small" aria-label="Export the result" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon name="download" size={14} />
        <span className="export-label">Export</span>
      </button>
      {open && (
        <div className="menu" role="menu">
          {result.file && item("Full result (CSV file)", () => downloadStored(result.file!.name))}
          {item("Map layers (GeoJSON)", () => downloadJson(`${base}.geojson`, mapGeojson()), !hasFeatures)}
          {tool.supportsGeojson &&
            tool.method === "POST" &&
            !result.file &&
            item("Result as GeoJSON, as the API returns it", async () => {
              const text = await engineGeojson();
              if (text) downloadText(`${base}-api.geojson`, text, "application/geo+json");
            })}
          {item("Table (CSV)", () => { if (table) downloadText(`${base}.csv`, toCsv(table), "text/csv"); }, !table)}
          {canExportTable(result) &&
            (["gpkg", "parquet", "csv"] as const).map((extension) =>
              item(`Result table (${extension === "gpkg" ? "GeoPackage" : extension === "parquet" ? "Parquet" : "CSV"})`, async () => {
                const name = await exportTable(extension, base).catch((error) => failed(error));
                if (name) await downloadStored(name);
              }),
            )}
          {canExportArrow(result) &&
            !result.file &&
            (["parquet", "arrow", "csv"] as const).map((format) =>
              item(`${result.tool === "route" || result.tool === "directions" ? "Routes" : result.tool === "matrix" ? "All cells" : "All rows"} (${format === "parquet" ? "Parquet" : format === "arrow" ? "Arrow stream" : "CSV from the table endpoint"})`, async () => {
                try {
                  const bytes = await arrowTable(format);
                  if (bytes) downloadBytes(`${base}-table.${format}`, bytes);
                  else failed(new Error("the request of this result has no points to tabulate"));
                } catch (error) {
                  failed(error);
                }
              }),
            )}
          {result.tool === "vrp" &&
            !result.error &&
            (
              [
                ["vroom", "Plan (VROOM JSON)", "json", "application/json"],
                ["csv", "Stops (CSV)", "csv", "text/csv"],
                ["geojson", "Plan (GeoJSON)", "geojson", "application/geo+json"],
                ["sol", "Solution (.sol)", "sol", "text/plain"],
              ] as [PlanFormat, string, string, string][]
            ).map(([format, label, extension, mime]) =>
              item(label, async () => {
                try {
                  const text = await planExport(format);
                  if (text !== null) downloadText(`${base}${format === "vroom" ? "-vroom" : format === "csv" ? "-stops" : ""}.${extension}`, text, mime);
                  else failed(new Error("run the plan again; it is no longer in memory"));
                } catch (error) {
                  failed(error);
                }
              }),
            )}
          {canReport(result) &&
            item("Run report (HTML)", async () => {
              const report = await runReport().catch((error) => failed(error));
              if (report) downloadText(`${report.run_id}.html`, report.html, "text/html");
            })}
          {canReport(result) &&
            item("Run report (Markdown)", async () => {
              const report = await runReport().catch((error) => failed(error));
              if (report) downloadText(`${report.run_id}.md`, report.markdown, "text/markdown");
            })}
          {item("Reply (JSON)", () => downloadJson(`${base}.json`, exportResponse(result)))}
          {item("Request (JSON)", () => downloadJson(`${base}-request.json`, exportRequest(result)))}
        </div>
      )}
    </div>
  );
}

function SimulationBar() {
  const view = useStore((s) => s.simulation);
  if (!view.frameCount) return null;
  return (
    <div className="sim-bar">
      <button type="button" className="icon-btn" aria-label={view.playing ? "Pause" : "Play"} onClick={() => playSimulation(!view.playing)}>
        <Icon name={view.playing ? "pause" : "play"} />
      </button>
      <input type="range" min={0} max={view.frameCount - 1} value={view.frameIndex} aria-label="Simulation time" onChange={(event) => showSimulationFrame(Number(event.target.value))} />
      <span className="sim-time">{fmtDuration(view.timeS)}</span>
    </div>
  );
}

function Problem({ result }: { result: ResultRecord }) {
  const problem = result.problem;
  return (
    <div className="problem" role="alert">
      <p className="problem-title">{problem?.title ?? result.error}</p>
      {problem && problem.remedies.length > 0 && (
        <ul className="remedies">
          {problem.remedies.map((remedy) => (
            <li key={remedy}>{remedy}</li>
          ))}
        </ul>
      )}
      {problem?.detail && (
        <details>
          <summary>Detail</summary>
          <pre className="code-block">{problem.detail}</pre>
        </details>
      )}
    </div>
  );
}

export function ResultsPanel() {
  const result = useStore((s) => s.result);
  const open = useStore((s) => s.resultsOpen);
  const tab = useStore((s) => s.resultsTab);
  const selectedRun = useStore((s) => s.selectedRun);
  const [table, setTable] = useState<TableData | null>(null);
  if (!result) return null;
  if (result.underWay) return <SimulationRun />;
  const tool = TOOL_BY_ID[result.tool];
  const run = result.runs[selectedRun ?? 0] ?? result.runs[0];
  const failed = !run || (!!result.error && !result.runs.some((entry) => !entry.error));
  const hasSteps = !!run && stepsOf(run).length > 0;
  const tabs = (hasSteps ? ["steps", "summary", "table", "json"] : ["summary", "table", "json"]) as ("steps" | "summary" | "table" | "json")[];
  const labels = { steps: "Directions", summary: "Summary", table: "Table", json: "JSON" };
  const current = tabs.includes(tab) ? tab : "summary";
  const engineMs = result.runs.reduce((sum, entry) => sum + entry.engineMs, 0);
  return (
    <section className={`results${open ? "" : " results-closed"}`} aria-label="Result">
      <header className="results-head">
        <button type="button" className="results-title" aria-expanded={open} onClick={() => setState({ resultsOpen: !open })}>
          <Icon name={open ? "chevron-down" : "chevron-up"} size={14} />
          <span>{tool.label}</span>
        </button>
        {!failed && (
          <span className="meta results-timing" title="Time inside the engine, and from pressing Run to the result">
            {fmtMs(engineMs)} computing · {fmtMs(result.wallMs)} in all
          </span>
        )}
        {failed && <span className="state state-error">Failed</span>}
        <span className="spacer" />
        {open && !failed && (
          <div className="tabs" role="tablist" aria-label="Result views">
            {tabs.map((entry) => (
              <button key={entry} type="button" role="tab" aria-selected={current === entry} onClick={() => setState({ resultsTab: entry })}>
                {labels[entry]}
              </button>
            ))}
          </div>
        )}
        {!failed && result.features.features.length > 0 && (
          <button type="button" className="icon-btn results-fit" aria-label="Zoom the map to the result" title="Zoom to the result" onClick={() => requestFit(selectedRun)}>
            <Icon name="fit" />
          </button>
        )}
        {!failed && <ExportMenu result={result} table={current === "table" ? table : firstTable(run, tool.tableKey)} />}
        <button type="button" className="icon-btn" aria-label="Remove the result" title="Remove the result" onClick={clearMap}>
          <Icon name="close" />
        </button>
      </header>
      {open && result.tool === "simulation" && !failed && <SimulationBar />}
      {open && (
        <div className={`results-body${!failed && current === "table" ? " results-body-table" : ""}`}>
          {failed ? (
            <Problem result={result} />
          ) : current === "summary" ? (
            <SummaryTab result={result} run={run} />
          ) : current === "table" ? (
            <TableTab run={run} preferred={tool.tableKey} onTable={setTable} />
          ) : current === "steps" ? (
            <StepsTab run={run} />
          ) : (
            <JsonTab result={result} run={run} />
          )}
        </div>
      )}
    </section>
  );
}

function firstTable(run: RunRecord | undefined, preferred?: string): TableData | null {
  if (!run) return null;
  const tables = findTables(run.response);
  const pick = tables.find((entry) => entry.key === preferred) ?? tables[0];
  return pick ? toTable(pick.rows) : null;
}
