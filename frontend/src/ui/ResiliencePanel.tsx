import { useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { bottleneckTable, closedStructureIds, routePoints, type RoutePoint } from "../tools/resilience";
import { closuresCall, onClosuresChanged, reopenAll, setStructureClosed } from "../state/resilience";
import { useStore, type RunRecord } from "../state/store";

function hours(seconds: number): string {
  const minutes = Math.round(seconds / 60);
  return minutes >= 60 ? `${Math.floor(minutes / 60)} h ${String(minutes % 60).padStart(2, "0")} min` : `${minutes} min`;
}

function percent(value: number | null): string {
  return value === null ? "" : `${(value * 100).toFixed(value >= 0.995 ? 0 : 1)} %`;
}

/** Travel time against certainty of the routes: one dot for each route. */
export function TradeoffChart({ routes }: { routes: RoutePoint[] }) {
  const scored = routes.filter((route) => route.certainty !== null);
  if (scored.length < 2) return null;
  const times = scored.map((route) => route.travelTimeS);
  const [minTime, maxTime] = [Math.min(...times), Math.max(...times)];
  const span = maxTime - minTime || 1;
  const [width, height, pad] = [260, 120, 22];
  const x = (time: number) => pad + ((time - minTime) / span) * (width - 2 * pad);
  const y = (certainty: number) => height - pad - certainty * (height - 2 * pad);
  return (
    <svg className="resilience-chart" viewBox={`0 0 ${width} ${height}`} role="img" aria-label="Travel time and certainty of the routes">
      <line x1={pad} y1={height - pad} x2={width - pad} y2={height - pad} />
      <line x1={pad} y1={pad} x2={pad} y2={height - pad} />
      <text x={pad} y={height - 6}>{hours(minTime)}</text>
      <text x={width - pad} y={height - 6} textAnchor="end">{hours(maxTime)}</text>
      <text x={4} y={pad + 3}>1</text>
      <text x={4} y={height - pad}>0</text>
      {scored.map((route) => (
        <circle key={`${route.pairId}-${route.rank}`} cx={x(route.travelTimeS)} cy={y(route.certainty ?? 0)} r={route.rank === 0 ? 5 : 4} className={route.rank === 0 ? "is-best" : undefined}>
          <title>{`${route.role}: ${hours(route.travelTimeS)}, certainty ${percent(route.certainty)}`}</title>
        </circle>
      ))}
    </svg>
  );
}

/**
 * The bottlenecks of a sweep: the routes with time and certainty, the
 * structures by extra time with a button that closes or reopens each, and
 * the current closures of the API.
 */
export function ResiliencePanel({ run }: { run: RunRecord }) {
  const apiBase = useStore((s) => s.apiBase);
  const queryClient = useQueryClient();
  const current = useQuery({ queryKey: ["resilience-closures", apiBase], queryFn: () => closuresCall<unknown>() });
  useEffect(() => onClosuresChanged(() => void queryClient.invalidateQueries({ queryKey: ["resilience-closures"] })), [queryClient]);
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const rows = useMemo(() => bottleneckTable(run.response, 60), [run.response]);
  const routes = useMemo(() => routePoints(run.response), [run.response]);
  const closed = closedStructureIds(current.data);
  const manyPairs = new Set(routes.map((route) => route.pairId)).size > 1;

  const change = async (structureId: string, close: boolean) => {
    setBusy(structureId);
    setMessage(null);
    try {
      await setStructureClosed(structureId, close);
    } catch (error) {
      setMessage((error as Error).message);
    } finally {
      setBusy(null);
    }
  };
  const clear = async () => {
    setBusy("*");
    setMessage(null);
    try {
      await reopenAll();
    } catch (error) {
      setMessage((error as Error).message);
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="resilience-panel">
      <h4>Routes</h4>
      <table className="resilience-table">
        <thead>
          <tr>
            {manyPairs && <th>Pair</th>}
            <th>Route</th>
            <th>Time</th>
            <th>Distance</th>
            <th>Certainty</th>
            <th>Weakest section</th>
          </tr>
        </thead>
        <tbody>
          {routes.map((route) => (
            <tr key={`${route.pairId}-${route.rank}`}>
              {manyPairs && <td>{route.pairId}</td>}
              <td>{route.rank === 0 ? route.role : `${route.role} ${route.rank}`}</td>
              <td>{hours(route.travelTimeS)}</td>
              <td>{(route.distanceM / 1000).toFixed(0)} km</td>
              <td>{percent(route.certainty)}</td>
              <td>{route.weakest ? `${route.weakest} (${route.lowestScore})` : ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <TradeoffChart routes={routes} />

      <h4>Closed now</h4>
      {closed.length ? (
        <ul className="resilience-closed">
          {closed.map((id) => (
            <li key={id}>
              <span>{id}</span>
              <button type="button" disabled={busy !== null} onClick={() => void change(id, false)}>Reopen</button>
            </li>
          ))}
          <li>
            <button type="button" disabled={busy !== null} onClick={() => void clear()}>Reopen every road</button>
          </li>
        </ul>
      ) : (
        <p className="hint-text">No structure is closed. Click a structure on the map, or use Close in the table.</p>
      )}
      {message && <p className="hint-text">{message}</p>}

      <h4>Bottlenecks by extra time</h4>
      {rows.length ? (
        <table className="resilience-table">
          <thead>
            <tr>
              {manyPairs && <th>Pair</th>}
              <th>Structure</th>
              <th>Length</th>
              <th>Extra time</th>
              <th>Extra distance</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={`${row.pairId}-${row.structureId}`} title={row.structureId}>
                {manyPairs && <td>{row.pairId}</td>}
                <td>{row.label}</td>
                <td>{Math.round(row.lengthM)} m</td>
                <td>{row.extraTimeS === null ? "no route" : `+${hours(row.extraTimeS)}`}</td>
                <td>{row.extraDistanceM === null ? "" : `${(row.extraDistanceM / 1000).toFixed(1)} km`}</td>
                <td>
                  <button type="button" disabled={busy !== null} onClick={() => void change(row.structureId, true)}>
                    {busy === row.structureId ? "…" : "Close"}
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <p className="hint-text">No structure of the routes changes the best route when it is closed.</p>
      )}
    </div>
  );
}
