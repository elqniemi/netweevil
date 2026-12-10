import { useRef, useState } from "react";
import { apiRequest } from "../api/client";
import { PAINT_RESOLUTION, distributeBody, isValidLayerId, numericProperties } from "../geo/cells";
import { CELLS_TOOL, cellsCall } from "../state/cells";
import { fmtNumber } from "./format";

interface DistributeResponse {
  report: { features: number; skipped: number; source_total: number; output_total: number };
}

/**
 * Spreads the values of polygons (census areas, zones) over the cells of a
 * layer, by area share. The layer is then demand for the analyses.
 */
export function PolygonDemand({ layerId, onStored }: { layerId: string | null; onStored: (layerId: string, column: string | null) => void }) {
  const [file, setFile] = useState<File | null>(null);
  const [properties, setProperties] = useState<string[]>([]);
  const [value, setValue] = useState("");
  const [target, setTarget] = useState("");
  const [resolution, setResolution] = useState<number>(PAINT_RESOLUTION.default);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement | null>(null);

  const choose = async (chosen: File | null) => {
    setFile(chosen);
    setValue("");
    setProperties(chosen ? numericProperties(await chosen.text()) : []);
  };

  const run = async () => {
    setBusy(true);
    setError(null);
    setMessage(null);
    try {
      if (!file) throw new Error("Choose a GeoJSON file.");
      const layer = target.trim() || layerId || "";
      if (!isValidLayerId(layer)) throw new Error("Choose a layer or type a layer id.");
      const body = distributeBody(await file.text(), { layerId: layer, value, resolution, column: "" });
      const response = await cellsCall((base) => apiRequest<DistributeResponse>(base, "/v1/demand/distribute", { tool: CELLS_TOOL, body }));
      const report = response.report;
      setMessage(`${fmtNumber(report.features)} features read, ${fmtNumber(report.skipped)} skipped. Total ${fmtNumber(report.output_total)} of ${fmtNumber(report.source_total)} stored.`);
      setFile(null);
      setTarget("");
      if (input.current) input.current.value = "";
      onStored(layer, value || "weight");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="points">
      <div className="points-head">
        <span className="section-title">Import polygons</span>
      </div>
      <div className="slot-body">
        <input ref={input} type="file" accept=".geojson,.json,application/geo+json" onChange={(e) => void choose(e.target.files?.[0] ?? null)} aria-label="GeoJSON file" />
        <div className="form-grid">
          <label className="field">
            <span>Into layer</span>
            <input type="text" value={target} onChange={(e) => setTarget(e.target.value)} placeholder={layerId ?? "layer id"} />
          </label>
          <label className="field">
            <span>Resolution</span>
            <input type="number" min={0} max={15} step={1} value={resolution} onChange={(e) => setResolution(Math.max(0, Math.min(15, Math.round(Number(e.target.value) || 0))))} />
          </label>
          <label className="field field-wide">
            <span>Value property</span>
            <select value={value} onChange={(e) => setValue(e.target.value)} disabled={!file}>
              <option value="">1 for each feature</option>
              {properties.map((name) => (
                <option key={name} value={name}>
                  {name}
                </option>
              ))}
            </select>
            <small className="muted">The value of a polygon is split over its cells by area.</small>
          </label>
        </div>
        <div className="cells-row">
          <button type="button" className="btn btn-small" onClick={() => void run()} disabled={busy || !file}>
            {busy ? "Working…" : "Import"}
          </button>
        </div>
        {message && <p className="muted">{message}</p>}
        {error && <p className="error-text" role="alert">{error}</p>}
      </div>
    </div>
  );
}
