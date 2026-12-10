/** The road nearest to a place: its OpenStreetMap way id, from `POST /v1/locate`. */

import { engine } from "./engine";
import { getState } from "./store";

/** Furthest a click may be from the road it selects. */
export const WAY_SNAP_M = 250;

export interface Road {
  wayId: number;
  name: string | null;
  lon: number;
  lat: number;
}

interface Located {
  point_id: string;
  nearest: { distance_m: number; lon: number; lat: number; edges: { way_id: number; name: string | null }[] }[];
}

export async function locateRoads(points: { id: string; lon: number; lat: number }[]): Promise<Map<string, Road>> {
  const state = getState();
  const found = new Map<string, Road>();
  if (!state.service || !points.length) return found;
  const body = { profile_id: state.profileId ?? state.service.default_profile_id, request: { points, snap: { max_distance_m: WAY_SNAP_M }, count: 1 } };
  const reply = await engine().call<{ result: Located[] }>("POST", "/v1/locate", body);
  for (const located of reply.data.result ?? []) {
    const nearest = located.nearest[0];
    const edge = nearest?.edges[0];
    if (nearest && edge) found.set(located.point_id, { wayId: edge.way_id, name: edge.name, lon: nearest.lon, lat: nearest.lat });
  }
  return found;
}

export async function pickRoad(lon: number, lat: number): Promise<Road | null> {
  try {
    return (await locateRoads([{ id: "p", lon, lat }])).get("p") ?? null;
  } catch {
    return null;
  }
}
