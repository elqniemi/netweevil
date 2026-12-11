// The 3D view of the map, as in the console: results drawn at their
// elevations in an overlay of their own, the dataset's heights as terrain,
// a tilted camera and a compass. Everything here undoes itself when 3D is
// switched off, so the flat map is the one it was.

import maplibregl, { type Map as MapLibreMap } from "maplibre-gl";
import { useEffect, useMemo, useRef, useState, type RefObject } from "react";
import type { Feature, FeatureCollection } from "../geo/features";
import { MAX_GROUND_POSITIONS, positionsWithoutHeight, takesGroundHeight, withGroundHeights } from "../geo/ground";
import { getState, setMapStyle, setState, useStore, type AppState } from "../state/store";
import { groundHeights, refreshTerrain, terrainPixels } from "../state/terrain";
import { NOTHING_DRAPED, applyAreas, areasNeedGround, withoutAreas, type Draped } from "./areas3d";
import type { createThreeDOverlay } from "./ThreeDOverlay";
import { TERRAIN_PROTOCOL, TERRAIN_SOURCE, applyTerrain, terrainProtocol } from "./terrain";

/** Layers of the flat map that the overlay draws instead. */
export const FLAT_LAYERS = [
  "reference-fill",
  "reference-line",
  "reference-point",
  "results-fill",
  "results-outline",
  "results-line-casing",
  "results-line",
  "results-line-dashed",
  "results-point",
  "results-badge",
  "results-badge-label",
  "results-label",
];

/** The steepest view in 3D; MapLibre stops at 60 degrees by default. */
const MAX_PITCH_3D = 80;
const MAX_PITCH_2D = 60;
const EMPTY: FeatureCollection = { type: "FeatureCollection", features: [] };

maplibregl.addProtocol(TERRAIN_PROTOCOL, terrainProtocol(terrainPixels, 256));

/** What the overlay draws: the result, the geometry a panel shows, and the user's own layers, without the areas the map lays on the terrain. */
export function overlayFeatures(state: Pick<AppState, "result" | "reference" | "referenceLayers">, draped: Draped = NOTHING_DRAPED): FeatureCollection {
  const result = state.result && state.result.tool !== "simulation" ? state.result.features : EMPTY;
  const results = draped.results ? withoutAreas(result.features) : result.features;
  // Reference geometry keeps its strength when a run is selected.
  const reference = (draped.reference ? withoutAreas(state.reference?.features ?? []) : (state.reference?.features ?? [])).map((feature): Feature => ({ ...feature, properties: { ...feature.properties, _reference: true } }));
  const local = state.referenceLayers.flatMap((layer) => layer.features.features);
  if (!reference.length && !local.length && !draped.results) return result;
  return { type: "FeatureCollection", features: [...reference, ...results, ...local] };
}

type Overlay = ReturnType<typeof createThreeDOverlay>;

/** Shows or hides the flat layers, the faded background map, the terrain and the areas on it. Safe to repeat. */
function present(map: MapLibreMap, overlay: Overlay | null, draped: Draped): void {
  const { mapStyle, terrain, selectedRun, result } = getState();
  const active = mapStyle.view3d && overlay !== null;
  for (const id of FLAT_LAYERS) {
    const visibility = active ? "none" : "visible";
    if (map.getLayer(id) && (map.getLayoutProperty(id, "visibility") ?? "visible") !== visibility) map.setLayoutProperty(id, "visibility", visibility);
  }
  // Fading the map shows what lies under the ground; no elevation is changed.
  // A simulation is drawn by the map itself and would fade with it.
  const fade = active && mapStyle.xray && result?.tool !== "simulation" ? mapStyle.basemapOpacity : 1;
  const opacity = fade === 1 ? "" : String(fade);
  if (map.getCanvas().style.opacity !== opacity) map.getCanvas().style.opacity = opacity;
  // Sources cannot be added before the background map's style is there.
  if (!map.getLayer("results-line")) return;
  applyAreas(map, active ? draped : NOTHING_DRAPED, fade, selectedRun);
  try {
    applyTerrain(map, { view3d: active, enabled: mapStyle.terrainEnabled, exaggeration: mapStyle.verticalExaggeration, source: terrain.source });
  } catch (error) {
    reportTerrainError(`Terrain could not start: ${error instanceof Error ? error.message : String(error)}`);
  }
}

function reportTerrainError(message: string): void {
  if (getState().terrain.error !== message) setState((prev) => ({ terrain: { ...prev.terrain, error: message } }));
}

export interface ThreeDView {
  /** Why 3D could not start. */
  error: string | null;
  /** What the overlay draws, with ground heights where the geometry had none. */
  drawn: FeatureCollection;
}

/** Adds the 3D view to the map. `placing` says whether a click places a point. */
export function useThreeD(mapRef: RefObject<MapLibreMap | null>, placing: () => boolean): ThreeDView {
  const style = useStore((s) => s.mapStyle);
  const view3d = style.view3d;
  const result = useStore((s) => s.result);
  const reference = useStore((s) => s.reference);
  const referenceLayers = useStore((s) => s.referenceLayers);
  const selectedRun = useStore((s) => s.selectedRun);
  const terrain = useStore((s) => s.terrain);
  const dataset = useStore((s) => (s.service ? `${s.service.dataset.dataset_id}@${s.service.dataset.imported_at}` : null));
  const overlayRef = useRef<Overlay | null>(null);
  /** The flat view's camera angles, put back when 3D is left. */
  const flatCamera = useRef<{ pitch: number; bearing: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const onTerrain = view3d && style.terrainEnabled && terrain.source !== null;
  const draped = useMemo<Draped>(() => (onTerrain ? { reference: areasNeedGround(reference), results: result?.tool !== "simulation" && areasNeedGround(result?.features) } : NOTHING_DRAPED), [onTerrain, reference, result]);
  const drapedRef = useRef(draped);
  drapedRef.current = draped;

  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;
    // After the map's own handler, which adds the layers again on a new background map.
    map.on("style.load", () => present(map, overlayRef.current, drapedRef.current));
    map.on("error", (event) => {
      if ((event as unknown as { sourceId?: string }).sourceId === TERRAIN_SOURCE) reportTerrainError(`Terrain tiles could not load: ${event.error.message}`);
    });
    // The tilt slider follows a tilt made with the mouse or two fingers.
    map.on("pitchend", (event) => {
      if (event.originalEvent && getState().mapStyle.view3d) setMapStyle({ pitch: Math.round(map.getPitch()) });
    });
    return () => {
      // The map is removed with its controls; a new one starts without them.
      overlayRef.current = null;
      flatCamera.current = null;
    };
  }, [mapRef]);

  useEffect(() => {
    if (view3d) void refreshTerrain();
  }, [view3d, dataset]);

  const collection = useMemo(() => (view3d ? overlayFeatures({ result, reference, referenceLayers }, draped) : EMPTY), [view3d, result, reference, referenceLayers, draped]);
  const [lifted, setLifted] = useState<{ from: FeatureCollection; features: FeatureCollection } | null>(null);
  const hasHeights = terrain.source !== null;
  useEffect(() => {
    if (!view3d) setLifted(null);
    if (!view3d || !hasHeights) return;
    const positions = positionsWithoutHeight({ ...collection, features: collection.features.filter(takesGroundHeight) });
    if (!positions.length || positions.length > MAX_GROUND_POSITIONS) return;
    let cancelled = false;
    groundHeights(positions)
      .then((heights) => {
        if (!cancelled) setLifted({ from: collection, features: withGroundHeights(collection, positions, heights) });
      })
      // Without the heights the geometry is drawn at 0 m, as the panel says.
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [view3d, hasHeights, collection]);
  const drawn = hasHeights && lifted?.from === collection ? lifted.features : collection;

  // The renderer is fetched when 3D is first asked for and then kept.
  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;
    let cancelled = false;
    void (async () => {
      if (view3d && !overlayRef.current) {
        try {
          const { createThreeDOverlay } = await import("./ThreeDOverlay");
          if (cancelled || mapRef.current !== map || overlayRef.current) return;
          const overlay = createThreeDOverlay(
            (hoverInfo) => setState({ hoverInfo }),
            (run) => {
              if (!placing()) setState((prev) => ({ selectedRun: prev.selectedRun === run ? null : run }));
            },
          );
          map.addControl(overlay.control);
          overlayRef.current = overlay;
          setError(null);
        } catch (failure) {
          if (!cancelled) setError(failure instanceof Error ? failure.message : String(failure));
          return;
        }
      }
      if (cancelled) return;
      overlayRef.current?.update(drawn, style, selectedRun);
      present(map, overlayRef.current, draped);
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [style, drawn, draped, selectedRun, terrain.source]);

  // The compass turns the map back to north. The flat map has none.
  useEffect(() => {
    const map = mapRef.current;
    if (!map || !view3d) return;
    const compass = new maplibregl.NavigationControl({ showZoom: false, visualizePitch: true });
    map.addControl(compass, "top-right");
    return () => {
      if (mapRef.current === map) map.removeControl(compass);
    };
  }, [mapRef, view3d]);

  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;
    if (view3d) {
      flatCamera.current ??= { pitch: map.getPitch(), bearing: map.getBearing() };
      map.setMaxPitch(MAX_PITCH_3D);
      if (Math.abs(map.getPitch() - style.pitch) >= 0.5) map.easeTo({ pitch: style.pitch, duration: 400 });
    } else if (flatCamera.current) {
      const camera = flatCamera.current;
      flatCamera.current = null;
      map.once("moveend", () => {
        if (!getState().mapStyle.view3d) map.setMaxPitch(MAX_PITCH_2D);
      });
      map.easeTo({ ...camera, duration: 400 });
      if (getState().hoverInfo?.props._overlay) setState({ hoverInfo: null });
    }
  }, [mapRef, view3d, style.pitch]);

  return { error, drawn };
}
