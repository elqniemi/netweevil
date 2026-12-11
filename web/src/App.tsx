import { Component, Suspense, lazy, useEffect, useState, type ReactNode } from "react";
import { MapView } from "./map/MapView";
import { Legend } from "./ui/Legend";
import { cellBrush, setCellBrush } from "./state/cellBrush";
import { chooseFiles, classifyFile } from "./state/engine";
import { readPointsFile } from "./state/points";
import { setPoints, setState, useStore } from "./state/store";
import { TOOL_BY_ID } from "./tools/catalog";
import { DataPanel, FileButton, SampleButton } from "./ui/DataPanel";
import { ResultsPanel } from "./ui/ResultsPanel";
import { AreaBanner, CommandPalette, HoverCard, JobsPanel, Settings, TopBar, useThemeAttribute } from "./ui/Shell";
import { ToolPanel, runCurrentTool } from "./ui/ToolPanel";
import { getState } from "./state/store";
import { useProfilesOpen } from "./editors/profile/host";
import { useTransitFeedsOpen } from "./editors/transit/host";
import { useTimetableOpen } from "./editors/timetable/host";

// Loaded when first opened, so it stays out of the first paint.
const TransitFeedsPanel = lazy(() => import("./panels/TransitFeedsPanel").then((m) => ({ default: m.TransitFeedsPanel })));
const ProfileCreatorPanel = lazy(() => import("./panels/ProfileCreatorPanel").then((m) => ({ default: m.ProfileCreatorPanel })));
const TimetablePanel = lazy(() => import("./panels/TimetablePanel").then((m) => ({ default: m.TimetablePanel })));

function Sidebar() {
  const panel = useStore((s) => s.panel);
  const open = useStore((s) => s.sidebarOpen);
  const pending = useStore((s) => s.pendingFiles.length);
  if (!open) return null;
  return (
    <aside className="sidebar" aria-label="Analysis and data">
      <div className="segmented sidebar-tabs" role="tablist">
        <button type="button" role="tab" aria-selected={panel === "tool"} onClick={() => setState({ panel: "tool" })}>
          Analysis
        </button>
        <button type="button" role="tab" aria-selected={panel === "data"} onClick={() => setState({ panel: "data" })}>
          Data
          {pending > 0 && <span className="count count-accent">{pending}</span>}
        </button>
      </div>
      {panel === "tool" ? <ToolPanel /> : <DataPanel />}
    </aside>
  );
}

/** What the map area shows before any street network is stored. */
function Welcome() {
  const phase = useStore((s) => s.enginePhase);
  const error = useStore((s) => s.engineError);
  const workspace = useStore((s) => s.workspace);
  const service = useStore((s) => s.service);
  const pending = useStore((s) => s.pendingFiles.length);
  const jobs = useStore((s) => s.jobs.some((job) => job.state === "running"));
  if (phase === "unsupported" || phase === "failed") {
    return (
      <div className="welcome" role="alert">
        <h1>{phase === "unsupported" ? "This browser cannot run NetWeevil" : "NetWeevil did not start"}</h1>
        {(error ?? "").split("\n").map((line) => (
          <p key={line}>{line}</p>
        ))}
        {phase === "failed" && (
          <button type="button" className="btn btn-primary" onClick={() => window.location.reload()}>
            Reload
          </button>
        )}
      </div>
    );
  }
  if (phase === "starting") {
    return (
      <div className="welcome welcome-quiet" role="status">
        <p>Starting the engine</p>
        <div className="bar">
          <div className="bar-fill bar-unknown" />
        </div>
      </div>
    );
  }
  if (service || jobs || pending > 0 || (workspace && workspace.datasets.length > 0)) return null;
  return (
    <div className="welcome welcome-first">
      <h1>Open a street network</h1>
      <p>Drop an OpenStreetMap extract (.osm.pbf) here, or choose one. Routes, travel time matrices, service areas, transit, vehicle routing and simulation then run on this computer.</p>
      <div className="row-actions">
        <FileButton label="Choose a file" primary />
        <SampleButton />
      </div>
      <p className="hint">Extracts by region are available from download.geofabrik.de. The sample is the centre of Groningen, 0.4 MB. Files stay on this computer; nothing is uploaded.</p>
    </div>
  );
}

function useFileDrop(): boolean {
  const [over, setOver] = useState(false);
  useEffect(() => {
    let depth = 0;
    const hasFiles = (event: DragEvent) => [...(event.dataTransfer?.types ?? [])].includes("Files");
    const enter = (event: DragEvent) => {
      if (!hasFiles(event)) return;
      depth += 1;
      setOver(true);
    };
    const leave = (event: DragEvent) => {
      if (!hasFiles(event)) return;
      depth = Math.max(0, depth - 1);
      if (depth === 0) setOver(false);
    };
    const move = (event: DragEvent) => {
      if (hasFiles(event)) event.preventDefault();
    };
    const drop = (event: DragEvent) => {
      if (!hasFiles(event)) return;
      event.preventDefault();
      depth = 0;
      setOver(false);
      const files = [...(event.dataTransfer?.files ?? [])];
      chooseFiles(files);
      // Point files go to the active analysis's selected point list.
      const pointFile = files.find((file) => classifyFile(file.name) === "points");
      const state = getState();
      const tool = TOOL_BY_ID[state.tool];
      const slot = tool?.slots.find((entry) => entry.id === state.activeSlot[state.tool]) ?? tool?.slots.find((entry) => entry.max !== 1);
      if (pointFile && slot) void readPointsFile(pointFile, slot.id).then((points) => setPoints(slot.id, points)).catch(() => undefined);
    };
    window.addEventListener("dragenter", enter);
    window.addEventListener("dragleave", leave);
    window.addEventListener("dragover", move);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragenter", enter);
      window.removeEventListener("dragleave", leave);
      window.removeEventListener("dragover", move);
      window.removeEventListener("drop", drop);
    };
  }, []);
  return over;
}

function useShortcuts() {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const mod = event.ctrlKey || event.metaKey;
      if (mod && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setState((prev) => ({ paletteOpen: !prev.paletteOpen }));
      } else if (mod && event.key === "Enter") {
        event.preventDefault();
        runCurrentTool();
      } else if (event.key === "Escape") {
        const state = getState();
        if (state.area?.active) setState({ area: { ...state.area, active: false } });
        else if (cellBrush()) setCellBrush(null);
        else if (state.jobsOpen && !state.paletteOpen && !state.settingsOpen) setState({ jobsOpen: false });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
}

export function App() {
  useThemeAttribute();
  useShortcuts();
  const dropping = useFileDrop();
  const updateReady = useStore((s) => s.updateReady);
  const profilesOpen = useProfilesOpen();
  const feedsOpen = useTransitFeedsOpen();
  const timetableOpen = useTimetableOpen();
  return (
    <div className="app">
      <a className="skip-link" href="#panel">
        Skip to the analysis panel
      </a>
      <TopBar />
      <div className="workspace">
        <div id="panel" className="sidebar-slot">
          {profilesOpen ? (
            <Suspense fallback={null}>
              <ProfileCreatorPanel />
            </Suspense>
          ) : feedsOpen ? (
            <Suspense fallback={null}>
              <TransitFeedsPanel />
            </Suspense>
          ) : timetableOpen ? (
            <Suspense fallback={null}>
              <TimetablePanel />
            </Suspense>
          ) : (
            <Sidebar />
          )}
        </div>
        <main className="stage">
          <MapBoundary>
            <MapView />
          </MapBoundary>
          <Welcome />
          <AreaBanner />
          <Legend />
          <HoverCard />
          <JobsPanel />
          <ResultsPanel />
          {updateReady && (
            <div className="banner banner-bottom" role="status">
              <span>A newer version of the app is ready.</span>
              <button type="button" className="btn btn-quiet btn-small" onClick={() => window.location.reload()}>
                Reload
              </button>
            </div>
          )}
        </main>
      </div>
      {dropping && (
        <div className="drop-target" aria-hidden="true">
          <div className="drop-message">Drop to add: .osm.pbf street network, GTFS .zip timetable, or .csv / .geojson points</div>
        </div>
      )}
      <CommandPalette />
      <Settings />
    </div>
  );
}

/**
 * The map needs WebGL. Where the browser cannot give it (a blocked or
 * missing graphics driver), the rest of the app still works: imports,
 * analyses, tables and exports.
 */
class MapBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div className="map map-unavailable" role="status">
        <p>The map could not start because this browser did not provide WebGL. Analyses still run; place points by loading a CSV or GeoJSON file, and read results in the panel below.</p>
      </div>
    );
  }
}
