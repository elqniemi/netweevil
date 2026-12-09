import { Suspense, lazy, useMemo, useRef, useState } from "react";
import type { ServiceInfo } from "../api/types";
import { toCurl } from "../api/client";
import { copyText } from "../geo/export";
import { PALETTE, markerInk, routeColor, slotColor } from "../geo/features";
import { currentPlan, runTool } from "../state/run";
import { selectedModes } from "../state/transitModes";
import {
  addRoute,
  clearRoutes,
  clearSlots,
  emptyRoute,
  nextPointId,
  removePoint,
  removeRoute,
  removeVia,
  resetForm,
  setActiveRoute,
  setFormValue,
  setPoints,
  setRoutes,
  setRouteEnd,
  getState,
  setState,
  swapRoute,
  updatePoint,
  updateVia,
  useStore,
  type InputPoint,
  type RouteInput,
  type ToolId,
} from "../state/store";
import { TOOL_BY_ID, fieldDefaults, requestPath, type Field, type SlotDef, type ToolDef } from "../tools/registry";
import { Icon } from "./icons";
import { TrafficBadge, TrafficPanel } from "./TrafficPanel";
import { formatClock, parseClock, stopLetter } from "../tools/clock";
import { IndoorSitePanel } from "./IndoorSitePanel";
import { CellsPanel } from "./CellsPanel";
import { CostModelInputs } from "./CostModelInputs";
import { jobFromRow, parsePointTable } from "../geo/pointFiles";

// Single-tool panels, loaded when their tool is first opened.
const SimulationPanel = lazy(() => import("./SimulationPanel").then((m) => ({ default: m.SimulationPanel })));
const GtfsEditorPanel = lazy(() => import("./GtfsEditorPanel").then((m) => ({ default: m.GtfsEditorPanel })));
const FleetInputs = lazy(() => import("./FleetInputs").then((m) => ({ default: m.FleetInputs })));
const SitingInputs = lazy(() => import("./SitingInputs").then((m) => ({ default: m.SitingInputs })));

interface Props {
  service: ServiceInfo | null;
}

export function ToolPanel({ service }: Props) {
  const toolId = useStore((s) => s.tool);
  const open = useStore((s) => s.settingsOpen);
  const tool = TOOL_BY_ID[toolId];
  return (
    <section className={`tool-panel${open ? "" : " is-collapsed"}${tool.input === "cells" ? " is-full" : ""}`} aria-label={tool.label}>
      <div className="tool-head">
        <div className="tool-title-row">
          <h1>{tool.label}</h1>
          <button type="button" className="icon-btn tool-collapse" onClick={() => setState({ settingsOpen: !open })} title={open ? "Hide settings" : "Show settings"} aria-label={open ? "Hide settings" : "Show settings"} aria-expanded={open}>
            <Icon name={open ? "chevron-up" : "chevron-down"} />
          </button>
        </div>
        {open && <p className="tool-desc">{tool.description}</p>}
        {open && tool.group === "transit" && service?.loaded_transit_feeds.some((feed) => feed.agency_timezone === "Asia/Hong_Kong") && <p className="style-note">MTR and light rail use community estimated times. Surface services use Transport Department headways. Choose a date inside the imported service window.</p>}
      </div>
      {open && tool.input !== "editor" && tool.input !== "cells" && (
        <>
          {tool.group === "indoor" && <IndoorSitePanel tool={tool.id} />}
          <ProfilePicker tool={tool} service={service} />
          {tool.fields.some((f) => f.key === "traffic") && <TrafficBadge />}
          {tool.input === "routes" && <RoutesEditor tool={tool} />}
          {tool.inputs !== "siting" && <PointsEditor tool={tool} />}
          {tool.inputs && <Suspense fallback={<p className="muted">Loading…</p>}>{tool.inputs === "fleet" ? <FleetInputs service={service} /> : <SitingInputs service={service} />}</Suspense>}
          <FormFields tool={tool} service={service} />
        </>
      )}
      {tool.id === "traffic" && <TrafficPanel service={service} open={open} />}
      {tool.input === "cells" ? (
        open ? <CellsPanel /> : null
      ) : tool.input === "editor" || tool.id === "simulation" ? (
        open ? (
          <Suspense fallback={<p className="muted">Loading…</p>}>{tool.input === "editor" ? <GtfsEditorPanel service={service} /> : <SimulationPanel service={service} />}</Suspense>
        ) : null
      ) : (
        <RunBar tool={tool} service={service} />
      )}
    </section>
  );
}

function ProfilePicker({ tool, service }: { tool: ToolDef; service: ServiceInfo | null }) {
  const profileId = useStore((s) => s.profileId);
  const feedId = useStore((s) => s.feedId);
  const form = useStore((s) => s.form[tool.id]);
  const engineMode = String(form?.engine_mode ?? "auto");
  const compare = useStore((s) => s.compareProfiles);
  const showEngine = ["route", "od", "matrix", "accessibility"].includes(tool.id);
  const showFeed = tool.group === "transit";
  const showCompare = tool.usesProfile && !!tool.buildEach;
  const active = profileId ?? service?.default_profile_id ?? "";
  const others = (service?.loaded_profiles ?? []).filter((p) => p.profile_id !== active);
  if (!tool.usesProfile && !showFeed) return null;
  const toggleCompare = (id: string) => setState((prev) => ({ compareProfiles: prev.compareProfiles.includes(id) ? prev.compareProfiles.filter((x) => x !== id) : [...prev.compareProfiles, id] }));
  return (
    <div className="picker-row">
      {tool.usesProfile && (
        <label className="field">
          <span>Profile</span>
          <select value={profileId ?? service?.default_profile_id ?? ""} onChange={(e) => setState({ profileId: e.target.value })}>
            {(service?.loaded_profiles ?? []).map((p) => (
              <option key={p.profile_id} value={p.profile_id}>
                {p.profile_id} ({p.mode})
              </option>
            ))}
            {!service && <option value="">Loading…</option>}
          </select>
          <small className="muted">{service?.loaded_profiles.find((p) => p.profile_id === active)?.label}</small>
          <WalkingProfileHint profile={active} service={service} />
        </label>
      )}
      {showFeed && (
        <label className="field">
          <span>Transit feed</span>
          <select value={feedId ?? service?.loaded_transit_feeds[0]?.feed_id ?? ""} onChange={(e) => setState({ feedId: e.target.value })}>
            {(service?.loaded_transit_feeds ?? []).map((f) => (
              <option key={f.feed_id} value={f.feed_id}>
                {f.feed_id}
              </option>
            ))}
            {service && service.loaded_transit_feeds.length === 0 && <option value="">No feed loaded</option>}
          </select>
        </label>
      )}
      {showEngine && (
        <label className="field">
          <span>Turn restrictions</span>
          <select value={engineMode} onChange={(e) => setFormValue(tool.id, "engine_mode", e.target.value)}>
            <option value="auto">all restrictions</option>
            <option value="ignore_multi_edge_restrictions">ignore multi-edge restrictions</option>
          </select>
        </label>
      )}
      {showCompare && others.length > 0 && (
        <div className="field field-wide compare-row">
          <span>Compare with</span>
          <div className="chip-row">
            {others.map((p) => (
              <button key={p.profile_id} type="button" className={`chip${compare.includes(p.profile_id) ? " is-active" : ""}`} onClick={() => toggleCompare(p.profile_id)} title={p.label}>
                {p.profile_id} <span className="muted">({p.mode})</span>
              </button>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

function WalkingProfileHint({ profile, service }: { profile: string; service: ServiceInfo | null }) {
  const fastest = profile === "pedestrian_multilayer" ? "pedestrian_fastest_multilayer"
    : profile === "pedestrian_step_free_multilayer" ? "pedestrian_step_free_fastest_multilayer" : null;
  if (!fastest) return null;
  return <small className="muted">This profile favours covered paths and reduced climbing, which can lengthen routes.{service?.loaded_profiles.some(p => p.profile_id === fastest) && <> Choose {fastest} for fastest walking.</>}</small>;
}

// --- Routes (shared start/end pairs) ---

function coord(p: InputPoint | null): string {
  return p ? `${p.lon.toFixed(4)}, ${p.lat.toFixed(4)}` : "";
}

function RoutesEditor({ tool }: { tool: ToolDef }) {
  const routes = useStore((s) => s.routes);
  const activeRoute = useStore((s) => s.activeRoute);
  const activeEnd = useStore((s) => s.activeEnd);
  // Only whether a view exists: the bounds are read on click, so a map move does not render the list again.
  const hasViewport = useStore((s) => s.viewport.bbox !== null);
  const [count, setCount] = useState(10);
  const [pasteOpen, setPasteOpen] = useState(false);
  const [pasteText, setPasteText] = useState("");
  const view3d = useStore((s) => s.mapStyle.view3d);
  // Swatches use the map's colours, which follow the basemap tone.
  useStore((s) => s.mapTone);
  const multi = routes.length > 1;
  const active = routes[Math.min(activeRoute, routes.length - 1)];
  const showAltitude = view3d || [active?.origin?.z, active?.destination?.z].some((z) => typeof z === "number" && Number.isFinite(z));
  const placed = routes.filter((r) => r.origin && r.destination).length;

  const scatter = () => {
    const viewport = getState().viewport.bbox;
    if (!viewport) return;
    const [w, s, e, n] = viewport;
    const padX = (e - w) * 0.1;
    const padY = (n - s) * 0.1;
    const random = (prefix: string): InputPoint => ({
      id: nextPointId(prefix),
      lon: w + padX + Math.random() * (e - w - 2 * padX),
      lat: s + padY + Math.random() * (n - s - 2 * padY),
    });
    const generated = Array.from({ length: Math.max(1, count) }, () => ({ ...emptyRoute(), origin: random("origin"), destination: random("destination") }));
    const kept = routes.filter((r) => r.origin || r.destination);
    setRoutes([...kept, ...generated], kept.length);
  };

  const applyPaste = () => {
    const parsed: RouteInput[] = [];
    const point = (prefix: string, lon: number, lat: number, z?: unknown): InputPoint => ({ id: nextPointId(prefix), lon, lat, ...(typeof z === "number" && Number.isFinite(z) ? { z } : {}) });
    try {
      const value = JSON.parse(pasteText);
      const list = Array.isArray(value) ? value : Array.isArray((value as { routes?: unknown[] }).routes) ? (value as { routes: unknown[] }).routes : [];
      for (const item of list as Record<string, unknown>[]) {
        const o = item.origin as Record<string, unknown> | undefined;
        const d = item.destination as Record<string, unknown> | undefined;
        if (o && d && typeof o.lon === "number" && typeof o.lat === "number" && typeof d.lon === "number" && typeof d.lat === "number") {
          parsed.push({ ...emptyRoute(), origin: point("origin", o.lon, o.lat, o.z), destination: point("destination", d.lon, d.lat, d.z) });
        } else if (Array.isArray(item) && item.length >= 4 && item.every((v) => typeof v === "number")) {
          parsed.push({ ...emptyRoute(), origin: point("origin", item[0], item[1]), destination: point("destination", item[2], item[3]) });
        }
      }
    } catch {
      // Fall back to four numbers per line: "lon lat lon lat" with any separators.
      for (const line of pasteText.split(/\n/)) {
        const nums = line.match(/-?\d+(?:\.\d+)?/g)?.map(Number) ?? [];
        if (nums.length >= 4) parsed.push({ ...emptyRoute(), origin: point("origin", nums[0], nums[1]), destination: point("destination", nums[2], nums[3]) });
      }
    }
    if (parsed.length) {
      const kept = routes.filter((r) => r.origin || r.destination);
      setRoutes([...kept, ...parsed], kept.length);
      setPasteText("");
      setPasteOpen(false);
    }
  };

  return (
    <div className="points routes">
      <div className="points-head">
        <span className="section-title">{multi ? `${routes.length} routes` : "Start and end"}</span>
        <button type="button" className="btn btn-ghost btn-small" onClick={() => addRoute()}>
          Add route
        </button>
        {(placed > 0 || multi) && (
          <button type="button" className="btn btn-ghost btn-small" onClick={clearRoutes}>
            Clear
          </button>
        )}
      </div>
      <ul className="route-list">
        {routes.slice(0, 80).map((route, index) => {
          const isActive = index === activeRoute;
          const color = multi ? routeColor(index) : PALETTE.crimson;
          return (
            <li key={route.id} className={`route-row${isActive ? " is-active" : ""}`}>
              <button type="button" className="route-swatch" style={{ background: color, color: markerInk() }} onClick={() => setActiveRoute(index)} title="Make this the active route" aria-label={`Route ${index + 1}`} aria-pressed={isActive}>
                {multi ? index + 1 : ""}
              </button>
              <EndButton label="A" point={route.origin} active={isActive && activeEnd === "origin"} onClick={() => setActiveRoute(index, "origin")} />
              <EndButton label="B" point={route.destination} active={isActive && activeEnd === "destination"} onClick={() => setActiveRoute(index, "destination")} />
              <button type="button" className="icon-btn" onClick={() => swapRoute(index)} title="Swap start and end" aria-label="Swap start and end" disabled={!route.origin && !route.destination}>
                <Icon name="swap" />
              </button>
              <button type="button" className="icon-btn" onClick={() => removeRoute(index)} aria-label="Remove route" title="Remove route">
                <Icon name="close" />
              </button>
            </li>
          );
        })}
        {routes.length > 80 && <li className="muted">and {routes.length - 80} more</li>}
      </ul>
      {showAltitude && active && <div className="altitude-inputs">
        {(["origin", "destination"] as const).map((end) => <label key={end}>{end === "origin" ? "A" : "B"} altitude m<input type="number" step={0.1} placeholder="auto snap" disabled={!active[end]} value={active[end]?.z ?? ""} onChange={(e) => {
          const point = active[end];
          if (point) setRouteEnd(activeRoute, end, { ...point, z: e.target.value === "" ? undefined : Number(e.target.value) });
        }} /></label>)}
      </div>}
      {showAltitude && active && <p className="style-note">Moving a marker clears its fixed elevation.</p>}
      {tool.usesVias && active && active.vias.length > 0 && (
        <ul className="point-list via-list">
          {active.vias.map((via, v) => (
            <li key={`${via.id}-${v}`}>
              <span className="point-index">via {v + 1}</span>
              <span className="point-coord">{coord(via)}</span>
              <select value={via.kind ?? "break"} onChange={(e) => updateVia(activeRoute, v, { kind: e.target.value })} aria-label="Stop kind">
                <option value="break">break</option>
                <option value="through">through</option>
              </select>
              <button type="button" className="icon-btn" onClick={() => removeVia(activeRoute, v)} aria-label="Remove via" title="Remove via">
                <Icon name="close" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="slot-body">
        <div className="slot-actions">
          <input type="number" min={1} max={2000} value={count} onChange={(e) => setCount(Number(e.target.value))} aria-label="Random route count" />
          <button type="button" className="btn btn-small" onClick={scatter} disabled={!hasViewport}>
            Scatter routes in view
          </button>
          <button type="button" className="btn btn-ghost btn-small" onClick={() => setPasteOpen((v) => !v)}>
            Paste
          </button>
        </div>
        {pasteOpen && (
          <div className="paste">
            <textarea rows={4} value={pasteText} onChange={(e) => setPasteText(e.target.value)} placeholder={'[{"origin":{"lon":6.56,"lat":53.22},"destination":{"lon":6.6,"lat":53.2}}] or one "lon,lat,lon,lat" per line'} />
            <button type="button" className="btn btn-small" onClick={applyPaste}>
              Add routes
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

function EndButton({ label, point, active, onClick }: { label: string; point: InputPoint | null; active: boolean; onClick: () => void }) {
  return (
    <button type="button" className={`route-end${active ? " is-target" : ""}${point ? "" : " is-empty"}`} onClick={onClick} title={point ? `Next click moves ${label}` : `Next click places ${label}`}>
      <span className="route-end-label">{label}</span>
      <span className="route-end-coord">{point ? coord(point) : "Click the map"}</span>
    </button>
  );
}

// --- Slot points (tools with their own point lists) ---

function PointsEditor({ tool }: { tool: ToolDef }) {
  const points = useStore((s) => s.points);
  const activeSlot = useStore((s) => s.activeSlot[tool.id]) ?? tool.slots[0]?.id;
  // Only whether a view exists: the bounds are read on click, so a map move does not render the list again.
  const hasViewport = useStore((s) => s.viewport.bbox !== null);
  if (!tool.slots.length) return null;
  const total = tool.slots.reduce((n, slot) => n + (points[slot.id]?.length ?? 0), 0);
  return (
    <div className="points">
      <div className="points-head">
        <span className="section-title">Points</span>
        {total > 0 && (
          <button type="button" className="btn btn-ghost btn-small" onClick={() => clearSlots(tool.slots.map((s) => s.id))}>
            Clear
          </button>
        )}
      </div>
      {tool.slots.map((slot) => (
        <SlotRow key={slot.id} tool={tool} slot={slot} points={points[slot.id] ?? []} active={activeSlot === slot.id} hasViewport={hasViewport} />
      ))}
    </div>
  );
}

export function SlotRow({ tool, slot, points, active, hasViewport }: { tool: ToolDef; slot: SlotDef; points: InputPoint[]; active: boolean; hasViewport: boolean }) {
  const [randomCount, setRandomCount] = useState(slot.max === 1 ? 1 : 20);
  const [pasteOpen, setPasteOpen] = useState(false);
  const [pasteText, setPasteText] = useState("");
  const [fileNote, setFileNote] = useState<{ text: string; error: boolean } | null>(null);
  // In a long list only the row being edited shows its service time and window.
  const [timingRow, setTimingRow] = useState<number | null>(null);
  const fileInput = useRef<HTMLInputElement | null>(null);
  useStore((s) => s.mapTone);
  const color = slotColor(slot.id);
  const multi = slot.max !== 1;

  const scatter = () => {
    const viewport = getState().viewport.bbox;
    if (!viewport) return;
    const [w, s, e, n] = viewport;
    // Keep away from the edges so snapping has network nearby.
    const padX = (e - w) * 0.1;
    const padY = (n - s) * 0.1;
    const generated: InputPoint[] = Array.from({ length: Math.max(1, randomCount) }, () => ({
      id: nextPointId(slot.idPrefix ?? slot.id),
      lon: w + padX + Math.random() * (e - w - 2 * padX),
      lat: s + padY + Math.random() * (n - s - 2 * padY),
    }));
    setPoints(slot.id, multi ? [...points, ...generated] : generated.slice(0, 1));
  };

  const loadFile = async (file: File | undefined) => {
    if (!file) return;
    try {
      const table = parsePointTable(await file.text());
      const taken = new Set(points.map((p) => p.id));
      const loaded: InputPoint[] = table.rows.map((row) => {
        const point = jobFromRow(row, nextPointId(slot.idPrefix ?? slot.id));
        // Ids must stay distinct when a file is loaded twice.
        const id = taken.has(point.id) ? nextPointId(slot.idPrefix ?? slot.id) : point.id;
        taken.add(id);
        return Object.fromEntries(Object.entries({ ...point, id }).filter(([, v]) => v !== undefined)) as unknown as InputPoint;
      });
      if (!loaded.length) throw new Error("The file has no points");
      setPoints(slot.id, multi ? [...points, ...loaded] : loaded.slice(0, 1));
      setFileNote({ text: `${loaded.length.toLocaleString("en-US")} points added from ${file.name}${table.skipped ? `, ${table.skipped} rows without a position skipped` : ""}.`, error: false });
    } catch (cause) {
      setFileNote({ text: (cause as Error).message, error: true });
    } finally {
      if (fileInput.current) fileInput.current.value = "";
    }
  };

  const applyPaste = () => {
    const parsed: InputPoint[] = [];
    try {
      const value = JSON.parse(pasteText);
      const list = Array.isArray(value) ? value : Array.isArray((value as { points?: unknown[] }).points) ? (value as { points: unknown[] }).points : [];
      for (const item of list as Record<string, unknown>[]) {
        if (typeof item.lon === "number" && typeof item.lat === "number") {
          parsed.push({ id: String(item.id ?? nextPointId(slot.idPrefix ?? slot.id)), lon: item.lon, lat: item.lat, z: typeof item.z === "number" ? item.z : undefined, weight: typeof item.weight === "number" ? item.weight : undefined });
        }
      }
    } catch {
      // Fall back to "lon,lat" or "lon lat" per line.
      for (const line of pasteText.split(/\n/)) {
        const m = line.trim().match(/^(-?\d+(?:\.\d+)?)[ ,;\t]+(-?\d+(?:\.\d+)?)/);
        if (m) parsed.push({ id: nextPointId(slot.idPrefix ?? slot.id), lon: Number(m[1]), lat: Number(m[2]) });
      }
    }
    if (parsed.length) {
      setPoints(slot.id, multi ? [...points, ...parsed] : parsed.slice(0, 1));
      setPasteText("");
      setPasteOpen(false);
    }
  };

  return (
    <div className={`slot${active ? " is-active" : ""}`}>
      <button type="button" className="slot-head" onClick={() => setState((prev) => ({ activeSlot: { ...prev.activeSlot, [tool.id]: slot.id } }))} title="Map clicks add points here" aria-pressed={active}>
        <span className="slot-swatch" style={{ background: color }} />
        <span className="slot-label">{slot.label}</span>
        <span className="slot-count">{points.length}</span>
      </button>
      {active && (
        <div className="slot-body">
          {slot.hint && <div className="muted">{slot.hint}</div>}
          <div className="slot-actions">
            {multi && <input type="number" min={1} max={5000} value={randomCount} onChange={(e) => setRandomCount(Number(e.target.value))} aria-label="Random point count" />}
            <button type="button" className="btn btn-small" onClick={scatter} disabled={!hasViewport}>
              {multi ? "Scatter in view" : "Random in view"}
            </button>
            <button type="button" className="btn btn-ghost btn-small" onClick={() => setPasteOpen((v) => !v)}>
              Paste
            </button>
            {slot.file && (
              <>
                <button type="button" className="btn btn-ghost btn-small" onClick={() => fileInput.current?.click()} title="CSV with a header row, or GeoJSON points">
                  Load file
                </button>
                <input ref={fileInput} type="file" accept=".csv,.geojson,.json,text/csv,application/geo+json" hidden onChange={(e) => void loadFile(e.target.files?.[0])} aria-label={`${slot.label} file`} />
              </>
            )}
          </div>
          {fileNote && <div className={fileNote.error ? "error-text" : "muted"} role={fileNote.error ? "alert" : "status"}>{fileNote.text}</div>}
          {pasteOpen && (
            <div className="paste">
              <textarea rows={4} value={pasteText} onChange={(e) => setPasteText(e.target.value)} placeholder={'[{"id":"a","lon":6.56,"lat":53.22}] or one "lon,lat" per line'} />
              <button type="button" className="btn btn-small" onClick={applyPaste}>
                Add points
              </button>
            </div>
          )}
          {points.length > 0 && (
            <ul className="point-list">
              {points.slice(0, 60).map((p, index) => (
                <li key={`${p.id}-${index}`} className={slot.timed || slot.ways ? "point-row-wrap" : undefined}>
                  <span className="point-index">{slot.timed && !slot.numbered ? stopLetter(index) : index + 1}</span>
                  <input value={p.id} onChange={(e) => updatePoint(slot.id, index, { id: e.target.value })} aria-label="Point id" />
                  <span className="point-coord">
                    {p.lon.toFixed(5)}, {p.lat.toFixed(5)}
                  </span>
                  {slot.weighted && (
                    <input type="number" className="point-weight" step={0.5} min={0} value={p.weight ?? 1} onChange={(e) => updatePoint(slot.id, index, { weight: Number(e.target.value) })} aria-label={slot.weightLabel ?? "Weight"} title={slot.weightLabel ?? "Demand weight"} />
                  )}
                  {slot.numbered && slot.timed && !hasTiming(p) && (
                    <button type="button" className="btn btn-ghost btn-small" onClick={() => setTimingRow(timingRow === index ? null : index)} aria-expanded={timingRow === index} title="Service time and time window of this job">
                      Times
                    </button>
                  )}
                  <button type="button" className="icon-btn" onClick={() => removePoint(slot.id, index)} aria-label="Remove point" title="Remove point">
                    <Icon name="close" />
                  </button>
                  {slot.timed && (!slot.numbered || timingRow === index || hasTiming(p)) && <StopTiming slot={slot.id} index={index} point={p} />}
                  {slot.ways && (
                    <span className="point-extra muted">
                      {p.way_id === undefined ? "finding the nearest road…" : `way ${p.way_id}${p.way_name ? ` · ${p.way_name}` : ""}`}
                    </span>
                  )}
                </li>
              ))}
              {points.length > 60 && <li className="muted">and {points.length - 60} more</li>}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

function hasTiming(p: InputPoint): boolean {
  return p.service_s !== undefined || p.earliest_s !== undefined || p.latest_s !== undefined;
}

/** Service time and time window of one trip stop, on the trip clock. */
function StopTiming({ slot, index, point }: { slot: string; index: number; point: InputPoint }) {
  const clock = (key: "earliest_s" | "latest_s", label: string) => (
    <input
      type="time"
      value={formatClock(point[key]).slice(0, 5)}
      onChange={(e) => updatePoint(slot, index, { [key]: e.target.value === "" ? undefined : parseClock(e.target.value) })}
      aria-label={label}
      title={label}
    />
  );
  return (
    <span className="point-extra stop-timing">
      <label title="Service time at this stop (s); blank uses the default">
        service
        <input
          type="number"
          min={0}
          step={60}
          className="point-weight"
          placeholder="default"
          value={point.service_s ?? ""}
          onChange={(e) => updatePoint(slot, index, { service_s: e.target.value === "" ? undefined : Number(e.target.value) })}
        />
        s
      </label>
      <label>
        window {clock("earliest_s", "Window opens")}–{clock("latest_s", "Window closes")}
      </label>
    </span>
  );
}

// --- Form ---

function FormFields({ tool, service }: { tool: ToolDef; service: ServiceInfo | null }) {
  const form = useStore((s) => s.form[tool.id]) ?? {};
  const merged = useMemo(() => ({ ...fieldDefaults(tool), ...form }), [tool, form]);
  const [openGroups, setOpenGroups] = useState<Record<string, boolean>>({});
  const groups: { name: string | undefined; fields: Field[] }[] = [];
  for (const field of tool.fields) {
    if (field.when && !field.when(merged)) continue;
    const last = groups[groups.length - 1];
    if (last && last.name === field.group) last.fields.push(field);
    else groups.push({ name: field.group, fields: [field] });
  }
  return (
    <div className="form">
      {groups.map((group, i) =>
        group.name ? (
          <details key={`${group.name}-${i}`} open={openGroups[group.name] ?? false} onToggle={(e) => setOpenGroups((g) => ({ ...g, [group.name!]: (e.target as HTMLDetailsElement).open }))}>
            <summary>{group.name}</summary>
            <div className="form-grid">
              {group.fields.map((f) => (
                <FieldControl key={f.key} tool={tool.id} field={f} value={merged[f.key]} service={service} />
              ))}
            </div>
          </details>
        ) : (
          <div className="form-grid" key={`ungrouped-${i}`}>
            {group.fields.map((f) => (
              <FieldControl key={f.key} tool={tool.id} field={f} value={merged[f.key]} service={service} />
            ))}
          </div>
        ),
      )}
    </div>
  );
}

function FieldControl({ tool, field, value, service }: { tool: ToolId; field: Field; value: unknown; service: ServiceInfo | null }) {
  const set = (v: unknown) => setFormValue(tool, field.key, v);
  if (field.type === "multiselect") {
    const options = typeof field.options === "function" ? field.options(service) : (field.options ?? []);
    let selected: string[] = [];
    let error: string | null = null;
    const defaults = Array.isArray(field.default) ? field.default.map(String) : options.map((option) => option.value);
    try { selected = selectedModes(value, options.map((option) => option.value), defaults); }
    catch (cause) { error = (cause as Error).message; }
    return (
      <fieldset className="field field-wide mode-selection">
        <legend>{field.label}</legend>
        <div className="mode-selection-actions">
          <button type="button" className="btn btn-ghost btn-small" onClick={() => set(options.map((option) => option.value))}>Allow all</button>
          <button type="button" className="btn btn-ghost btn-small" onClick={() => set([])}>Allow none</button>
        </div>
        <div className="mode-selection-options">
          {options.map((option) => (
            <label key={option.value} className="field field-check">
              <input type="checkbox" checked={selected.includes(option.value)} onChange={(event) => set(event.target.checked ? [...selected, option.value] : selected.filter((mode) => mode !== option.value))} />
              <span>{option.label}</span>
            </label>
          ))}
        </div>
        {error && <small role="alert">{error}</small>}
        {!error && !selected.length && <small className="muted">No transit modes allowed.</small>}
        {field.hint && <small className="muted">{field.hint}</small>}
      </fieldset>
    );
  }
  if (field.type === "cost_model") return <CostModelInputs value={value} onChange={set} breakdown={tool === "route" || tool === "od" || tool === "matrix"} />;
  if (field.type === "checkbox") {
    return (
      <label className="field field-check">
        <input type="checkbox" checked={value === true} onChange={(e) => set(e.target.checked)} />
        <span>{field.label}</span>
      </label>
    );
  }
  if (field.type === "select") {
    const options = typeof field.options === "function" ? field.options(service) : (field.options ?? []);
    return (
      <label className="field">
        <span>{field.label}</span>
        <select value={String(value ?? "")} onChange={(e) => set(e.target.value)}>
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
        {(field.key === "pedestrian_profile_id" || field.key === "transfer_profile_id") && <WalkingProfileHint profile={String(value ?? "")} service={service} />}
      </label>
    );
  }
  if (field.type === "clock") {
    let error: string | null = null;
    try {
      parseClock(value);
    } catch (cause) {
      error = (cause as Error).message;
    }
    return (
      <label className="field">
        <span>{field.label}</span>
        <input type="text" inputMode="numeric" value={String(value ?? "")} placeholder="HH:MM" onChange={(e) => set(e.target.value)} />
        {error ? <small role="alert">{error}</small> : field.hint && <small className="muted">{field.hint}</small>}
      </label>
    );
  }
  if (field.type === "json") {
    return (
      <label className="field field-wide">
        <span>{field.label}</span>
        <textarea rows={2} value={String(value ?? "")} onChange={(e) => set(e.target.value)} placeholder={field.placeholder} spellCheck={false} />
        {field.hint && <small className="muted">{field.hint}</small>}
      </label>
    );
  }
  return (
    <label className="field">
      <span>{field.label}</span>
      <input
        type={field.type === "number" ? "number" : "text"}
        value={value === undefined || value === null ? "" : String(value)}
        step={field.step}
        min={field.min}
        placeholder={field.placeholder}
        onChange={(e) => set(field.type === "number" ? (e.target.value === "" ? undefined : Number(e.target.value)) : e.target.value)}
      />
      {field.hint && <small className="muted">{field.hint}</small>}
    </label>
  );
}

// --- Request preview and run ---

/** "Network explorer" becomes "network explorer"; an acronym such as "OD pairs" keeps its capitals. */
function lowerFirst(label: string): string {
  const first = label.split(" ")[0];
  return first.length > 1 && first === first.toUpperCase() ? label : label.charAt(0).toLowerCase() + label.slice(1);
}

function RunBar({ tool, service }: { tool: ToolDef; service: ServiceInfo | null }) {
  const running = useStore((s) => s.running);
  const format = useStore((s) => s.format);
  const live = useStore((s) => s.live);
  const apiBase = useStore((s) => s.apiBase);
  const raw = useStore((s) => s.raw[tool.id] ?? null);
  // Before the first run the results area says what is missing; after it, the hint sits under the button.
  const hasResult = useStore((s) => s.result !== null);
  // Re-derive the preview when points, routes or form values change.
  useStore((s) => s.points);
  useStore((s) => s.routes);
  useStore((s) => s.form[tool.id]);
  useStore((s) => s.profileId);
  useStore((s) => s.feedId);
  useStore((s) => (tool.inputs === "siting" ? s.files : null));
  // Only the tools that send the map view need to follow it.
  useStore((s) => (tool.input === "viewport" ? s.viewport : null));
  const [showJson, setShowJson] = useState(false);
  const [copied, setCopied] = useState<string | null>(null);
  const plan = currentPlan(tool.id, service);
  const first = plan.requests[0]?.body ?? null;
  const previewText = raw ?? (first ? JSON.stringify(first, null, 2) : "");
  const count = plan.requests.length;

  const run = () => {
    void runTool(tool.id, { fit: true });
  };

  const copy = async (what: "json" | "curl") => {
    const text = what === "json" ? previewText : toCurl(apiBase, tool.supportsGeojson && format === "geojson" ? `${tool.path}?format=geojson` : tool.path, first);
    if (await copyText(text)) {
      setCopied(what);
      setTimeout(() => setCopied(null), 1200);
    }
  };

  return (
    <>
      <details className="request-group" open={showJson} onToggle={(e) => {
          const group = e.currentTarget;
          setShowJson(group.open);
          // The group is the last one in the form: bring the opened editor above the run bar.
          if (group.open) requestAnimationFrame(() => group.scrollIntoView({ block: "nearest" }));
        }}
      >
        <summary title="The request that Run sends, and the response format">Request</summary>
        {showJson && (
          <div className="json-editor">
            <div className="json-editor-head">
              <code className="endpoint">{tool.method} {requestPath(tool, format)}</code>
              {tool.supportsGeojson && (
                <div className="segmented" role="group" aria-label="Response format">
                  <button type="button" className={format === "json" ? "is-active" : ""} onClick={() => setState({ format: "json" })}>
                    JSON
                  </button>
                  <button type="button" className={format === "geojson" ? "is-active" : ""} onClick={() => setState({ format: "geojson" })}>
                    GeoJSON
                  </button>
                </div>
              )}
            </div>
            <textarea
              value={previewText}
              spellCheck={false}
              onChange={(e) => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: e.target.value } }))}
              rows={12}
              aria-label="Request JSON"
            />
            <div className="json-editor-actions">
              <span className="muted">{count > 1 ? `First of ${count} requests` : ""}</span>
              <span className="spacer" />
              <button type="button" className="btn btn-ghost btn-small" onClick={() => copy("json")}>
                {copied === "json" ? "Copied" : "Copy JSON"}
              </button>
              <button type="button" className="btn btn-ghost btn-small" onClick={() => copy("curl")}>
                {copied === "curl" ? "Copied" : "Copy curl"}
              </button>
              <button
                type="button"
                className="btn btn-ghost btn-small"
                onClick={() => {
                  resetForm(tool.id);
                }}
              >
                Reset
              </button>
            </div>
          </div>
        )}
      </details>
      <div className="run-bar">
        <div className="run-row">
          <button type="button" className="btn btn-primary" onClick={run} disabled={running || !!plan.error}>
            {running ? "Running…" : count > 1 ? `Run ${count} routes` : (tool.runLabel ?? `Run ${lowerFirst(tool.label)}`)}
          </button>
          {tool.live && (
            <label className="field-check live-toggle" title="Run again whenever a marker moves or an option changes">
              <input type="checkbox" checked={live} onChange={(e) => setState({ live: e.target.checked })} />
              <span>Run on change</span>
            </label>
          )}
        </div>
        {raw !== null && <div className="request-override-notice" role="status">
          <span>{/^\s*\{\s*"vroom"/.test(raw) ? "A VROOM problem is loaded, so the form is ignored." : "The request JSON was edited, so form changes are ignored."}</span>
          <button type="button" className="btn btn-small" onClick={() => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: null } }))}>Use the form</button>
        </div>}
        {plan.error && (hasResult || plan.raw) && <div className="hint-text">{plan.error}</div>}
      </div>
    </>
  );
}
