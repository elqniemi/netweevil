import { useEffect, useRef, useState } from "react";
import type { ServiceInfo } from "../api/types";
import { formatBytes } from "../engine/budget";
import { routeColor } from "../geo/features";
import { engine } from "../state/engine";
import { readPointsFile } from "../state/points";
import { abortRun, currentBody, currentPlan, matrixPlanFor, runTool } from "../state/run";
import {
  addRoute,
  clearSlots,
  getState,
  removePoint,
  removeRoute,
  removeVia,
  setActiveRoute,
  setForm,
  setPoints,
  setRouteEnd,
  setRoutes,
  setState,
  swapRoute,
  updatePoint,
  useStore,
  type InputPoint,
  type RouteInput,
} from "../state/store";
import { GROUP_LABELS, GROUP_ORDER, TOOLS, TOOL_BY_ID, commonFields, fieldGroups, isHeavy, needsFeed } from "../tools/catalog";
import { formatClock, parseClock, stopLetter } from "../tools/clock";
import { fieldDefaults, type Field, type SlotDef, type ToolDef } from "../tools/registry";
import { selectedModes } from "../state/transitModes";
import { EDITORS } from "../editors/defs";
import { EditsPicker, useChoiceFits } from "../editors/timetable/EditsPicker";
import { listEdits, setEditsLister } from "../editors/timetable/host";
import type { EditSummary } from "../editors/timetable/model";
import { fmtNumber } from "./format";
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
  return `${point.lat.toFixed(digits)}, ${point.lon.toFixed(digits)}`;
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
        <select value={String(value ?? "")} onChange={(event) => set(event.target.value)}>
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

function Fields({ tool, fields, form, service }: { tool: ToolDef; fields: Field[]; form: Record<string, unknown>; service: ServiceInfo | null }) {
  const shown = fields.filter((field) => !field.when || field.when(form));
  if (!shown.length) return null;
  return (
    <div className="fields">
      {shown.map((field) => (
        <FieldControl key={field.key} tool={tool} field={field} value={form[field.key]} service={service} />
      ))}
    </div>
  );
}

function RoutesEditor({ tool }: { tool: ToolDef }) {
  const routes = useStore((s) => s.routes);
  const activeRoute = useStore((s) => s.activeRoute);
  const row = (route: RouteInput, index: number, end: "origin" | "destination", letter: string, empty: string) => {
    const point = route[end];
    return (
      <div className="point-row">
        <span className="badge" style={{ background: routeColor(index) }}>
          {letter}
        </span>
        {point ? <span className="coord">{coordinate(point)}</span> : <span className="placeholder">{empty}</span>}
        {point && (
          <button type="button" className="icon-btn" aria-label={`Remove ${end === "origin" ? "start" : "end"}`} onClick={() => setRouteEnd(index, end, null)}>
            <Icon name="close" size={14} />
          </button>
        )}
      </div>
    );
  };
  return (
    <section className="section" aria-label="Routes">
      {routes.map((route, index) => (
        <div key={route.id} className={`route${index === activeRoute && routes.length > 1 ? " route-active" : ""}`} onClick={() => setActiveRoute(index)}>
          {routes.length > 1 && (
            <div className="route-head">
              <span className="route-title">Route {index + 1}</span>
              <button
                type="button"
                className="icon-btn"
                aria-label={`Remove route ${index + 1}`}
                onClick={(event) => {
                  event.stopPropagation();
                  removeRoute(index);
                }}
              >
                <Icon name="trash" size={14} />
              </button>
            </div>
          )}
          {row(route, index, "origin", "A", "Click the map to set the start")}
          {tool.usesVias &&
            route.vias.map((via, v) => (
              <div className="point-row" key={via.id}>
                <span className="badge" style={{ background: routeColor(index) }}>
                  {v + 1}
                </span>
                <span className="coord">{coordinate(via)}</span>
                <button type="button" className="icon-btn" aria-label={`Remove stop ${v + 1}`} onClick={() => removeVia(index, v)}>
                  <Icon name="close" size={14} />
                </button>
              </div>
            ))}
          {row(route, index, "destination", "B", route.origin ? "Click the map to set the end" : "Then the end")}
          {index === Math.min(activeRoute, routes.length - 1) && <AltitudeFields route={route} index={index} />}
          {route.origin && route.destination && (
            <div className="route-actions">
              <button type="button" className="btn btn-quiet btn-small" onClick={() => swapRoute(index)}>
                <Icon name="swap" size={14} />
                Reverse
              </button>
              {tool.usesVias && <span className="hint">Further clicks add stops in between.</span>}
            </div>
          )}
        </div>
      ))}
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" onClick={() => addRoute()}>
          <Icon name="plus" size={14} />
          Add a route
        </button>
        {routes.some((route) => route.origin || route.destination) && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => setRoutes([])}>
            Clear
          </button>
        )}
      </div>
    </section>
  );
}

const SHOWN_POINTS = 8;

function SlotEditor({ tool, slot, active, multiple }: { tool: ToolDef; slot: SlotDef; active: boolean; multiple: boolean }) {
  const points = useStore((s) => s.points[slot.id]) ?? [];
  const [expanded, setExpanded] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement | null>(null);
  const shown = expanded ? points.slice(0, 200) : points.slice(0, SHOWN_POINTS);
  const activate = () => setState((prev) => ({ activeSlot: { ...prev.activeSlot, [tool.id]: slot.id } }));
  const load = async (file: File | undefined) => {
    if (!file) return;
    try {
      setPoints(slot.id, await readPointsFile(file, slot.id));
      setFileError(null);
      activate();
    } catch (error) {
      setFileError((error as Error).message);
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
        {slot.max !== 1 && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => input.current?.click()} title="Load points from a CSV or GeoJSON file">
            <Icon name="upload" size={14} />
            File
          </button>
        )}
        {points.length > 0 && (
          <button type="button" className="icon-btn" aria-label={`Remove all ${slot.label.toLowerCase()}`} onClick={() => clearSlots([slot.id])}>
            <Icon name="trash" size={14} />
          </button>
        )}
        <input ref={input} type="file" accept=".csv,.geojson,.json" hidden onChange={(event) => void load(event.target.files?.[0]).then(() => (event.target.value = ""))} />
      </div>
      {points.length === 0 && <p className="placeholder slot-empty">{active || !multiple ? (slot.max === 1 ? "Click the map to place it." : "Click the map to add points.") : "Select, then click the map."}</p>}
      {slot.hint && points.length === 0 && <p className="hint">{slot.hint}</p>}
      {fileError && <p className="hint hint-error">{fileError}</p>}
      {shown.map((point, index) => (
        <div className="point-row" key={point.id}>
          <span className="index">{slot.max === 1 ? "" : points.length > 26 ? index + 1 : stopLetter(index)}</span>
          <span className="coord" title={coordinate(point)}>
            {coordinate(point, slot.timed ? 3 : slot.weighted ? 4 : 5)}
          </span>
          {slot.weighted && <input className="mini" type="number" aria-label="Weight" title="Weight" value={point.weight ?? 1} min={0} step={1} onChange={(event) => updatePoint(slot.id, index, { weight: event.target.value === "" ? undefined : Number(event.target.value) })} />}
          {slot.timed && (
            <>
              <input className="mini clock" type="text" aria-label="Earliest arrival" title="Earliest arrival (HH:MM)" placeholder="from" defaultValue={formatClock(point.earliest_s)} onBlur={(event) => setWindow(slot.id, index, "earliest_s", event.target.value)} />
              <input className="mini clock" type="text" aria-label="Latest arrival" title="Latest arrival (HH:MM)" placeholder="until" defaultValue={formatClock(point.latest_s)} onBlur={(event) => setWindow(slot.id, index, "latest_s", event.target.value)} />
            </>
          )}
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

function setWindow(slot: string, index: number, key: "earliest_s" | "latest_s", text: string) {
  try {
    updatePoint(slot, index, { [key]: parseClock(text) });
  } catch {
    // Left as it was; the field shows what was typed.
  }
}

function OptionGroup({ tool, name, fields, form, service }: { tool: ToolDef; name: string; fields: Field[]; form: Record<string, unknown>; service: ServiceInfo | null }) {
  const key = `${tool.id}:${name}`;
  const open = useStore((s) => s.openGroups[key] === true);
  const defaults = fieldDefaults(tool);
  const changed = fields.filter((field) => form[field.key] !== undefined && form[field.key] !== "" && form[field.key] !== defaults[field.key]).length;
  return (
    <div className="group">
      <button type="button" className="group-head" aria-expanded={open} onClick={() => setState((prev) => ({ openGroups: { ...prev.openGroups, [key]: !open } }))}>
        <Icon name={open ? "chevron-down" : "chevron-right"} size={14} />
        <span>{name}</span>
        {changed > 0 && <span className="count">{changed} changed</span>}
      </button>
      {open && <Fields tool={tool} fields={fields} form={form} service={service} />}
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
            <span>The request this form sends, as JSON. Edit it to use options the form does not show.</span>
            <textarea className="code" rows={10} spellCheck={false} value={text} placeholder={preview?.error ?? ""} onChange={(event) => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: event.target.value } }))} />
          </label>
          {raw !== null && (
            <button type="button" className="btn btn-quiet btn-small" onClick={() => setState((prev) => ({ raw: { ...prev.raw, [tool.id]: null } }))}>
              Use the form again
            </button>
          )}
        </div>
      )}
    </div>
  );
}

function ToolPicker({ tool }: { tool: ToolDef }) {
  return (
    <div className="tool-picker">
      <label className="field field-wide">
        <span className="sr-only">Analysis</span>
        <select value={tool.id} onChange={(event) => setState({ tool: event.target.value as ToolDef["id"] })} className="tool-select">
          {GROUP_ORDER.map((group) => {
            const tools = TOOLS.filter((entry) => entry.group === group);
            if (!tools.length) return null;
            return (
              <optgroup key={group} label={GROUP_LABELS[group]}>
                {tools.map((entry) => (
                  <option key={entry.id} value={entry.id}>
                    {entry.label}
                  </option>
                ))}
              </optgroup>
            );
          })}
        </select>
      </label>
      <p className="tool-description">{tool.description}</p>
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
  useStore((s) => s.raw[tool.id]);
  const form = { ...fieldDefaults(tool), ...(stored ?? {}) };
  const plan = service ? currentPlan(tool.id) : null;
  const feedMissing = needsFeed(tool) && !!service && service.loaded_transit_feeds.length === 0;
  const matrix = matrixPlanFor(tool.id);
  const blocked = !service ? "Open a street network to run this." : feedMissing ? "This analysis needs a timetable. Add a GTFS zip under Data." : (plan?.error ?? null);
  const selectedSlot = tool.slots.find((slot) => slot.id === activeSlot)?.id ?? tool.slots[0]?.id;

  return (
    <div className="panel-body">
      <div className="panel-scroll">
        <ToolPicker tool={tool} />
        {service && tool.usesProfile && service.loaded_profiles.length > 0 && (
          <div className="fields">
            <label className="field field-wide">
              <span>Travel profile</span>
              <select value={profileId ?? service.default_profile_id} onChange={(event) => setState({ profileId: event.target.value })}>
                {service.loaded_profiles.map((profile) => (
                  <option key={profile.profile_id} value={profile.profile_id}>
                    {profile.profile_id}
                  </option>
                ))}
              </select>
            </label>
          </div>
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
        {tool.input === "viewport" && <p className="hint section">Uses the area the map shows. Move or zoom the map, then run.</p>}
        <Fields tool={tool} fields={commonFields(tool)} form={form} service={service} />
        {tool.id === "traffic" && <TrafficStatus />}
        {fieldGroups(tool).length > 0 && (
          <div className="groups">
            {fieldGroups(tool).map(([name, fields]) => (
              <OptionGroup key={name} tool={tool} name={name} fields={fields} form={form} service={service} />
            ))}
            <RequestEditor tool={tool} />
          </div>
        )}
        {fieldGroups(tool).length === 0 && (
          <div className="groups">
            <RequestEditor tool={tool} />
          </div>
        )}
      </div>
      {tool.input !== "cells" && tool.input !== "editor" && (
      <div className="run-bar">
        {matrix?.streamed && !blocked && (
          <p className="note">
            {fmtNumber(matrix.cells)} cells: computed in {fmtNumber(matrix.chunks)} parts and written to a CSV file of about {formatBytes(matrix.fileBytes)}, so memory stays level.
          </p>
        )}
        {blocked && <p className="note">{blocked}</p>}
        {running && progress && (
          <div className="run-progress" role="status">
            <div className="bar">
              <div className={`bar-fill${progress.percent === null ? " bar-unknown" : ""}`} style={progress.percent === null ? undefined : { width: `${Math.max(2, Math.min(100, progress.percent))}%` }} />
            </div>
            <span>{progress.message}</span>
          </div>
        )}
        <div className="run-row">
          {running ? (
            <button type="button" className="btn btn-primary" onClick={abortRun}>
              <Icon name="stop" size={14} />
              Cancel
            </button>
          ) : (
            <button type="button" className="btn btn-primary" disabled={!!blocked} onClick={() => void runTool(tool.id, { fit: true })}>
              {tool.runLabel ?? `Run ${tool.label.toLowerCase()}`}
            </button>
          )}
          {tool.live && (
            <label className="check" title="Run again whenever a point or option changes">
              <input type="checkbox" checked={live} onChange={(event) => setState({ live: event.target.checked })} />
              <span>Live</span>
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

/** Runs the current tool from the keyboard. */
export function runCurrentTool(): void {
  const state = getState();
  if (state.service && !state.running) void runTool(state.tool, { fit: true });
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
