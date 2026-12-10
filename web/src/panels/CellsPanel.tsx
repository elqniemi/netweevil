/** Stored H3 cell layers: show one on the map, paint values on cells, read a table from a CSV file. */

import { useCallback, useEffect, useRef, useState } from "react";
import type { CellAggregation, CellLayerSummary, CellPaintOp } from "../api/types";
import { PAINT_RESOLUTION, importBody, isScratchLayer, isValidLayerId, styleValueCells, valueLegend } from "../geo/cells";
import type { FeatureCollection } from "../geo/features";
import { engine, refreshCellLayers } from "../state/engine";
import { messageOf } from "../state/extras";
import { clickTarget, releaseClickTarget, setClickTarget, useMapEdit } from "../state/mapEdit";
import { setState, useStore } from "../state/store";
import { fmtNumber } from "../ui/format";
import { Icon } from "../ui/icons";

const TARGET = "cells:paint";
const OPS: { value: CellPaintOp; label: string }[] = [
  { value: "set", label: "set to" },
  { value: "add", label: "add" },
  { value: "multiply", label: "multiply by" },
  { value: "clear", label: "clear" },
];
const AGGREGATIONS: CellAggregation[] = ["sum", "mean", "min", "max", "count", "last"];

const layerPath = (id: string, rest = "") => `/v1/h3/layers/${encodeURIComponent(id)}${rest}`;

export function CellsPanel() {
  const area = useStore((s) => s.area);
  useMapEdit();
  const [layers, setLayers] = useState<CellLayerSummary[]>([]);
  const [layerId, setLayerId] = useState<string | null>(null);
  const [column, setColumn] = useState("");
  const [newLayer, setNewLayer] = useState("");
  const [op, setOp] = useState<CellPaintOp>("set");
  const [valueText, setValueText] = useState("1");
  const [resolution, setResolution] = useState<number>(PAINT_RESOLUTION.default);
  const [features, setFeatures] = useState<FeatureCollection | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [file, setFile] = useState<File | null>(null);
  const [asPoints, setAsPoints] = useState(false);
  const [aggregation, setAggregation] = useState<CellAggregation>("sum");
  const fileInput = useRef<HTMLInputElement | null>(null);

  const summary = layers.find((layer) => layer.layer_id === layerId) ?? null;
  const columns = summary?.columns ?? [];
  const stats = columns.find((entry) => entry.name === column) ?? null;
  const value = Number(valueText.replace(",", "."));
  const valueValid = op === "clear" || (valueText.trim() !== "" && Number.isFinite(value));
  const columnValid = /^[A-Za-z_][A-Za-z0-9_]*$/.test(column.trim());
  const painting = clickTarget()?.id === TARGET;

  const reload = useCallback(async (select?: string) => {
    const reply = await engine().call<{ layers: CellLayerSummary[] }>("GET", "/v1/h3/layers");
    const list = (reply.data.layers ?? []).filter((layer) => !isScratchLayer(layer.layer_id));
    setLayers(list);
    setLayerId((current) => select ?? (current && list.some((layer) => layer.layer_id === current) ? current : (list[0]?.layer_id ?? null)));
    void refreshCellLayers();
    return list;
  }, []);

  const showLayer = useCallback(async (id: string | null) => {
    if (!id) return setFeatures(null);
    const reply = await engine().call<FeatureCollection>("GET", layerPath(id, "?format=geojson"));
    setFeatures(reply.data && Array.isArray(reply.data.features) ? reply.data : null);
  }, []);

  const act = useCallback(async (work: () => Promise<string | null>) => {
    setBusy(true);
    try {
      const said = await work();
      setFailed(false);
      setMessage(said);
    } catch (error) {
      setFailed(true);
      setMessage(messageOf(error));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void reload().catch(() => undefined);
    return () => {
      releaseClickTarget(TARGET);
      setState({ reference: null });
    };
  }, [reload]);

  useEffect(() => {
    void showLayer(layerId).catch(() => setFeatures(null));
  }, [layerId, showLayer]);

  // A layer starts on its first column unless it has the current one.
  useEffect(() => {
    if (!summary) return;
    const names = summary.columns.map((entry) => entry.name);
    if (names.length && !names.includes(column)) setColumn(names[0]);
  }, [summary]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    setState({ reference: features ? styleValueCells(features, column, stats) : null });
  }, [features, column, stats]);

  const paint = useCallback(
    (shape: { bbox: [number, number, number, number] }) =>
      act(async () => {
        if (!layerId) throw new Error("Choose a layer first");
        const body = { column: column.trim(), op, ...(op === "clear" ? {} : { value }), ...shape, resolution };
        const reply = await engine().call<{ changed?: number }>("POST", layerPath(layerId, "/paint"), body);
        await engine().rescan();
        await reload(layerId);
        await showLayer(layerId);
        const changed = reply.data.changed;
        return changed !== undefined ? `${fmtNumber(changed)} ${changed === 1 ? "cell" : "cells"} changed.` : null;
      }),
    [act, column, layerId, op, reload, resolution, showLayer, value],
  );

  // The click target keeps the function it was given: give it the current one.
  const paintRef = useRef(paint);
  paintRef.current = paint;

  // A rectangle drawn for this panel paints every cell in it.
  useEffect(() => {
    if (area?.purpose !== "cells" || area.active || !area.bbox) return;
    const bbox = area.bbox;
    setState({ area: null });
    void paintRef.current({ bbox });
  }, [area]);

  const canPaint = !!layerId && columnValid && valueValid && !busy;
  const togglePaint = () => {
    if (painting) return releaseClickTarget(TARGET);
    setClickTarget({ id: TARGET, instruction: "Click the map to paint the cell under the pointer.", click: (lon, lat) => void paintRef.current({ bbox: [lon, lat, lon, lat] }) });
  };

  const legend = valueLegend(column, stats);
  return (
    <>
      <section className="section">
        <div className="fields">
          <label className="field">
            <span>Layer</span>
            <select value={layerId ?? ""} onChange={(event) => setLayerId(event.target.value || null)}>
              {layers.length === 0 && <option value="">none stored</option>}
              {layers.map((layer) => (
                <option key={layer.layer_id} value={layer.layer_id}>
                  {layer.layer_id} ({fmtNumber(layer.cell_count)} cells)
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>New layer</span>
            <span className="ed-pair">
              <input type="text" value={newLayer} placeholder="name" aria-invalid={newLayer !== "" && !isValidLayerId(newLayer)} onChange={(event) => setNewLayer(event.target.value)} />
              <button
                type="button"
                className="btn btn-small"
                disabled={busy || !isValidLayerId(newLayer)}
                onClick={() =>
                  act(async () => {
                    // `merge` keeps a layer of the same name as it is.
                    await engine().call("POST", "/v1/h3/layers", { layer_id: newLayer, merge: true });
                    await engine().rescan();
                    await reload(newLayer);
                    setNewLayer("");
                    return null;
                  })
                }
              >
                Create
              </button>
            </span>
          </label>
        </div>
        {summary && (
          <div className="row-actions">
            <span className="meta">{summary.resolutions.length ? `resolution ${summary.resolutions.join(", ")}` : "empty"}</span>
            <button
              type="button"
              className="btn btn-quiet btn-small"
              disabled={busy}
              onClick={() =>
                act(async () => {
                  const reply = await engine().call("GET", layerPath(summary.layer_id, "?format=csv"));
                  const url = URL.createObjectURL(new Blob([reply.raw], { type: "text/csv" }));
                  const link = document.createElement("a");
                  link.href = url;
                  link.download = `${summary.layer_id}.csv`;
                  link.click();
                  setTimeout(() => URL.revokeObjectURL(url), 10_000);
                  return null;
                })
              }
            >
              <Icon name="download" size={14} />
              CSV
            </button>
            <button
              type="button"
              className="btn btn-quiet btn-small"
              disabled={busy}
              onClick={() => {
                if (!window.confirm(`Delete the layer ${summary.layer_id}?`)) return;
                void act(async () => {
                  await engine().call("DELETE", layerPath(summary.layer_id));
                  await engine().rescan();
                  await reload();
                  return `Deleted ${summary.layer_id}.`;
                });
              }}
            >
              <Icon name="trash" size={14} />
              Delete
            </button>
          </div>
        )}
      </section>
      {layerId && (
        <section className="section" aria-label="Paint">
          <h2 className="section-title">Paint values</h2>
          <div className="fields">
            <label className="field">
              <span>Column</span>
              <input type="text" list="cell-columns" value={column} placeholder="demand" aria-invalid={column !== "" && !columnValid} onChange={(event) => setColumn(event.target.value)} />
              <datalist id="cell-columns">
                {columns.map((entry) => (
                  <option key={entry.name} value={entry.name} />
                ))}
              </datalist>
            </label>
            <label className="field">
              <span>Cell size</span>
              <select value={resolution} onChange={(event) => setResolution(Number(event.target.value))}>
                {Array.from({ length: PAINT_RESOLUTION.max - PAINT_RESOLUTION.min + 1 }, (_, index) => PAINT_RESOLUTION.min + index).map((entry) => (
                  <option key={entry} value={entry}>
                    resolution {entry}
                  </option>
                ))}
              </select>
            </label>
            <label className="field">
              <span>Change</span>
              <select value={op} onChange={(event) => setOp(event.target.value as CellPaintOp)}>
                {OPS.map((entry) => (
                  <option key={entry.value} value={entry.value}>
                    {entry.label}
                  </option>
                ))}
              </select>
            </label>
            {op !== "clear" && (
              <label className="field">
                <span>Value</span>
                <input type="text" inputMode="decimal" value={valueText} aria-invalid={!valueValid} onChange={(event) => setValueText(event.target.value)} />
              </label>
            )}
          </div>
          <div className="row-actions">
            <button type="button" className="btn btn-small" aria-pressed={painting} disabled={!canPaint && !painting} onClick={togglePaint}>
              <Icon name="pin" size={14} />
              {painting ? "Done" : "Paint cells by clicking"}
            </button>
            <button type="button" className="btn btn-quiet btn-small" disabled={!canPaint} onClick={() => setState({ area: { purpose: "cells", active: true, bbox: null } })}>
              <Icon name="area" size={14} />
              Paint a rectangle
            </button>
          </div>
          {area?.purpose === "cells" && area.active && <p className="hint">Drag a rectangle on the map. Every cell that touches it is painted.</p>}
          {column !== "" && !columnValid && <p className="hint hint-error">A column name has letters, digits and underscores, and does not start with a digit.</p>}
          {legend && (
            <div className="cell-legend" aria-label={`Colours of ${legend.title}`}>
              <span className="meta">{legend.labels[0]}</span>
              <span className="cell-legend-ramp">
                {legend.colors.map((color) => (
                  <i key={color} style={{ background: color }} />
                ))}
              </span>
              <span className="meta">{legend.labels[2]}</span>
            </div>
          )}
        </section>
      )}
      <section className="section" aria-label="Table from a file">
        <h2 className="section-title">Table from a file</h2>
        <div className="fields">
          <label className="field field-wide">
            <span>CSV file</span>
            <input ref={fileInput} type="file" accept=".csv,.txt" onChange={(event) => setFile(event.target.files?.[0] ?? null)} />
            <small className="hint">Either a table with a column named cell (H3 ids), or points with lon and lat columns that are counted into cells.</small>
          </label>
          {file && (
            <>
              <label className="check field-wide">
                <input type="checkbox" checked={asPoints} onChange={(event) => setAsPoints(event.target.checked)} />
                <span>The rows are points (lon, lat)</span>
              </label>
              {asPoints && (
                <label className="field">
                  <span>Combine the points of a cell by</span>
                  <select value={aggregation} onChange={(event) => setAggregation(event.target.value as CellAggregation)}>
                    {AGGREGATIONS.map((entry) => (
                      <option key={entry} value={entry}>
                        {entry}
                      </option>
                    ))}
                  </select>
                </label>
              )}
            </>
          )}
        </div>
        <div className="row-actions">
          <button
            type="button"
            className="btn btn-small"
            disabled={busy || !file || !(layerId || isValidLayerId(newLayer))}
            onClick={() =>
              act(async () => {
                const target = isValidLayerId(newLayer) ? newLayer : layerId!;
                const body = importBody(await file!.text(), { layerId: target, points: asPoints, resolution, lonColumn: "lon", latColumn: "lat", aggregation });
                const reply = await engine().call<{ csv_rows?: [number, number] }>("POST", "/v1/h3/layers", body);
                await engine().rescan();
                await reload(target);
                await showLayer(target);
                setFile(null);
                if (fileInput.current) fileInput.current.value = "";
                const rows = reply.data.csv_rows;
                return rows ? `${fmtNumber(rows[0])} rows read, ${fmtNumber(rows[1])} skipped.` : `Read into ${target}.`;
              })
            }
          >
            Read into {isValidLayerId(newLayer) ? newLayer : (layerId ?? "a layer")}
          </button>
        </div>
      </section>
      {message && (
        <p className={failed ? "hint hint-error section" : "hint section"} role="status">
          {message}
        </p>
      )}
      <p className="hint section">Cell layers are inputs of other analyses: a zone of a cost model, demand of location-allocation, jobs of vehicle routing.</p>
    </>
  );
}
