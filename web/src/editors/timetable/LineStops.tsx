/**
 * The stops of a new line, or of a new part of a line: placed by clicks on
 * the map (a click near a stop of the feed uses that stop), moved by
 * dragging, read from a GeoJSON file. Below them, where the running times
 * come from: the path and a speed, the speed profile of the mode, or the
 * seconds typed for each stop.
 */

import { useEffect, useRef, useState } from "react";
import { clickTarget, releaseClickTarget, setClickTarget, setEditLayer, useMapEdit } from "../../state/mapEdit";
import type { TimetableHost } from "./host";
import { MODE_PROFILES, defaultSpeedProfile, distanceM, legSeconds, lineDraft, lineSeconds, stopsFromGeojson, withLineDraft, type EditChange, type LineDraft, type LineStop, type LonLat } from "./model";

interface Place {
  lon: number;
  lat: number;
  name: string;
}

/** Places of the stops of the feeds, as they were looked up. */
const places = new Map<string, Place>();
const placeKey = (feedId: string | null | undefined, stopId: string) => `${feedId ?? ""}\u0000${stopId}`;

export function placeOf(stop: LineStop, feedId: string | null): LonLat | null {
  if (typeof stop.lon === "number" && typeof stop.lat === "number") return [stop.lon, stop.lat];
  if (!stop.stop_id) return null;
  const place = places.get(placeKey(stop.feed_id ?? feedId, stop.stop_id));
  return place ? [place.lon, place.lat] : null;
}

export function nameOf(stop: LineStop, feedId: string | null): string {
  if (stop.name) return stop.name;
  if (!stop.stop_id) return "";
  return places.get(placeKey(stop.feed_id ?? feedId, stop.stop_id))?.name ?? stop.stop_id;
}

interface FeedStop {
  stop_id: string;
  name: string;
  lon: number;
  lat: number;
}

/** Looks up the places of stop ids that are not known yet; returns a number that changes when some were found. */
export function useStopPlaces(host: TimetableHost, feedId: string | null, stops: LineStop[]): number {
  const [found, setFound] = useState(0);
  const missing = stops.filter((stop) => stop.stop_id && typeof stop.lon !== "number" && !places.has(placeKey(stop.feed_id ?? feedId, stop.stop_id))).map((stop) => [stop.feed_id ?? feedId, stop.stop_id!] as const);
  const key = missing.map((entry) => entry.join(":")).join(",");
  useEffect(() => {
    if (!missing.length) return;
    let live = true;
    void Promise.all(
      missing.slice(0, 60).map(async ([feed, stopId]) => {
        if (!feed) return;
        try {
          const reply = await host.call<{ stops: FeedStop[] }>("GET", `/v1/transit-feeds/${encodeURIComponent(feed)}/stops?q=${encodeURIComponent(stopId)}&limit=20`);
          const stop = reply.stops.find((entry) => entry.stop_id === stopId);
          places.set(placeKey(feed, stopId), stop ? { lon: stop.lon, lat: stop.lat, name: stop.name } : { lon: NaN, lat: NaN, name: stopId });
        } catch {
          places.set(placeKey(feed, stopId), { lon: NaN, lat: NaN, name: stopId });
        }
      }),
    ).then(() => live && setFound((count) => count + 1));
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, host]);
  return found;
}

/** The stop of the feed nearest to a place, within `radius` metres. */
async function nearStop(host: TimetableHost, feedId: string | null, lon: number, lat: number, radius = 60): Promise<FeedStop | null> {
  if (!feedId) return null;
  const dLat = radius / 111_000;
  const dLon = dLat / Math.max(0.2, Math.cos((lat * Math.PI) / 180));
  try {
    const reply = await host.call<{ stops: FeedStop[] }>("GET", `/v1/transit-feeds/${encodeURIComponent(feedId)}/stops?bbox=${lon - dLon},${lat - dLat},${lon + dLon},${lat + dLat}&limit=50`);
    let best: FeedStop | null = null;
    for (const stop of reply.stops) {
      const metres = distanceM([lon, lat], [stop.lon, stop.lat]);
      if (metres <= radius && (!best || metres < distanceM([lon, lat], [best.lon, best.lat]))) best = stop;
    }
    if (best) places.set(placeKey(feedId, best.stop_id), { lon: best.lon, lat: best.lat, name: best.name });
    return best;
  } catch {
    return null;
  }
}

const round6 = (value: number) => Math.round(value * 1e6) / 1e6;

function fmtTime(seconds: number | null): string {
  if (seconds === null) return "–";
  const minutes = Math.floor(seconds / 60);
  return minutes >= 60 ? `${Math.floor(minutes / 60)} h ${minutes % 60} min` : `${minutes} min ${Math.round(seconds % 60)} s`;
}

export function LineStops({
  host,
  change,
  onChange,
  scope,
  color,
  feedId,
  mode,
  onFill,
  filling,
  autoPlace,
}: {
  host: TimetableHost;
  change: EditChange;
  onChange: (next: EditChange) => void;
  scope: string;
  color: string;
  feedId: string | null;
  mode: string;
  /** Writes the ways that the line follows into the stops (`convert/fill`). */
  onFill?: () => void;
  filling?: boolean;
  /** Starts placing stops at once, for a line that was just added. */
  autoPlace?: boolean;
}) {
  useMapEdit();
  const draft = lineDraft(change);
  const stops = draft.stops;
  const found = useStopPlaces(host, feedId, stops);
  const [error, setError] = useState<string | null>(null);
  const [snap, setSnap] = useState(true);
  const file = useRef<HTMLInputElement | null>(null);
  const live = useRef({ change, draft, onChange, snap });
  live.current = { change, draft, onChange, snap };
  const write = (next: Partial<LineDraft>) => live.current.onChange(withLineDraft(live.current.change, { ...live.current.draft, ...next }));
  const setStops = (next: LineStop[]) => write({ stops: next });
  const layerId = `${scope}:stops`;
  const placing = clickTarget()?.id === layerId;

  const where = stops.map((stop) => placeOf(stop, feedId));
  const geometryKey = JSON.stringify([stops, found, color]);
  useEffect(() => {
    const points = where.map((at, index) => (at && Number.isFinite(at[0]) ? { lon: at[0], lat: at[1], label: String(index + 1) } : null));
    const line: [number, number][] = [];
    stops.forEach((stop, index) => {
      const at = where[index];
      if (!at || !Number.isFinite(at[0])) return;
      if (index > 0 && stop.path?.length) line.push(...(stop.path as [number, number][]));
      line.push(at);
    });
    const shown = points.filter((point): point is { lon: number; lat: number; label: string } => point !== null);
    const indexOf = points.map((point, index) => (point ? index : -1)).filter((index) => index >= 0);
    setEditLayer(layerId, {
      color: "primary",
      points: shown,
      lines: line.length > 1 ? [{ coordinates: line, color, width: 4 }] : [],
      move: (at, lon, lat) => {
        const index = indexOf[at];
        const current = live.current.draft.stops;
        const stop = current[index];
        if (!stop) return;
        // A dragged stop of the feed becomes a new stop at the new place.
        const moved: LineStop = { ...stop, lon: round6(lon), lat: round6(lat), name: stop.name ?? nameOf(stop, feedId) };
        delete moved.stop_id;
        delete moved.feed_id;
        delete moved.path;
        const next = current.map((entry, i) => (i === index ? moved : i === index + 1 ? withoutPath(entry) : entry));
        live.current.onChange(withLineDraft(live.current.change, { ...live.current.draft, stops: next }));
      },
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [geometryKey, layerId]);
  useEffect(
    () => () => {
      setEditLayer(layerId, null);
      releaseClickTarget(layerId);
    },
    [layerId],
  );

  const place = () => {
    if (placing) return releaseClickTarget(layerId);
    setClickTarget({
      id: layerId,
      instruction: "Click the map to add stops in order. A click near a stop of the feed uses that stop. Drag a stop to move it.",
      click: (lon, lat) => {
        void (async () => {
          const near = live.current.snap ? await nearStop(host, feedId, lon, lat) : null;
          const current = live.current.draft.stops;
          const stop: LineStop = near ? { stop_id: near.stop_id } : { name: `Stop ${current.length + 1}`, lon: round6(lon), lat: round6(lat) };
          live.current.onChange(withLineDraft(live.current.change, { ...live.current.draft, stops: [...current, stop] }));
        })();
      },
    });
  };

  useEffect(() => {
    if (autoPlace && clickTarget()?.id !== layerId) place();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoPlace]);

  const readFile = async (picked: File | undefined) => {
    if (!picked) return;
    try {
      const root = JSON.parse(await picked.text());
      const read = stopsFromGeojson(root);
      setStops(read);
      setError(null);
    } catch (cause) {
      setError(`${picked.name}: ${(cause as Error).message}`);
    }
  };

  const legs = legSeconds(draft, mode, (stop) => placeOf(stop, feedId));
  const total = lineSeconds(draft, mode, (stop) => placeOf(stop, feedId));
  const profile = MODE_PROFILES[mode] ?? MODE_PROFILES.other;
  const update = (index: number, patch: Partial<LineStop>) =>
    setStops(
      stops.map((stop, i) => {
        if (i !== index) return stop;
        const next: LineStop = { ...stop, ...patch };
        for (const key of Object.keys(patch) as (keyof LineStop)[]) if (next[key] === undefined) delete next[key];
        return next;
      }),
    );

  return (
    <div className="tt-stops">
      <div className="tt-bar">
        <button type="button" className={`btn btn-small${placing ? " btn-primary" : ""}`} onClick={place} aria-pressed={placing}>
          {placing ? "Done placing" : "Place stops on the map"}
        </button>
        <label className="tt-check">
          <input type="checkbox" checked={snap} onChange={(event) => setSnap(event.target.checked)} /> Use stops of the feed
        </label>
        {change.op === "add_line" && (
          <>
            <button type="button" className="btn btn-quiet btn-small" onClick={() => file.current?.click()} title="A GeoJSON line with points for the stops">
              Read GeoJSON
            </button>
            <input
              ref={file}
              type="file"
              hidden
              accept=".geojson,.json,application/geo+json,application/json"
              onChange={(event) => {
                void readFile(event.target.files?.[0]);
                event.target.value = "";
              }}
            />
          </>
        )}
        {stops.length > 0 && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => setStops([...stops].reverse().map((stop, index, all) => (index === 0 ? withoutPath(stop) : { ...withoutPath(stop), ...(all[index - 1].path ? { path: [...all[index - 1].path!].reverse() } : {}) })))}>
            Reverse
          </button>
        )}
      </div>
      {error && <p className="hint tt-error">{error}</p>}
      {stops.length === 0 && !change.geojson && <p className="hint">No stops yet.</p>}
      {stops.length > 0 && (
        <ol className="tt-stop-list">
          {stops.map((stop, index) => (
            <li key={index}>
              <span className="tt-stop-n">{index + 1}</span>
              {stop.stop_id ? (
                <span className="tt-stop-name" title={stop.stop_id}>
                  {nameOf(stop, feedId)} <em>{stop.stop_id}</em>
                </span>
              ) : (
                <input className="tt-input tt-stop-name" aria-label={`Name of stop ${index + 1}`} value={stop.name ?? ""} onChange={(event) => update(index, { name: event.target.value })} />
              )}
              {index > 0 && (
                <input
                  className="tt-input tt-num"
                  aria-label={`Seconds to stop ${index + 1}`}
                  placeholder={legs[index] !== null ? String(Math.round(legs[index]!)) : "s"}
                  title="Seconds from the stop before. Empty: from the way and the speed."
                  value={stop.travel_s ?? ""}
                  onChange={(event) => update(index, { travel_s: event.target.value === "" ? undefined : Math.max(1, Math.round(Number(event.target.value))) || undefined })}
                />
              )}
              {index > 0 && index < stops.length - 1 ? (
                <input
                  className="tt-input tt-num"
                  aria-label={`Dwell at stop ${index + 1}`}
                  placeholder={String(draft.defaultDwellS ?? profile.dwell_s)}
                  title="Seconds at the stop"
                  value={stop.dwell_s ?? ""}
                  onChange={(event) => update(index, { dwell_s: event.target.value === "" ? undefined : Math.max(0, Math.round(Number(event.target.value))) })}
                />
              ) : (
                <span className="tt-num" />
              )}
              <span className="tt-stop-tools">
                {stop.path?.length ? <span className="tt-tag" title="The way to this stop is written in the edit">way</span> : null}
                <button type="button" className="icon-btn" aria-label={`Move stop ${index + 1} up`} disabled={index === 0} onClick={() => setStops(swap(stops, index, index - 1))}>
                  ↑
                </button>
                <button type="button" className="icon-btn" aria-label={`Move stop ${index + 1} down`} disabled={index === stops.length - 1} onClick={() => setStops(swap(stops, index, index + 1))}>
                  ↓
                </button>
                <button type="button" className="icon-btn" aria-label={`Remove stop ${index + 1}`} onClick={() => setStops(stops.filter((_, i) => i !== index).map((entry, i) => (i === index ? withoutPath(entry) : entry)))}>
                  ×
                </button>
              </span>
            </li>
          ))}
        </ol>
      )}
      {stops.length > 1 && (
        <p className="hint">
          About {fmtTime(total)} from the first to the last stop
          {stops.some((stop) => stop.path?.length) ? "" : draft.follow === "none" ? " in straight lines" : `, the way ${draft.follow === "rail" ? "along the rails" : "along the streets"} is found when the edit is applied`}. Columns: seconds from the stop before, seconds at the stop.
        </p>
      )}
      <Running host={host} draft={draft} mode={mode} write={write} onFill={onFill} filling={filling} stops={stops} />
    </div>
  );
}

function withoutPath(stop: LineStop): LineStop {
  if (!stop.path) return stop;
  const next = { ...stop };
  delete next.path;
  return next;
}

/** Two stops change places; the ways around them no longer fit and are dropped. */
function swap(list: LineStop[], a: number, b: number): LineStop[] {
  const next = list.map(withoutPath);
  [next[a], next[b]] = [next[b], next[a]];
  return next;
}

function Running({ host, draft, mode, write, onFill, filling, stops }: { host: TimetableHost; draft: LineDraft; mode: string; write: (next: Partial<LineDraft>) => void; onFill?: () => void; filling?: boolean; stops: LineStop[] }) {
  const [tracks, setTracks] = useState<string | null>(null);
  const profile = draft.speedProfile ?? defaultSpeedProfile(mode);
  const number = (text: string) => (text === "" ? null : Number(text));
  return (
    <fieldset className="tt-running">
      <legend>Way and running times</legend>
      <div className="tt-row">
        <span className="tt-key">Way</span>
        <div className="tt-chips">
          {(
            [
              ["none", "Straight or drawn"],
              ["streets", "Follow the streets"],
              ["rail", "Follow the rails"],
            ] as const
          ).map(([value, label]) => (
            <button key={value} type="button" className={`tt-chip${draft.follow === value ? " on" : ""}`} disabled={value === "streets" && !host.streets} title={value === "streets" && !host.streets ? "Load a street dataset first" : undefined} onClick={() => write({ follow: value })}>
              {label}
            </button>
          ))}
          {draft.follow === "streets" && host.profiles.length > 0 && (
            <select className="tt-input tt-small" aria-label="Profile of the streets" value={draft.profileId ?? ""} onChange={(event) => write({ profileId: event.target.value || null })}>
              <option value="">default profile</option>
              {host.profiles.map((id) => (
                <option key={id} value={id}>
                  {id}
                </option>
              ))}
            </select>
          )}
        </div>
      </div>
      {draft.follow !== "none" && (
        <div className="tt-bar">
          {onFill && (
            <button type="button" className="btn btn-quiet btn-small" disabled={filling || stops.length < 2} onClick={onFill} title="Finds the ways now and writes them into the stops, so that they can be checked and kept">
              {filling ? "Finding the ways…" : "Write the ways into the edit"}
            </button>
          )}
          {draft.follow === "rail" && (
            <button
              type="button"
              className="btn btn-quiet btn-small"
              onClick={() => {
                setTracks("Building the rail tracks…");
                host.buildTracks().then(setTracks, (error: Error) => setTracks(error.message));
              }}
            >
              Build the rail tracks
            </button>
          )}
          {tracks && <span className="hint">{tracks}</span>}
        </div>
      )}
      <div className="tt-row">
        <span className="tt-key">Speed</span>
        <div className="tt-chips">
          <button type="button" className={`tt-chip${draft.source === "mode" ? " on" : ""}`} onClick={() => write({ source: "mode" })} title={`Top speed ${MODE_PROFILES[mode]?.top_speed_kph ?? 40} km/h, with time to speed up and to brake`}>
            Of the mode
          </button>
          <button type="button" className={`tt-chip${draft.source === "speed" ? " on" : ""}`} onClick={() => write({ source: "speed", averageSpeedKph: draft.averageSpeedKph ?? 25 })}>
            Average speed
          </button>
          <button type="button" className={`tt-chip${draft.source === "profile" ? " on" : ""}`} onClick={() => write({ source: "profile", speedProfile: profile })}>
            Speed profile
          </button>
        </div>
      </div>
      {draft.source === "speed" && (
        <label className="tt-field">
          Average speed
          <input className="tt-input tt-num" type="number" min={1} value={draft.averageSpeedKph ?? ""} onChange={(event) => write({ averageSpeedKph: number(event.target.value) })} /> km/h
        </label>
      )}
      {draft.source === "profile" && (
        <div className="tt-fields">
          {(
            [
              ["top_speed_kph", "Top speed", "km/h"],
              ["acceleration_ms2", "Acceleration", "m/s²"],
              ["braking_ms2", "Braking", "m/s²"],
              ["margin", "Margin", ""],
            ] as const
          ).map(([key, label, unit]) => (
            <label key={key} className="tt-field">
              {label}
              <input className="tt-input tt-num" type="number" step="any" min={0} value={profile[key]} onChange={(event) => write({ speedProfile: { ...profile, [key]: Number(event.target.value) } })} /> {unit}
            </label>
          ))}
        </div>
      )}
      <label className="tt-field">
        Time at each stop
        <input className="tt-input tt-num" type="number" min={0} placeholder={String(draft.source === "speed" ? 0 : (MODE_PROFILES[mode] ?? MODE_PROFILES.other).dwell_s)} value={draft.defaultDwellS ?? ""} onChange={(event) => write({ defaultDwellS: number(event.target.value) })} /> s
      </label>
    </fieldset>
  );
}
