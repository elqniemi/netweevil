import { useRef, useState } from "react";
import type { CellLayerSummary, ServiceInfo } from "../api/types";
import { parsePointTable } from "../geo/pointFiles";
import { clearSlots, setFile, setFormValue, setState, useStore, type PointFile } from "../state/store";
import { TOOL_BY_ID, fieldDefaults } from "../tools/registry";
import { CANDIDATE_FILE, CANDIDATE_SOURCES, DEMAND_FILE, DEMAND_SOURCES, sitingModesOf, type SitingModeForm } from "../tools/planning";
import { CostModelInputs } from "./CostModelInputs";
import { Icon } from "./icons";
import { SlotRow } from "./ToolPanel";
import { useCellLayers } from "./useCellLayers";

const TOOL = "location_allocation" as const;

const IMPEDANCES = [
  { value: "time", label: "travel time" },
  { value: "cost", label: "routing cost of the profile" },
  { value: "money", label: "money" },
  { value: "generalized", label: "travel time plus money" },
];

function numberOrBlank(text: string): number | undefined {
  return text === "" ? undefined : Number(text);
}

/** Reads a point file for a source that the API parses; the console only counts its rows and columns. */
function FileSource({ name, what }: { name: string; what: string }) {
  const file = useStore((s) => s.files[name]);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement | null>(null);
  const choose = async (chosen: File | undefined) => {
    if (!chosen) return;
    try {
      const text = await chosen.text();
      const table = parsePointTable(text);
      if (!table.rows.length) throw new Error("The file has no points");
      const next: PointFile = { name: chosen.name, kind: table.kind, text, rows: table.rows.length, columns: table.columns };
      setFile(name, next);
      setError(null);
    } catch (cause) {
      setFile(name, null);
      setError((cause as Error).message);
    }
  };
  return (
    <>
      <input ref={input} type="file" accept=".csv,.geojson,.json,text/csv,application/geo+json" onChange={(e) => void choose(e.target.files?.[0])} aria-label={`${what} file`} />
      {file && (
        <div className="muted">
          {file.rows.toLocaleString("en-US")} points{file.columns.length ? ` · columns ${file.columns.join(", ")}` : ""}
        </div>
      )}
      {error && <div className="error-text" role="alert">{error}</div>}
    </>
  );
}

function LayerSource({ layers, layerKey, columnKey, columnLabel, optionalColumn }: { layers: CellLayerSummary[]; layerKey: string; columnKey: string; columnLabel: string; optionalColumn?: string }) {
  const form = useStore((s) => s.form[TOOL]) ?? {};
  const layerId = String(form[layerKey] ?? "");
  const layer = layers.find((l) => l.layer_id === layerId) ?? null;
  if (!layers.length) return <div className="muted">No cell layer is stored. Make one in Cells.</div>;
  return (
    <div className="form-grid">
      <label className="field">
        <span>Layer</span>
        <select value={layer ? layerId : ""} onChange={(e) => setState((prev) => ({ form: { ...prev.form, [TOOL]: { ...(prev.form[TOOL] ?? {}), [layerKey]: e.target.value || undefined, [columnKey]: undefined } } }))}>
          <option value="">choose a layer</option>
          {layers.map((l) => (
            <option key={l.layer_id} value={l.layer_id}>
              {l.layer_id} ({l.cell_count.toLocaleString("en-US")} cells)
            </option>
          ))}
        </select>
      </label>
      {layer && (
        <label className="field">
          <span>{columnLabel}</span>
          <select value={String(form[columnKey] ?? "")} onChange={(e) => setFormValue(TOOL, columnKey, e.target.value || undefined)}>
            <option value="">{optionalColumn ?? "choose a column"}</option>
            {layer.columns.map((c) => (
              <option key={c.name} value={c.name}>
                {c.name}
              </option>
            ))}
          </select>
        </label>
      )}
    </div>
  );
}

/** Demand, candidates and travel modes of a location-allocation problem. */
export function SitingInputs({ service }: { service: ServiceInfo | null }) {
  const tool = TOOL_BY_ID[TOOL];
  const stored = useStore((s) => s.form[TOOL]) ?? {};
  const form = { ...fieldDefaults(tool), ...stored };
  const points = useStore((s) => s.points);
  const activeSlot = useStore((s) => s.activeSlot[TOOL]) ?? "demand";
  const hasViewport = useStore((s) => s.viewport.bbox !== null);
  const demandFile = useStore((s) => s.files[DEMAND_FILE]);
  const layers = useCellLayers().data ?? [];
  const demandSource = String(form.demand_source ?? "map");
  const candidateSource = String(form.candidate_source ?? "map");
  const modes = sitingModesOf(form);
  const [demandSlot, candidateSlot] = tool.slots;

  // Map clicks go to the slot that still takes map points.
  const setSource = (key: "demand_source" | "candidate_source", value: string) => {
    const demandOnMap = (key === "demand_source" ? value : demandSource) === "map";
    const candidatesOnMap = (key === "candidate_source" ? value : candidateSource) === "map";
    const slot = key === "demand_source" ? (demandOnMap ? "demand" : "candidates") : candidatesOnMap ? "candidates" : "demand";
    setState((prev) => ({
      form: { ...prev.form, [TOOL]: { ...(prev.form[TOOL] ?? {}), [key]: value } },
      activeSlot: { ...prev.activeSlot, [TOOL]: demandOnMap || candidatesOnMap ? slot : prev.activeSlot[TOOL] },
    }));
  };

  const setModes = (next: SitingModeForm[]) => setFormValue(TOOL, "modes", next);
  const patch = (index: number, change: Partial<SitingModeForm>) => setModes(modes.map((mode, i) => (i === index ? { ...mode, ...change } : mode)));
  const addMode = () => {
    const taken = new Set(modes.map((m) => m.name));
    let n = modes.length + 1;
    while (taken.has(`mode_${n}`)) n += 1;
    setModes([...modes, { name: `mode_${n}`, type: "street", cutoff_s: modes[0]?.cutoff_s ?? 1800 }]);
  };
  const feeds = service?.loaded_transit_feeds ?? [];
  const fileColumns = demandFile?.columns ?? [];

  return (
    <>
      <div className="points plan-inputs">
        <div className="points-head">
          <span className="section-title">Demand</span>
          {demandSource === "map" && (points.demand?.length ?? 0) > 0 && (
            <button type="button" className="btn btn-ghost btn-small" onClick={() => clearSlots(["demand"])}>
              Clear
            </button>
          )}
          <div className="segmented" role="group" aria-label="Demand source">
            {DEMAND_SOURCES.map((o) => (
              <button key={o.value} type="button" className={demandSource === o.value ? "is-active" : ""} aria-pressed={demandSource === o.value} onClick={() => setSource("demand_source", o.value)}>
                {o.label}
              </button>
            ))}
          </div>
        </div>
        {demandSource === "map" && <SlotRow tool={tool} slot={demandSlot} points={points.demand ?? []} active={activeSlot === "demand"} hasViewport={hasViewport} />}
        {demandSource === "file" && (
          <div className="slot-body">
            <FileSource name={DEMAND_FILE} what="Demand" />
            {demandFile && fileColumns.length > 0 && (
              <div className="form-grid">
                <label className="field">
                  <span>Weight column</span>
                  <select value={String(form.demand_weight_column ?? "")} onChange={(e) => setFormValue(TOOL, "demand_weight_column", e.target.value || undefined)}>
                    <option value="">weight, or 1 for each point</option>
                    {fileColumns.map((c) => (
                      <option key={c} value={c}>
                        {c}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
            )}
          </div>
        )}
        {demandSource === "layer" && (
          <div className="slot-body">
            <LayerSource layers={layers} layerKey="demand_layer" columnKey="demand_column" columnLabel="Weight column" />
          </div>
        )}
      </div>

      <div className="points plan-inputs">
        <div className="points-head">
          <span className="section-title">Candidates</span>
          {candidateSource === "map" && (points.candidates?.length ?? 0) > 0 && (
            <button type="button" className="btn btn-ghost btn-small" onClick={() => clearSlots(["candidates"])}>
              Clear
            </button>
          )}
          <select className="plan-source" value={candidateSource} onChange={(e) => setSource("candidate_source", e.target.value)} aria-label="Candidate source">
            {CANDIDATE_SOURCES.map((o) => (
              <option key={o.value} value={o.value}>
                {o.label}
              </option>
            ))}
          </select>
        </div>
        {candidateSource === "map" && <SlotRow tool={tool} slot={candidateSlot} points={points.candidates ?? []} active={activeSlot === "candidates"} hasViewport={hasViewport} />}
        {candidateSource === "file" && (
          <div className="slot-body">
            <FileSource name={CANDIDATE_FILE} what="Candidate" />
            <div className="muted">The file can have the columns id, role, capacity, fixed_cost and attractiveness.</div>
          </div>
        )}
        {candidateSource === "layer" && (
          <div className="slot-body">
            <LayerSource layers={layers} layerKey="candidate_layer" columnKey="candidate_column" columnLabel="Only cells with a value in" optionalColumn="all cells" />
          </div>
        )}
        {candidateSource === "grid" && (
          <div className="slot-body">
            <div className="form-grid">
              <label className="field">
                <span>Grid spacing (m)</span>
                <input type="number" min={50} step={100} value={form.grid_spacing_m === undefined ? "" : String(form.grid_spacing_m)} placeholder="1000" onChange={(e) => setFormValue(TOOL, "grid_spacing_m", numberOrBlank(e.target.value))} />
              </label>
            </div>
          </div>
        )}
      </div>

      <div className="points plan-inputs">
        <div className="points-head">
          <span className="section-title">Travel modes</span>
          <button type="button" className="btn btn-ghost btn-small" onClick={addMode} disabled={modes.length >= 8}>
            Add mode
          </button>
        </div>
        {modes.map((mode, index) => (
          <div className="plan-item" key={index}>
            <div className="plan-item-head">
              <input type="text" value={mode.name} onChange={(e) => patch(index, { name: e.target.value })} aria-label="Mode name" placeholder="mode name" />
              <select value={mode.type} onChange={(e) => patch(index, { type: e.target.value as SitingModeForm["type"] })} aria-label="Mode type">
                <option value="street">street</option>
                <option value="transit" disabled={!feeds.length}>
                  {feeds.length ? "transit" : "transit (no feed loaded)"}
                </option>
              </select>
              <button type="button" className="icon-btn" onClick={() => setModes(modes.filter((_, i) => i !== index))} disabled={modes.length === 1} aria-label={`Remove mode ${mode.name}`} title="Remove mode">
                <Icon name="close" />
              </button>
            </div>
            <div className="form-grid">
              {mode.type === "street" ? (
                <label className="field">
                  <span>Profile</span>
                  <select value={mode.profile_id ?? ""} onChange={(e) => patch(index, { profile_id: e.target.value || undefined })}>
                    <option value="">the profile above</option>
                    {(service?.loaded_profiles ?? []).map((p) => (
                      <option key={p.profile_id} value={p.profile_id}>
                        {p.profile_id} ({p.mode})
                      </option>
                    ))}
                  </select>
                </label>
              ) : (
                <label className="field">
                  <span>Transit feed</span>
                  <select value={mode.feed_id ?? ""} onChange={(e) => patch(index, { feed_id: e.target.value || undefined })}>
                    <option value="">the first loaded feed</option>
                    {feeds.map((f) => (
                      <option key={f.feed_id} value={f.feed_id}>
                        {f.feed_id}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <label className="field">
                <span>Cutoff (s)</span>
                <input type="number" min={1} step={300} value={mode.cutoff_s ?? ""} placeholder="1800" onChange={(e) => patch(index, { cutoff_s: numberOrBlank(e.target.value) })} />
                <small className="muted">Longer trips are not considered.</small>
              </label>
              {mode.type === "transit" && (
                <label className="field field-wide">
                  <span>Date and time (feed timezone)</span>
                  <input type="text" value={mode.datetime ?? ""} placeholder="2026-05-12T08:30:00" onChange={(e) => patch(index, { datetime: e.target.value })} />
                  <small className="muted">The latest arrival at the site, or the departure when the site serves the demand.</small>
                </label>
              )}
            </div>
            {mode.type === "street" && (
              <details>
                <summary>Impedance and cost model</summary>
                <div className="form-grid">
                  <label className="field field-wide">
                    <span>Impedance</span>
                    <select value={mode.impedance ?? "time"} onChange={(e) => patch(index, { impedance: e.target.value })}>
                      {IMPEDANCES.map((o) => (
                        <option key={o.value} value={o.value}>
                          {o.label}
                        </option>
                      ))}
                    </select>
                  </label>
                  <CostModelInputs value={mode.cost_model} onChange={(cost_model) => patch(index, { cost_model })} />
                </div>
              </details>
            )}
          </div>
        ))}
      </div>
    </>
  );
}
