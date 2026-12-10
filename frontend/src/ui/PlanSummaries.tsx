import { useMemo } from "react";
import type { TableData } from "../geo/export";
import { PALETTE, ordinalColor } from "../geo/features";
import { requestFit, setState, useStore, type RunRecord } from "../state/store";
import { DataTable } from "./DataTable";
import { niceTicks } from "./RouteExtras";
import { fmtDistance, fmtDuration, fmtMs, fmtNumber } from "./format";

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function resultOf(run: RunRecord): Record<string, unknown> | null {
  const root = isObject(run.response) ? run.response : null;
  if (!root) return null;
  return isObject(root.result) ? root.result : root;
}

function rowsOf(value: unknown): Record<string, unknown>[] {
  return Array.isArray(value) ? value.filter(isObject) : [];
}

const numberOr = (value: unknown, fallback = 0) => (typeof value === "number" && Number.isFinite(value) ? value : fallback);

/** A load is one number for each capacity dimension; one dimension stays a number so that the column sorts. */
function load(value: unknown): number | string | null {
  if (!Array.isArray(value) || value.length === 0) return null;
  return value.length === 1 && typeof value[0] === "number" ? value[0] : value.join(" / ");
}

type Figure = [label: string, value: string];

function Figures({ figures }: { figures: Figure[] }) {
  return (
    <dl className="kv kv-figures">
      {figures.map(([label, value]) => (
        <div key={label} className={value.length > 28 ? "is-text" : undefined}>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Selects one part of the result (a vehicle route, a site) on the map; a second click clears it. */
function usePartSelection(run: RunRecord) {
  const selected = useStore((s) => s.selectedPart);
  // Swatches use the map's colours, which follow the basemap tone.
  useStore((s) => s.mapTone);
  const select = (part: number) => {
    const next = selected === part ? null : part;
    setState({ selectedPart: next });
    if (next !== null && run.features.features.some((f) => f.properties._part === next)) requestFit(null, next);
  };
  return { selected, select };
}

// --- Vehicle routing ---

/** Routes, unassigned jobs and search figures of a `/v1/vrp` result. */
export function VrpSummary({ run }: { run: RunRecord }) {
  const result = resultOf(run);
  const { selected, select } = usePartSelection(run);
  const routes = useMemo(() => rowsOf(result?.routes), [result]);
  const unassigned = useMemo(() => rowsOf(result?.unassigned), [result]);
  const routeTable = useMemo<TableData>(() => {
    const priced = routes.some((r) => typeof r.money === "number");
    const picks = routes.some((r) => Array.isArray(r.pickup) && r.pickup.some((v) => v !== 0));
    const overtime = routes.some((r) => numberOr(r.overtime_s) > 0);
    const columns = ["route", "vehicle", "stops", "delivered", ...(picks ? ["picked_up"] : []), "distance_m", "duration_s", ...(overtime ? ["overtime_s"] : []), ...(priced ? ["money"] : [])];
    const rows = routes.map((r, i) => ({
      route: i + 1,
      vehicle: r.vehicle ?? r.vehicle_type ?? "",
      // The start and the end at the depot are not stops of the round.
      stops: rowsOf(r.stops).filter((s) => !["start", "end", "reload", "break"].includes(String(s.type))).length,
      delivered: load(r.delivery),
      picked_up: load(r.pickup),
      distance_m: r.distance_m,
      duration_s: r.duration_s,
      overtime_s: r.overtime_s,
      money: r.money,
    }));
    return { columns, rows };
  }, [routes]);
  const unassignedTable = useMemo<TableData>(
    () => ({ columns: ["id", "type", "reason"], rows: unassigned.map((u) => ({ id: u.id ?? u.index, type: u.type, reason: String(u.reason ?? "").replace(/_/g, " ") })) }),
    [unassigned],
  );
  if (!result || !isObject(result.summary)) return null;
  const summary = result.summary;
  const stats = isObject(result.stats) ? result.stats : {};
  const timings = isObject(result.timings) ? result.timings : {};
  const objective = isObject(result.objective) ? result.objective : {};
  const warnings = Array.isArray(result.warnings) ? result.warnings.map(String) : [];
  const jobs = numberOr(result.jobs) + numberOr(result.shipments);
  const figures: Figure[] = [
    ["Routes", `${fmtNumber(routes.length)} of ${fmtNumber(numberOr(result.vehicles))} vehicles`],
    ["Jobs assigned", `${fmtNumber(jobs - unassigned.length)} of ${fmtNumber(jobs)}`],
    ["Distance", fmtDistance(numberOr(summary.distance_m))],
    ["Duration", fmtDuration(numberOr(summary.duration_s))],
    ["Driving", fmtDuration(numberOr(summary.travel_time_s))],
    ["Service", fmtDuration(numberOr(summary.service_s))],
  ];
  if (numberOr(summary.waiting_s) > 0) figures.push(["Waiting", fmtDuration(numberOr(summary.waiting_s))]);
  if (numberOr(summary.overtime_s) > 0) figures.push(["Overtime", fmtDuration(numberOr(summary.overtime_s))]);
  if (typeof summary.money === "number") figures.push(["Money", fmtNumber(Math.round(summary.money * 100) / 100)]);
  figures.push(["Objective value", fmtNumber(numberOr(summary.cost))]);
  return (
    <div className="trip-summary">
      <p className="trip-status">
        {unassigned.length === 0 ? <span>All jobs assigned</span> : <span className="pill pill-warn">{unassigned.length} unassigned</span>}
        <span className="muted">
          minimises {String(objective.minimize ?? "cost").replace(/_/g, " ")}
          {result.feasible === false && unassigned.length === 0 ? " · some limits are broken" : ""}
        </span>
      </p>
      <Figures figures={figures} />
      {routes.length > 0 && (
        <>
          <div className="section-title">Routes</div>
          <DataTable table={routeTable} activeRow={selected} onRowClick={select} rowColor={(i) => ordinalColor(i)} />
        </>
      )}
      {unassigned.length > 0 && (
        <>
          <div className="section-title">Unassigned jobs</div>
          <DataTable table={unassignedTable} rowColor={() => PALETTE.crimson} />
        </>
      )}
      {warnings.length > 0 && (
        <ul className="plan-warnings">
          {warnings.map((w) => (
            <li key={w}>{w}</li>
          ))}
        </ul>
      )}
      <details className="service-context">
        <summary>Search</summary>
        <dl className="kv">
          <dt>stopped by</dt>
          <dd>{String(stats.stop_reason ?? "–").replace(/_/g, " ")}</dd>
          <dt>iterations</dt>
          <dd>
            {fmtNumber(numberOr(stats.iterations))} on {fmtNumber(numberOr(stats.threads, 1))} {numberOr(stats.threads, 1) === 1 ? "thread" : "threads"}
          </dd>
          <dt>best plan found after</dt>
          <dd>{typeof stats.best_found_at_s === "number" ? fmtMs(stats.best_found_at_s * 1000) : "–"}</dd>
          <dt>time</dt>
          <dd>
            matrices {fmtMs(numberOr(timings.matrices_ms))} · search {fmtMs(numberOr(timings.solve_ms))} · geometry {fmtMs(numberOr(timings.geometry_ms))}
          </dd>
        </dl>
      </details>
    </div>
  );
}

// --- Location-allocation ---

const W = 340;
const H = 132;
const PAD = { left: 46, right: 10, top: 8, bottom: 22 };

interface CurvePoint {
  x: number;
  y: number;
}

/** A small line chart of a few points: hairline grid, a 2px line and a dot at each point. */
function CurveChart({ points, title, xLabel, format, color }: { points: CurvePoint[]; title: string; xLabel: string; format: (y: number) => string; color: string }) {
  if (points.length < 2) return null;
  const xs = points.map((p) => p.x);
  const ys = points.map((p) => p.y);
  const minX = Math.min(...xs);
  const maxX = Math.max(...xs);
  const yTicks = niceTicks(Math.min(...ys), Math.max(...ys), 3);
  const lo = Math.min(...ys, ...yTicks);
  const hi = Math.max(...ys, ...yTicks);
  const x = (v: number) => PAD.left + ((v - minX) / (maxX - minX || 1)) * (W - PAD.left - PAD.right);
  const y = (v: number) => PAD.top + (1 - (v - lo) / (hi - lo || 1)) * (H - PAD.top - PAD.bottom);
  const line = points.map((p, i) => `${i ? "L" : "M"}${x(p.x).toFixed(1)},${y(p.y).toFixed(1)}`).join("");
  // A few points get a tick each; a dense curve gets clean ticks.
  const xTicks = points.length <= 8 ? xs : niceTicks(minX, maxX, 4);
  return (
    <figure className="elevation-chart">
      <figcaption>{title}</figcaption>
      <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={`${title}, from ${format(points[0].y)} at ${fmtNumber(points[0].x)} to ${format(points[points.length - 1].y)} at ${fmtNumber(points[points.length - 1].x)}`}>
        {yTicks.map((t) => (
          <g key={t}>
            <line x1={PAD.left} x2={W - PAD.right} y1={y(t)} y2={y(t)} className="chart-grid" />
            <text x={PAD.left - 5} y={y(t)} className="chart-tick" textAnchor="end" dominantBaseline="middle">
              {format(t)}
            </text>
          </g>
        ))}
        {xTicks.map((t, i) => (
          <text key={t} x={x(t)} y={H - 6} className="chart-tick" textAnchor={i === 0 ? "start" : i === xTicks.length - 1 ? "end" : "middle"}>
            {i === 0 ? `${fmtNumber(t)} ${xLabel}` : fmtNumber(t)}
          </text>
        ))}
        <path d={line} fill="none" stroke={color} strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" />
        {points.length <= 24 &&
          points.map((p) => (
            <circle key={p.x} cx={x(p.x)} cy={y(p.y)} r={3} fill={color} className="chart-point">
              <title>{`${fmtNumber(p.x)} ${xLabel} · ${format(p.y)}`}</title>
            </circle>
          ))}
      </svg>
    </figure>
  );
}

const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 });
const percent = (share: number) => `${(share * 100).toFixed(share > 0.995 || share < 0.005 ? 0 : 1)} %`;

/** Chosen sites, coverage and the trade-off curve of a `/v1/location-allocation` result. */
export function SitingSummary({ run }: { run: RunRecord }) {
  const result = resultOf(run);
  const { selected, select } = usePartSelection(run);
  const solution = result && isObject(result.solution) ? result.solution : null;
  const facilities = useMemo(() => rowsOf(solution?.facilities), [solution]);
  const sites = useMemo(() => rowsOf(result?.sites), [result]);
  // The map numbers the sites in the order of the GeoJSON; the table follows it.
  const parts = useMemo(() => {
    const byCandidate = new Map<number, number>();
    for (const f of run.features.features) {
      const p = f.properties;
      if (p._kind === "siting_sites" && typeof p.candidate === "number" && typeof p._part === "number") byCandidate.set(p.candidate, p._part);
    }
    return facilities.map((f, i) => byCandidate.get(Number(f.candidate)) ?? i);
  }, [facilities, run.features]);
  const table = useMemo<TableData>(() => {
    const capacitated = facilities.some((f) => typeof f.capacity === "number");
    const columns = ["site", "id", "demand_points", "weight", ...(capacitated ? ["capacity", "used"] : []), "mean_impedance", "max_impedance"];
    const rows = facilities.map((f, i) => ({
      site: parts[i] + 1,
      id: sites.find((s) => s.candidate === f.candidate)?.id ?? f.id ?? f.candidate,
      demand_points: f.demand_count,
      weight: f.weight,
      capacity: f.capacity,
      used: typeof f.utilization === "number" ? percent(f.utilization) : null,
      mean_impedance: f.mean_impedance,
      max_impedance: f.max_impedance,
      required: f.required,
    }));
    return { columns, rows };
  }, [facilities, sites, parts]);
  if (!result || !solution) return null;
  const summary = isObject(solution.summary) ? solution.summary : {};
  const objective = isObject(solution.objective) ? solution.objective : {};
  const total = numberOr(summary.total_weight);
  const share = (key: string): string | null => {
    const value = summary[key];
    return typeof value === "number" ? `${fmtNumber(value)}${total > 0 ? ` (${percent(value / total)})` : ""}` : null;
  };
  const figures: Figure[] = [["Sites chosen", `${fmtNumber(facilities.length)} of ${fmtNumber(numberOr(result.candidate_count))} candidates`]];
  figures.push(["Demand points", fmtNumber(numberOr(result.demand_count))]);
  for (const [label, key] of [
    ["Demand served", "served_weight"],
    ["Demand covered", "covered_weight"],
    ["Demand captured", "captured_weight"],
  ] as const) {
    const text = share(key);
    if (text) figures.push([label, text]);
  }
  if (numberOr(summary.unreachable_weight) > 0) figures.push(["Demand out of reach", share("unreachable_weight")!]);
  if (typeof summary.mean_impedance === "number") figures.push(["Mean impedance", fmtNumber(summary.mean_impedance)]);
  if (typeof summary.max_impedance === "number") figures.push(["Largest impedance", fmtNumber(summary.max_impedance)]);
  if (typeof objective.value === "number") figures.push([`Objective (${String(objective.name ?? "value").replace(/_/g, " ")})`, fmtNumber(objective.value)]);
  if (typeof objective.gap === "number") figures.push(["Gap to the bound", percent(objective.gap)]);
  const curve = rowsOf(solution.curve)
    .map((c) => ({ x: numberOr(c.facilities, NaN), y: numberOr(c.objective, NaN) }))
    .filter((p) => Number.isFinite(p.x) && Number.isFinite(p.y));
  const coverage = rowsOf(summary.coverage_curve)
    .map((c) => ({ x: numberOr(c.impedance, NaN), y: numberOr(c.share, NaN) }))
    .filter((p) => Number.isFinite(p.x) && Number.isFinite(p.y));
  const modes = rowsOf(result.modes);
  const split = rowsOf(summary.mode_split);
  const status = String(solution.status ?? "");
  const unsnapped = modes.reduce((n, m) => n + numberOr(m.unsnapped_demand) + numberOr(m.unsnapped_candidates), 0);
  return (
    <div className="trip-summary">
      <p className="trip-status">
        {status === "optimal" ? <span>Proven optimal</span> : status === "infeasible" ? <span className="pill pill-error">No solution</span> : <span>{status.charAt(0).toUpperCase() + status.slice(1).replace(/_/g, " ")}</span>}
        <span className="muted">
          {String(result.direction ?? "").replace(/_/g, " ")}
          {unsnapped > 0 ? ` · ${fmtNumber(unsnapped)} points off the network` : ""}
        </span>
      </p>
      <Figures figures={figures} />
      {facilities.length > 0 && (
        <>
          <div className="section-title">Chosen sites</div>
          <DataTable table={table} activeRow={selected === null ? null : parts.indexOf(selected)} onRowClick={(i) => select(parts[i])} rowColor={(i) => ordinalColor(parts[i])} />
        </>
      )}
      <CurveChart points={curve} title="Objective by number of sites" xLabel={curve[0]?.x === 1 ? "site" : "sites"} format={(v) => compact.format(v)} color={PALETTE.blue} />
      <CurveChart points={coverage} title="Share of demand within an impedance" xLabel="" format={percent} color={PALETTE.green} />
      {modes.length > 0 && (
        <details className="service-context">
          <summary>Travel modes</summary>
          <dl className="kv">
            {modes.map((m, i) => {
              const part = split.find((s) => s.mode === m.name);
              return (
                <div key={i}>
                  <dt>{String(m.name ?? i + 1)}</dt>
                  <dd>
                    {String(m.profile_id ?? m.network ?? "")} · {fmtNumber(numberOr(m.pairs))} pairs in {fmtMs(numberOr(m.build_ms))}
                    {part && typeof part.share === "number" ? ` · ${percent(part.share)} of the served demand` : ""}
                  </dd>
                </div>
              );
            })}
          </dl>
        </details>
      )}
    </div>
  );
}
