import { PointEntry } from "../../../frontend/src/workspace/PointEntry";
import { RouteEditor } from "../../../frontend/src/workspace/RouteEditor";
import { Options, ProfileControl, withTurnRestrictions } from "../../../frontend/src/workspace/Options";
import { releaseClickTarget, setClickTarget } from "../state/mapEdit";
import * as routeActions from "../state/store";
import { useEffect, useRef, useState } from "react";
import type { ServiceInfo } from "../api/types";
import { formatBytes } from "../engine/budget";
import { routeColor } from "../geo/features";
import { engine } from "../state/engine";
import { POINT_FILE_ACCEPT, readAnyPointFile } from "../state/points";
import { PointFileOptions, type FileReadOptions } from "../../../frontend/src/workspace/PointFileOptions";
import { slotPoints } from "../../../frontend/src/workspace/pointFiles";
import { abortRun, currentBody, currentPlan, matrixPlanFor, runTool } from "../state/run";
import {
  clearSlots,
  getState,
  removePoint,
  setForm,
  setPoints,
  setRoutes,
  setState,
  updatePoint,
  useStore,
  type InputPoint,
} from "../state/store";
import { TOOL_BY_ID, isHeavy, needsFeed } from "../tools/catalog";
import { formatClock, parseClock, stopLetter } from "../tools/clock";
import { fieldDefaults, type Field, type SlotDef, type ToolDef } from "../tools/registry";
import { selectedModes } from "../state/transitModes";
import { EDITORS } from "../editors/defs";
import { EditsPicker, useChoiceFits } from "../editors/timetable/EditsPicker";
import { listEdits, setEditsLister } from "../editors/timetable/host";
import type { EditSummary } from "../editors/timetable/model";
import { fmtDuration, fmtNumber } from "./format";
import { StructuredField } from "./StructuredField";
import { VrpImport, type InstanceSource } from "./VrpImport";
import { AltitudeFields } from "./MapTools";
import { Icon } from "./icons";
import { TrafficStatus } from "../panels/TrafficStatus";
import { IndoorPicker } from "../panels/IndoorPicker";
import { CellsPanel } from "../panels/CellsPanel";
import { GtfsEditorPanel } from "../panels/GtfsEditorPanel";
import { FeedChoiceControl } from "../editors/transit/FeedChoiceControl";
import { useFeedChoice } from "../editors/transit/host";

// The edit pickers of the transit tools and forms read the stored edits from the engine.
setEditsLister(async () => (await engine().call<EditSummary[]>("GET", "/v1/transit-edits")).data);

function coordinate(point: InputPoint, digits = 5): string {
  return `${point.lon.toFixed(digits)}, ${point.lat.toFixed(digits)}`;
}

/** Fields whose label, options or hint need the full width to stay on one line. */
function isWide(field: Field, service: ServiceInfo | null): boolean {
  if (field.label.length > 24 || (field.hint?.length ?? 0) > 48) return true;
  const options = typeof field.options === "function" ? field.options(service) : (field.options ?? []);
  return options.some((option) => option.label.length > 18);
}

/** The edits of a transit tool: only those whose base fits the tool's feed or feed choice are offered. */
function ToolEditsPicker({ value, onChange, service }: { value: unknown; onChange: (next: string) => void; service: ServiceInfo | null }) {
  const feedId = useStore((s) => s.feedId) ?? service?.loaded_transit_feeds[0]?.feed_id ?? null;
  const fits = useChoiceFits(feedId);
  return <EditsPicker value={value} onChange={onChange} list={listEdits} fits={fits} />;
}

function FieldControl({ tool, field, value, service }: { tool: ToolDef; field: Field; value: unknown; service: ServiceInfo | null }) {
  const set = (next: unknown) => setForm(tool.id, field.key, next);
  const width = isWide(field, service) ? "field field-wide" : "field";
  const hint = field.hint ? <small className="hint">{field.hint}</small> : null;
  const instance = useStore((s) => (tool.id === "vrp" ? (s.form.vrp?.instance as InstanceSource | undefined) : undefined));
  if (field.type === "multiselect") {
    const options = typeof field.options === "function" ? field.options(service) : (field.options ?? []);
    const defaults = Array.isArray(field.default) ? field.default.map(String) : options.map((option) => option.value);
    let selected: string[] = [];
    try {
      selected = selectedModes(value, options.map((option) => option.value), defaults);
    } catch {
      selected = defaults;
    }
    return (
      <fieldset className="field field-wide checks">
        <legend>{field.label}</legend>
        <div className="checks-grid">
          {options.map((option) => (
            <label key={option.value} className="check">
              <input type="checkbox" checked={selected.includes(option.value)} onChange={(event) => set(event.target.checked ? [...selected, option.value] : selected.filter((entry) => entry !== option.value))} />
              <span>{option.label}</span>
            </label>
          ))}
        </div>
        {hint}
      </fieldset>
    );
  }
  if (field.type === "checkbox") {
    return (
      <label className="check field-wide">
        <input type="checkbox" checked={value === true} onChange={(event) => set(event.target.checked)} />
        <span>{field.label}</span>
      </label>
    );
  }
  if (field.type === "select") {
    const options = typeof field.options === "function" ? field.options(service) : (field.options ?? []);
    return (
      <label className={width}>
        <span>{field.label}</span>
        <select value={String(value ?? field.default ?? "")} onChange={(event) => set(event.target.value)}>
          {options.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>
        {hint}
      </label>
    );
  }
  if (field.type === "edits") {
    return (
      <div className="field field-wide">
        <span>{field.label}</span>
        <ToolEditsPicker value={value} onChange={set} service={service} />
        {hint}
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
      <label className={width}>
        <span>{field.label}</span>
        <input type="text" inputMode="numeric" value={String(value ?? "")} placeholder="HH:MM" aria-invalid={!!error} onChange={(event) => set(event.target.value)} />
        {error ? <small className="hint hint-error">{error}</small> : hint}
      </label>
    );
  }
  if (field.type === "json" && field.editor === "vrp" && instance) {
    // A benchmark file is open: its tables replace the places of the street problem.
    return (
      <StructuredField def={EDITORS.vrp_instance} label={instance.name} value={instance.doc} onChange={(doc) => setForm(tool.id, "instance", { ...instance, doc: doc ?? {} })} scope="vrp.instance" wide>
        <VrpImport />
      </StructuredField>
    );
  }
  if (field.type === "json" && field.editor) {
    return (
      <StructuredField
        def={EDITORS[field.editor]}
        label={field.label}
        hint={field.hint}
        value={value}
        onChange={set}
        scope={`${tool.id}.${field.key}`}
        wide={field.editor === "vrp" || field.editor === "siting" || field.editor === "cost_model" || field.editor === "overlays" || field.editor === "traffic_updates"}
      >
        {field.editor === "vrp" ? <VrpImport /> : null}
      </StructuredField>
    );
  }
  if (field.type === "json") {
    return (
      <label className="field field-wide">
        <span>{field.label}</span>
        <textarea className="code" rows={3} value={String(value ?? "")} onChange={(event) => set(event.target.value)} placeholder={field.placeholder} spellCheck={false} />
        {hint}
      </label>
    );
  }
  return (
    <label className={width}>
      <span>{field.label}</span>
      <input
        type={field.type === "number" ? "number" : "text"}
        value={value === undefined || value === null ? "" : String(value)}
        step={field.step}
        min={field.min}
        placeholder={field.placeholder}
        onChange={(event) => set(field.type === "number" ? (event.target.value === "" ? undefined : Number(event.target.value)) : event.target.value)}
      />
      {hint}
    </label>
  );
}

function RoutesEditor({ tool }: { tool: ToolDef }) {
  const routes = useStore((s) => s.routes);
  const activeRoute = useStore((s) => Math.min(s.activeRoute, s.routes.length - 1));
  const active = routes[activeRoute];
  const hasViewport = useStore((s) => s.viewport.bbox !== null);
  return (
    <RouteEditor
      key={tool.id + active.id}
      hasViewport={hasViewport} routes={routes} index={activeRoute} actions={routeActions} usesVias={tool.usesVias}
      canAddStop={!!tool.usesVias || tool.id === "route"}
      selectWaypoints={() => setState({ tool: "waypoints" })}
      clear={() => setRoutes([])} color={routeColor(activeRoute)}
      setClickTarget={setClickTarget} releaseClickTarget={releaseClickTarget}
      icon={(name) => <Icon name={name} size={15} />}
      readFile={readAnyPointFile} fileAccept={POINT_FILE_ACCEPT} fileOptions={["layer", "idColumn"]} maxRoutes={tool.buildEach ? 2_000 : Infinity}
    >
      <AltitudeFields route={active} index={activeRoute} />
    </RouteEditor>
  );
}

const SHOWN_POINTS = 8;

function SlotEditor({ tool, slot, active, multiple }: { tool: ToolDef; slot: SlotDef; active: boolean; multiple: boolean }) {
  const points = useStore((s) => s.points[slot.id]) ?? [];
  const hasViewport = useStore((s) => s.viewport.bbox !== null);
  const [expanded, setExpanded] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [fileNotes, setFileNotes] = useState<string[]>([]);
  const [reading, setReading] = useState<string | null>(null);
  const [layer, setLayer] = useState<FileReadOptions>({});
  const input = useRef<HTMLInputElement | null>(null);
  const shown = expanded ? points.slice(0, 200) : points.slice(0, SHOWN_POINTS);
  const activate = () => setState((prev) => ({ activeSlot: { ...prev.activeSlot, [tool.id]: slot.id } }));
  const load = async (file: File | undefined) => {
    if (!file || reading) return;
    setReading(file.name);
    setFileError(null);
    setFileNotes([]);
    try {
      const answer = await readAnyPointFile(file, layer);
      const read = slotPoints(answer.points, { prefix: slot.id, max: slot.max, weighted: slot.weighted, label: slot.label, nextId: routeActions.nextPointId });
      setPoints(slot.id, read.points);
      setFileNotes([`${fmtNumber(read.points.length)} ${slot.label.toLowerCase()} from ${file.name}.`, ...answer.warnings, ...read.notes]);
      activate();
    } catch (error) {
      setFileError((error as Error).message);
    } finally {
      setReading(null);
    }
  };
  return (
    <div className={`slot${active && multiple ? " slot-active" : ""}`}>
      <div className="slot-head">
        {multiple ? (
          <label className="slot-pick">
            <input type="radio" name={`slot-${tool.id}`} checked={active} onChange={activate} />
            <span className="slot-title">{slot.label}</span>
          </label>
        ) : (
          <span className="slot-title">{slot.label}</span>
        )}
        <span className="count">{points.length ? fmtNumber(points.length) : ""}</span>
        {!slot.ways && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => input.current?.click()} disabled={!!reading} title="Load points from a CSV, GeoJSON, GeoPackage or GeoParquet file">
            <Icon name="upload" size={14} />
            {reading ? "Reading…" : "File"}
          </button>
        )}
        {points.length > 0 && (
          <button type="button" className="icon-btn" aria-label={`Remove all ${slot.label.toLowerCase()}`} onClick={() => clearSlots([slot.id])}>
            <Icon name="trash" size={14} />
          </button>
        )}
        <input ref={input} type="file" accept={POINT_FILE_ACCEPT} hidden onChange={(event) => void load(event.target.files?.[0]).then(() => (event.target.value = ""))} />
      </div>
      {active && !slot.ways && <PointFileOptions value={layer} onChange={setLayer} fileName={null} fields={["layer", "idColumn"]} />}
      {points.length === 0 && <p className="placeholder slot-empty">{active || !multiple ? (slot.max === 1 ? "Click the map to place it." : "Click the map to add points.") : "Select, then click the map."}</p>}
      {slot.hint && points.length === 0 && <p className="hint">{slot.hint}</p>}
      {active && <PointEntry multiple={slot.max !== 1} hasViewport={hasViewport} getBounds={() => getState().viewport.bbox}
        add={(list) => setPoints(slot.id, [...(slot.max === 1 ? [] : points), ...list.map((point) => ({ ...point, id: point.id ?? routeActions.nextPointId(slot.id) }))])} />}
      {fileError && <p className="hint hint-error" role="alert">{fileError}</p>}
      {fileNotes.length > 0 && (
        <ul className="point-file-notes" role="status">
          {fileNotes.slice(0, 6).map((note, index) => <li key={index}>{note}</li>)}
          {fileNotes.length > 6 && <li>and {fileNotes.length - 6} more notes</li>}
        </ul>
      )}
      {shown.map((point, index) => (
        <div className={slot.timed ? "point-row timed-point" : "point-row"} key={point.id}>
          <span className="index">{slot.max === 1 ? "" : points.length > 26 ? index + 1 : stopLetter(index)}</span>
          <span className="coord" title={coordinate(point)}>
            {coordinate(point, slot.timed ? 3 : slot.weighted ? 4 : 5)}
          </span>
          {slot.weighted && <input className="mini" type="number" aria-label="Weight" title="Weight" value={point.weight ?? 1} min={0} step={1} onChange={(event) => updatePoint(slot.id, index, { weight: event.target.value === "" ? undefined : Number(event.target.value) })} />}
          {slot.timed && <StopTiming point={point} slot={slot.id} index={index} />}
          {slot.kinds && (
            <select className="mini" aria-label="Kind" value={point.kind ?? slot.kinds[0]} onChange={(event) => updatePoint(slot.id, index, { kind: event.target.value })}>
              {slot.kinds.map((kind) => (
                <option key={kind}>{kind}</option>
              ))}
            </select>
          )}
          <button type="button" className="icon-btn" aria-label="Remove point" onClick={() => removePoint(slot.id, index)}>
            <Icon name="close" size={14} />
          </button>
        </div>
      ))}
      {points.length > SHOWN_POINTS && (
        <button type="button" className="btn btn-quiet btn-small" onClick={() => setExpanded(!expanded)}>
          {expanded ? "Show fewer" : `Show ${points.length > 200 ? "the first 200" : `all ${points.length}`}`}
        </button>
      )}
    </div>
  );
}

function StopTiming({ slot, index, point }: { slot: string; index: number; point: InputPoint }) {
  const [error, setError] = useState("");
  const arrival = (key: "earliest_s" | "latest_s", label: string) => (
    <label className="field">
      <span>{label}</span>
      <input type="text" placeholder="HH:MM" defaultValue={formatClock(point[key])}
        onBlur={(event) => {
          try {
            const value = parseClock(event.target.value);
            event.target.value = formatClock(value);
            updatePoint(slot, index, { [key]: value });
            setError("");
          } catch {
            event.target.value = formatClock(point[key]);
            setError("Time unchanged. Enter HH:MM or seconds.");
          }
        }}
      />
    </label>
  );
  return (
    <div className="arrival-window">
      {arrival("earliest_s", "Earliest arrival")}
      {arrival("latest_s", "Latest arrival")}
      <label className="field">
        <span>Service (s)</span>
        <input type="number" min={0} step={1} placeholder="Default" value={point.service_s ?? ""}
          onChange={(event) => updatePoint(slot, index, { service_s: event.target.value === "" ? undefined : Math.max(0, Number(event.target.value)) })} />
      </label>
      {error && <p className="field-wide hint-error" role="alert">{error}</p>}
    </div>
  );
}

function RequestEditor({ tool }: { tool: ToolDef }) {
  const open = useStore((s) => s.openGroups[`${tool.id}:__request`] === true);
  const raw = useStore((s) => s.raw[tool.id] ?? null);
  useStore((s) => s.form[tool.id]);
  useStore((s) => s.points);
  useStore((s) => s.routes);
  const preview = open ? currentBody(tool.id) : null;
  const text = raw ?? (preview?.body ? JSON.stringify(preview.body, null, 2) : "");
  return (
    <div className="group">
      <button type="button" className="group-head" aria-expanded={open} onClick={() => setState((prev) => ({ openGroups: { ...prev.openGroups, [`${tool.id}:__request`]: !open } }))}>
        <Icon name={open ? "chevron-down" : "chevron-right"} size={14} />
        <span>Request</span>
        {raw !== null && <span className="count">edited</span>}
      </button>
      {open && (
        <div className="fields">
          <label className="field field-wide">
            <span>Request JSON</span>
            <textarea className="code" rows={10} spellCheck={false} value={text} placeholder={preview?.error ?? ""} onChange={(event) => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: event.target.value } }))} />
          </label>
        </div>
      )}
    </div>
  );
}

export function ToolPanel() {
  const toolId = useStore((s) => s.tool);
  const tool = TOOL_BY_ID[toolId] ?? TOOL_BY_ID.route;
  const service = useStore((s) => s.service);
  const stored = useStore((s) => s.form[tool.id]);
  const activeSlot = useStore((s) => s.activeSlot[tool.id]);
  const profileId = useStore((s) => s.profileId);
  const feedId = useStore((s) => s.feedId);
  const active = profileId ?? service?.default_profile_id ?? "";
  const compare = useStore((s) => s.compareProfiles);
  const toggleCompare = (id: string) => setState((prev) => ({ compareProfiles: prev.compareProfiles.includes(id) ? prev.compareProfiles.filter((x) => x !== id) : [...prev.compareProfiles, id] }));
  const running = useStore((s) => s.running);
  const progress = useStore((s) => s.runProgress);
  const live = useStore((s) => s.live);
  useStore((s) => s.points);
  useStore((s) => s.routes);
  // Heavy analyses run in a second worker; it loads the dataset while the form is filled in.
  const loaded = service !== null;
  useEffect(() => {
    if (loaded && isHeavy(tool)) engine().warm();
  }, [tool, loaded]);
  const raw = useStore((s) => s.raw[tool.id]);
  useStore((s) => tool.input === "viewport" ? s.viewport : null);
  const form = { ...fieldDefaults(tool), ...(stored ?? {}) };
  const plan = service ? currentPlan(tool.id) : null;
  const feedMissing = needsFeed(tool) && !!service && service.loaded_transit_feeds.length === 0;
  const matrix = matrixPlanFor(tool.id);
  const blocked = !service ? "Open a street network to run this." : feedMissing ? "This analysis needs a timetable. Add a GTFS zip under Data." : (plan?.error ?? null);
  const selectedSlot = tool.slots.find((slot) => slot.id === activeSlot)?.id ?? tool.slots[0]?.id;

  return (
    <div className="panel-body">
      <div className="panel-scroll analysis-inputs" key={tool.id}>
        <div className="tool-picker">
          <h1>{tool.label}</h1>
          {tool.id !== "route" && <p className="tool-description">{tool.description}</p>}
        </div>
        {service && tool.usesProfile && service.loaded_profiles.length > 0 && (
          <ProfileControl
            profiles={service?.loaded_profiles ?? []} selected={active}
            choose={(id) => setState({ profileId: id, compareProfiles: compare.filter((other) => other !== id) })}
            compare={tool.buildEach ? compare : undefined} toggle={toggleCompare}
          />
        )}
        {service && needsFeed(tool) && service.loaded_transit_feeds.length > 1 && (
          <div className="fields">
            <label className="field field-wide">
              <span>Timetable</span>
              <select value={feedId ?? ""} onChange={(event) => setState({ feedId: event.target.value })}>
                {service.loaded_transit_feeds.map((feed) => (
                  <option key={feed.feed_id} value={feed.feed_id}>
                    {feed.feed_id}
                  </option>
                ))}
              </select>
            </label>
          </div>
        )}
        {service && FEED_CHOICE_TOOLS.has(tool.id) && service.loaded_transit_feeds.length > 0 && (
          <div className="fields">
            <FeedChoiceControl call={feedCall} loaded={service.loaded_transit_feeds.map((feed) => feed.feed_id)} feedId={feedId} />
            <PageLiveData />
          </div>
        )}
        {service && tool.group === "indoor" && <IndoorPicker tool={tool.id} />}
        {tool.input === "routes" && <RoutesEditor tool={tool} />}
        {tool.input === "slots" && tool.slots.length > 0 && (
          <section className="section" aria-label="Points">
            {tool.slots.map((slot) => (
              <SlotEditor key={slot.id} tool={tool} slot={slot} active={slot.id === selectedSlot} multiple={tool.slots.length > 1} />
            ))}
          </section>
        )}
        {tool.input === "cells" && service && <CellsPanel />}
        {tool.input === "editor" && service && <GtfsEditorPanel />}
        {tool.id === "network" && <p className="hint section">Move or zoom the map to choose an area.</p>}
        <Options key={tool.id} fields={withTurnRestrictions(tool)} form={form} grid="fields" initiallyOpen={tool.input !== "routes" || tool.group === "transit"}
          render={(field) => <FieldControl key={field.key} tool={tool} field={field} value={form[field.key]} service={service} />} />
        {tool.id === "traffic" && <TrafficStatus />}
        {tool.input !== "cells" && tool.input !== "editor" && <div className="groups"><RequestEditor tool={tool} /></div>}
      </div>
      {tool.input !== "cells" && tool.input !== "editor" && (
      <div className="run-bar">
        {matrix?.streamed && !blocked && (
          <p className="note">
            {fmtNumber(matrix.cells)} cells: computed in {fmtNumber(matrix.chunks)} parts and written to a CSV file of about {formatBytes(matrix.fileBytes)}, so memory stays level.
          </p>
        )}
        {raw != null && <div className="request-warning" role="status">Using edited JSON. Form changes are ignored.
          <button type="button" className="journey-action" onClick={() => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: null } }))}>Use the form</button>
        </div>}
        {blocked && <p className="note" role="status">{blocked}</p>}
        {(!service || feedMissing) && <button type="button" className="journey-action" onClick={() => setState({ panel: "data" })}>{feedMissing ? "Add timetable" : "Open data"}</button>}
        {running && progress && <RunProgressBar progress={progress} />}
        <div className="run-row">
          {running ? (
            <button type="button" className="btn btn-primary" onClick={abortRun}>
              <Icon name="stop" size={14} />
              Cancel
            </button>
          ) : (
            <button type="button" className="btn btn-primary" disabled={!!blocked} onClick={() => void runTool(tool.id, { fit: true })}>
              {tool.id === "route" ? "Calculate route" : tool.runLabel ?? `Run ${tool.label.toLowerCase()}`}
            </button>
          )}
          {tool.live && (
            <label className="check" title="Run again whenever a point or option changes">
              <input type="checkbox" checked={live} onChange={(event) => setState({ live: event.target.checked })} />
              <span>Run on change</span>
            </label>
          )}
          <kbd className="kbd-hint" aria-hidden="true">
            Ctrl Enter
          </kbd>
        </div>
      </div>
      )}
    </div>
  );
}

/**
 * The bar of a running analysis. The engine runs a request in one call, so
 * most analyses report nothing until they end: the bar then slides and the
 * line shows the time since the start. It appears after a short delay, so
 * a quick run does not make the panel jump.
 */
function RunProgressBar({ progress }: { progress: { message: string; percent: number | null; startedAt: number } }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 400);
    return () => clearInterval(timer);
  }, []);
  const elapsedMs = now - progress.startedAt;
  if (elapsedMs < 400 && progress.percent === null && !progress.message) return null;
  const share = progress.percent === null ? null : Math.max(0, Math.min(100, progress.percent));
  const line = [progress.message || "Running", share === null ? null : `${Math.round(share)} %`, fmtDuration(Math.max(0, elapsedMs) / 1000)].filter(Boolean).join(", ");
  return (
    <div className="run-progress">
      <div className="bar" role="progressbar" aria-label="Analysis" aria-valuemin={0} aria-valuemax={100} aria-valuenow={share === null ? undefined : Math.round(share)} aria-valuetext={line}>
        <div className={`bar-fill${share === null ? " bar-unknown" : ""}`} style={share === null ? undefined : { width: `${Math.max(2, share)}%` }} />
      </div>
      <span>{line}</span>
    </div>
  );
}

/** Runs the current tool from the keyboard. */
export function runCurrentTool(): void {
  const state = getState();
  const tool = TOOL_BY_ID[state.tool];
  if (!state.service || state.running || !tool || tool.input === "editor" || tool.input === "cells") return;
  if (needsFeed(tool) && !state.service.loaded_transit_feeds.length) return;
  if (!currentPlan(state.tool).error) void runTool(state.tool, { fit: true });
}

/** The transit tools that take several feeds and live data. */
const FEED_CHOICE_TOOLS = new Set<string>(["transit_route", "transit_directions", "transit_service_area"]);

const feedCall = async <T,>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T> => (await engine().call<T>(method, path, body)).data;

/** Starts the page's reading of live data when a tool asks for live data. */
function PageLiveData() {
  const realtime = useFeedChoice().realtime;
  useEffect(() => {
    if (realtime === "off") return;
    void import("../state/feedJobs").then(({ livePoller }) => (livePoller.running() ? undefined : livePoller.start(livePoller.intervalS()))).catch(() => undefined);
  }, [realtime]);
  return null;
}
