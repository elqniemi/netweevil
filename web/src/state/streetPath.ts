/** The way along the streets between two places, from the engine in the page. */

import type { ProfileInfo } from "../api/types";
import { EngineError } from "../engine/client";
import { pathAlong, type LonLat, type Place } from "../geo/transitLines";
import { engine } from "./engine";

/** Modes whose streets suit a transit vehicle, best first. */
const VEHICLE_MODES = ["bus", "car", "taxi", "hgv"];

/** The loaded profile a line follows the streets with: a bus or a car when there is one. */
export function streetProfile(profiles: ProfileInfo[], preferred: string | null): string | null {
  for (const mode of VEHICLE_MODES) {
    const matching = profiles.filter((profile) => profile.mode === mode);
    const found = matching.find((profile) => profile.profile_id === preferred) ?? matching[0];
    if (found) return found.profile_id;
  }
  return profiles.find((profile) => profile.profile_id === preferred)?.profile_id ?? profiles[0]?.profile_id ?? null;
}

/** The path from stop to stop, or null when the streets do not join them. */
export async function streetPath(profileId: string, from: Place, to: Place): Promise<LonLat[] | null> {
  try {
    const reply = await engine().call<{ result?: { geometry?: number[][] | null } }>("POST", "/v1/route", {
      profile_id: profileId,
      request: { route_id: "transit_line", origin: { id: "from", lon: from.lon, lat: from.lat }, destination: { id: "to", lon: to.lon, lat: to.lat }, returns: { geometry: "full" } },
    });
    const geometry = reply.data.result?.geometry;
    return Array.isArray(geometry) && geometry.length ? pathAlong(from, geometry, to) : null;
  } catch (error) {
    // No street near a stop, or no way between them.
    if (error instanceof EngineError && error.status >= 400 && error.status < 500) return null;
    throw error;
  }
}
