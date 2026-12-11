/** Form controls that are not plain fields: areas drawn on the map, zones from cell layers. */

import { useEffect, useRef, useState } from "react";
import { clickTarget, releaseClickTarget, setClickTarget, setEditLayer, useMapEdit } from "../state/mapEdit";
import { Icon } from "../ui/icons";
import { isObj, round6, splitLine, type Obj } from "./schema";
import type { CustomControlProps, CustomControls } from "./SchemaForm";
import { EditsPicker, useRowFits } from "./timetable/EditsPicker";
import { listEdits } from "./timetable/host";
import { parseEditUses } from "./timetable/model";

type Position = [number, number];

/** The corners of a closed ring, without the repeated first one. */
export function cornersOf(ring: unknown): Position[] {
  if (!Array.isArray(ring)) return [];
  const points = ring.filter((point): point is Position => Array.isArray(point) && typeof point[0] === "number" && typeof point[1] === "number").map((point) => [point[0], point[1]] as Position);
  if (points.length > 1 && points[0][0] === points[points.length - 1][0] && points[0][1] === points[points.length - 1][1]) points.pop();
  return points;
}

/** A closed ring of the corners, or nothing when there are none. */
export function ringOf(corners: Position[]): Position[] | undefined {
  return corners.length ? [...corners, corners[0]] : undefined;
}

/** The rings of the first polygon in a GeoJSON document. */
export function polygonFromGeojson(text: string): Position[][] {
  const root = JSON.parse(text) as Obj;
  const geometries: Obj[] = [];
  const visit = (node: unknown) => {
    if (!isObj(node)) return;
    if (node.type === "FeatureCollection" && Array.isArray(node.features)) node.features.forEach(visit);
    else if (node.type === "Feature") visit(node.geometry);
    else if (node.type === "GeometryCollection" && Array.isArray(node.geometries)) node.geometries.forEach(visit);
    else geometries.push(node);
  };
  visit(root);
  for (const geometry of geometries) {
    if (geometry.type === "Polygon" && Array.isArray(geometry.coordinates)) return (geometry.coordinates as unknown[]).map((ring) => ringOf(cornersOf(ring))!).filter(Boolean);
    if (geometry.type === "MultiPolygon" && Array.isArray(geometry.coordinates) && Array.isArray(geometry.coordinates[0])) return (geometry.coordinates[0] as unknown[]).map((ring) => ringOf(cornersOf(ring))!).filter(Boolean);
  }
  throw new Error("The file has no polygon.");
}

/** Cells with an optional value, from CSV lines (`cell,value`) or a JSON list. */
export function cellsFromText(text: string): { cell: string; weight: number }[] {
  const trimmed = text.trim();
  const isCell = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{15}$/i.test(value);
  if (trimmed.startsWith("[") || trimmed.startsWith("{")) {
    const root = JSON.parse(trimmed) as unknown;
    const list = Array.isArray(root) ? root : isObj(root) && Array.isArray(root.cells) ? root.cells : [];
    const cells = list.flatMap((entry) => (isCell(entry) ? [{ cell: entry, weight: 1 }] : isObj(entry) && isCell(entry.cell) ? [{ cell: entry.cell, weight: typeof entry.weight === "number" ? entry.weight : typeof entry.value === "number" ? entry.value : 1 }] : []));
    if (!cells.length) throw new Error("The file has no H3 cells.");
    return cells;
  }
  const cells: { cell: string; weight: number }[] = [];
  for (const line of trimmed.split(/\r?\n/)) {
    const parts = splitLine(line, line.includes("\t") ? "\t" : line.includes(";") ? ";" : ",");
    const index = parts.findIndex(isCell);
    if (index < 0) continue;
    const value = parts.slice(index + 1).map(Number).find(Number.isFinite);
    cells.push({ cell: parts[index].toLowerCase(), weight: value ?? 1 });
  }
  if (!cells.length) throw new Error("No line of the file starts with an H3 cell (15 hexadecimal digits).");
  return cells;
}

/** Draws and edits one polygon: corners by map clicks, moved by dragging, or loaded from a file. */
export function PolygonControl({ rings, onRings, layerId, noun, issue }: { rings: unknown; onRings: (rings: Position[][] | undefined) => void; layerId: string; noun: string; issue: string | null }) {
  useMapEdit();
  const corners = cornersOf(Array.isArray(rings) ? rings[0] : undefined);
  const holes = Array.isArray(rings) ? (rings.slice(1) as Position[][]) : [];
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement | null>(null);
  const live = useRef({ corners, holes, onRings });
  live.current = { corners, holes, onRings };
  const write = (next: Position[]) => live.current.onRings(next.length ? [ringOf(next)!, ...live.current.holes] : undefined);
  const key = JSON.stringify(corners);
  useEffect(() => {
    const current = live.current.corners;
    setEditLayer(layerId, {
      color: "zone",
      points: current.map(([lon, lat], index) => ({ lon, lat, label: String(index + 1) })),
      polygons: current.length >= 3 ? [[ringOf(current)!, ...live.current.holes]] : [],
      move: (index, lon, lat) => write(live.current.corners.map((corner, i) => (i === index ? [round6(lon), round6(lat)] : corner))),
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, layerId]);
  useEffect(
    () => () => {
      setEditLayer(layerId, null);
      releaseClickTarget(layerId);
    },
    [layerId],
  );
  const drawing = clickTarget()?.id === layerId;
  const toggle = () => {
    if (drawing) return releaseClickTarget(layerId);
    setClickTarget({ id: layerId, instruction: `Click the map to place the corners of the ${noun}. Drag a corner to move it.`, click: (lon, lat) => write([...live.current.corners, [round6(lon), round6(lat)]]) });
  };
  const load = async (file: File | undefined) => {
    if (!file) return;
    try {
      onRings(polygonFromGeojson(await file.text()));
      setError(null);
    } catch (cause) {
      setError(`${file.name}: ${(cause as Error).message}`);
    }
  };
  return (
    <div className="ed-area">
      <span className="ed-area-state">{corners.length >= 3 ? `Area with ${corners.length} corners${holes.length ? ` and ${holes.length} ${holes.length === 1 ? "hole" : "holes"}` : ""}` : corners.length ? `${corners.length} of at least 3 corners` : "No area yet"}</span>
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" aria-pressed={drawing} onClick={toggle}>
          <Icon name="area" size={14} />
          {drawing ? "Done" : corners.length ? "Add corners" : "Draw on the map"}
        </button>
        <button type="button" className="btn btn-quiet btn-small" onClick={() => input.current?.click()} title="Take the first polygon of a GeoJSON file">
          <Icon name="upload" size={14} />
          File
        </button>
        {corners.length > 0 && (
          <>
            <button type="button" className="btn btn-quiet btn-small" onClick={() => write(corners.slice(0, -1))}>
              Undo corner
            </button>
            <button type="button" className="btn btn-quiet btn-small" onClick={() => onRings(undefined)}>
              Clear
            </button>
          </>
        )}
        <input ref={input} type="file" hidden accept=".geojson,.json" onChange={(event) => void load(event.target.files?.[0]).then(() => (event.target.value = ""))} />
      </div>
      {(error ?? issue) && <p className="hint hint-error">{error ?? issue}</p>}
    </div>
  );
}

type ZoneKind = "polygon" | "layer" | "cells" | "surge";

function zoneKind(zone: Obj): ZoneKind {
  if (zone.layer !== undefined) return "layer";
  if (Array.isArray(zone.cells) && zone.cells.length) return "cells";
  if (zone.surge !== undefined) return "surge";
  return "polygon";
}

/** Where a cost zone is: a drawn area, a stored cell layer, or cells from a file. */
function ZoneArea({ parent, onParent, path, scope, context, issue }: CustomControlProps) {
  const [chosen, setChosen] = useState<ZoneKind | null>(null);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement | null>(null);
  const kind = chosen ?? zoneKind(parent);
  const strip = (zone: Obj): Obj => {
    const { polygon: _p, cells: _c, layer: _l, surge: _s, ...rest } = zone;
    return rest;
  };
  const choose = (next: ZoneKind) => {
    setChosen(next);
    setError(null);
    if (next !== zoneKind(parent)) onParent(next === "layer" ? { ...strip(parent), layer: { layer_id: context.layers[0]?.layer_id ?? "" } } : strip(parent));
  };
  const layer = isObj(parent.layer) ? parent.layer : {};
  const columns = context.layers.find((entry) => entry.layer_id === layer.layer_id)?.columns ?? [];
  const loadCells = async (file: File | undefined) => {
    if (!file) return;
    try {
      onParent({ ...strip(parent), cells: cellsFromText(await file.text()) });
      setError(null);
    } catch (cause) {
      setError(`${file.name}: ${(cause as Error).message}`);
    }
  };
  return (
    <div className="field">
      <span>Area of the zone</span>
      <div className="segmented" role="tablist" aria-label="How the area is given">
        <button type="button" role="tab" aria-selected={kind === "polygon"} onClick={() => choose("polygon")}>
          Drawn
        </button>
        <button type="button" role="tab" aria-selected={kind === "layer"} onClick={() => choose("layer")}>
          Cell layer
        </button>
        <button type="button" role="tab" aria-selected={kind === "cells"} onClick={() => choose("cells")}>
          Cells file
        </button>
      </div>
      {kind === "polygon" && <PolygonControl rings={parent.polygon} onRings={(rings) => onParent(rings ? { ...strip(parent), polygon: rings } : strip(parent))} layerId={`${scope}:${path}:zone`} noun="zone" issue={issue} />}
      {kind === "layer" && (
        <div className="fields">
          <label className="field">
            <span>Cell layer</span>
            <select value={String(layer.layer_id ?? "")} onChange={(event) => onParent({ ...parent, layer: { ...layer, layer_id: event.target.value } })}>
              {!context.layers.some((entry) => entry.layer_id === layer.layer_id) && <option value={String(layer.layer_id ?? "")}>{String(layer.layer_id ?? "")}</option>}
              {context.layers.map((entry) => (
                <option key={entry.layer_id} value={entry.layer_id}>
                  {entry.layer_id}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span>Values from column</span>
            <select
              value={String(layer.column ?? "")}
              onChange={(event) => {
                const { column: _column, ...rest } = layer;
                onParent({ ...parent, layer: event.target.value ? { ...rest, column: event.target.value } : rest });
              }}
            >
              <option value="">none: every cell is in the zone</option>
              {columns.map((column) => (
                <option key={column} value={column}>
                  {column}
                </option>
              ))}
            </select>
          </label>
          {context.layers.length === 0 && <p className="hint field-wide">No cell layer is stored yet. The Cell layers analysis makes one.</p>}
          {issue && <p className="hint hint-error field-wide">{issue}</p>}
        </div>
      )}
      {kind === "cells" && (
        <div className="ed-area">
          <span className="ed-area-state">{Array.isArray(parent.cells) && parent.cells.length ? `${parent.cells.length} cells` : "No cells yet"}</span>
          <div className="row-actions">
            <button type="button" className="btn btn-quiet btn-small" onClick={() => input.current?.click()} title="A CSV with a cell and an optional value per line, or a JSON list">
              <Icon name="upload" size={14} />
              File
            </button>
            <input ref={input} type="file" hidden accept=".csv,.txt,.json" onChange={(event) => void loadCells(event.target.files?.[0]).then(() => (event.target.value = ""))} />
          </div>
          {(error ?? issue) && <p className="hint hint-error">{error ?? issue}</p>}
        </div>
      )}
      {kind === "surge" && <p className="hint">The area is a surge balance of demand and supply cells. Edit it as JSON.</p>}
    </div>
  );
}

function AvoidArea({ parent, onParent, path, scope, issue }: CustomControlProps) {
  return <PolygonControl rings={parent.rings} onRings={(rings) => onParent({ ...parent, rings: rings ?? [] })} layerId={`${scope}:${path}:avoid`} noun="area" issue={issue} />;
}

/** The timetable edits of a transit mode: stored edits with their variants, in order. */
function EditUses({ parent, onParent }: CustomControlProps) {
  const uses = Array.isArray(parent.edits) ? parent.edits.filter((use): use is string => typeof use === "string") : [];
  const fits = useRowFits(parent);
  return (
    <EditsPicker
      value={uses.join(", ")}
      list={listEdits}
      fits={fits}
      onChange={(text) => {
        const next = { ...parent };
        const chosen = parseEditUses(text);
        if (chosen.length) next.edits = chosen;
        else delete next.edits;
        onParent(next);
      }}
    />
  );
}

export const CONTROLS: CustomControls = {
  zone_area: (props) => <ZoneArea {...props} />,
  avoid_area: (props) => <AvoidArea {...props} />,
  edit_uses: (props) => <EditUses {...props} />,
};
