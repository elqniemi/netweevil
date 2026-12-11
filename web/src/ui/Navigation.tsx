import { lazy, Suspense, useState } from "react";
import { Navigation } from "../../../frontend/src/workspace/Navigation";
import { analyses, utilities, type Operation, type Entry } from "../../../frontend/src/workspace/catalog";
import { TOOLS } from "../tools/catalog";
import { setState, useStore, clearAll } from "../state/store";
import { openProfiles, useProfilesOpen } from "../editors/profile/host";
import { openTransitFeeds, useTransitFeedsOpen } from "../editors/transit/host";
import { openTimetable, useTimetableOpen } from "../editors/timetable/host";
import { closeSidePanels } from "../editors/sidePanels";
import { copyText } from "../geo/export";
import { shareUrl } from "../state/share";

const action = (id: string, label: string, run: () => void): Entry => ({ id, label, run, group: "Data", description: "" });
const actions: Entry[] = [
  action("jobs", "Show jobs", () => setState({ jobsOpen: true })),
  action("settings", "Open settings", () => setState({ settingsOpen: true })),
  action("light", "Use the light theme", () => setState({ theme: "light" })),
  action("dark", "Use the dark theme", () => setState({ theme: "dark" })),
  action("system", "Follow the device theme", () => setState({ theme: "system" })),
  action("share", "Copy a link to these points and options", () => void copyText(shareUrl())),
  action("clear", "Remove all points and the result", clearAll),
];

const Operations = lazy(() => import("./OperationsDialog").then(m => ({ default: m.OperationsDialog })));

export function ToolNavigation() {
  const [operation, open] = useState<Operation | null>(null);
  const tool = useStore(s => s.tool);
  const profiles = useProfilesOpen();
  const feeds = useTransitFeedsOpen();
  const timetable = useTimetableOpen();
  const searching = useStore(s => s.paletteOpen);
  const onClose = () => setState({ paletteOpen: false });
  const data = useStore(s => s.panel === "data");
  const active = profiles ? "profiles" : feeds ? "feeds" : timetable ? "timetable" : data ? "data" : tool;
  const entries: Entry[] = [
    ...analyses(TOOLS, entry => {
      closeSidePanels();
      setState({ tool: entry.id, sidebarOpen: true, panel: "tool", ...(window.innerWidth < 860 ? { resultsOpen: false } : {}) });
    }),
    { group: "Data", id: "data", label: "Stored data and imports", description: "Load street networks, travel profiles and transit feeds.", run: () => {
      closeSidePanels();
      setState({ panel: "data", sidebarOpen: true, resultsOpen: false });
    }},
    ...utilities(open, openProfiles, openTransitFeeds, () => openTimetable({ kind: "list" })).map(entry => ({
      ...entry,
      run: () => {
        if (window.innerWidth < 860 && ["profiles", "feeds", "timetable"].includes(entry.id)) setState({ resultsOpen: false });
        entry.run();
      },
    })),
  ];
  return <>
    <Navigation entries={entries} actions={actions} active={active} searching={searching} onClose={onClose} />
    {operation && <Suspense fallback={<div role="status">Opening…</div>}>
      <Operations {...operation} onClose={() => open(null)}/>
    </Suspense>}
  </>;
}
