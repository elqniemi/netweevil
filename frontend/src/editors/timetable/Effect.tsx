/**
 * What an edit does: vehicles and vehicle kilometres (`apply/fleet`), and
 * one journey routed with and without the edit, side by side.
 */

import { useEffect, useState } from "react";
import { setEditLayer } from "../../state/mapEdit";
import type { TimetableHost } from "./host";
import type { EditUse, FleetFigures, FleetReport } from "./model";

type FeedPart = Record<string, unknown>;

const FIGURES: { key: keyof FleetFigures; label: string; digits: number }[] = [
  { key: "vehicle_count", label: "Vehicles", digits: 0 },
  { key: "trips_at_peak", label: "Trips at the peak", digits: 0 },
  { key: "trip_count", label: "Trips", digits: 0 },
  { key: "vehicle_km", label: "Vehicle km", digits: 0 },
  { key: "empty_km", label: "Empty km", digits: 0 },
  { key: "vehicle_hours", label: "Vehicle hours", digits: 1 },
];

const fmt = (value: number, digits = 0) => value.toLocaleString("en-GB", { maximumFractionDigits: digits, minimumFractionDigits: digits });
const delta = (after: number, before: number, digits = 0) => {
  const change = after - before;
  if (Math.abs(change) < 10 ** -digits / 2) return "";
  return `${change > 0 ? "+" : "−"}${fmt(Math.abs(change), digits)}`;
};

export function FleetView({ host, feeds, edits, label }: { host: TimetableHost; feeds: FeedPart; edits: EditUse[]; label: string }) {
  const [date, setDate] = useState("");
  const [layover, setLayover] = useState("");
  const [all, setAll] = useState(false);
  const [report, setReport] = useState<FleetReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const run = async () => {
    setBusy(true);
    setError(null);
    try {
      const body: Record<string, unknown> = { ...feeds, edits };
      if (date) body.date = date;
      if (layover) body.layover_s = Number(layover);
      if (all) body.all_routes = true;
      setReport(await host.call<FleetReport>("POST", "/v1/transit-edits/apply/fleet", body));
    } catch (cause) {
      setError((cause as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const routes = report ? [...report.routes].sort((a, b) => Math.abs(b.after.vehicle_km - b.before.vehicle_km) - Math.abs(a.after.vehicle_km - a.before.vehicle_km)).slice(0, 20) : [];
  return (
    <section className="tt-effect">
      <h3>Vehicles of {label}</h3>
      <div className="tt-bar">
        <label className="tt-field">
          Day <input className="tt-input tt-date" placeholder="busiest" value={date} onChange={(event) => setDate(event.target.value)} aria-label="Day of the fleet" />
        </label>
        <label className="tt-field">
          Layover <input className="tt-input tt-num" placeholder="300" value={layover} onChange={(event) => setLayover(event.target.value)} aria-label="Layover seconds" /> s
        </label>
        <label className="tt-check">
          <input type="checkbox" checked={all} onChange={(event) => setAll(event.target.checked)} /> All routes
        </label>
        <button type="button" className="btn btn-small btn-primary" disabled={busy} onClick={() => void run()}>
          {busy ? "Counting…" : report ? "Count again" : "Count vehicles"}
        </button>
      </div>
      {error && <p className="hint tt-error">{error}</p>}
      {report && (
        <>
          <table className="tt-table" aria-label="Fleet">
            <thead>
              <tr>
                <th>{report.date}</th>
                <th>Before</th>
                <th>After</th>
                <th>Change</th>
              </tr>
            </thead>
            <tbody>
              {FIGURES.map((figure) => (
                <tr key={figure.key}>
                  <th>{figure.label}</th>
                  <td>{fmt(report.before[figure.key], figure.digits)}</td>
                  <td>{fmt(report.after[figure.key], figure.digits)}</td>
                  <td>{delta(report.after[figure.key], report.before[figure.key], figure.digits)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {routes.length > 0 && (
            <table className="tt-table" aria-label="Fleet by route">
              <thead>
                <tr>
                  <th>Route</th>
                  <th>Vehicles</th>
                  <th>Trips</th>
                  <th>Vehicle km</th>
                </tr>
              </thead>
              <tbody>
                {routes.map((route) => (
                  <tr key={`${route.feed_id}:${route.route_id}`}>
                    <th title={`${route.route_id} ${route.long_name}`}>{route.short_name || route.route_id}</th>
                    <td>
                      {fmt(route.before.vehicle_count)} → {fmt(route.after.vehicle_count)}
                    </td>
                    <td>
                      {fmt(route.before.trip_count)} → {fmt(route.after.trip_count)}
                    </td>
                    <td>
                      {fmt(route.before.vehicle_km)} → {fmt(route.after.vehicle_km)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {report.days.length > 1 && (
            <p className="hint">
              Vehicles by day: {report.days.map((day) => `${day.date.slice(5)} ${fmt(day.before.vehicle_count)}→${fmt(day.after.vehicle_count)}`).join(", ")}
            </p>
          )}
        </>
      )}
    </section>
  );
}

interface Leg {
  leg_type: string;
  from_name: string;
  to_name: string;
  departure_s: number;
  arrival_s: number;
  mode?: string;
  street_mode?: string;
  route_short_name?: string;
  route_id?: string;
  headsign?: string;
  geometry?: number[][];
}

interface RouteResult {
  outcome: string;
  summary: { departure_s: number; arrival_s: number | null; total_travel_time_s: number | null; boarding_count: number; wait_time_s: number; transit_time_s: number };
  legs: Leg[];
  diagnostics?: string[];
}

const clock = (seconds: number) => {
  const day = ((seconds % 86400) + 86400) % 86400;
  return `${String(Math.floor(day / 3600)).padStart(2, "0")}:${String(Math.floor((day % 3600) / 60)).padStart(2, "0")}`;
};
const minutes = (seconds: number | null) => (seconds === null ? "–" : `${Math.round(seconds / 60)} min`);

function legText(leg: Leg): string {
  if (leg.leg_type === "transit") return `${leg.mode ?? "transit"} ${leg.route_short_name || leg.route_id || ""}${leg.headsign ? ` to ${leg.headsign}` : ""}`;
  return `${leg.street_mode ?? "walk"} ${leg.leg_type}`;
}

function lineOf(result: RouteResult | null): [number, number][] {
  return (result?.legs ?? []).flatMap((leg) => (leg.geometry ?? []).map((point) => [point[0], point[1]] as [number, number]));
}

export function CompareRoute({ host, feeds, edits, scope, color }: { host: TimetableHost; feeds: FeedPart; edits: EditUse[]; scope: string; color: string }) {
  const ends = host.routeEnds();
  const [when, setWhen] = useState(() => host.departure() ?? "");
  const [results, setResults] = useState<{ before: RouteResult | null; after: RouteResult | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const layerId = `${scope}:compare`;
  useEffect(() => {
    if (!results) return;
    const lines = [
      { coordinates: lineOf(results.before), color: "#8a8f98", width: 5 },
      { coordinates: lineOf(results.after), color, width: 3 },
    ].filter((line) => line.coordinates.length > 1);
    setEditLayer(layerId, { color: "fixed", points: [], lines });
  }, [results, layerId, color]);
  useEffect(() => () => setEditLayer(layerId, null), [layerId]);
  const run = async () => {
    if (!ends) return;
    setBusy(true);
    setError(null);
    try {
      const request = {
        route_id: "edit_compare",
        origin: { id: "origin", lon: ends.origin[0], lat: ends.origin[1] },
        destination: { id: "destination", lon: ends.destination[0], lat: ends.destination[1] },
        time: { datetime: when, search_window_s: 3600 },
        returns: { include_geometry: true, include_stops: false },
      };
      const route = (withEdits: boolean) => host.call<{ result: RouteResult }>("POST", "/v1/transit-route", { ...feeds, ...(withEdits ? { edits } : {}), request }).then((reply) => reply.result);
      const [before, after] = await Promise.all([route(false), route(true)]);
      setResults({ before, after });
    } catch (cause) {
      setError((cause as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="tt-effect">
      <h3>A journey with and without the edit</h3>
      {!ends ? (
        <p className="hint">Place a start and an end in the transit route tool; the journey between them is compared here.</p>
      ) : (
        <div className="tt-bar">
          <label className="tt-field">
            Leaving <input className="tt-input tt-datetime" value={when} placeholder="2027-01-05T08:00:00+01:00" onChange={(event) => setWhen(event.target.value)} aria-label="Departure time" />
          </label>
          <button type="button" className="btn btn-small btn-primary" disabled={busy || !when} onClick={() => void run()}>
            {busy ? "Routing…" : "Route both"}
          </button>
        </div>
      )}
      {error && <p className="hint tt-error">{error}</p>}
      {results && (
        <div className="tt-compare">
          {(["before", "after"] as const).map((side) => {
            const result = results[side];
            const reached = result && result.outcome !== "unreachable";
            return (
              <div key={side} className={`tt-compare-side tt-${side}`}>
                <h4>{side === "before" ? "Without the edit" : "With the edit"}</h4>
                {!reached ? (
                  <p className="hint">No journey{result?.diagnostics?.length ? `: ${result.diagnostics.join(" ")}` : " in the hour after the departure time."}</p>
                ) : (
                  <>
                    <p className="tt-big">
                      {minutes(result.summary.total_travel_time_s)} · {Math.max(0, result.summary.boarding_count - 1)} {result.summary.boarding_count - 1 === 1 ? "transfer" : "transfers"}
                    </p>
                    <p className="hint">
                      {clock(result.summary.departure_s)} → {result.summary.arrival_s !== null ? clock(result.summary.arrival_s) : "–"}, waiting {minutes(result.summary.wait_time_s)}
                    </p>
                    <ol className="tt-legs">
                      {result.legs.map((leg, index) => (
                        <li key={index} className={leg.leg_type === "transit" ? "tt-ride" : undefined}>
                          <span>{clock(leg.departure_s)}</span> {legText(leg)}
                          <em>
                            {leg.from_name} → {leg.to_name}
                          </em>
                        </li>
                      ))}
                    </ol>
                  </>
                )}
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}
