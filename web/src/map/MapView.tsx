import { attributionHtml } from "../../../frontend/src/workspace/attribution";
import { tintLandmarks } from "../../../frontend/src/workspace/cartography";
import maplibregl, { type ExpressionSpecification, type GeoJSONSource, type Map as MapLibreMap, type MapLayerMouseEvent, type MapMouseEvent, type MapTouchEvent, type StyleSpecification } from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
import { useEffect, useMemo, useRef } from "react";
import { PALETTE, SLOT_COLORS, featureBounds, routeColor, setMapDark, type Feature, type FeatureCollection } from "../geo/features";
import { cellBrush } from "../state/cellBrush";
import { lineView, useLineView } from "../state/lineView";
import { clickTarget, editLayers, moveEditPoint, useMapEdit } from "../state/mapEdit";
import { restyleResult } from "../state/run";
import {
  addPoint,
  getPoints,
  getState,
  moveRouteEnd,
  nextPointId,
  placeRoutePoint,
  resolvedBasemap,
  resolvedTheme,
  setActiveRoute,
  setState,
  updatePoint,
  updateVia,
  useStore,
  type Basemap,
} from "../state/store";
import { stopLetter } from "../tools/clock";
import { TOOL_BY_ID } from "../tools/catalog";
import { MapTools } from "../ui/MapTools";
import { AREA_FILLS } from "./areas3d";
import { useThreeD } from "./threeD";
import { attachCellBrush } from "./cellBrush";
import { setCells } from "./cellSource";
import { addLineLayers, attachLineHandlers, lineClick, lineCursor, syncLineLayers } from "./lineLayers";

const GLYPHS = "https://tiles.openfreemap.org/fonts/{fontstack}/{range}.pbf";

/** Key-free basemaps. Positron and dark are vector styles; OpenStreetMap is raster. */
function basemapStyle(basemap: Basemap): string | StyleSpecification {
  const raster = (tiles: string[], attribution: string): StyleSpecification => ({
    version: 8,
    glyphs: GLYPHS,
    sources: { base: { type: "raster", tiles, tileSize: 256, attribution, maxzoom: 19 } },
    layers: [{ id: "base", type: "raster", source: "base" }],
  });
  if (basemap === "positron") return "https://tiles.openfreemap.org/styles/positron";
  if (basemap === "dark") return "https://tiles.openfreemap.org/styles/dark";
  return raster(["https://tile.openstreetmap.org/{z}/{x}/{y}.png"], "© OpenStreetMap contributors");
}

const SOURCES = ["reference", "results", "sim-edges", "sim-agents", "area", "edit-areas", "inputs"] as const;

/** Separates the parts of a reference to a point of a form editor; layer ids contain colons. */
const EDIT_SEPARATOR = "|";
const FONT = ["Noto Sans Bold"];
const isLine: ExpressionSpecification = ["any", ["==", ["geometry-type"], "LineString"], ["==", ["geometry-type"], "MultiLineString"]];
const isPolygon: ExpressionSpecification = ["any", ["==", ["geometry-type"], "Polygon"], ["==", ["geometry-type"], "MultiPolygon"]];

function addLayers(map: MapLibreMap, dark: boolean) {
  const casing = dark ? "#0c1217" : "#ffffff";
  for (const id of SOURCES) {
    if (!map.getSource(id)) map.addSource(id, { type: "geojson", data: { type: "FeatureCollection", features: [] } });
  }
  const add = (layer: maplibregl.LayerSpecification) => {
    if (!map.getLayer(layer.id)) map.addLayer(layer);
  };
  // Background geometry a panel shows for orientation: the level of an indoor site, a cell layer.
  add({ id: "reference-fill", type: "fill", source: "reference", filter: isPolygon, paint: { "fill-color": ["get", "_color"], "fill-opacity": ["coalesce", ["get", "_fill"], 0.12] } });
  add({ id: "reference-line", type: "line", source: "reference", filter: ["any", isLine, isPolygon], paint: { "line-color": ["get", "_color"], "line-width": ["coalesce", ["get", "_width"], 1], "line-opacity": 0.8 } });
  add({ id: "reference-point", type: "circle", source: "reference", filter: ["==", ["geometry-type"], "Point"], paint: { "circle-color": ["get", "_color"], "circle-radius": ["coalesce", ["get", "_radius"], 4], "circle-stroke-color": casing, "circle-stroke-width": 1 } });
  add({ id: "results-fill", type: "fill", source: "results", filter: isPolygon, paint: { "fill-color": ["get", "_color"], "fill-opacity": ["coalesce", ["get", "_fill"], 0] } });
  add({ id: "results-outline", type: "line", source: "results", filter: isPolygon, paint: { "line-color": ["get", "_color"], "line-width": ["coalesce", ["get", "_width"], 1], "line-opacity": 0.9 } });
  add({ id: "sim-edges", type: "line", source: "sim-edges", layout: { "line-cap": "round", "line-sort-key": ["coalesce", ["get", "_sort"], 0] }, paint: { "line-color": ["get", "_color"], "line-width": ["coalesce", ["get", "_width"], 1], "line-opacity": 0.85 } });
  add({
    id: "results-line-casing",
    type: "line",
    source: "results",
    filter: ["all", isLine, ["==", ["coalesce", ["get", "_dash"], 0], 0]],
    layout: { "line-cap": "round", "line-join": "round", "line-sort-key": ["coalesce", ["get", "_sort"], 0] },
    paint: { "line-color": casing, "line-width": ["+", ["coalesce", ["get", "_width"], 1], 2.5], "line-opacity": 0.85 },
  });
  add({
    id: "results-line",
    type: "line",
    source: "results",
    filter: ["all", isLine, ["==", ["coalesce", ["get", "_dash"], 0], 0]],
    layout: { "line-cap": "round", "line-join": "round", "line-sort-key": ["coalesce", ["get", "_sort"], 0] },
    paint: { "line-color": ["get", "_color"], "line-width": ["coalesce", ["get", "_width"], 1], "line-opacity": ["coalesce", ["get", "_opacity"], 1], "line-offset": ["coalesce", ["get", "_offset"], 0] },
  });
  add({
    id: "results-line-dashed",
    type: "line",
    source: "results",
    filter: ["all", isLine, ["==", ["coalesce", ["get", "_dash"], 0], 1]],
    paint: { "line-color": ["get", "_color"], "line-width": ["coalesce", ["get", "_width"], 1], "line-opacity": ["coalesce", ["get", "_opacity"], 1], "line-dasharray": [1.5, 2] },
  });
  add({
    id: "results-point",
    type: "circle",
    source: "results",
    filter: ["all", ["==", ["geometry-type"], "Point"], ["!", ["in", ["get", "_kind"], ["literal", ["trip_stops", "sites"]]]]],
    paint: { "circle-radius": ["coalesce", ["get", "_radius"], 5], "circle-color": ["get", "_color"], "circle-opacity": ["coalesce", ["get", "_opacity"], 1], "circle-stroke-color": casing, "circle-stroke-width": 1 },
  });
  add({
    id: "results-badge",
    type: "circle",
    source: "results",
    filter: ["in", ["get", "_kind"], ["literal", ["trip_stops", "sites"]]],
    paint: { "circle-radius": 9, "circle-color": ["get", "_color"], "circle-stroke-color": casing, "circle-stroke-width": 1.5, "circle-translate": [12, -12] },
  });
  add({
    id: "results-badge-label",
    type: "symbol",
    source: "results",
    filter: ["in", ["get", "_kind"], ["literal", ["trip_stops", "sites"]]],
    layout: { "text-field": ["get", "_label"], "text-size": 10, "text-font": FONT, "text-allow-overlap": true, "text-ignore-placement": true },
    paint: { "text-color": "#ffffff", "text-translate": [12, -12] },
  });
  add({
    id: "results-label",
    type: "symbol",
    source: "results",
    filter: ["all", ["==", ["geometry-type"], "Point"], ["==", ["get", "_kind"], "heights"]],
    layout: { "text-field": ["get", "_label"], "text-size": 11, "text-font": FONT, "text-anchor": "left", "text-offset": [0.8, 0] },
    paint: { "text-color": dark ? "#e6edf2" : PALETTE.ink, "text-halo-color": casing, "text-halo-width": 1.5 },
  });
  add({ id: "sim-agents", type: "circle", source: "sim-agents", paint: { "circle-radius": ["interpolate", ["linear"], ["zoom"], 10, 2, 15, 4.5], "circle-color": ["get", "_color"], "circle-stroke-color": casing, "circle-stroke-width": 0.75 } });
  add({ id: "area-fill", type: "fill", source: "area", paint: { "fill-color": "#0e7c86", "fill-opacity": 0.1 } });
  add({ id: "area-line", type: "line", source: "area", paint: { "line-color": dark ? "#3fb5bf" : "#0e7c86", "line-width": 1.5, "line-dasharray": [3, 2] } });
  add({ id: "edit-areas-fill", type: "fill", source: "edit-areas", filter: isPolygon, paint: { "fill-color": ["get", "color"], "fill-opacity": 0.16 } });
  add({ id: "edit-areas-line", type: "line", source: "edit-areas", layout: { "line-join": "round", "line-cap": "round" }, paint: { "line-color": ["get", "color"], "line-width": ["coalesce", ["get", "width"], 1.5] } });
  add({ id: "inputs-halo", type: "circle", source: "inputs", paint: { "circle-radius": ["case", ["==", ["get", "small"], 1], 7, 11], "circle-color": casing, "circle-opacity": 0.95 } });
  add({ id: "inputs-point", type: "circle", source: "inputs", paint: { "circle-radius": ["case", ["==", ["get", "small"], 1], 5, 9], "circle-color": ["get", "color"] } });
  add({
    id: "inputs-label",
    type: "symbol",
    source: "inputs",
    filter: ["==", ["get", "small"], 0],
    layout: { "text-field": ["get", "label"], "text-size": 10, "text-font": FONT, "text-allow-overlap": true, "text-ignore-placement": true },
    paint: { "text-color": "#ffffff" },
  });
  addLineLayers(map, dark);
}

function setSource(map: MapLibreMap, id: string, data: FeatureCollection | null) {
  const source = map.getSource(id) as GeoJSONSource | undefined;
  source?.setData((data ?? { type: "FeatureCollection", features: [] }) as unknown as Parameters<GeoJSONSource["setData"]>[0]);
}

/** The placed points of the active tool, as features the map can drag. */
function inputFeatures(): FeatureCollection {
  const state = getState();
  const tool = TOOL_BY_ID[state.tool];
  const features: Feature[] = [];
  const push = (lon: number, lat: number, props: Record<string, unknown>) => {
    features.push({ type: "Feature", id: features.length, geometry: { type: "Point", coordinates: [lon, lat] }, properties: props });
  };
  // Rows of form editors that have a place: depots, jobs, demand points, corners of a zone.
  const drawn = lineView()?.replaces;
  for (const [layerId, layer] of editLayers()) {
    if (drawn !== undefined && layerId.startsWith(drawn)) continue;
    const color = editColor(layer.color);
    const small = layer.points.length > 40 ? 1 : 0;
    layer.points.forEach((point, index) => push(point.lon, point.lat, { ref: ["edit", layerId, index].join(EDIT_SEPARATOR), color, label: point.label ?? String(index + 1), small }));
  }
  if (!tool) return { type: "FeatureCollection", features };
  if (tool.input === "routes") {
    state.routes.forEach((route, index) => {
      const color = routeColor(index);
      if (route.origin) push(route.origin.lon, route.origin.lat, { ref: `route:${index}:origin`, color, label: "A", small: 0 });
      if (tool.usesVias) route.vias.forEach((via, v) => push(via.lon, via.lat, { ref: `via:${index}:${v}`, color, label: String(v + 1), small: 0 }));
      if (route.destination) push(route.destination.lon, route.destination.lat, { ref: `route:${index}:destination`, color, label: "B", small: 0 });
    });
  } else {
    for (const slot of tool.slots) {
      const points = getPoints(slot.id);
      const small = points.length > 40 ? 1 : 0;
      const color = SLOT_COLORS[slot.id] ?? PALETTE.violet;
      points.forEach((point, index) => push(point.lon, point.lat, { ref: `slot:${slot.id}:${index}`, color, label: slot.max === 1 ? slot.label[0] : points.length > 26 ? String(index + 1) : stopLetter(index), small }));
    }
  }
  return { type: "FeatureCollection", features };
}

function editColor(name: string): string {
  return name === "secondary" ? PALETTE.blue : name === "zone" ? PALETTE.green : name === "fixed" ? PALETTE.ink : PALETTE.crimson;
}

function editAreas(): FeatureCollection {
  const features: Feature[] = [];
  for (const [, layer] of editLayers()) {
    for (const polygon of layer.polygons ?? []) features.push({ type: "Feature", id: features.length, geometry: { type: "Polygon", coordinates: polygon }, properties: { color: editColor(layer.color) } });
    for (const line of layer.lines ?? []) features.push({ type: "Feature", id: features.length, geometry: { type: "LineString", coordinates: line.coordinates }, properties: { color: line.color, width: line.width } });
  }
  return { type: "FeatureCollection", features };
}

function moveInput(ref: string, lon: number, lat: number) {
  if (ref.startsWith(`edit${EDIT_SEPARATOR}`)) {
    const [, layerId, index] = ref.split(EDIT_SEPARATOR);
    moveEditPoint(layerId, Number(index), lon, lat);
    return;
  }
  const [kind, a, b] = ref.split(":");
  if (kind === "route") moveRouteEnd(Number(a), b as "origin" | "destination", lon, lat);
  else if (kind === "via") updateVia(Number(a), Number(b), { lon, lat });
  else updatePoint(a, Number(b), { lon, lat });
}

function areaFeature(bbox: [number, number, number, number] | null): FeatureCollection {
  if (!bbox) return { type: "FeatureCollection", features: [] };
  const [w, s, e, n] = bbox;
  return { type: "FeatureCollection", features: [{ type: "Feature", geometry: { type: "Polygon", coordinates: [[[w, s], [e, s], [e, n], [w, n], [w, s]]] }, properties: {} }] };
}

/** Whether a click on the map would place a point. */
function placing(): boolean {
  const state = getState();
  if (!state.service || state.area?.active) return false;
  if (clickTarget() || cellBrush()) return true;
  const tool = TOOL_BY_ID[state.tool];
  if (!tool || tool.input === "viewport") return false;
  if (tool.input === "routes") {
    const route = state.routes[Math.min(state.activeRoute, state.routes.length - 1)];
    return !route.origin || !route.destination || !!tool.usesVias;
  }
  return tool.slots.length > 0;
}

const HOVER_LAYERS = ["results-line", "results-line-dashed", "results-point", "results-badge", "results-fill", "sim-edges", "sim-agents", ...AREA_FILLS];

export function MapView() {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const mapRef = useRef<MapLibreMap | null>(null);
  const ready = useRef(false);
  const basemap = useStore((s) => resolvedBasemap(s));
  const theme = useStore((s) => resolvedTheme(s.theme));
  const tool = useStore((s) => s.tool);
  const points = useStore((s) => s.points);
  const routes = useStore((s) => s.routes);
  const result = useStore((s) => s.result);
  const selectedRun = useStore((s) => s.selectedRun);
  const fitRequest = useStore((s) => s.fitRequest);
  const fitBounds = useStore((s) => s.fitBounds);
  const flyRequest = useStore((s) => s.flyRequest);
  const area = useStore((s) => s.area);
  const agents = useStore((s) => s.simulation.agents);
  const edges = useStore((s) => s.simulation.edges);
  const hasService = useStore((s) => !!s.service);
  const reference = useStore((s) => s.reference);
  const editVersion = useMapEdit();
  const lineVersion = useLineView();
  const inputs = useMemo(() => inputFeatures(), [tool, points, routes, hasService, editVersion, lineVersion]);
  const dark = basemap === "dark";

  const sync = () => {
    const map = mapRef.current;
    if (!map || !ready.current) return;
    const state = getState();
    const isSimulation = state.result?.tool === "simulation";
    setCells(map.getSource("reference"), state.reference);
    setSource(map, "results", isSimulation ? null : (state.result?.features ?? null));
    setSource(map, "sim-edges", isSimulation ? state.simulation.edges : null);
    setSource(map, "sim-agents", isSimulation ? state.simulation.agents : null);
    setSource(map, "area", areaFeature(state.area?.bbox ?? null));
    setSource(map, "inputs", state.service ? inputFeatures() : null);
    setSource(map, "edit-areas", editAreas());
    syncLineLayers(map);
    applySelection(map, state.selectedRun);
  };

  useEffect(() => {
    if (!containerRef.current || mapRef.current) return;
    const initial = getState();
    setMapDark(resolvedBasemap(initial) === "dark");
    const map = new maplibregl.Map({
      container: containerRef.current,
      style: basemapStyle(resolvedBasemap(initial)),
      center: initial.viewport.center ?? [6.5665, 53.2194],
      zoom: initial.viewport.zoom ?? 11,
      attributionControl: { compact: true, customAttribution: attributionHtml(import.meta.env.BASE_URL) },
      fadeDuration: 0,
    });
    map.addControl(new maplibregl.NavigationControl({ showCompass: false }), "top-right");
    map.addControl(new maplibregl.ScaleControl({ maxWidth: 120 }), "bottom-right");
    mapRef.current = map;
    (window as unknown as { __map?: MapLibreMap }).__map = map;

    const syncViewport = () => {
      const bounds = map.getBounds();
      const center = map.getCenter();
      setState({ viewport: { bbox: [bounds.getWest(), bounds.getSouth(), bounds.getEast(), bounds.getNorth()], zoom: map.getZoom(), center: [center.lng, center.lat] } });
    };
    map.on("moveend", syncViewport);
    map.on("style.load", () => {
      if (resolvedBasemap(getState()) === "positron") tintLandmarks(map);
      addLayers(map, resolvedBasemap(getState()) === "dark");
      ready.current = true;
      sync();
      syncViewport();
    });
    const detachCellBrush = attachCellBrush(map, () => resolvedBasemap(getState()) === "dark");

    // --- Dragging placed points -------------------------------------------------
    let dragging: string | null = null;
    let dragged = false;
    const startDrag = (event: MapLayerMouseEvent | (MapTouchEvent & { features?: maplibregl.MapGeoJSONFeature[] })) => {
      if (getState().area?.active || cellBrush()) return;
      const ref = event.features?.[0]?.properties?.ref as string | undefined;
      if (!ref) return;
      event.preventDefault();
      dragging = ref;
      dragged = false;
      map.dragPan.disable();
      const [kind, index] = ref.split(":");
      if (kind === "route" || kind === "via") setActiveRoute(Number(index));
    };
    const drag = (event: MapMouseEvent | MapTouchEvent) => {
      if (!dragging) return;
      dragged = true;
      moveInput(dragging, event.lngLat.lng, event.lngLat.lat);
    };
    const endDrag = () => {
      if (!dragging) return;
      dragging = null;
      map.dragPan.enable();
      // The click that ends a drag must not place a point.
      if (dragged) suppressClick = performance.now();
    };
    let suppressClick = 0;
    map.on("mousedown", "inputs-point", startDrag);
    map.on("touchstart", "inputs-point", startDrag);
    map.on("mousemove", drag);
    map.on("touchmove", drag);
    map.on("mouseup", endDrag);
    map.on("touchend", endDrag);
    map.on("mouseenter", "inputs-point", () => (map.getCanvas().style.cursor = "grab"));
    map.on("mouseleave", "inputs-point", () => (map.getCanvas().style.cursor = placing() ? "crosshair" : ""));

    attachLineHandlers(map);

    // --- Drawing an area ----------------------------------------------------------
    let corner: maplibregl.LngLat | null = null;
    const areaStart = (event: MapMouseEvent | MapTouchEvent) => {
      if (!getState().area?.active) return;
      event.preventDefault();
      corner = event.lngLat;
      map.dragPan.disable();
    };
    const areaMove = (event: MapMouseEvent | MapTouchEvent) => {
      if (!corner) return;
      const here = event.lngLat;
      setState((prev) => (prev.area ? { area: { ...prev.area, bbox: [Math.min(corner!.lng, here.lng), Math.min(corner!.lat, here.lat), Math.max(corner!.lng, here.lng), Math.max(corner!.lat, here.lat)] } } : {}));
    };
    const areaEnd = () => {
      if (!corner) return;
      corner = null;
      map.dragPan.enable();
      suppressClick = performance.now();
      setState((prev) => {
        if (!prev.area) return {};
        const bbox = prev.area.bbox;
        const usable = bbox && bbox[2] - bbox[0] > 1e-5 && bbox[3] - bbox[1] > 1e-5;
        return { area: { ...prev.area, active: !usable, bbox: usable ? bbox : null } };
      });
    };
    map.on("mousedown", areaStart);
    map.on("touchstart", areaStart);
    map.on("mousemove", areaMove);
    map.on("touchmove", areaMove);
    map.on("mouseup", areaEnd);
    map.on("touchend", areaEnd);

    // --- Placing points, picking results ---------------------------------------------
    map.on("click", (event) => {
      if (performance.now() - suppressClick < 250) return;
      const state = getState();
      if (state.area?.active || cellBrush() || lineClick(map, event)) return;
      const layers = HOVER_LAYERS.filter((id) => map.getLayer(id));
      const hit = layers.length ? map.queryRenderedFeatures(event.point, { layers })[0] : undefined;
      if (!placing()) {
        if (hit && typeof hit.properties?._run === "number") setState({ selectedRun: state.selectedRun === hit.properties._run ? null : hit.properties._run });
        return;
      }
      const definition = TOOL_BY_ID[state.tool];
      const { lng, lat } = event.lngLat;
      const target = clickTarget();
      if (target) {
        target.click(lng, lat);
        return;
      }
      if (definition.input === "routes") {
        placeRoutePoint(lng, lat, !!definition.usesVias);
        return;
      }
      const slot = definition.slots.find((entry) => entry.id === state.activeSlot[state.tool]) ?? definition.slots[0];
      if (!slot) return;
      addPoint(slot.id, { id: nextPointId(slot.id), lon: lng, lat, ...(slot.kinds ? { kind: slot.kinds[0] } : {}) }, slot.max);
      // A single-point slot is done after one click: move on to the next slot.
      if (slot.max === 1) {
        const next = definition.slots[definition.slots.indexOf(slot) + 1];
        if (next) setState((prev) => ({ activeSlot: { ...prev.activeSlot, [state.tool]: next.id } }));
      }
    });
    map.on("mousemove", (event) => {
      if (dragging || corner || cellBrush()) return;
      const layers = HOVER_LAYERS.filter((id) => map.getLayer(id));
      const hit = layers.length ? map.queryRenderedFeatures(event.point, { layers })[0] : undefined;
      if (hit) {
        setState({ hoverInfo: { x: event.point.x, y: event.point.y, props: hit.properties ?? {} } });
      } else if (getState().hoverInfo && !getState().hoverInfo?.props._overlay) {
        setState({ hoverInfo: null });
      }
      if (!map.queryRenderedFeatures(event.point, { layers: map.getLayer("inputs-point") ? ["inputs-point"] : [] }).length) {
        map.getCanvas().style.cursor = lineCursor(map, event.point) ?? (getState().area?.active || placing() ? "crosshair" : hit ? "pointer" : "");
      }
    });
    map.on("mouseout", () => getState().hoverInfo && setState({ hoverInfo: null }));

    const observer = new ResizeObserver(() => map.resize());
    observer.observe(containerRef.current);
    return () => {
      observer.disconnect();
      detachCellBrush();
      map.remove();
      mapRef.current = null;
      ready.current = false;
    };
  }, []);

  const threeD = useThreeD(mapRef, placing);

  // Basemap follows the theme unless the user picked one.
  const shownBasemap = useRef(basemap);
  useEffect(() => {
    const map = mapRef.current;
    if (!map || shownBasemap.current === basemap) return;
    shownBasemap.current = basemap;
    ready.current = false;
    // Data colours follow the map background, so results stay legible on it.
    setMapDark(basemap === "dark");
    restyleResult();
    map.setStyle(basemapStyle(basemap));
  }, [basemap]);

  useEffect(sync, [result, inputs, agents, edges, area, selectedRun, dark, theme, reference]);

  useEffect(() => {
    const map = mapRef.current;
    if (!map || !fitRequest) return;
    const state = getState();
    const run = state.fitRun;
    const source = state.result?.tool === "simulation" ? state.simulation.edges : state.result?.features;
    if (!source) return;
    const features = run === null ? source : { ...source, features: source.features.filter((feature) => feature.properties._run === run) };
    const bounds = featureBounds(features);
    if (bounds) map.fitBounds(bounds as [number, number, number, number], { padding: fitPadding(), maxZoom: 16, duration: 300 });
  }, [fitRequest]);

  useEffect(() => {
    const map = mapRef.current;
    if (!map || !fitBounds) return;
    map.fitBounds(fitBounds.bbox, { padding: fitPadding(), duration: 0 });
  }, [fitBounds]);

  useEffect(() => {
    const map = mapRef.current;
    if (!map || !flyRequest) return;
    map.flyTo({ center: [flyRequest.lon, flyRequest.lat], zoom: flyRequest.zoom, duration: 300 });
  }, [flyRequest]);

  return (
    <>
      <div ref={containerRef} className="map" role="application" aria-label="Map" />
      <MapTools {...threeD} />
    </>
  );
}

/** Keeps a fitted result clear of the panels that float over the map. */
function fitPadding(): maplibregl.PaddingOptions {
  const state = getState();
  const wide = window.innerWidth >= 860;
  return { top: 48, right: 56, bottom: state.result && state.resultsOpen ? Math.min(360, window.innerHeight * 0.42) : 48, left: wide && state.sidebarOpen ? 48 : 32 };
}

function applySelection(map: MapLibreMap, selected: number | null) {
  const dim = (base: ExpressionSpecification | number): ExpressionSpecification | number => (selected === null ? base : ["*", base, ["case", ["==", ["get", "_run"], selected], 1, 0.2]]);
  if (map.getLayer("results-line")) map.setPaintProperty("results-line", "line-opacity", dim(["coalesce", ["get", "_opacity"], 1]));
  if (map.getLayer("results-line-dashed")) map.setPaintProperty("results-line-dashed", "line-opacity", dim(["coalesce", ["get", "_opacity"], 1]));
  if (map.getLayer("results-line-casing")) map.setPaintProperty("results-line-casing", "line-opacity", dim(0.85));
  if (map.getLayer("results-point")) map.setPaintProperty("results-point", "circle-opacity", dim(["coalesce", ["get", "_opacity"], 1]));
  if (map.getLayer("results-fill")) map.setPaintProperty("results-fill", "fill-opacity", dim(["coalesce", ["get", "_fill"], 0]));
}
