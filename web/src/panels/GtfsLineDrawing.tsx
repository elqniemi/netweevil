/**
 * The lines of a timetable scenario on the map: clicks place stops in
 * order, the way between two stops follows the streets, and stops are
 * dragged, inserted and removed. Every edit goes into the scenario
 * document, which the form beside it shows as well.
 */

import { useEffect, useMemo, useRef, useState } from "react";
import type { FeedStop, GtfsScenario, ScenarioLine } from "../api/types";
import {
  STREET_MODES,
  clearPaths,
  estimateRunTime,
  insertNewStop,
  insertStop,
  lineCoordinates,
  moveStop,
  newLine,
  pathKey,
  removeLine,
  removeStopAt,
  renameStop,
  settlePaths,
  shiftStop,
  type LonLat,
  type PlaceOf,
} from "../geo/transitLines";
import { routeColor } from "../geo/features";
import { engine } from "../state/engine";
import { messageOf } from "../state/extras";
import { setLineView, type LineViewStop } from "../state/lineView";
import { clickTarget, releaseClickTarget, setClickTarget, useMapEdit } from "../state/mapEdit";
import { setState, useStore } from "../state/store";
import { streetPath, streetProfile } from "../state/streetPath";
import { fmtDuration } from "../ui/format";
import { Icon } from "../ui/icons";

const TARGET = "gtfs.lines";
/** Below this zoom the stops of the base timetable are too dense to pick. */
const BASE_STOP_ZOOM = 9.5;

/** Colour of a line on the map: its GTFS colour or an ordinal hue. */
function lineColor(line: ScenarioLine, index: number): string {
  const raw = (line.color ?? "").trim().replace(/^#/, "");
  return /^[0-9a-fA-F]{6}$/.test(raw) ? `#${raw}` : routeColor(index);
}

interface Props {
  scenario: GtfsScenario;
  /** The loaded timetable whose stops a line can call at. */
  feedId: string | null;
  /** Prefix of the form's own map layers, which show the same stops. */
  formScope: string;
  /** Changes the newest document. */
  change: (edit: (scenario: GtfsScenario) => GtfsScenario) => void;
  /** Whether a way along the streets is still being looked for. */
  onPending: (pending: boolean) => void;
}

export function GtfsLineDrawing({ scenario, feedId, formScope, change, onPending }: Props) {
  useMapEdit();
  const profiles = useStore((s) => s.service?.loaded_profiles);
  const selectedProfile = useStore((s) => s.profileId);
  const viewport = useStore((s) => s.viewport);
  const [active, setActive] = useState<number | null>(scenario.lines.length ? 0 : null);
  /** Where the next click puts a stop; at the end when null. */
  const [insertAt, setInsertAt] = useState<number | null>(null);
  /** Lines (by id) that follow the streets, where it was said or seen. */
  const [following, setFollowing] = useState<Record<string, boolean>>({});
  const [chosenProfile, setChosenProfile] = useState<string | null>(null);
  const [baseStops, setBaseStops] = useState<FeedStop[]>([]);
  /** Every stop of the base timetable seen so far: a line can leave the view. */
  const [seen, setSeen] = useState<ReadonlyMap<string, FeedStop>>(new Map());
  const [error, setError] = useState<string | null>(null);
  /** Ways found so far; null where the streets do not join two stops. */
  const [known, setKnown] = useState<ReadonlyMap<string, LonLat[] | null>>(new Map());
  const asking = useRef(false);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const profile = chosenProfile && profiles?.some((entry) => entry.profile_id === chosenProfile) ? chosenProfile : streetProfile(profiles ?? [], selectedProfile);
  const placeOf: PlaceOf = useMemo(() => {
    const own = new Map(scenario.stops.filter((stop) => Number.isFinite(stop.lon) && Number.isFinite(stop.lat)).map((stop) => [stop.stop_id, stop]));
    return (stopId) => own.get(stopId) ?? seen.get(stopId) ?? null;
  }, [scenario.stops, seen]);
  const follows = (line: ScenarioLine) => following[line.line_id] ?? line.stops.some((stop) => !!stop.path?.length);

  // --- The way between stops ---
  const settled = useMemo(
    () => (profile ? settlePaths(scenario, follows, placeOf, known, profile) : { scenario, missing: [] }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [scenario, following, placeOf, known, profile],
  );
  useEffect(() => {
    // A line that came with paths keeps following the streets while its only path is being replaced.
    const found = scenario.lines.filter((line) => following[line.line_id] === undefined && follows(line));
    if (found.length) setFollowing((old) => ({ ...Object.fromEntries(found.map((line) => [line.line_id, true])), ...old }));
    if (settled.scenario !== scenario) change((current) => (profile ? settlePaths(current, follows, placeOf, known, profile).scenario : current));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [settled]);
  useEffect(() => {
    // One round at a time: while a stop is dragged, the next round asks for where it is by then.
    if (!profile || !settled.missing.length || asking.current) return;
    asking.current = true;
    void Promise.all(settled.missing.map(async ({ key, from, to }) => [key, await streetPath(profile, from, to)] as const))
      .then((found) => {
        if (!alive.current) return;
        setError(null);
        asking.current = false;
        // A long drag leaves many ways behind that nothing needs any more.
        setKnown((old) => new Map([...(old.size > 2000 ? [] : old), ...found]));
      })
      .catch((cause: unknown) => {
        if (!alive.current) return;
        asking.current = false;
        setError(`The way along the streets could not be found: ${messageOf(cause)}`);
        // Straight for now; the checkbox asks again.
        setKnown((old) => new Map([...old, ...settled.missing.map(({ key }) => [key, null] as const)]));
      });
  }, [settled, profile]);
  const pending = settled.missing.length > 0;
  useEffect(() => onPending(pending), [pending, onPending]);

  // --- Stops of the base timetable: those in view, and those the lines call at ---
  useEffect(() => {
    if (!feedId || !viewport.bbox || (viewport.zoom ?? 0) < BASE_STOP_ZOOM) {
      setBaseStops([]);
      return;
    }
    const [w, s, e, n] = viewport.bbox;
    const padX = (e - w) * 0.2;
    const padY = (n - s) * 0.2;
    const bbox = [w - padX, s - padY, e + padX, n + padY].map((value) => value.toFixed(5)).join(",");
    let dropped = false;
    const timer = window.setTimeout(() => {
      void engine()
        .call<{ stops: FeedStop[] }>("GET", `/v1/transit-feeds/${encodeURIComponent(feedId)}/stops?bbox=${bbox}&limit=6000`)
        .then((reply) => {
          if (dropped) return;
          setBaseStops(reply.data.stops);
          setSeen((old) => new Map([...old, ...reply.data.stops.map((stop) => [stop.stop_id, stop] as const)]));
        })
        .catch(() => undefined);
    }, 150);
    return () => {
      dropped = true;
      clearTimeout(timer);
    };
  }, [feedId, viewport]);
  const looked = useRef(new Set<string>());
  useEffect(() => {
    if (!feedId) return;
    const wanted = new Set(scenario.lines.flatMap((line) => line.stops.map((stop) => stop.stop_id)).filter((id) => id && !placeOf(id) && !looked.current.has(`${feedId}|${id}`)));
    for (const id of wanted) {
      looked.current.add(`${feedId}|${id}`);
      void engine()
        .call<{ stops: FeedStop[] }>("GET", `/v1/transit-feeds/${encodeURIComponent(feedId)}/stops?q=${encodeURIComponent(id)}&limit=6000`)
        .then((reply) => {
          const stop = reply.data.stops.find((entry) => entry.stop_id === id);
          if (stop && alive.current) setSeen((old) => new Map(old).set(id, stop));
        })
        .catch(() => undefined);
    }
  }, [feedId, scenario.lines, placeOf]);

  // --- Placing ---
  const line = active !== null ? (scenario.lines[active] ?? null) : null;
  const adding = clickTarget()?.id === TARGET;
  const put = (edit: (scenario: GtfsScenario, index: number, position: number) => GtfsScenario) => {
    if (active === null || !line) return;
    const position = insertAt ?? line.stops.length;
    if (edit(scenario, active, position).lines[active].stops.length === line.stops.length) return;
    change((current) => edit(current, active, position));
    if (insertAt !== null) setInsertAt(insertAt + 1);
  };
  const actions = {
    click: (lon: number, lat: number) => put((current, index, position) => insertNewStop(current, index, position, lon, lat, placeOf)),
    pick: (stopId: string) => adding && put((current, index, position) => insertStop(current, index, position, stopId)),
    move: (stopId: string, lon: number, lat: number) => change((current) => moveStop(current, stopId, lon, lat)),
    remove: (stopId: string) => {
      const position = line?.stops.map((stop) => stop.stop_id).lastIndexOf(stopId) ?? -1;
      if (active === null || position < 0) return;
      takeOut(position);
    },
  };
  const takeOut = (position: number) => {
    if (active === null) return;
    change((current) => removeStopAt(current, active, position));
    if (insertAt !== null && insertAt > position) setInsertAt(insertAt - 1);
  };
  // The map keeps the functions it was given: they call the current ones.
  const current = useRef(actions);
  current.current = actions;

  const startAdding = (position: number | null) => {
    setInsertAt(position);
    const where = position === null ? "in order" : `to insert them after stop ${position}`;
    setClickTarget({ id: TARGET, instruction: `Click stops on the map ${where}. Right-click a stop to remove it.`, click: (lon, lat) => current.current.click(lon, lat) });
  };
  useEffect(() => () => releaseClickTarget(TARGET), []);
  useEffect(() => {
    if (!adding) setInsertAt(null);
  }, [adding]);
  // The form or its JSON can take the active line away.
  useEffect(() => {
    if (active !== null && !line) {
      setActive(null);
      releaseClickTarget(TARGET);
    }
  }, [active, line]);

  const choose = (index: number) => {
    const next = scenario.lines[index];
    if (next.stops.length < 2 && following[next.line_id] === undefined) setFollowing((old) => ({ ...old, [next.line_id]: STREET_MODES.includes(next.mode) }));
    setActive(index);
    startAdding(null);
  };
  const add = () => {
    const created = newLine(scenario.lines);
    change((current) => ({ ...current, lines: [...current.lines, created] }));
    setFollowing((old) => ({ ...old, [created.line_id]: true }));
    setActive(scenario.lines.length);
    startAdding(null);
  };
  const setFollow = (on: boolean) => {
    if (active === null || !line) return;
    setFollowing((old) => ({ ...old, [line.line_id]: on }));
    // Asks again where no way was found before.
    if (on) setKnown((old) => new Map([...old].filter(([, path]) => path !== null)));
    else change((current) => clearPaths(current, active));
  };

  // --- What the map shows ---
  useEffect(() => {
    const own = new Set(scenario.stops.map((stop) => stop.stop_id));
    const sequence = new Map<string, number[]>();
    line?.stops.forEach((stop, at) => sequence.set(stop.stop_id, [...(sequence.get(stop.stop_id) ?? []), at + 1]));
    const shown = new Map<string, LineViewStop>();
    const show = (stopId: string, isNew: boolean) => {
      const place = placeOf(stopId);
      if (place) shown.set(stopId, { stopId, name: place.name ?? stopId, lon: place.lon, lat: place.lat, isNew, sequence: (sequence.get(stopId) ?? []).join(", ") });
    };
    for (const stop of baseStops) if (!own.has(stop.stop_id)) show(stop.stop_id, false);
    for (const entry of scenario.lines) for (const stop of entry.stops) if (!own.has(stop.stop_id)) show(stop.stop_id, false);
    for (const stop of scenario.stops) show(stop.stop_id, true);
    setLineView({
      lines: scenario.lines.map((entry, index) => ({ coordinates: lineCoordinates(entry, placeOf), color: lineColor(entry, index), active: index === active })),
      stops: [...shown.values()],
      replaces: formScope,
      pick: (stopId) => current.current.pick(stopId),
      move: (stopId, lon, lat) => current.current.move(stopId, lon, lat),
      remove: (stopId) => current.current.remove(stopId),
    });
    // `current` is a ref and `line` follows from `scenario` and `active`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scenario, active, baseStops, placeOf, formScope]);
  useEffect(() => () => setLineView(null), []);

  const isNew = (stopId: string) => scenario.stops.some((stop) => stop.stop_id === stopId);
  /** Positions in the active line the streets do not lead to. */
  const unjoined =
    line && profile && follows(line)
      ? line.stops.flatMap((stop, at) => {
          const from = at > 0 ? placeOf(line.stops[at - 1].stop_id) : null;
          const to = placeOf(stop.stop_id);
          return from && to && known.get(pathKey(from, to, profile)) === null && !stop.path ? [at + 1] : [];
        })
      : [];
  const runTime = line ? estimateRunTime(line, placeOf) : null;

  return (
    <section className="section" aria-label="Lines on the map">
      <div className="line-head">
        <h2 className="section-title">Lines on the map</h2>
        <button type="button" className="btn btn-quiet btn-small" onClick={add}>
          <Icon name="plus" size={14} />
          Add line
        </button>
      </div>
      {scenario.lines.length === 0 && <p className="hint">Add a line, then click stops on the map in order. {feedId ? "Existing stops of the base timetable can be clicked; clicking elsewhere creates a new stop." : "Each click creates a new stop."}</p>}
      {scenario.lines.map((entry, index) => {
        const name = entry.short_name || entry.line_id;
        return (
          <div key={`${entry.line_id}-${index}`} className={`slot${index === active ? " slot-active" : ""}`}>
            <div className="slot-head">
              <button type="button" className="line-pick" aria-pressed={index === active} onClick={() => choose(index)}>
                <span className="swatch" style={{ background: lineColor(entry, index) }} />
                <span className="slot-title">{name}</span>
                <span className="meta">
                  {entry.stops.length} {entry.stops.length === 1 ? "stop" : "stops"}, {entry.mode.replace(/_/g, " ")}
                </span>
              </button>
              <button
                type="button"
                className="icon-btn"
                aria-label={`Remove line ${name}`}
                title="Remove line"
                onClick={() => {
                  if (entry.stops.length && !window.confirm(`Remove line ${name}?`)) return;
                  change((current) => removeLine(current, index));
                  releaseClickTarget(TARGET);
                  setActive(null);
                }}
              >
                <Icon name="trash" size={14} />
              </button>
            </div>
            {index === active && line && (
              <>
                <div className="row-actions">
                  <button type="button" className={`btn btn-small${adding ? " btn-primary" : ""}`} aria-pressed={adding} title={adding ? "Map clicks add stops to this line. Click to stop adding." : "Map clicks will add stops to this line"} onClick={() => (adding ? releaseClickTarget(TARGET) : startAdding(null))}>
                    {adding ? "Adding stops" : "Add stops"}
                  </button>
                  {runTime !== null && <span className="meta">{fmtDuration(runTime)} end to end</span>}
                </div>
                <label className="check">
                  <input type="checkbox" checked={follows(line)} disabled={!profile} onChange={(event) => setFollow(event.target.checked)} />
                  <span>Follow the streets</span>
                </label>
                {follows(line) && (profiles?.length ?? 0) > 1 && (
                  <label className="field">
                    <span>Streets of the profile</span>
                    <select
                      value={profile ?? ""}
                      onChange={(event) => {
                        setChosenProfile(event.target.value);
                        change((current) => clearPaths(current, index));
                      }}
                    >
                      {profiles?.map((option) => (
                        <option key={option.profile_id} value={option.profile_id}>
                          {option.label || option.profile_id}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
                {line.stops.length === 0 && <p className="hint">Click stops on the map in order. Right-click a stop to remove it; drag a new stop to move it.</p>}
                <ol className="line-stops" aria-label={`Stops of line ${name}`}>
                  {line.stops.map((stop, position) => {
                    const place = placeOf(stop.stop_id);
                    const called = place?.name ?? stop.stop_id;
                    return (
                      <li key={`${stop.stop_id}-${position}`}>
                        <button type="button" className="index line-index" disabled={!place} title="Show on the map" aria-label={`Show stop ${position + 1} on the map`} onClick={() => place && setState((old) => ({ flyRequest: { lon: place.lon, lat: place.lat, zoom: 14, n: (old.flyRequest?.n ?? 0) + 1 } }))}>
                          {position + 1}
                        </button>
                        {isNew(stop.stop_id) ? (
                          <input type="text" aria-label={`Name of stop ${position + 1}`} title={`New stop ${stop.stop_id}`} value={called} onChange={(event) => change((current) => renameStop(current, stop.stop_id, event.target.value))} />
                        ) : (
                          <span className="line-stop-name" title={`Stop ${stop.stop_id} of the base timetable`}>
                            {called}
                          </span>
                        )}
                        <button type="button" className="icon-btn" aria-label={`Insert stops after stop ${position + 1}`} title="Insert stops after this one" aria-pressed={adding && insertAt === position + 1} onClick={() => startAdding(position + 1)}>
                          <Icon name="plus" size={14} />
                        </button>
                        <button type="button" className="icon-btn" aria-label={`Move stop ${position + 1} up`} title="Move up" disabled={position === 0} onClick={() => change((current) => shiftStop(current, index, position, -1))}>
                          <Icon name="chevron-up" size={14} />
                        </button>
                        <button type="button" className="icon-btn" aria-label={`Move stop ${position + 1} down`} title="Move down" disabled={position === line.stops.length - 1} onClick={() => change((current) => shiftStop(current, index, position, 1))}>
                          <Icon name="chevron-down" size={14} />
                        </button>
                        <button type="button" className="icon-btn" aria-label={`Remove stop ${position + 1} from the line`} title="Remove from line" onClick={() => takeOut(position)}>
                          <Icon name="close" size={14} />
                        </button>
                      </li>
                    );
                  })}
                </ol>
                {unjoined.length > 0 && <p className="hint">No way along the streets to stop {unjoined.join(", ")}: the line is straight there.</p>}
              </>
            )}
          </div>
        );
      })}
      {error && <p className="hint hint-error">{error}</p>}
    </section>
  );
}
