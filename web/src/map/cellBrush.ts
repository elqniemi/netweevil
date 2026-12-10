/**
 * Painting cells on the map: a click paints the cell under the pointer, a
 * drag paints along the stroke (brush) or inside its rectangle (area). One
 * stroke is handed over when the pointer is released; nothing is asked of
 * the engine before that. While Paint is on the map does not pan by
 * dragging; the wheel and a pinch still zoom.
 */

import type { GeoJSONSource, Map as MapLibreMap, MapMouseEvent, MapTouchEvent } from "maplibre-gl";
import { strokePreview, type LonLat } from "../geo/cells";
import type { FeatureCollection } from "../geo/features";
import { cellBrush, subscribeCellBrush } from "../state/cellBrush";
import { getState, setState } from "../state/store";

const SOURCE = "cells-stroke";
type SourceData = Parameters<GeoJSONSource["setData"]>[0];
const EMPTY: FeatureCollection = { type: "FeatureCollection", features: [] };

/** Pointer travel in pixels before the next position is kept, and before a press is a drag. */
const STEP_PX = 3;
const DRAG_PX = 4;

interface Stroke {
  pointer: number;
  points: LonLat[];
  start: { x: number; y: number };
  last: { x: number; y: number };
  moved: boolean;
}

/** Connects the map to the brush of the cell layers panel. Returns the function that disconnects it. */
export function attachCellBrush(map: MapLibreMap, isDark: () => boolean): () => void {
  const container = map.getCanvasContainer();
  let stroke: Stroke | null = null;
  let frame = 0;
  let painting = false;

  const draw = () => {
    frame = 0;
    const data = stroke ? strokePreview(stroke.points, cellBrush()?.mode ?? "brush") : EMPTY;
    (map.getSource(SOURCE) as GeoJSONSource | undefined)?.setData(data as unknown as SourceData);
  };
  // However often the pointer reports, the map source changes once a frame.
  const requestDraw = () => {
    if (!frame) frame = requestAnimationFrame(draw);
  };

  const addLayers = () => {
    const ink = isDark() ? "#e6edf2" : "#15212b";
    if (!map.getSource(SOURCE)) map.addSource(SOURCE, { type: "geojson", data: EMPTY as unknown as SourceData });
    if (map.getLayer("cells-stroke-line")) return;
    map.addLayer({ id: "cells-stroke-fill", type: "fill", source: SOURCE, filter: ["==", ["geometry-type"], "Polygon"], paint: { "fill-color": ink, "fill-opacity": 0.08 } });
    map.addLayer({ id: "cells-stroke-line", type: "line", source: SOURCE, filter: ["!=", ["geometry-type"], "Point"], layout: { "line-cap": "round", "line-join": "round" }, paint: { "line-color": ink, "line-width": 2, "line-dasharray": [2, 1.5], "line-opacity": 0.8 } });
    map.addLayer({ id: "cells-stroke-point", type: "circle", source: SOURCE, filter: ["==", ["geometry-type"], "Point"], paint: { "circle-radius": 4, "circle-color": ink, "circle-opacity": 0.6 } });
  };

  const at = (event: PointerEvent) => {
    const box = container.getBoundingClientRect();
    return { x: event.clientX - box.left, y: event.clientY - box.top };
  };
  const position = (point: { x: number; y: number }): LonLat => {
    const { lng, lat } = map.unproject([point.x, point.y]);
    return [lng, lat];
  };

  const end = () => {
    window.removeEventListener("pointermove", move);
    window.removeEventListener("pointerup", up);
    window.removeEventListener("pointercancel", cancel);
    const done = stroke;
    stroke = null;
    if (done) requestDraw();
    return done;
  };
  const extend = (event: PointerEvent, step: number) => {
    // Over a panel the stroke waits; it goes on in a straight line where the pointer returns.
    if (!stroke || !container.contains(event.target as Node | null)) return;
    const point = at(event);
    if (Math.hypot(point.x - stroke.last.x, point.y - stroke.last.y) < step) return;
    stroke.last = point;
    if (Math.hypot(point.x - stroke.start.x, point.y - stroke.start.y) > DRAG_PX) stroke.moved = true;
    stroke.points.push(position(point));
    requestDraw();
  };
  const move = (event: PointerEvent) => {
    if (event.pointerId === stroke?.pointer) extend(event, STEP_PX);
  };
  const up = (event: PointerEvent) => {
    if (event.pointerId !== stroke?.pointer) return;
    extend(event, 1);
    const done = end();
    if (done) cellBrush()?.stroke(done.points, done.moved);
  };
  const cancel = (event: PointerEvent) => {
    if (event.pointerId === stroke?.pointer) end();
  };
  const down = (event: PointerEvent) => {
    if (stroke) {
      // A second finger: this is a pinch, not a stroke.
      if (event.pointerId !== stroke.pointer) end();
      return;
    }
    if (!cellBrush() || !event.isPrimary || event.button !== 0 || getState().area?.active) return;
    const point = at(event);
    stroke = { pointer: event.pointerId, points: [position(point)], start: point, last: point, moved: false };
    if (getState().hoverInfo) setState({ hoverInfo: null });
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    requestDraw();
  };

  // The pointer events above come before the map's own. A press that starts
  // a stroke starts no gesture of the map; a second finger still zooms.
  const holdMouse = (event: MapMouseEvent) => stroke && event.preventDefault();
  const holdTouch = (event: MapTouchEvent) => stroke && event.points.length < 2 && event.preventDefault();

  const apply = () => {
    const on = !!cellBrush();
    if (stroke) end();
    if (on === painting) return;
    painting = on;
    if (on) {
      map.dragPan.disable();
      map.doubleClickZoom.disable();
    } else {
      map.dragPan.enable();
      map.doubleClickZoom.enable();
    }
    // Without this the browser takes a touch drag for scrolling and ends the stroke.
    for (const element of [container, map.getCanvas()]) element.style.touchAction = on ? "none" : "";
    map.getCanvas().style.cursor = on ? "crosshair" : "";
  };

  container.addEventListener("pointerdown", down);
  map.on("mousedown", holdMouse);
  map.on("touchstart", holdTouch);
  map.on("style.load", addLayers);
  const unsubscribe = subscribeCellBrush(apply);
  apply();

  return () => {
    unsubscribe();
    end();
    if (frame) cancelAnimationFrame(frame);
    container.removeEventListener("pointerdown", down);
  };
}
