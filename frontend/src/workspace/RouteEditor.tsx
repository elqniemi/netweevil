import { useEffect, useId, useState, type ReactNode } from "react";
import { readCoordinate, readRoutes } from "./coordinates";
import { PointFileOptions, type FileReadOptions, type PointFileReader } from "./PointFileOptions";
import { MAX_FILE_STOPS, pairPoints, routeStops, type PairBy } from "./pointFiles";

type Point = { id: string; lon: number; lat: number; kind?: string; z?: number };
type Route = { id: string; origin: Point | null; destination: Point | null; vias: Point[] };
type End = "origin" | "destination";
type Target = { id: string; instruction: string; click: (lon: number, lat: number) => void };

interface Props {
  routes: Route[];
  index: number;
  usesVias?: boolean;
  canAddStop: boolean;
  hasViewport: boolean;
  actions: {
    setActiveRoute(index: number, end?: End): void;
    setRouteEnd(index: number, end: End, point: Point | null): void;
    nextPointId(prefix: string): string;
    addVia(index: number, point: Point): void;
    updateVia(index: number, via: number, patch: Partial<Point>): void;
    removeVia(index: number, via: number): void;
    swapRoute(index: number): void;
    addRoute(): void;
    emptyRoute(): Route;
    setRoutes(routes: Route[], active?: number): void;
    getState(): { viewport: { bbox: number[] | null }; routes: Route[] };
    removeRoute(index: number): void;
  };
  selectWaypoints(): void;
  clear(): void;
  setClickTarget(target: Target | null): void;
  releaseClickTarget(id: string): void;
  icon(name: "swap" | "pin" | "plus" | "close"): ReactNode;
  color: string;
  children?: ReactNode;
  /** Reads the points of a file; without it the editor offers no files. */
  readFile?: PointFileReader;
  /** The `accept` list of the file inputs. */
  fileAccept?: string;
  /** Read options the app applies. */
  fileOptions?: (keyof FileReadOptions)[];
  /** Most routes the tool takes from files. */
  maxRoutes?: number;
}

/** Above this many routes the route picker is a number field, not a list. */
const LIST_ROUTES = 300;

function Coordinate({ point, label, apply, remove, pick, icon, children }: {
  point: Point | null;
  label: string;
  apply: (lon: number, lat: number) => void;
  remove?: () => void;
  pick: () => void;
  icon: Props["icon"];
  children?: ReactNode;
}) {
  const id = useId();
  const [draft, setDraft] = useState<string | null>(null);
  const [invalid, setInvalid] = useState(false);
  const current = point ? `${point.lon.toFixed(6)}, ${point.lat.toFixed(6)}` : "";
  const commit = () => {
    if (draft === null) return;
    const value = readCoordinate(draft);
    setDraft(null);
    if (!value) {
      if (!draft.trim() && remove) remove();
      else setInvalid(!!draft.trim());
      return;
    }
    if (draft !== current) apply(value.lon, value.lat);
  };
  return (
    <div className="journey-stop">
      <div className="journey-label">
        <label htmlFor={id}>{label}</label>
        {children}
      </div>
      <div className="journey-input">
        <input
          id={id} type="text" autoComplete="off" spellCheck={false}
          placeholder="Click map or enter lon, lat"
          value={draft ?? current}
          onChange={(event) => { setInvalid(false); setDraft(event.target.value); }}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.stopPropagation();
              setInvalid(false);
              setDraft(null);
            } else if (event.key === "Enter") {
              event.preventDefault();
              event.currentTarget.blur();
            }
          }}
        />
        <button type="button" className="icon-btn" title={`Pick ${label.toLowerCase()} on map`} aria-label={`Pick ${label.toLowerCase()} on map`} onClick={pick}>{icon("pin")}</button>
        {remove && <button type="button" className="icon-btn" title={`Remove ${label.toLowerCase()}`} aria-label={`Remove ${label.toLowerCase()}`} onClick={remove}>{icon("close")}</button>}
      </div>
      {invalid && <p role="alert">Point unchanged. Enter longitude (−180 to 180), then latitude (−90 to 90).</p>}
    </div>
  );
}

/** Only the selected route needs a full editor, including for large pasted batches. */
export function RouteEditor({ routes, index, actions, usesVias, canAddStop, hasViewport, clear, selectWaypoints, color, icon, setClickTarget, releaseClickTarget, children, readFile, fileAccept, fileOptions, maxRoutes }: Props) {
  const route = routes[index];
  const multi = routes.length > 1;
  const [adding, setAdding] = useState(false);
  const targetId = useId();
  useEffect(() => () => releaseClickTarget(targetId), [releaseClickTarget, targetId, route.id, index]);
  const pick = (label: string, apply: Target["click"]) => {
    setClickTarget({
      id: targetId,
      instruction: `Click the map to place ${label.toLowerCase()}.`,
      click: (lon, lat) => {
        releaseClickTarget(targetId);
        apply(lon, lat);
      },
    });
  };
  const endField = (end: End, label: string) => {
    const point = route[end];
    const apply = (lon: number, lat: number) => {
      releaseClickTarget(targetId);
      actions.setRouteEnd(index, end, { id: point?.id ?? actions.nextPointId(end), lon, lat });
      actions.setActiveRoute(index, end === "origin" && !route.destination ? "destination" : end);
    };
    return <Coordinate key={`${end}:${point?.lon}:${point?.lat}`} label={label} point={point} apply={apply}
      remove={point ? () => actions.setRouteEnd(index, end, null) : undefined}
      pick={() => pick(label, apply)} icon={icon} />;
  };
  const addStop = (lon: number, lat: number) => {
    releaseClickTarget(targetId);
    actions.addVia(index, { id: actions.nextPointId("via"), lon, lat, kind: "break" });
    if (!usesVias) selectWaypoints();
    setAdding(false);
  };
  return (
    <section className="journey" aria-label="Routes">
      {multi && <div className="journey-select">
        <span style={{ backgroundColor: color }} />
        {routes.length > LIST_ROUTES ? (
          // A list of thousands of options would be slow to open: pick by number.
          <label className="journey-route-number">Route
            <input type="number" min={1} max={routes.length} step={1} value={index + 1} aria-label="Edit route number"
              onChange={(event) => {
                const next = Math.round(Number(event.target.value));
                if (Number.isFinite(next) && next >= 1 && next <= routes.length) actions.setActiveRoute(next - 1);
              }} />
            of {routes.length.toLocaleString("en-US")}
          </label>
        ) : (
          <select aria-label="Edit route" value={index} onChange={(event) => actions.setActiveRoute(Number(event.target.value))}>
            {routes.map((item, i) => <option key={item.id} value={i}>Route {i + 1}{!item.origin || !item.destination ? " (incomplete)" : ""}</option>)}
          </select>
        )}
        <button type="button" className="icon-btn" onClick={() => actions.removeRoute(index)} aria-label={`Remove route ${index + 1}`}>{icon("close")}</button>
      </div>}
      <div className="journey-fields">
        {endField("origin", "Start")}
        {usesVias && route.vias.map((via, i) => {
          const label = `Stop ${i + 1}`;
          const apply = (lon: number, lat: number) => {
            releaseClickTarget(targetId);
            actions.updateVia(index, i, { lon, lat, z: undefined });
          };
          return <Coordinate key={`${via.id}:${via.lon}:${via.lat}`} point={via} label={label} icon={icon}
            apply={apply} pick={() => pick(label, apply)}
            remove={() => { releaseClickTarget(targetId); actions.removeVia(index, i); }}>
            <select aria-label={`Stop ${i + 1} kind`} value={via.kind ?? "break"} onChange={(event) => actions.updateVia(index, i, { kind: event.target.value })}>
              <option value="break">Break</option>
              <option value="through">Pass through</option>
            </select>
          </Coordinate>;
        })}
        {adding && <Coordinate label="New stop" point={null} icon={icon} apply={addStop} pick={() => pick("the stop", addStop)}
          remove={() => { releaseClickTarget(targetId); setAdding(false); }} />}
        {endField("destination", "Destination")}
      </div>
      {adding && !usesVias && <p className="journey-hint">Adding a stop switches to Waypoints and uses its route options.</p>}
      {!usesVias && route.vias.length > 0 && <p className="journey-hint">This tool skips intermediate stops. <button className="journey-action" type="button" onClick={selectWaypoints}>Use Waypoints</button></p>}
      <div className="journey-actions">
        {canAddStop && !adding && <button type="button" className="journey-action" onClick={() => { setAdding(true); pick("the stop", addStop); }}>{icon("plus")}Add stop</button>}
        <button type="button" className="journey-action" onClick={() => actions.addRoute()}>{icon("plus")}Add route</button>
        {(route.origin || route.destination) && <button type="button" className="journey-action" onClick={() => { releaseClickTarget(targetId); actions.swapRoute(index); }}>{icon("swap")}Reverse</button>}
        {(multi || route.origin || route.destination || route.vias.length > 0) && <button type="button" className="journey-action" onClick={clear}>{multi ? "Clear all" : "Clear"}</button>}
      </div>
      {children}
      <RouteBatch routes={routes} actions={actions} hasViewport={hasViewport} />
      {readFile && <RouteFiles actions={actions} index={index} usesVias={!!usesVias} readFile={readFile} accept={fileAccept} fields={fileOptions} maxRoutes={maxRoutes} />}
    </section>
  );
}

/**
 * Routes from files. Two files give start and end pairs, matched by id or
 * by order; they replace the routes. A tool with stops also takes one file
 * whose points, in order, become the stops of the selected route.
 */
function RouteFiles({ actions, index, usesVias, readFile, accept, fields, maxRoutes }: {
  actions: Props["actions"];
  index: number;
  usesVias: boolean;
  readFile: PointFileReader;
  accept?: string;
  fields?: (keyof FileReadOptions)[];
  maxRoutes?: number;
}) {
  const [origins, setOrigins] = useState<File | null>(null);
  const [destinations, setDestinations] = useState<File | null>(null);
  const [stops, setStops] = useState<File | null>(null);
  const [by, setBy] = useState<PairBy>("id");
  const [options, setOptions] = useState<FileReadOptions>({});
  const [busy, setBusy] = useState(false);
  const [notes, setNotes] = useState<string[]>([]);
  const [error, setError] = useState("");
  const work = async (task: () => Promise<string[]>) => {
    setBusy(true);
    setError("");
    setNotes([]);
    try {
      setNotes(await task());
    } catch (cause) {
      setError((cause as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const read = async (file: File) => {
    try {
      return await readFile(file, options);
    } catch (cause) {
      throw new Error(`${file.name}: ${(cause as Error).message}`);
    }
  };
  const loadPairs = () => work(async () => {
    const [from, to] = await Promise.all([read(origins!), read(destinations!)]);
    const { pairs, notes: pairNotes } = pairPoints(from.points, to.points, by, maxRoutes);
    actions.setRoutes(pairs.map(({ origin, destination }) => ({
      ...actions.emptyRoute(),
      origin: { id: origin.id || actions.nextPointId("origin"), lon: origin.lon, lat: origin.lat },
      destination: { id: destination.id || actions.nextPointId("destination"), lon: destination.lon, lat: destination.lat },
    })), 0);
    return [`${pairs.length.toLocaleString("en-US")} ${pairs.length === 1 ? "route" : "routes"} from ${origins!.name} and ${destinations!.name}.`, ...from.warnings, ...to.warnings, ...pairNotes];
  });
  const loadStops = () => work(async () => {
    const answer = await read(stops!);
    const route = routeStops(answer.points, actions.nextPointId);
    const routes = actions.getState().routes;
    const at = Math.min(index, routes.length - 1);
    actions.setRoutes(routes.map((item, i) => (i === at ? { ...item, origin: route.origin, destination: route.destination, vias: route.vias.map((via) => ({ ...via, kind: "break" })) } : item)), at);
    return [`${(route.vias.length + 2).toLocaleString("en-US")} stops from ${stops!.name}.`, ...answer.warnings, ...route.notes];
  });
  const fileField = (label: string, set: (file: File | null) => void) => (
    <label className="route-file">{label}
      <input type="file" accept={accept} disabled={busy} onChange={(event) => set(event.target.files?.[0] ?? null)} />
    </label>
  );
  return (
    <details className="route-batch route-files">
      <summary>Load routes from files</summary>
      {fileField("Origins", setOrigins)}
      {fileField("Destinations", setDestinations)}
      <label>Match origins and destinations
        <select value={by} onChange={(event) => setBy(event.target.value as PairBy)} disabled={busy}>
          <option value="id">By id</option>
          <option value="order">By order in the files</option>
        </select>
      </label>
      <button type="button" className="btn btn-small" onClick={() => void loadPairs()} disabled={busy || !origins || !destinations}>{busy ? "Reading…" : "Load routes"}</button>
      <p className="journey-hint">The routes from the files replace the routes of the list.{maxRoutes !== undefined && Number.isFinite(maxRoutes) ? ` This tool takes at most ${maxRoutes.toLocaleString("en-US")}.` : ""}</p>
      {usesVias && (
        <>
          {fileField("Stops of the selected route", setStops)}
          <button type="button" className="btn btn-small" onClick={() => void loadStops()} disabled={busy || !stops}>Load stops</button>
          <p className="journey-hint">The first point is the start and the last the destination. At most {MAX_FILE_STOPS} stops.</p>
        </>
      )}
      <PointFileOptions value={options} onChange={setOptions} fileName={(stops ?? origins ?? destinations)?.name ?? null} fields={fields} />
      {error && <p role="alert">{error}</p>}
      {notes.length > 0 && (
        <ul className="point-file-notes" role="status">
          {notes.slice(0, 6).map((note, i) => <li key={i}>{note}</li>)}
          {notes.length > 6 && <li>and {notes.length - 6} more notes</li>}
        </ul>
      )}
    </details>
  );
}

function RouteBatch({ actions, routes, hasViewport }: Pick<Props, "actions" | "routes" | "hasViewport">) {
  const [count, setCount] = useState(10);
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  const append = (pairs: ReturnType<typeof readRoutes>) => {
    const additions = pairs.map(({ origin, destination }) => ({
      ...actions.emptyRoute(),
      origin: { id: actions.nextPointId("origin"), ...origin },
      destination: { id: actions.nextPointId("destination"), ...destination },
    }));
    const kept = routes.filter((route) => route.origin || route.destination || route.vias.length);
    actions.setRoutes([...kept, ...additions], kept.length);
  };
  const generate = () => {
    const bounds = actions.getState().viewport.bbox;
    if (!bounds) return;
    const [west, south, east, north] = bounds;
    const point = () => ({
      lon: west + (0.1 + Math.random() * 0.8) * (east - west),
      lat: south + (0.1 + Math.random() * 0.8) * (north - south),
    });
    append(Array.from({ length: count }, () => ({ origin: point(), destination: point() })));
  };
  const paste = () => {
    try {
      append(readRoutes(text));
      setText("");
      setError("");
    } catch (cause) {
      setError(cause instanceof SyntaxError ? "Check the route JSON." : (cause as Error).message);
    }
  };
  return (
    <details className="route-batch">
      <summary>Paste or generate routes</summary>
      <label>One start and destination per line, or a JSON array
        <textarea rows={3} value={text} onChange={(event) => setText(event.target.value)} placeholder="lon, lat, lon, lat" />
      </label>
      {error && <p role="alert">{error}</p>}
      <button type="button" className="btn btn-small" onClick={paste} disabled={!text.trim()}>Add routes</button>
      <div className="journey-actions">
        <input type="number" min={1} max={2000} value={count} onChange={(event) => setCount(Number(event.target.value))} aria-label="Random route count" />
        <button type="button" className="btn btn-small" onClick={generate} disabled={!hasViewport || !Number.isInteger(count) || count < 1 || count > 2000}>Scatter routes in view</button>
      </div>
    </details>
  );
}
