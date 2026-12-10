import { useRef, useState } from "react";
import type { ServiceInfo } from "../api/types";
import { setFormValue, setState, useStore } from "../state/store";
import { fieldDefaults, TOOL_BY_ID } from "../tools/registry";
import { vehicleTypesOf, vroomBody, type VehicleTypeForm } from "../tools/planning";
import { parseClock } from "../tools/clock";
import { CostModelInputs } from "./CostModelInputs";
import { Icon } from "./icons";
import { useCellLayers } from "./useCellLayers";

const TOOL = "vrp" as const;

function numberOrBlank(text: string): number | undefined {
  return text === "" ? undefined : Number(text);
}

function clockError(value: string | undefined): string | null {
  try {
    parseClock(value);
    return null;
  } catch (cause) {
    return (cause as Error).message;
  }
}

/** The vehicle types of the fleet, jobs from a cell layer, and the import of a VROOM problem. */
export function FleetInputs({ service }: { service: ServiceInfo | null }) {
  const form = useStore((s) => s.form[TOOL]) ?? {};
  const depots = useStore((s) => s.points.depots) ?? [];
  const types = vehicleTypesOf(form);
  const layers = useCellLayers();
  const [vroomNote, setVroomNote] = useState<string | null>(null);
  const vroomInput = useRef<HTMLInputElement | null>(null);

  const setTypes = (next: VehicleTypeForm[]) => setFormValue(TOOL, "vehicle_types", next);
  const patch = (index: number, change: Partial<VehicleTypeForm>) => setTypes(types.map((type, i) => (i === index ? { ...type, ...change } : type)));
  const add = () => {
    const taken = new Set(types.map((t) => t.type_id));
    let n = types.length + 1;
    while (taken.has(`type_${n}`)) n += 1;
    setTypes([...types, { type_id: `type_${n}`, count: 1, shift_start: types[0]?.shift_start, shift_end: types[0]?.shift_end }]);
  };

  const layerId = String(form.job_layer ?? "");
  const layer = layers.data?.find((l) => l.layer_id === layerId) ?? null;

  const importVroom = async (file: File | undefined) => {
    if (!file) return;
    try {
      const limit = Number({ ...fieldDefaults(TOOL_BY_ID[TOOL]), ...form }.time_limit_s);
      const body = vroomBody(JSON.parse(await file.text()), Number.isFinite(limit) && limit > 0 ? limit : undefined);
      setState((prev) => ({ raw: { ...prev.raw, [TOOL]: JSON.stringify(body, null, 2) } }));
      setVroomNote(null);
    } catch (cause) {
      setVroomNote(cause instanceof SyntaxError ? "The file is not valid JSON" : (cause as Error).message);
    } finally {
      if (vroomInput.current) vroomInput.current.value = "";
    }
  };

  return (
    <>
      <div className="points plan-inputs">
        <div className="points-head">
          <span className="section-title">Vehicle types</span>
          <button type="button" className="btn btn-ghost btn-small" onClick={add}>
            Add type
          </button>
        </div>
        {types.map((type, index) => {
          const startError = clockError(type.shift_start);
          const endError = clockError(type.shift_end);
          return (
            <div className="plan-item" key={index}>
              <div className="plan-item-head">
                <input type="text" value={type.type_id} onChange={(e) => patch(index, { type_id: e.target.value })} aria-label="Type name" placeholder="type name" />
                <label className="plan-count">
                  <input type="number" min={0} step={1} value={type.count} onChange={(e) => patch(index, { count: Number(e.target.value) })} aria-label="Vehicles of this type" />
                  <span>{type.count === 1 ? "vehicle" : "vehicles"}</span>
                </label>
                <button type="button" className="icon-btn" onClick={() => setTypes(types.filter((_, i) => i !== index))} disabled={types.length === 1} aria-label={`Remove type ${type.type_id}`} title="Remove type">
                  <Icon name="close" />
                </button>
              </div>
              <div className="form-grid">
                <label className="field">
                  <span>Capacity</span>
                  <input type="number" min={0} step={1} value={type.capacity ?? ""} placeholder="no limit" onChange={(e) => patch(index, { capacity: numberOrBlank(e.target.value) })} />
                </label>
                <label className="field">
                  <span>Depot</span>
                  <select value={depots.some((d) => d.id === type.depot) ? type.depot : ""} onChange={(e) => patch(index, { depot: e.target.value || undefined })} disabled={!depots.length}>
                    <option value="">{depots.length ? `first depot (${depots[0].id})` : "no depot placed"}</option>
                    {depots.map((d) => (
                      <option key={d.id} value={d.id}>
                        {d.id}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="field">
                  <span>Shift starts</span>
                  <input type="text" inputMode="numeric" value={type.shift_start ?? ""} placeholder="HH:MM" onChange={(e) => patch(index, { shift_start: e.target.value })} />
                  {startError && <small role="alert">{startError}</small>}
                </label>
                <label className="field">
                  <span>Shift ends</span>
                  <input type="text" inputMode="numeric" value={type.shift_end ?? ""} placeholder="HH:MM" onChange={(e) => patch(index, { shift_end: e.target.value })} />
                  {endError && <small role="alert">{endError}</small>}
                </label>
                <label className="field field-wide">
                  <span>Profile</span>
                  <select value={type.profile_id ?? ""} onChange={(e) => patch(index, { profile_id: e.target.value || undefined })}>
                    <option value="">the profile above</option>
                    {(service?.loaded_profiles ?? []).map((p) => (
                      <option key={p.profile_id} value={p.profile_id}>
                        {p.profile_id} ({p.mode})
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              <details>
                <summary>Costs</summary>
                <div className="form-grid">
                  <label className="field">
                    <span>Fixed cost per vehicle</span>
                    <input type="number" min={0} step={1} value={type.fixed_cost ?? ""} placeholder="0" onChange={(e) => patch(index, { fixed_cost: numberOrBlank(e.target.value) })} />
                  </label>
                  <label className="field">
                    <span>Cost per hour</span>
                    <input type="number" min={0} step={1} value={type.cost_per_hour ?? ""} placeholder="0" onChange={(e) => patch(index, { cost_per_hour: numberOrBlank(e.target.value) })} />
                    <small className="muted">Both are in the unit of the objective.</small>
                  </label>
                  <CostModelInputs value={type.cost_model} onChange={(cost_model) => patch(index, { cost_model })} />
                </div>
              </details>
            </div>
          );
        })}
      </div>

      <div className="points plan-inputs">
        <div className="points-head">
          <span className="section-title">Jobs from a cell layer</span>
        </div>
        <div className="form-grid">
          <label className="field">
            <span>Layer</span>
            <select value={layer ? layerId : ""} onChange={(e) => setState((prev) => ({ form: { ...prev.form, [TOOL]: { ...(prev.form[TOOL] ?? {}), job_layer: e.target.value || undefined, job_layer_column: undefined } } }))}>
              <option value="">none</option>
              {(layers.data ?? []).map((l) => (
                <option key={l.layer_id} value={l.layer_id}>
                  {l.layer_id} ({l.cell_count.toLocaleString("en-US")} cells)
                </option>
              ))}
            </select>
          </label>
          {layer && (
            <>
              <label className="field">
                <span>Amount column</span>
                <select value={String(form.job_layer_column ?? "")} onChange={(e) => setFormValue(TOOL, "job_layer_column", e.target.value || undefined)}>
                  <option value="">one job for each cell</option>
                  {layer.columns.map((c) => (
                    <option key={c.name} value={c.name}>
                      {c.name}
                    </option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>Largest job</span>
                <input type="number" min={0} step={1} value={form.job_layer_max_amount === undefined ? "" : String(form.job_layer_max_amount)} placeholder="no limit" onChange={(e) => setFormValue(TOOL, "job_layer_max_amount", numberOrBlank(e.target.value))} />
                <small className="muted">A cell with more becomes several jobs.</small>
              </label>
            </>
          )}
        </div>
      </div>

      <div className="points plan-inputs">
        <div className="points-head">
          <span className="section-title">Problem file</span>
        </div>
        <div className="cells-row plan-import">
          <button type="button" className="btn btn-small" onClick={() => vroomInput.current?.click()} title="Loads a VROOM problem file as the request">
            Import VROOM problem
          </button>
          <input ref={vroomInput} type="file" accept=".json,application/json" hidden onChange={(e) => void importVroom(e.target.files?.[0])} aria-label="VROOM problem file" />
          {vroomNote && <span className="error-text" role="alert">{vroomNote}</span>}
        </div>
      </div>
    </>
  );
}
