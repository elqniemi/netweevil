// Ground heights for drawn lines and points that have none. Routes of a
// dataset with heights carry them; straight lines between points and points
// do not, and would be drawn at 0 m, below the terrain. Areas are not given
// any: see src/map/areas3d.ts.

import type { Feature, FeatureCollection } from "./features";

export const GROUND_HEIGHT = "imported_terrain_height";
/** Above this many positions the geometry stays at 0 m: asking for the heights would stall the view. */
export const MAX_GROUND_POSITIONS = 400_000;

const key = (position: number[]): string => `${position[0]},${position[1]}`;

function isPosition(value: unknown): value is number[] {
  return Array.isArray(value) && typeof value[0] === "number" && typeof value[1] === "number";
}

const lacksHeight = (position: number[]): boolean => !(typeof position[2] === "number" && Number.isFinite(position[2]));

function visit(coordinates: unknown, found: (position: number[]) => void): void {
  if (isPosition(coordinates)) found(coordinates);
  else if (Array.isArray(coordinates)) for (const child of coordinates) visit(child, found);
}

/** Whether the feature is a line or a point. */
export const takesGroundHeight = (feature: Feature): boolean => !/Polygon/.test(feature.geometry.type);

/** The distinct positions without a height, as `[lon, lat]`. */
export function positionsWithoutHeight(collection: FeatureCollection): [number, number][] {
  const positions = new Map<string, [number, number]>();
  for (const feature of collection.features) {
    visit(feature.geometry.coordinates, (position) => {
      if (lacksHeight(position)) positions.set(key(position), [position[0], position[1]]);
    });
  }
  return [...positions.values()];
}

/** A copy in which positions without a height have the one of the ground. The given collection is not changed. */
export function withGroundHeights(collection: FeatureCollection, positions: [number, number][], heights: (number | null)[]): FeatureCollection {
  const ground = new Map<string, number>();
  positions.forEach((position, index) => {
    const height = heights[index];
    if (typeof height === "number") ground.set(key(position), height);
  });
  if (!ground.size) return collection;
  return {
    ...collection,
    features: collection.features.map((feature): Feature => {
      if (!takesGroundHeight(feature)) return feature;
      let lifted = 0;
      let missing = 0;
      const lift = (coordinates: unknown): unknown => {
        if (isPosition(coordinates)) {
          if (!lacksHeight(coordinates)) return coordinates;
          const height = ground.get(key(coordinates));
          if (height === undefined) {
            missing++;
            return coordinates;
          }
          lifted++;
          return [coordinates[0], coordinates[1], height];
        }
        return Array.isArray(coordinates) ? coordinates.map(lift) : coordinates;
      };
      const coordinates = lift(feature.geometry.coordinates);
      if (!lifted) return feature;
      const properties = { ...feature.properties };
      // A gap between a point and the network is an estimate, whatever its height.
      if (properties._kind !== "off_network_connection") {
        properties.geometry_elevation_source = GROUND_HEIGHT;
        if (!missing) properties.elevation_known = true;
      }
      return { ...feature, geometry: { ...feature.geometry, coordinates } as Feature["geometry"], properties };
    }),
  };
}
