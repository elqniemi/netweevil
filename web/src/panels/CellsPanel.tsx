/** Stored H3 cell layers: show one on the map, paint values on cells, read a table from a CSV file. */

import { useCallback, useEffect, useRef, useState } from "react";
import type { CellAggregation, CellLayerSummary, CellPaintOp, CellPaintRequest, CellPaintResponse } from "../api/types";
import { PAINT_RESOLUTION, importBody, isScratchLayer, isValidLayerId, mergeCells, planStroke, styleValueCells, valueLegend, type CellRows, type LonLat } from "../geo/cells";
import type { FeatureCollection } from "../geo/features";
import { setCellBrush, useCellBrush, type PaintMode } from "../state/cellBrush";
import { engine, refreshCellLayers } from "../state/engine";
import { messageOf } from "../state/extras";
import { setState } from "../state/store";
import { fmtNumber } from "../ui/format";
import { Icon } from "../ui/icons";

const OPS: { value: CellPaintOp; label: string }[] = [
  { value: "set", label: "set to" },
  { value: "add", label: "add" },
  { value: "multiply", label: "multiply by" },
  { value: "clear", label: "clear" },
];
const AGGREGATIONS: CellAggregation[] = ["sum", "mean", "min", "max", "count", "last"];

const layerPath = (id: string, rest = "") => `/v1/h3/layers/${encodeURIComponent(id)}${rest}`;

async function readHexagons(id: string): Promise<FeatureCollection> {
  const { data } = await engine().call<FeatureCollection>("GET", layerPath(id, "?format=geojson"));
  return Array.isArray(data?.features) ? data : { type: "FeatureCollection", features: [] };
}

/** The hexagons of a layer after strokes: its new values on the hexagons at hand, plus the hexagons at the painted positions. */
async function readPainted(id: string, before: FeatureCollection, strokes: CellPaintRequest[]): Promise<FeatureCollection> {
  const rows = (await engine().call<{ layer: CellRows }>("GET", layerPath(id))).data.layer;
  let merged = mergeCells(before, rows, null);
  if (!merged) {
    const painted: FeatureCollection = { type: "FeatureCollection", features: [] };
    for (const stroke of strokes) {
      // A click is a rectangle of one position.
      const points = stroke.points ?? (stroke.bbox ? [[stroke.bbox[0], stroke.bbox[1]]] : []);
      const reply = await engine().call<FeatureCollection>("POST", "/v1/h3/aggregate?format=geojson", { points: points.map(([lon, lat]) => ({ lon, lat })), resolutions: [stroke.resolution] });
      painted.features.push(...reply.data.features);
    }
    merged = mergeCells(before, rows, painted);
  }
  return merged ?? readHexagons(id);
}

export function CellsPanel() {
  const painting = !!useCellBrush();
  const [mode, setMode] = useState<PaintMode>("brush");
  const [pending, setPending] = useState(0);
  const [layers, setLayers] = useState<CellLayerSummary[]>([]);
  const [layerId, setLayerId] = useState<string | null>(null);
  const [column, setColumn] = useState("");
  const [newLayer, setNewLayer] = useState("");
  const [op, setOp] = useState<CellPaintOp>("set");
  const [valueText, setValueText] = useState("1");
  const [resolution, setResolution] = useState<number>(PAINT_RESOLUTION.default);
  /** The hexagons on the map and the layer they are of. */
  const [shown, setShown] = useState<{ id: string; features: FeatureCollection } | null>(null);
  const features = shown?.features ?? null;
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

  const reload = useCallback(async (select?: string) => {
    const reply = await engine().call<{ layers: CellLayerSummary[] }>("GET", "/v1/h3/layers");
    const list = (reply.data.layers ?? []).filter((layer) => !isScratchLayer(layer.layer_id));
    setLayers(list);
    setLayerId((current) => select ?? (current && list.some((layer) => layer.layer_id === current) ? current : (list[0]?.layer_id ?? null)));
    void refreshCellLayers();
    return list;
  }, []);

  const wanted = useRef<string | null>(null);
  const showLayer = useCallback(async (id: string | null) => {
    wanted.current = id;
    if (!id) return setShown(null);
    const features = await readHexagons(id);
    if (wanted.current === id) setShown({ id, features });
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
      setCellBrush(null);
      setState({ reference: null });
    };
  }, [reload]);

  useEffect(() => {
    if (!layerId) setCellBrush(null);
    void showLayer(layerId).catch(() => setShown(null));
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

  // What is chosen now, for strokes: the map keeps the function it was given.
  const now = useRef({ shown, layerId, column, op, value, valueValid, columnValid, resolution, mode });
  now.current = { shown, layerId, column, op, value, valueValid, columnValid, resolution, mode };
  const strokes = useRef({ queue: Promise.resolve(), waiting: 0, painted: [] as { id: string; body: CellPaintRequest; summary: CellLayerSummary }[] });

  /** Shows what the last strokes changed: the totals and the cells at once, so the map is drawn once. */
  const showPainted = useCallback(async () => {
    const painted = strokes.current.painted.splice(0);
    if (!painted.length) return;
    await engine().rescan();
    const { layerId: id, shown: before } = now.current;
    const here = painted.filter((entry) => entry.id === id).map((entry) => entry.body);
    const next = id && here.length ? await (before?.id === id ? readPainted(id, before.features, here) : readHexagons(id)) : null;
    const summaries = new Map(painted.map((entry) => [entry.id, entry.summary]));
    setLayers((list) => list.map((layer) => summaries.get(layer.layer_id) ?? layer));
    if (id && next && wanted.current === id) setShown({ id, features: next });
    void refreshCellLayers();
  }, []);

  /**
   * Paints one finished stroke. Strokes run one after the other in the order
   * drawn, so the map stays free to draw the next one; the layer is read
   * again when none is left.
   */
  const paintStroke = useCallback(
    (points: LonLat[], moved: boolean) => {
      const { layerId: id, column: name, valueValid: hasValue, columnValid: hasColumn, op: change, value: amount, resolution: size, mode: how } = now.current;
      let body;
      try {
        if (!id) throw new Error("Choose a layer.");
        if (!hasColumn) throw new Error("Choose a column.");
        if (!hasValue) throw new Error("Type a value.");
        body = planStroke(points, moved, { column: name.trim(), op: change, value: amount, resolution: size, mode: how });
      } catch (error) {
        setFailed(true);
        setMessage(messageOf(error));
        return;
      }
      if (!body) return;
      const state = strokes.current;
      setPending(++state.waiting);
      state.queue = state.queue.then(async () => {
        let failure: unknown = null;
        let changed = 0;
        try {
          const reply = await engine().call<CellPaintResponse>("POST", layerPath(id, "/paint"), body);
          changed = reply.data.changed;
          state.painted.push({ id, body, summary: reply.data.layer });
        } catch (error) {
          failure = error;
        }
        state.waiting--;
        try {
          if (!state.waiting) await showPainted();
        } catch (error) {
          failure ??= error;
        }
        setPending(state.waiting);
        setFailed(!!failure);
        setMessage(failure ? messageOf(failure) : `${fmtNumber(changed)} ${changed === 1 ? "cell" : "cells"} changed.`);
      });
    },
    [showPainted],
  );

  const choosePaint = (on: boolean, next: PaintMode = mode) => {
    setMode(next);
    setCellBrush(on ? { mode: next, stroke: paintStroke } : null);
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
          <label className="check">
            <input type="checkbox" checked={painting} onChange={(event) => choosePaint(event.target.checked)} />
            <span>Paint</span>
            {pending > 0 && <span className="meta">Painting…</span>}
          </label>
          {painting && (
            <>
              <div className="segmented" role="tablist" aria-label="Paint mode">
                <button type="button" role="tab" aria-selected={mode === "brush"} title="Click or drag to paint cells along the pointer" onClick={() => choosePaint(true, "brush")}>
                  Brush
                </button>
                <button type="button" role="tab" aria-selected={mode === "area"} title="Drag a rectangle to paint every cell inside it" onClick={() => choosePaint(true, "area")}>
                  Area
                </button>
              </div>
              <p className="hint">The map does not pan while Paint is on. The brush is one cell wide. To erase, choose the change "clear".</p>
            </>
          )}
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
