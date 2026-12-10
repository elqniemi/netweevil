import { COST_OBJECTIVES, asCostModelForm, type CostModelForm } from "../tools/costModel";

interface Props {
  value: unknown;
  onChange: (next: CostModelForm) => void;
  /** Whether the request can report the parts of the money. */
  breakdown?: boolean;
  /** The objective is set elsewhere (a vehicle routing objective, a mode impedance). */
  fixedObjective?: boolean;
}

/**
 * The fields of one cost model, as direct children of a `.form-grid`. The
 * model is sent when a rate or a zone is set.
 */
export function CostModelInputs({ value, onChange, breakdown = false, fixedObjective = false }: Props) {
  const model = asCostModelForm(value);
  const set = (patch: Partial<CostModelForm>) => onChange({ ...model, ...patch });
  const rate = (key: "start_fee" | "per_km" | "per_minute" | "toll_per_km" | "value_of_time_per_hour", label: string, step: number, help?: string) => (
    <label className="field">
      <span>{label}</span>
      <input type="number" min={0} step={step} value={model[key] ?? ""} placeholder="0" onChange={(e) => set({ [key]: e.target.value === "" ? undefined : Number(e.target.value) })} />
      {help && <small className="muted">{help}</small>}
    </label>
  );
  const objective = model.optimize ?? "fastest";
  return (
    <>
      {!fixedObjective && (
        <label className="field field-wide">
          <span>Objective</span>
          <select value={objective} onChange={(e) => set({ optimize: e.target.value })}>
            {COST_OBJECTIVES.map((o) => (
              <option key={o.value} value={o.value}>
                {o.label}
              </option>
            ))}
          </select>
          <small className="muted">The model is sent when a rate or a zone is set.</small>
        </label>
      )}
      {rate("start_fee", "Start fee", 0.5)}
      {rate("per_km", "Per km", 0.1)}
      {rate("per_minute", "Per minute", 0.05)}
      {rate("toll_per_km", "Toll per km", 0.05, "Added on toll roads.")}
      {(fixedObjective || objective === "generalized") && rate("value_of_time_per_hour", "Value of time per hour", 1)}
      <label className="field">
        <span>Currency</span>
        <input type="text" value={model.currency ?? ""} placeholder="EUR" onChange={(e) => set({ currency: e.target.value })} />
      </label>
      {breakdown && (
        <label className="field field-check field-wide">
          <input type="checkbox" checked={model.breakdown === true} onChange={(e) => set({ breakdown: e.target.checked })} />
          <span>Report the parts of the money</span>
        </label>
      )}
      <label className="field field-wide">
        <span>Zones (JSON)</span>
        <textarea rows={2} value={model.zones ?? ""} spellCheck={false} placeholder='[{"id": "center", "polygon": [[[6.555, 53.212], [6.575, 53.212], [6.575, 53.225], [6.555, 53.212]]], "entry_charge": 4.0}]' onChange={(e) => set({ zones: e.target.value })} />
        <small className="muted">Areas with their own charges: polygon, cells or layer, with entry_charge, per_km, per_minute, fare_factor or cost_factor.</small>
      </label>
    </>
  );
}
