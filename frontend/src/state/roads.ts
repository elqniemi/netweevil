/** The road nearest to a place: its OpenStreetMap way id, from `POST /v1/locate`. */

import { apiRequest } from "../api/client";
import { getState } from "./store";

/** Furthest a click may be from the road it selects. */
const WAY_SNAP_M = 250;

interface Located {
  point_id: string;
  nearest: { distance_m: number; lon: number; lat: number; edges: { way_id: number; name: string | null }[] }[];
}

export async function pickRoad(lon: number, lat: number): Promise<{ wayId: number; name: string | null } | null> {
  const state = getState();
  if (!state.service) return null;
  const body = { profile_id: state.profileId ?? state.service.default_profile_id, request: { points: [{ id: "p", lon, lat }], snap: { max_distance_m: WAY_SNAP_M }, count: 1 } };
  try {
    const reply = await apiRequest<{ result: Located[] }>(state.apiBase, "/v1/locate", { tool: "locate", body });
    const edge = reply.data.result?.[0]?.nearest[0]?.edges[0];
    return edge ? { wayId: edge.way_id, name: edge.name } : null;
  } catch {
    return null;
  }
}
