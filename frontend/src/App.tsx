import { Suspense, lazy, useEffect, useRef, useState } from "react";
import { MapView } from "./map/MapView";
import { abortRun, restyleResult, runTool, startLiveRunner } from "./state/run";
import { useService } from "./state/service";
import { SIDEBAR_WIDTH, clampSidebarWidth, clearAll, getState, removeVia, setRouteEnd, setState, useStore } from "./state/store";
import { useThemeSync } from "./state/theme";
import { TOOL_BY_ID } from "./tools/registry";
import { Header } from "./ui/Header";
import { Legend } from "./ui/Legend";
import { MapTools } from "./ui/MapTools";
import { ToolNavigation } from "./ui/Navigation";
import { ResultsPanel } from "./ui/ResultsPanel";
import { ToolPanel } from "./ui/ToolPanel";
import { useCellsOverlay } from "./ui/CellsPanel";
import { fieldLabel, fmtValue } from "./ui/format";
import { Icon } from "./ui/icons";
import { PlacingBanner } from "./ui/StructuredField";
import { transitTimeContext } from "./api/time";
import { ApiError } from "./api/client";
import { useProfilesOpen } from "./editors/profile/host";
import { useTransitFeedsOpen } from "./editors/transit/host";
import { useTimetableOpen } from "./editors/timetable/host";
import { anySidePanelOpen, closeSidePanels } from "./editors/sidePanels";
import { hongKongTransitDefaults, mergeTransitDefaults, TRANSIT_ANALYSIS_TOOLS } from "./state/transitDefaults";

// Loaded when first shown, so they stay out of the first paint.
const SetupPanel = lazy(() => import("./ui/SetupPanel").then((m) => ({ default: m.SetupPanel })));
const TransitFeedsPanel = lazy(() => import("./ui/TransitFeedsPanel").then((m) => ({ default: m.TransitFeedsPanel })));
const ProfileCreatorPanel = lazy(() => import("./ui/ProfileCreatorPanel").then((m) => ({ default: m.ProfileCreatorPanel })));
const TimetablePanel = lazy(() => import("./ui/TimetablePanel").then((m) => ({ default: m.TimetablePanel })));
const PerfHud = lazy(() => import("./ui/PerfHud").then((m) => ({ default: m.PerfHud })));

let autoOpenedSetup = false;

export function App() {
  const service = useService();
  const [searching, setSearching] = useState(false);
  const sidebarOpen = useStore((s) => s.sidebarOpen);
  const sidebarWidth = useStore((s) => s.sidebarWidth);
  const setupOpen = useStore((s) => s.setupOpen);
  const profilesOpen = useProfilesOpen();
  // At most one is open: opening one side panel closes the others.
  const feedsOpen = useTransitFeedsOpen() && !profilesOpen;
  const timetableOpen = useTimetableOpen() && !profilesOpen && !feedsOpen;
  const sidePanelOpen = profilesOpen || feedsOpen || timetableOpen;
  // Setup stays mounted after its first use, so its step and drafts survive closing it.
  const setupUsed = useRef(false);
  if (setupOpen) setupUsed.current = true;
  const hasTimings = useStore((s) => s.timings.length > 0);
  // Theme on the document; results are recoloured when the basemap tone changes.
  useThemeSync(restyleResult);
  const cellsTool = useStore((s) => s.tool === "cells");
  const info = service.data ?? null;
  // The API answers 503 until a dataset is loaded: open Setup once, automatically.
  const setupNeeded = service.error instanceof ApiError && service.error.status === 503;
  useEffect(() => {
    if (setupNeeded && !autoOpenedSetup) {
      autoOpenedSetup = true;
      setState({ setupOpen: true });
    }
  }, [setupNeeded]);

  // Keep the profile/feed selection valid for the connected API and share the
  // service info with non-React code (request building, live runner).
  useEffect(() => {
    const current = getState();
    if (!info) {
      if (current.service) setState({ service: null });
      return;
    }
    const patch: Partial<typeof current> = { service: info };
    const profiles = info.loaded_profiles.map((p) => p.profile_id);
    patch.compareProfiles = current.compareProfiles.filter((id) => profiles.includes(id));
    if (!current.profileId || !profiles.includes(current.profileId)) patch.profileId = info.default_profile_id;
    const feeds = info.loaded_transit_feeds.map((f) => f.feed_id);
    if (!current.feedId || !feeds.includes(current.feedId)) patch.feedId = feeds[0] ?? null;
    const transitDefaults = hongKongTransitDefaults(info);
    if (transitDefaults) {
      patch.form = { ...current.form };
      for (const tool of TRANSIT_ANALYSIS_TOOLS) patch.form[tool] = mergeTransitDefaults(transitDefaults, current.form[tool], info);
    }
    setState(patch);
  }, [info]);

  // The Cells tool draws its layer whether or not the panel is shown.
  useCellsOverlay();

  // Live updating: re-run route tools as their inputs change.
  useEffect(() => startLiveRunner(), []);

  // Keyboard: Enter runs, Escape cancels, Delete removes the active route's last point, Ctrl+Shift+Backspace clears everything.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (document.querySelector("dialog[open]")) return;
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (!getState().setupOpen) setSearching(true);
        return;
      }
      const target = e.target as HTMLElement | null;
      const typing = !!target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT" || target.isContentEditable);
      const s = getState();
      if (e.key === "Escape") {
        abortRun();
        setState({ hoverInfo: null, setupOpen: false });
        return;
      }
      if (typing || s.setupOpen) return;
      // A focused button, link or table row handles its own Enter and Backspace.
      if (target && target !== document.body && target.closest("button, a, summary, [tabindex], [role='menu']")) return;
      const input = TOOL_BY_ID[s.tool].input;
      if (input === "editor" || input === "cells") return;
      if (e.key === "Enter" && s.tool !== "simulation") {
        e.preventDefault();
        void runTool(s.tool, { fit: true });
      } else if ((e.key === "Delete" || e.key === "Backspace") && e.ctrlKey && e.shiftKey) {
        e.preventDefault();
        clearAll();
      } else if (e.key === "Delete" || e.key === "Backspace") {
        if (TOOL_BY_ID[s.tool].input !== "routes") return;
        e.preventDefault();
        const index = Math.min(s.activeRoute, s.routes.length - 1);
        const route = s.routes[index];
        if (route.vias.length) removeVia(index, route.vias.length - 1);
        else if (route.destination) setRouteEnd(index, "destination", null);
        else if (route.origin) setRouteEnd(index, "origin", null);
        setState({ activeEnd: route.destination || route.vias.length ? "destination" : "origin" });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <div className="app">
      <Header onSearch={() => setSearching(true)} service={info} error={service.error ? (service.error as Error).message : null} loading={service.isLoading} setupNeeded={setupNeeded} />
      <ToolNavigation searching={searching} onClose={() => setSearching(false)} />
      <div className="body">
        {setupUsed.current && (
          <Suspense fallback={null}>
            <SetupPanel />
          </Suspense>
        )}
        {profilesOpen && (
          <Suspense fallback={null}>
            <ProfileCreatorPanel />
          </Suspense>
        )}
        {feedsOpen && (
          <Suspense fallback={null}>
            <TransitFeedsPanel />
          </Suspense>
        )}
        {timetableOpen && (
          <Suspense fallback={null}>
            <TimetablePanel />
          </Suspense>
        )}
        {sidebarOpen && !profilesOpen && !feedsOpen && !timetableOpen && (
          <div className="sidebar" style={{ "--sidebar-w": `${sidebarWidth}px` } as React.CSSProperties}>
            <ToolPanel service={info} />
            {!cellsTool && <ResultsPanel />}
            <SidebarResizer width={sidebarWidth} />
          </div>
        )}
        <main className="map-area">
          <MapView service={info} />
          <button
            type="button"
            className={`sidebar-toggle${sidebarOpen || sidePanelOpen ? " is-open" : ""}`}
            onClick={() => (anySidePanelOpen() ? closeSidePanels() : setState({ sidebarOpen: !sidebarOpen }))}
            title={sidebarOpen || sidePanelOpen ? "Hide panel" : "Show panel"}
            aria-label={sidebarOpen || sidePanelOpen ? "Hide panel" : "Show panel"}
          >
            <Icon name={sidebarOpen || sidePanelOpen ? "chevron-left" : "chevron-right"} />
          </button>
          <HoverCard />
          <MapTools />
          <PlacingBanner />
          <Legend />
          {hasTimings && (
            <Suspense fallback={null}>
              <PerfHud />
            </Suspense>
          )}
        </main>
      </div>
    </div>
  );
}

const HIDDEN_PROPS = new Set(["dataset_id", "feed_id", "agency_timezone", "time_origin_unix_s"]);
const ELEVATION_PROPS = ["name", "station_code", "platform_numbers", "platform_code", "direction", "source_kind", "surface_note", "display_elevation", "horizontal_gap_m", "connection_note", "z_min_m", "z_max_m", "source_binding_z_m", "elevation_m", "from_z_m", "to_z_m", "elevation_known", "geometry_elevation_source", "structure", "pedestrian_kind", "level", "floor_id", "indoor_location"];

/** Drag handle on the sidebar edge. Arrow keys move it by 16 px; double-click resets it. */
function SidebarResizer({ width }: { width: number }) {
  const [dragging, setDragging] = useState(false);
  const start = useRef<{ x: number; width: number } | null>(null);
  const set = (next: number) => setState({ sidebarWidth: clampSidebarWidth(next) });
  return (
    <div
      className={`sidebar-resizer${dragging ? " is-dragging" : ""}`}
      role="separator"
      aria-orientation="vertical"
      aria-label="Panel width"
      aria-valuemin={SIDEBAR_WIDTH.min}
      aria-valuemax={SIDEBAR_WIDTH.max}
      aria-valuenow={width}
      tabIndex={0}
      title="Drag to resize the panel. Double-click to reset."
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        start.current = { x: e.clientX, width };
        setDragging(true);
      }}
      onPointerMove={(e) => {
        if (start.current) set(start.current.width + e.clientX - start.current.x);
      }}
      onPointerUp={() => {
        start.current = null;
        setDragging(false);
      }}
      onPointerCancel={() => {
        start.current = null;
        setDragging(false);
      }}
      onDoubleClick={() => set(SIDEBAR_WIDTH.default)}
      onKeyDown={(e) => {
        if (e.key === "ArrowLeft") set(width - 16);
        else if (e.key === "ArrowRight") set(width + 16);
        else if (e.key === "Home") set(SIDEBAR_WIDTH.min);
        else if (e.key === "End") set(SIDEBAR_WIDTH.max);
        else return;
        e.preventDefault();
      }}
    />
  );
}

/** Attributes of the map feature under the pointer. Subscribes on its own, so pointer moves re-render only this card. */
function HoverCard() {
  const hover = useStore((s) => s.hoverInfo);
  if (!hover) return null;
  const { x, y, props } = hover;
  const entries = Object.entries(props)
    .filter(([k, v]) => !k.startsWith("_") && !HIDDEN_PROPS.has(k) && v !== null && v !== undefined && v !== "")
    .sort(([a], [b]) => (ELEVATION_PROPS.includes(a) ? ELEVATION_PROPS.indexOf(a) : 100) - (ELEVATION_PROPS.includes(b) ? ELEVATION_PROPS.indexOf(b) : 100))
    .slice(0, 12);
  if (!entries.length) return null;
  const kind = typeof props._kind === "string" && props._kind !== "root" ? props._kind : null;
  const run = typeof props._run_label === "string" ? props._run_label : null;
  return (
    <div className="hover-card" style={{ left: x + 14, top: y + 14 }}>
      {(kind || run) && (
        <div className="hover-kind">
          {run && <strong>{run}</strong>}
          {run && kind && " · "}
          {kind && kind.replace(/_/g, " ")}
        </div>
      )}
      <dl>
        {entries.map(([k, v]) => (
          <div key={k}>
            <dt>{fieldLabel(k)}</dt>
            <dd>{fmtValue(k, v, transitTimeContext(props))}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
