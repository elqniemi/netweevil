/**
 * One route with the edited profile next to the same route with another
 * one, so that the effect of a change is seen before it is saved. Both
 * profiles go into the request as documents; nothing is stored.
 */

import { useEffect, useMemo, useRef, useState } from "react";
import { clickTarget, releaseClickTarget, setClickTarget, setEditLayer, useMapEdit } from "../../state/mapEdit";
import { Icon } from "../../ui/icons";
import { isObj, round6 } from "../schema";
import type { ProfileHost, ProfileTemplate } from "./host";
import type { EngineIssue } from "./model";

type Position = [number, number];

export interface CheckReply {
  valid: boolean;
  issues: EngineIssue[];
  document: unknown;
  dataset: { dataset_id: string; attributes: string[] } | null;
}

export function checkProfile(host: ProfileHost, yaml: string): Promise<CheckReply> {
  return host.call<CheckReply>("POST", "/v1/workspace/profile-check", { yaml });
}

/** The text of a profile file. */
export async function readProfileFile(host: ProfileHost, file: { source: string; file_name: string }): Promise<string> {
  const name = file.source === "examples" ? `examples/${file.file_name}` : file.file_name;
  return (await host.call<{ yaml: string }>("GET", `/v1/workspace/profiles/${encodeURIComponent(name)}`)).yaml;
}

interface Outcome {
  timeS: number;
  distanceM: number;
  line: Position[];
}

interface Comparison {
  edited: Outcome | string;
  base: Outcome | string;
  baseLabel: string;
  /** What was compared, to tell when it is out of date. */
  key: string;
}

/** Colours of the two routes on the map and in the table. */
const EDITED = "#d9480f";
const BASE = "#3b7ddd";
const LAYER = "profile-check";

/** The points stay while the app is open, whichever profile is edited. */
let kept: { a: Position | null; b: Position | null } = { a: null, b: null };

function readRoute(reply: unknown): Outcome | string {
  const result = isObj(reply) && isObj(reply.result) ? reply.result : null;
  const summary = result && isObj(result.summary) ? result.summary : null;
  const geometry = result && isObj(result.geometry) ? result.geometry : null;
  if (!summary || typeof summary.total_travel_time_s !== "number" || typeof summary.total_distance_m !== "number") return "No route was found.";
  const coordinates = geometry && Array.isArray(geometry.coordinates) ? geometry.coordinates : result && Array.isArray(result.geometry) ? result.geometry : [];
  const line = (coordinates as unknown[]).flatMap((point): Position[] => (Array.isArray(point) ? [[Number(point[0]), Number(point[1])]] : isObj(point) ? [[Number(point.lon), Number(point.lat)]] : []));
  return { timeS: summary.total_travel_time_s, distanceM: summary.total_distance_m, line };
}

async function route(host: ProfileHost, yaml: string, a: Position, b: Position): Promise<Outcome | string> {
  try {
    const check = await checkProfile(host, yaml);
    const broken = check.issues.find((issue) => issue.severity === "error");
    if (broken || !check.document) return `The profile has a problem: ${broken?.message ?? "it does not parse"}`;
    const point = (id: string, [lon, lat]: Position) => ({ id, lon, lat });
    return readRoute(
      await host.call("POST", "/v1/route", {
        profile: check.document,
        request: { route_id: "profile_check", origin: point("start", a), destination: point("end", b), snap: { max_distance_m: 1000 }, returns: { geometry: "full" } },
      }),
    );
  } catch (cause) {
    return (cause as Error).message;
  }
}

export function formatTime(seconds: number): string {
  const total = Math.round(Math.abs(seconds));
  if (total < 60) return `${total} s`;
  const minutes = Math.floor(total / 60);
  if (minutes < 60) return total % 60 ? `${minutes} min ${total % 60} s` : `${minutes} min`;
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

export function formatDistance(metres: number): string {
  const value = Math.abs(metres);
  return value < 1000 ? `${Math.round(value)} m` : `${(value / 1000).toFixed(value < 10_000 ? 2 : 1)} km`;
}

/** The difference in words: "2 min 10 s faster and 340 m longer". */
export function describeDifference(edited: Outcome, base: Outcome): string {
  const time = edited.timeS - base.timeS;
  const distance = edited.distanceM - base.distanceM;
  const sameLine = JSON.stringify(edited.line) === JSON.stringify(base.line);
  const parts: string[] = [];
  if (Math.abs(time) >= 0.5) parts.push(`${formatTime(time)} ${time < 0 ? "faster" : "slower"}`);
  if (Math.abs(distance) >= 0.5) parts.push(`${formatDistance(distance)} ${distance < 0 ? "shorter" : "longer"}`);
  if (!parts.length) return sameLine ? "The same route and the same time." : "Another route with the same time and distance.";
  return `The edited profile is ${parts.join(" and ")}${sameLine ? ", on the same route" : ""}.`;
}

export function QuickCheck({ host, text, blocked, start, templates }: { host: ProfileHost; text: string; blocked: string | null; start: { label: string; text: string } | null; templates: ProfileTemplate[] }) {
  useMapEdit();
  const [points, setPointsState] = useState(() => {
    if (!kept.a && !kept.b) {
      const ends = host.routeEnds();
      if (ends) kept = { a: ends.origin, b: ends.destination };
    }
    return kept;
  });
  const setPoints = (next: typeof kept) => {
    kept = next;
    setPointsState(next);
  };
  const [against, setAgainst] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<Comparison | null>(null);
  const run = useRef(0);

  const choices = useMemo(
    () => [
      ...(start ? [{ value: "start", label: `${start.label} (where this one started)` }] : []),
      ...host.files.filter((file) => !file.error).map((file) => ({ value: `file:${file.path}`, label: `${file.label ?? file.profile_id}${file.source === "examples" ? " (example)" : ""}` })),
      ...templates.map((template) => ({ value: `template:${template.template_id}`, label: `${template.label} template` })),
    ],
    [start, host.files, templates],
  );
  const chosen = choices.find((choice) => choice.value === against) ?? choices[0];
  const key = JSON.stringify([text, chosen?.value, points]);
  const stale = result !== null && result.key !== key;

  const baseText = async (): Promise<string> => {
    if (chosen.value === "start") return start!.text;
    if (chosen.value.startsWith("template:")) return templates.find((template) => `template:${template.template_id}` === chosen.value)!.yaml;
    return readProfileFile(host, host.files.find((file) => `file:${file.path}` === chosen.value)!);
  };
  const compare = async () => {
    if (!points.a || !points.b || !chosen) return;
    const mine = ++run.current;
    setBusy(true);
    const base = await baseText().then(
      (yaml) => route(host, yaml, points.a!, points.b!),
      (cause: Error) => cause.message,
    );
    const edited = await route(host, text, points.a, points.b);
    if (mine !== run.current) return;
    setResult({ edited, base, baseLabel: chosen.label, key });
    setBusy(false);
  };

  // Placing the second point on the map starts the comparison.
  const live = useRef({ points, compare, ready: false });
  live.current = { points, compare, ready: !blocked && !!host.dataset };
  const [wanted, setWanted] = useState(0);
  useEffect(() => {
    if (wanted && live.current.ready) void live.current.compare();
  }, [wanted]);

  useEffect(() => {
    const shown = [points.a, points.b].flatMap((point, index) => (point ? [{ lon: point[0], lat: point[1], label: index === 0 ? "A" : "B" }] : []));
    const lines = result ? [{ outcome: result.base, color: BASE, width: 8 }, { outcome: result.edited, color: EDITED, width: 3.5 }].flatMap(({ outcome, color, width }) => (typeof outcome !== "string" && outcome.line.length > 1 ? [{ coordinates: outcome.line, color, width }] : [])) : [];
    setEditLayer(LAYER, {
      color: "fixed",
      points: shown,
      lines,
      move: (index, lon, lat) => {
        const { a, b } = live.current.points;
        const moved: Position = [round6(lon), round6(lat)];
        setPoints(a && index === 0 ? { a: moved, b } : { a, b: moved });
      },
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [points, result]);
  useEffect(
    () => () => {
      setEditLayer(LAYER, null);
      releaseClickTarget(LAYER);
    },
    [],
  );

  const placing = clickTarget()?.id === LAYER;
  const place = () => {
    if (placing) return releaseClickTarget(LAYER);
    let first: Position | null = null;
    setClickTarget({
      id: LAYER,
      instruction: "Click the start of the test route, then its end.",
      click: (lon, lat) => {
        const at: Position = [round6(lon), round6(lat)];
        if (!first) {
          first = at;
          setPoints({ a: at, b: null });
          return;
        }
        setPoints({ a: first, b: at });
        releaseClickTarget(LAYER);
        setWanted((count) => count + 1);
      },
    });
  };

  const row = (label: string, color: string, outcome: Outcome | string) => (
    <tr>
      <td>
        <span className="pc-swatch" style={{ background: color }} />
        {label}
      </td>
      {typeof outcome === "string" ? (
        <td colSpan={2} className="pc-problem">
          {outcome}
        </td>
      ) : (
        <>
          <td className="pc-number">{formatTime(outcome.timeS)}</td>
          <td className="pc-number">{formatDistance(outcome.distanceM)}</td>
        </>
      )}
    </tr>
  );

  return (
    <section className="pc-check" aria-label="Try a route">
      <div className="pc-check-head">
        <h3>Try a route</h3>
        <span className="spacer" />
        {host.dataset && (
          <button type="button" className="btn btn-quiet btn-small" aria-pressed={placing} onClick={place}>
            <Icon name="pin" size={14} />
            {placing ? "Cancel" : points.a && points.b ? "Move the points" : "Place start and end"}
          </button>
        )}
      </div>
      {!host.dataset ? (
        <p className="hint">Load a street network to see what a change does to a route.</p>
      ) : (
        <>
          <div className="pc-check-row">
            <label className="field">
              <span>Compare with</span>
              <select value={chosen?.value ?? ""} onChange={(event) => setAgainst(event.target.value)}>
                {choices.map((choice) => (
                  <option key={choice.value} value={choice.value}>
                    {choice.label}
                  </option>
                ))}
              </select>
            </label>
            <button type="button" className="btn" disabled={busy || !!blocked || !points.a || !points.b || !chosen} title={blocked ?? (points.a && points.b ? undefined : "Place the start and the end on the map first")} onClick={() => void compare()}>
              {busy ? "Routing" : "Compare routes"}
            </button>
          </div>
          {result && (
            <div className={stale ? "pc-result pc-stale" : "pc-result"} role="status">
              <table>
                <thead>
                  <tr>
                    <th>Profile</th>
                    <th className="pc-number">Time</th>
                    <th className="pc-number">Distance</th>
                  </tr>
                </thead>
                <tbody>
                  {row("Edited", EDITED, result.edited)}
                  {row(result.baseLabel, BASE, result.base)}
                </tbody>
              </table>
              <p>{stale ? "Changed since this comparison. Compare again for the current values." : typeof result.edited !== "string" && typeof result.base !== "string" ? describeDifference(result.edited, result.base) : ""}</p>
            </div>
          )}
        </>
      )}
    </section>
  );
}
