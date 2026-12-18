import { PointEntry } from "../workspace/PointEntry";
import { RouteEditor } from "../workspace/RouteEditor";
import { Options, ProfileControl, withTurnRestrictions } from "../workspace/Options";
import { releaseClickTarget, setClickTarget } from "../state/mapEdit";
import * as routeActions from "../state/store";
import { Suspense, lazy, useState } from "react";
import type { ServiceInfo } from "../api/types";
import { apiRequest, toCurl } from "../api/client";
import { copyText } from "../geo/export";
import { routeColor, slotColor } from "../geo/features";
import { LIVE_INPUT_LIMIT, cancelRun, currentPlan, liveTooLarge, runTool } from "../state/run";
import { fmtBytes, fmtNumber } from "./format";

/** Above this size the request editor shows a note in place of the text. */
const MAX_EDITOR_CHARS = 1_000_000;
import { RunProgress } from "./ProgressBar";
import { PointFileLoad, serverPointReader } from "./PointFileLoad";
import { POINT_FILE_ACCEPT } from "../api/points";
import { selectedModes } from "../state/transitModes";
import {
  clearRoutes,
  clearSlots,
  nextPointId,
  removePoint,
  resetForm,
  setFormValue,
  setPoints,
  setRouteEnd,
  getState,
  setState,
  updatePoint,
  useStore,
  type InputPoint,
  type ToolId,
} from "../state/store";
import { TOOL_BY_ID, fieldDefaults, requestPath, type Field, type SlotDef, type ToolDef } from "../tools/registry";
import { Icon } from "./icons";
import { TrafficBadge, TrafficPanel } from "./TrafficPanel";
import { formatClock, parseClock, stopLetter } from "../tools/clock";
import { IndoorSitePanel } from "./IndoorSitePanel";
import { CellsPanel } from "./CellsPanel";
import { EDITORS } from "../editors/defs";
import { EditsPicker, useChoiceFits } from "../editors/timetable/EditsPicker";
import { listEdits, setEditsLister } from "../editors/timetable/host";
import type { EditSummary } from "../editors/timetable/model";
import { StructuredField } from "./StructuredField";
import { VrpImport } from "./VrpImport";
import { FeedChoiceControl } from "../editors/transit/FeedChoiceControl";

// The edit pickers of the transit tools and forms read the stored edits from the API.
setEditsLister(async () => (await apiRequest<EditSummary[]>(getState().apiBase, "/v1/transit-edits", { tool: "transit_edits" })).data);

// Single-tool panels, loaded when their tool is first opened.
const SimulationPanel = lazy(() => import("./SimulationPanel").then((m) => ({ default: m.SimulationPanel })));
const GtfsEditorPanel = lazy(() => import("./GtfsEditorPanel").then((m) => ({ default: m.GtfsEditorPanel })));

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
        {open && tool.id !== "route" && <p className="tool-desc">{tool.description}</p>}
        {open && tool.group === "transit" && service?.loaded_transit_feeds.some((feed) => feed.agency_timezone === "Asia/Hong_Kong") && <p className="style-note">MTR and light rail use community estimated times. Surface services use Transport Department headways. Choose a date inside the imported service window.</p>}
      </div>
      {open && tool.input !== "editor" && tool.input !== "cells" && (
        <>
          {tool.group === "indoor" && <IndoorSitePanel tool={tool.id} />}
          <ProfilePicker tool={tool} service={service} />
          {tool.fields.some((f) => f.key === "traffic") && <TrafficBadge />}
          {tool.input === "routes" && <RoutesEditor tool={tool} />}
          <PointsEditor tool={tool} />
          <FormFields key={tool.id} tool={tool} service={service} />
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
        <RunBar key={tool.id} tool={tool} service={service} />
      )}
    </section>
  );
}

function ProfilePicker({ tool, service }: { tool: ToolDef; service: ServiceInfo | null }) {
  const profileId = useStore((s) => s.profileId);
  const feedId = useStore((s) => s.feedId);
  const compare = useStore((s) => s.compareProfiles);
  const showFeed = tool.group === "transit";
  const active = profileId ?? service?.default_profile_id ?? "";
  if (!tool.usesProfile && !showFeed) return null;
  const toggleCompare = (id: string) => setState((prev) => ({ compareProfiles: prev.compareProfiles.includes(id) ? prev.compareProfiles.filter((x) => x !== id) : [...prev.compareProfiles, id] }));
  return (
    <div className="picker-row">
      {tool.usesProfile && (
        <ProfileControl
          profiles={service?.loaded_profiles ?? []} selected={active}
          choose={(id) => setState({ profileId: id, compareProfiles: compare.filter((other) => other !== id) })}
          compare={tool.buildEach ? compare : undefined} toggle={toggleCompare}
        >
          <WalkingProfileHint profile={active} service={service} />
        </ProfileControl>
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
      {showFeed && service && !service.loaded_transit_feeds.length && (
        <button className="journey-action" type="button" onClick={() => setState({ setupOpen: true })}>Add a transit feed</button>
      )}
      {showFeed && FEED_CHOICE_TOOLS.has(tool.id) && service && service.loaded_transit_feeds.length > 0 && (
        <div className="field field-wide">
          <FeedChoiceControl call={feedCall} loaded={service.loaded_transit_feeds.map((feed) => feed.feed_id)} feedId={feedId ?? service.loaded_transit_feeds[0]?.feed_id ?? null} />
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

function RoutesEditor({ tool }: { tool: ToolDef }) {
  const routes = useStore((s) => s.routes);
  const activeRoute = useStore((s) => Math.min(s.activeRoute, s.routes.length - 1));
  // Only whether a view exists: the bounds are read on click, so a map move does not render the list again.
  const hasViewport = useStore((s) => s.viewport.bbox !== null);
  const view3d = useStore((s) => s.mapStyle.view3d);
  // Swatches use the map's colours, which follow the basemap tone.
  useStore((s) => s.mapTone);
  const active = routes[activeRoute];
  const showAltitude = view3d || [active?.origin?.z, active?.destination?.z].some((z) => typeof z === "number" && Number.isFinite(z));
  return (
    <RouteEditor
      key={tool.id + active.id}
      hasViewport={hasViewport} routes={routes} index={activeRoute} actions={routeActions} usesVias={tool.usesVias}
      canAddStop={!!tool.usesVias || tool.id === "route"}
      selectWaypoints={() => setState({ tool: "waypoints" })}
      clear={clearRoutes} color={routeColor(activeRoute)}
      setClickTarget={setClickTarget} releaseClickTarget={releaseClickTarget}
      icon={(name) => <Icon name={name} size={15} />}
      readFile={serverPointReader} fileAccept={POINT_FILE_ACCEPT} maxRoutes={maxFileRoutes(tool)}
    >
      {showAltitude && active && <div className="altitude-inputs">
        {(["origin", "destination"] as const).map((end) => <label key={end}>{end === "origin" ? "A" : "B"} altitude m<input type="number" step={0.1} placeholder="auto snap" disabled={!active[end]} value={active[end]?.z ?? ""} onChange={(e) => {
          const point = active[end];
          if (point) setRouteEnd(activeRoute, end, { ...point, z: e.target.value === "" ? undefined : Number(e.target.value) });
        }} /></label>)}
      </div>}
      {showAltitude && active && <p className="style-note">Moving a marker clears its fixed elevation.</p>}
    </RouteEditor>
  );
}

/**
 * Most routes a tool takes from files. A tool that sends one request per
 * route (route, directions, transit) takes as many as "Scatter routes"
 * adds; OD pairs sends all pairs in one request and takes them all.
 */
export function maxFileRoutes(tool: Pick<ToolDef, "buildEach">): number {
  return tool.buildEach ? 2_000 : Infinity;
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

function SlotRow({ tool, slot, points, active, hasViewport }: { tool: ToolDef; slot: SlotDef; points: InputPoint[]; active: boolean; hasViewport: boolean }) {
  useStore((s) => s.mapTone);
  const color = slotColor(slot.id);
  const multi = slot.max !== 1;

  return (
    <div className={`slot${active ? " is-active" : ""}`}>
      <button type="button" className="slot-head" onClick={() => setState((prev) => ({ activeSlot: { ...prev.activeSlot, [tool.id]: slot.id } }))} title="Map clicks add points here" aria-pressed={active}>
        <span className="slot-swatch" style={{ background: color }} />
        <span className="slot-label">{slot.label}</span>
        <span className="slot-count">{points.length}</span>
      </button>
      {active && (
        <div className="slot-body">
          <div className="muted">{slot.hint ?? (multi ? "Click the map to add points." : "Click the map to set the point.")}</div>
          <PointEntry multiple={multi} hasViewport={hasViewport} getBounds={() => getState().viewport.bbox}
            add={(list) => setPoints(slot.id, [...(multi ? points : []), ...list.map((point) => ({ ...point, id: point.id ?? nextPointId(slot.id) }))])} />
          {/* Roads of live traffic are looked up from each click; a file has no roads. */}
          {!slot.ways && <PointFileLoad slot={slot} />}
          {points.length > 0 && (
            <ul className="point-list">
              {points.slice(0, 60).map((p, index) => (
                <li key={`${p.id}-${index}`} className={slot.timed || slot.ways ? "point-row-wrap" : undefined}>
                  <span className="point-index">{slot.timed ? stopLetter(index) : index + 1}</span>
                  <input value={p.id} onChange={(e) => updatePoint(slot.id, index, { id: e.target.value })} aria-label="Point id" />
                  <span className="point-coord">
                    {p.lon.toFixed(5)}, {p.lat.toFixed(5)}
                  </span>
                  {slot.weighted && (
                    <input type="number" className="point-weight" step={0.5} min={0} value={p.weight ?? 1} onChange={(e) => updatePoint(slot.id, index, { weight: Number(e.target.value) })} aria-label="Weight" title="Demand weight" />
                  )}
                  <button type="button" className="icon-btn" onClick={() => removePoint(slot.id, index)} aria-label="Remove point" title="Remove point">
                    <Icon name="close" />
                  </button>
                  {slot.timed && <StopTiming slot={slot.id} index={index} point={p} />}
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
  const merged = { ...fieldDefaults(tool), ...form };
  return (
    <div className="form">
      <Options fields={withTurnRestrictions(tool)} form={merged} grid="form-grid" initiallyOpen={tool.input !== "routes" || tool.group === "transit"}
        render={(field) => <FieldControl key={field.key} tool={tool.id} field={field} value={merged[field.key]} service={service} />} />
    </div>
  );
}

/** The edits of a transit tool: only those whose base fits the tool's feed or feed choice are offered. */
function ToolEditsPicker({ value, onChange, service }: { value: unknown; onChange: (next: string) => void; service: ServiceInfo | null }) {
  const feedId = useStore((s) => s.feedId) ?? service?.loaded_transit_feeds[0]?.feed_id ?? null;
  const fits = useChoiceFits(feedId);
  return <EditsPicker value={value} onChange={onChange} list={listEdits} fits={fits} />;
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
        <select value={String(value ?? field.default ?? "")} onChange={(e) => set(e.target.value)}>
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
        {field.hint && <small className="muted">{field.hint}</small>}
        {(field.key === "pedestrian_profile_id" || field.key === "transfer_profile_id") && <WalkingProfileHint profile={String(value ?? "")} service={service} />}
      </label>
    );
  }
  if (field.type === "edits") {
    return (
      <div className="field">
        <span>{field.label}</span>
        <ToolEditsPicker value={value} onChange={set} service={service} />
        {field.hint && <small className="muted">{field.hint}</small>}
      </div>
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
  if (field.type === "json" && field.editor) {
    // Tables need more room than the side panel has, so these forms can be widened over the map.
    const wide = field.editor === "vrp" || field.editor === "siting" || field.editor === "cost_model" || field.editor === "overlays";
    return (
      <StructuredField def={EDITORS[field.editor]} label={field.label} hint={field.hint} value={value} onChange={set} scope={`${tool}.${field.key}`} wide={wide}>
        {field.editor === "vrp" ? <VrpImport /> : null}
      </StructuredField>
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
  const progress = useStore((s) => s.runProgress);
  const format = useStore((s) => s.format);
  const live = useStore((s) => s.live);
  const apiBase = useStore((s) => s.apiBase);
  const raw = useStore((s) => s.raw[tool.id] ?? null);
  useStore((s) => s.compareProfiles);
  // Re-derive the preview when points, routes or form values change.
  useStore((s) => s.points);
  useStore((s) => s.routes);
  useStore((s) => s.form[tool.id]);
  useStore((s) => s.profileId);
  useStore((s) => s.feedId);
  // Only the tools that send the map view need to follow it.
  useStore((s) => (tool.input === "viewport" ? s.viewport : null));
  const [showJson, setShowJson] = useState(false);
  const [copied, setCopied] = useState<string | null>(null);
  const plan = currentPlan(tool.id, service);
  const first = plan.requests[0]?.body ?? null;
  // Written only when the editor is open: with 100,000 points the text is megabytes.
  const requestText = () => raw ?? (first ? JSON.stringify(first, null, 2) : "");
  const previewText = showJson ? requestText() : "";
  const tooLarge = raw === null && previewText.length > MAX_EDITOR_CHARS;
  const count = plan.requests.length;
  const livePaused = live && !!tool.live && liveTooLarge(tool.id);

  const run = () => {
    void runTool(tool.id, { fit: true });
  };

  const copy = async (what: "json" | "curl") => {
    const text = what === "json" ? requestText() : toCurl(apiBase, tool.supportsGeojson && format === "geojson" ? `${tool.path}?format=geojson` : tool.path, first);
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
            {tooLarge ? (
              <p className="hint-text">The request is {fmtBytes(previewText.length)} and is not shown here. Copy JSON and Copy curl copy all of it.</p>
            ) : (
              <textarea
                value={previewText}
                spellCheck={false}
                onChange={(e) => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: e.target.value } }))}
                rows={12}
                aria-label="Request JSON"
              />
            )}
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
        {running && progress && <RunProgress progress={progress} onCancel={cancelRun} />}
        <div className="run-row">
          <button type="button" className="btn btn-primary" onClick={run} disabled={running || !service || !!plan.error}>
            {running ? "Running…" : count > 1 ? `Run ${count} requests` : tool.id === "route" ? "Calculate route" : (tool.runLabel ?? `Run ${lowerFirst(tool.label)}`)}
          </button>
          {tool.live && (
            <label className="field-check live-toggle" title="Run again whenever a marker moves or an option changes">
              <input type="checkbox" checked={live} onChange={(e) => setState({ live: e.target.checked })} />
              <span>Run on change</span>
            </label>
          )}
        </div>
        {raw !== null && <div className="request-override-notice" role="status">
          <span>The request JSON was edited, so form changes are ignored.</span>
          <button type="button" className="btn btn-small" onClick={() => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: null } }))}>Use the form</button>
        </div>}
        {service && plan.error && <div role="status" className="hint-text">{plan.error}</div>}
        {livePaused && !plan.error && <div role="status" className="hint-text">Run on change waits while the tool has more than {fmtNumber(LIVE_INPUT_LIMIT)} points or routes. Run it with the button.</div>}
      </div>
    </>
  );
}

/** The transit tools that take several feeds and live data. */
const FEED_CHOICE_TOOLS = new Set<string>(["transit_route", "transit_directions", "transit_service_area"]);

const feedCall = async <T,>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T> => (await apiRequest<T>(getState().apiBase, path, { tool: "transit-feeds", method, body })).data;
