/**
 * The trips a change acts on: modes, lines, agencies, an area of the map,
 * days and times. "All buses in this part of the map on weekdays" is three
 * clicks: Bus, Map view, Weekdays.
 */

import { useEffect, useState } from "react";
import { setEditLayer } from "../../state/mapEdit";
import { PolygonControl } from "../controls";
import type { CustomControlProps, CustomControls } from "../SchemaForm";
import { SchemaForm } from "../SchemaForm";
import { EMPTY_CONTEXT, type Spec } from "../schema";
import type { TimetableHost } from "./host";
import { DAY_NAMES, DAY_SETS, MODES, dayNames, daysValue, isObj, type Obj, type Selection } from "./model";

export { dayNames, daysValue } from "./model";

/** Chips for the days of the week, with Weekdays, Weekend and Every day. */
export function DaysPicker({ value, onChange, emptyLabel }: { value: unknown; onChange: (next: unknown) => void; emptyLabel: string }) {
  const names = dayNames(value);
  const set = (next: string[]) => onChange(daysValue(next));
  return (
    <div className="tt-chips" role="group" aria-label="Days">
      <button type="button" className={`tt-chip${names === null ? " on" : ""}`} onClick={() => onChange(undefined)}>
        {emptyLabel}
      </button>
      {DAY_SETS.map((entry) => {
        const on = !!names && entry.names.length === names.length && entry.names.every((day) => names.includes(day));
        return (
          <button key={entry.value} type="button" className={`tt-chip${on ? " on" : ""}`} onClick={() => onChange(entry.value)}>
            {entry.label}
          </button>
        );
      })}
      <span className="tt-chip-gap" />
      {DAY_NAMES.map((day) => {
        const on = !!names?.includes(day);
        return (
          <button key={day} type="button" className={`tt-chip tt-chip-small${on ? " on" : ""}`} aria-pressed={on} onClick={() => set(on ? names!.filter((name) => name !== day) : [...(names ?? []), day])}>
            {day[0].toUpperCase() + day.slice(1, 2)}
          </button>
        );
      })}
    </div>
  );
}

/** Custom controls of the operation forms. */
export const TIMETABLE_CONTROLS: CustomControls = {
  tt_days: ({ parent, onParent }: CustomControlProps) => <DaysPicker value={parent.days} emptyLabel="Every day" onChange={(days) => onParent(withKey(parent, "days", days))} />,
  tt_to_days: ({ parent, onParent }: CustomControlProps) => <DaysPicker value={parent.to_days} emptyLabel="None" onChange={(days) => onParent(withKey(parent, "to_days", days ?? []))} />,
};

function withKey(parent: Obj, key: string, value: unknown): Obj {
  const next = { ...parent };
  if (value === undefined) delete next[key];
  else next[key] = value;
  return next;
}

const MORE_SPECS: Spec[] = [
  { kind: "strings", key: "route_names", label: "Line names", placeholder: "15, 51", hint: "Short or long names of routes." },
  { kind: "strings", key: "agency_ids", label: "Agencies", placeholder: "QBUZZ", hint: "GTFS agency ids." },
  { kind: "strings", key: "stop_ids", label: "Calling at stops", placeholder: "stop id" },
  { kind: "strings", key: "trip_ids", label: "Trips", placeholder: "trip id" },
  { kind: "numbers", key: "directions", label: "Directions", placeholder: "0, 1" },
  { kind: "strings", key: "dates", label: "Dates", placeholder: "2027-01-04" },
  { kind: "text", key: "from_date", label: "From date", placeholder: "2027-01-04", pattern: /^\d{4}-\d{2}-\d{2}$/, patternHint: "A date as 2027-01-04" },
  { kind: "text", key: "to_date", label: "To date", placeholder: "2027-03-31", pattern: /^\d{4}-\d{2}-\d{2}$/, patternHint: "A date as 2027-01-04" },
];
const SHOWN = new Set(["feed_ids", "route_ids", "modes", "area", "days", "from_time", "to_time"]);

interface FoundRoute {
  route_id: string;
  short_name: string;
  long_name: string;
  mode: string;
}

const routeNames = new Map<string, string>();

/** Picks routes of a feed by a text in their names. */
export function RouteSearch({ host, feedId, onPick, placeholder = "Find a line" }: { host: TimetableHost; feedId: string | null; onPick: (route: FoundRoute) => void; placeholder?: string }) {
  const [text, setText] = useState("");
  const [found, setFound] = useState<FoundRoute[]>([]);
  useEffect(() => {
    if (!feedId || !text.trim()) {
      setFound([]);
      return;
    }
    let live = true;
    const timer = setTimeout(() => {
      host
        .call<FoundRoute[]>("GET", `/v1/transit-feeds/${encodeURIComponent(feedId)}/routes?q=${encodeURIComponent(text.trim())}&limit=12`)
        .then((routes) => {
          for (const route of routes) routeNames.set(route.route_id, route.short_name || route.long_name);
          if (live) setFound(routes);
        })
        .catch(() => live && setFound([]));
    }, 200);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [host, feedId, text]);
  return (
    <div className="tt-search">
      <input className="tt-input" value={text} placeholder={feedId ? placeholder : "Load a transit feed first"} disabled={!feedId} onChange={(event) => setText(event.target.value)} aria-label={placeholder} />
      {found.length > 0 && (
        <ul className="tt-found">
          {found.map((route) => (
            <li key={route.route_id}>
              <button
                type="button"
                onClick={() => {
                  onPick(route);
                  setText("");
                }}
              >
                <strong>{route.short_name || route.route_id}</strong> <span>{route.long_name}</span> <em>{route.mode}</em>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function bboxRing([w, s, e, n]: [number, number, number, number]): [number, number][] {
  return [
    [w, s],
    [e, s],
    [e, n],
    [w, n],
    [w, s],
  ];
}

const round5 = (value: number) => Math.round(value * 1e5) / 1e5;

export function SelectionEditor({ host, value, onChange, scope, feedId, label = "Trips" }: { host: TimetableHost; value: unknown; onChange: (next: Selection) => void; scope: string; feedId: string | null; label?: string }) {
  const select = (isObj(value) ? value : {}) as Selection & Obj;
  const [more, setMore] = useState(() => MORE_SPECS.some((spec) => select[spec.key] !== undefined));
  const set = (key: string, next: unknown) => {
    const copy: Obj = { ...select };
    if (next === undefined || (Array.isArray(next) && next.length === 0)) delete copy[key];
    else copy[key] = next;
    onChange(copy as Selection);
  };
  const area = select.area;
  const bbox = area?.bbox;
  const layerId = `${scope}:area`;
  const bboxKey = JSON.stringify(bbox ?? null);
  useEffect(() => {
    if (!bbox) return;
    setEditLayer(`${layerId}:bbox`, { color: "zone", points: [], polygons: [[bboxRing(bbox)]] });
    return () => setEditLayer(`${layerId}:bbox`, null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bboxKey, layerId]);
  const modes = select.modes ?? [];
  const routes = select.route_ids ?? [];
  const drawnRings = isObj(area?.geojson) && Array.isArray((area.geojson as Obj).coordinates) ? (area.geojson as Obj).coordinates : undefined;
  const [drawing, setDrawing] = useState(!!drawnRings);
  return (
    <fieldset className="tt-select">
      <legend>{label}</legend>
      {host.feeds.length > 1 && (
        <div className="tt-row">
          <span className="tt-key">Feeds</span>
          <div className="tt-chips">
            {host.feeds.map((feed) => {
              const on = (select.feed_ids ?? []).includes(feed);
              return (
                <button key={feed} type="button" className={`tt-chip${on ? " on" : ""}`} onClick={() => set("feed_ids", on ? select.feed_ids!.filter((id) => id !== feed) : [...(select.feed_ids ?? []), feed])}>
                  {feed}
                </button>
              );
            })}
          </div>
        </div>
      )}
      <div className="tt-row">
        <span className="tt-key">Modes</span>
        <div className="tt-chips" role="group" aria-label="Modes">
          {MODES.slice(0, 6).map((mode) => {
            const on = modes.includes(mode);
            return (
              <button key={mode} type="button" className={`tt-chip${on ? " on" : ""}`} aria-pressed={on} onClick={() => set("modes", on ? modes.filter((entry) => entry !== mode) : [...modes, mode])}>
                {mode}
              </button>
            );
          })}
        </div>
      </div>
      <div className="tt-row">
        <span className="tt-key">Lines</span>
        <div className="tt-grow">
          {routes.length > 0 && (
            <div className="tt-chips">
              {routes.map((id) => (
                <button key={id} type="button" className="tt-chip on" title="Remove" onClick={() => set("route_ids", routes.filter((entry) => entry !== id))}>
                  {routeNames.get(id) ? `${routeNames.get(id)} (${id})` : id} ×
                </button>
              ))}
            </div>
          )}
          <RouteSearch host={host} feedId={feedId} onPick={(route) => !routes.includes(route.route_id) && set("route_ids", [...routes, route.route_id])} />
        </div>
      </div>
      <div className="tt-row">
        <span className="tt-key">Area</span>
        <div className="tt-grow">
          <div className="tt-chips">
            <button
              type="button"
              className={`tt-chip${bbox ? " on" : ""}`}
              title="The part of the map that is on screen"
              onClick={() => {
                const bounds = host.mapBounds();
                if (!bounds) return;
                setDrawing(false);
                set("area", { stops: area?.stops ?? "any", ...(area?.buffer_m ? { buffer_m: area.buffer_m } : {}), bbox: bounds.map(round5) as [number, number, number, number] });
              }}
            >
              Map view
            </button>
            <button type="button" className={`tt-chip${drawing ? " on" : ""}`} onClick={() => setDrawing(true)}>
              Draw
            </button>
            {area && (
              <button
                type="button"
                className="tt-chip"
                onClick={() => {
                  setDrawing(false);
                  set("area", undefined);
                }}
              >
                Anywhere
              </button>
            )}
            {area && (
              <select className="tt-input tt-small" aria-label="Stops in the area" value={area.stops ?? "most"} onChange={(event) => set("area", { ...area, stops: event.target.value as "any" | "most" | "all" })}>
                <option value="any">a stop in it</option>
                <option value="most">most stops in it</option>
                <option value="all">all stops in it</option>
              </select>
            )}
          </div>
          {drawing && (
            <PolygonControl
              rings={drawnRings}
              layerId={`${layerId}:polygon`}
              noun="area"
              issue={null}
              onRings={(rings) => {
                const rest = { ...(area ?? {}) };
                delete rest.bbox;
                if (rings) set("area", { ...rest, geojson: { type: "Polygon", coordinates: rings } });
                else {
                  delete rest.geojson;
                  set("area", Object.keys(rest).length ? rest : undefined);
                }
              }}
            />
          )}
        </div>
      </div>
      <div className="tt-row">
        <span className="tt-key">Days</span>
        <DaysPicker value={select.days} emptyLabel="Any day" onChange={(days) => set("days", days)} />
      </div>
      <div className="tt-row">
        <span className="tt-key">Leaving</span>
        <div className="tt-chips">
          <input className="tt-input tt-time" aria-label="Leaving from" placeholder="from" value={select.from_time ?? ""} onChange={(event) => set("from_time", event.target.value || undefined)} />
          <span>to</span>
          <input className="tt-input tt-time" aria-label="Leaving until" placeholder="to" value={select.to_time ?? ""} onChange={(event) => set("to_time", event.target.value || undefined)} />
        </div>
      </div>
      <button type="button" className="tt-link" onClick={() => setMore(!more)}>
        {more ? "Fewer conditions" : "More conditions: names, agencies, stops, trips, dates"}
      </button>
      {more && <SchemaForm specs={MORE_SPECS} value={select} onChange={(next) => onChange(next as Selection)} context={EMPTY_CONTEXT} issues={[]} scope={`${scope}:more`} elsewhere={SHOWN} />}
    </fieldset>
  );
}
