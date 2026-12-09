/**
 * The current analysis as a link: the tool, its points and its changed
 * options in the URL fragment. Nothing of it is sent anywhere; a fragment
 * stays in the browser.
 */

import { getState, setState, type AppState, type InputPoint, type RouteInput, type ToolId } from "./store";

interface Shared {
  t: ToolId;
  r?: [number, number][][];
  p?: Record<string, [number, number, number?][]>;
  f?: Record<string, unknown>;
  v?: [number, number, number];
}

const round = (value: number) => Math.round(value * 1e5) / 1e5;
/** Links stay short enough to paste: larger point sets are left out. */
const MAX_SHARED_POINTS = 60;

export function encodeShare(state: AppState): string {
  const shared: Shared = { t: state.tool };
  const routes = state.routes.filter((route) => route.origin && route.destination);
  if (routes.length) shared.r = routes.map((route) => [route.origin!, ...route.vias, route.destination!].map((point) => [round(point.lon), round(point.lat)] as [number, number]));
  const points: Shared["p"] = {};
  let total = 0;
  for (const [slot, list] of Object.entries(state.points)) {
    if (!list.length) continue;
    total += list.length;
    points[slot] = list.map((point) => (point.weight !== undefined ? [round(point.lon), round(point.lat), point.weight] : [round(point.lon), round(point.lat)]));
  }
  if (total > 0 && total <= MAX_SHARED_POINTS) shared.p = points;
  const form = state.form[state.tool];
  if (form && Object.keys(form).length) shared.f = form;
  if (state.viewport.center && state.viewport.zoom !== null) shared.v = [round(state.viewport.center[0]), round(state.viewport.center[1]), Math.round(state.viewport.zoom * 10) / 10];
  return encodeURIComponent(JSON.stringify(shared));
}

export function decodeShare(fragment: string): Partial<AppState> | null {
  try {
    const shared = JSON.parse(decodeURIComponent(fragment)) as Shared;
    if (!shared || typeof shared.t !== "string") return null;
    const patch: Partial<AppState> = { tool: shared.t, panel: "tool" };
    if (Array.isArray(shared.r)) {
      const routes: RouteInput[] = shared.r
        .filter((route) => Array.isArray(route) && route.length >= 2)
        .map((route, index) => {
          const at = (pair: [number, number], name: string): InputPoint => ({ id: `${name}_s${index}`, lon: Number(pair[0]), lat: Number(pair[1]) });
          return {
            id: `s${index}`,
            origin: at(route[0], "origin"),
            destination: at(route[route.length - 1], "destination"),
            vias: route.slice(1, -1).map((pair, v) => ({ ...at(pair, `via${v}`), kind: "break" })),
          };
        });
      if (routes.length) {
        patch.routes = routes;
        patch.activeRoute = 0;
      }
    }
    if (shared.p && typeof shared.p === "object") {
      const points: Record<string, InputPoint[]> = {};
      for (const [slot, list] of Object.entries(shared.p)) {
        if (!Array.isArray(list)) continue;
        points[slot] = list.map((entry, index) => ({ id: `${slot}_s${index}`, lon: Number(entry[0]), lat: Number(entry[1]), ...(entry[2] !== undefined ? { weight: Number(entry[2]) } : {}) }));
      }
      patch.points = points;
    }
    if (shared.f && typeof shared.f === "object") patch.form = { ...getState().form, [shared.t]: shared.f };
    if (Array.isArray(shared.v) && shared.v.length === 3) patch.viewport = { bbox: null, center: [Number(shared.v[0]), Number(shared.v[1])], zoom: Number(shared.v[2]) };
    return patch;
  } catch {
    return null;
  }
}

export function shareUrl(): string {
  const url = new URL(window.location.href);
  url.hash = `s=${encodeShare(getState())}`;
  return url.toString();
}

/** Applies a shared link once, at start, and clears it from the address bar. */
export function applySharedLink(): void {
  const match = /^#s=(.+)$/.exec(window.location.hash);
  if (!match) return;
  const patch = decodeShare(match[1]);
  if (patch) setState(patch);
  history.replaceState(null, "", window.location.pathname + window.location.search);
}
