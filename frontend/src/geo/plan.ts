// Map features of the two planning tools. A vehicle routing plan is drawn
// from its JSON result: one line and its ordered stops for each route. A
// location-allocation solution is drawn from the GeoJSON that the same run
// returns: the chosen sites and the allocation lines.

import type { Feature, FeatureCollection } from "./features";

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function position(value: unknown): number[] | null {
  return Array.isArray(value) && typeof value[0] === "number" && typeof value[1] === "number" ? [value[0], value[1]] : null;
}

function resultOf(data: unknown): Record<string, unknown> | null {
  const root = isObject(data) ? data : null;
  return root && isObject(root.result) ? root.result : root;
}

/** Above this many stops the order badges are left out: they would cover the map. */
export const BADGE_LIMIT = 250;

/**
 * Routes, stops, depots and unassigned jobs of a `/v1/vrp` result. `_part`
 * is the index of the route, so that the table can select one route.
 */
export function planFeatures(data: unknown): FeatureCollection {
  const result = resultOf(data);
  const routes = result && Array.isArray(result.routes) ? result.routes.filter(isObject) : [];
  const features: Feature[] = [];
  const stopTotal = routes.reduce((n, route) => n + (Array.isArray(route.stops) ? route.stops.length : 0), 0);
  const badges = stopTotal <= BADGE_LIMIT;
  routes.forEach((route, part) => {
    const stops = (Array.isArray(route.stops) ? route.stops : []).filter(isObject);
    const geometry = Array.isArray(route.geometry) ? route.geometry.map(position).filter((p): p is number[] => p !== null) : [];
    // Without route geometry the stops are joined by straight lines.
    const line = geometry.length >= 2 ? geometry : stops.map((s) => position(s.location)).filter((p): p is number[] => p !== null);
    if (line.length >= 2) {
      features.push({
        type: "Feature",
        geometry: { type: "LineString", coordinates: line },
        properties: {
          route: part + 1,
          vehicle: route.vehicle ?? null,
          vehicle_type: route.vehicle_type ?? null,
          stops: route.stop_count ?? null,
          distance_m: route.distance_m ?? null,
          duration_s: route.duration_s ?? null,
          money: route.money ?? null,
          _kind: "plan_routes",
          _part: part,
          _straight: geometry.length >= 2 ? 0 : 1,
        },
      });
    }
    let order = 0;
    for (const stop of stops) {
      const at = position(stop.location);
      if (!at) continue;
      const type = String(stop.type ?? "");
      const terminal = type === "start" || type === "end" || type === "reload";
      if (!terminal && type !== "break") order += 1;
      features.push({
        type: "Feature",
        geometry: { type: "Point", coordinates: at },
        properties: {
          route: part + 1,
          vehicle: route.vehicle ?? null,
          stop: terminal ? null : order,
          type,
          id: stop.id ?? null,
          arrival_s: stop.arrival_s ?? null,
          departure_s: stop.departure_s ?? null,
          waiting_s: stop.waiting_s ?? null,
          load: Array.isArray(stop.load) ? stop.load.join(", ") : null,
          _kind: terminal ? "plan_depots" : badges ? "plan_stops" : "plan_points",
          _part: part,
          ...(terminal ? {} : { _label: String(order) }),
        },
      });
    }
  });
  const unassigned = result && Array.isArray(result.unassigned) ? result.unassigned.filter(isObject) : [];
  for (const item of unassigned) {
    const at = position(item.location);
    if (!at) continue;
    features.push({
      type: "Feature",
      geometry: { type: "Point", coordinates: at },
      properties: { id: item.id ?? null, type: item.type ?? null, reason: item.reason ?? null, _kind: "plan_unassigned", _label: "!" },
    });
  }
  return { type: "FeatureCollection", features: features.map((f, id) => ({ ...f, id })) };
}

/** The GeoJSON export of a `/v1/location-allocation` job result: the first export without a table. */
export function sitingGeojson(data: unknown): FeatureCollection | null {
  const root = isObject(data) ? data : null;
  const exports = root && Array.isArray(root.exports) ? root.exports.filter(isObject) : [];
  const found = exports.find((e) => e.format === "geojson" && e.table === undefined && e.scenario === undefined);
  const content = found && isObject(found.content) ? found.content : null;
  return content && Array.isArray(content.features) ? (content as unknown as FeatureCollection) : null;
}

/**
 * Chosen sites and allocation lines of a location-allocation solution.
 * `_part` is the index of the site in `solution.facilities`, so that the
 * table can select one site with its lines.
 */
export function sitingFeatures(data: unknown): FeatureCollection {
  const collection = sitingGeojson(data);
  if (!collection) return { type: "FeatureCollection", features: [] };
  const partOf = new Map<string, number>();
  const sites: Feature[] = [];
  const lines: Feature[] = [];
  for (const f of collection.features) {
    const p = f.properties ?? {};
    if (p.kind === "facility") {
      const part = partOf.size;
      partOf.set(String(p.id), part);
      sites.push({ ...f, properties: { ...p, _kind: "siting_sites", _part: part, _label: String(part + 1) } });
    } else if (p.kind === "allocation") lines.push(f);
  }
  let maxWeight = 0;
  for (const f of lines) if (typeof f.properties.weight === "number" && f.properties.weight > maxWeight) maxWeight = f.properties.weight;
  const drawn = lines.map((f) => {
    const p = f.properties;
    const share = maxWeight > 0 && typeof p.weight === "number" ? p.weight / maxWeight : 0;
    return { ...f, properties: { ...p, _kind: "siting_lines", _part: partOf.get(String(p.facility)) ?? -1, _share: share } };
  });
  return { type: "FeatureCollection", features: [...drawn, ...sites].map((f, id) => ({ ...f, id })) };
}
