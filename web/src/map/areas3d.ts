// Areas in the 3D view. A reach polygon or a cell has no height of its own,
// and heights at its edge alone would stretch it through the hills inside.
// With terrain on, the map lays such areas over the ground; the overlay
// draws the rest.

import type { ExpressionSpecification, Map } from "maplibre-gl";
import type { Feature, FeatureCollection } from "../geo/features";
import { positionsWithoutHeight } from "../geo/ground";

/** Sources of the flat map whose areas can lie on the terrain. */
export const AREA_SOURCES = ["reference", "results"] as const;
export type AreaSource = (typeof AREA_SOURCES)[number];
export type Draped = Record<AreaSource, boolean>;
export const NOTHING_DRAPED: Draped = { reference: false, results: false };

const fillId = (source: AreaSource) => `${source}-3d-fill`;
const outlineId = (source: AreaSource) => `${source}-3d-outline`;
/** The layers a pointer can meet. */
export const AREA_FILLS = AREA_SOURCES.map(fillId);

const isArea = (feature: Feature): boolean => feature.geometry.type === "Polygon" || feature.geometry.type === "MultiPolygon";

/** Whether the collection has areas and all of them lack heights. Areas with heights (a level of a building) are drawn at them. */
export function areasNeedGround(collection: FeatureCollection | null | undefined): boolean {
  const areas = (collection?.features ?? []).filter(isArea);
  return areas.length > 0 && areas.every((feature) => positionsWithoutHeight({ type: "FeatureCollection", features: [feature] }).length > 0);
}

export const withoutAreas = (features: Feature[]): Feature[] => features.filter((feature) => !isArea(feature));

type AreaMap = Pick<Map, "getLayer" | "addLayer" | "removeLayer" | "getPaintProperty" | "setPaintProperty">;

/**
 * Adds or removes the draped layers. `fade` is the opacity of the whole map
 * under "X-ray basemap": areas are painted stronger by as much, so that
 * they stay as visible as on the flat map where that is possible.
 */
export function applyAreas(map: AreaMap, draped: Draped, fade: number, selected: number | null): void {
  for (const source of AREA_SOURCES) {
    const [fill, outline] = [fillId(source), outlineId(source)];
    if (!draped[source]) {
      for (const id of [outline, fill]) if (map.getLayer(id)) map.removeLayer(id);
      continue;
    }
    const strength = (opacity: ExpressionSpecification | number): ExpressionSpecification => {
      const dimmed: ExpressionSpecification | number = selected === null || source === "reference" ? opacity : ["*", opacity, ["case", ["==", ["get", "_run"], selected], 1, 0.2]];
      return ["min", 1, ["/", dimmed, Math.max(0.05, fade)]];
    };
    const paint: [string, "fill-opacity" | "line-opacity", ExpressionSpecification][] = [
      [fill, "fill-opacity", strength(["coalesce", ["get", "_fill"], source === "reference" ? 0.12 : 0])],
      [outline, "line-opacity", strength(source === "reference" ? 0.8 : 0.9)],
    ];
    if (!map.getLayer(fill)) {
      const filter: ExpressionSpecification = ["any", ["==", ["geometry-type"], "Polygon"], ["==", ["geometry-type"], "MultiPolygon"]];
      map.addLayer({ id: fill, type: "fill", source, filter, paint: { "fill-color": ["get", "_color"], "fill-opacity": paint[0][2] } }, "reference-fill");
      map.addLayer({ id: outline, type: "line", source, filter, paint: { "line-color": ["get", "_color"], "line-width": ["coalesce", ["get", "_width"], 1], "line-opacity": paint[1][2] } }, "reference-fill");
      continue;
    }
    for (const [id, property, value] of paint) {
      if (JSON.stringify(map.getPaintProperty(id, property)) !== JSON.stringify(value)) map.setPaintProperty(id, property, value);
    }
  }
}
