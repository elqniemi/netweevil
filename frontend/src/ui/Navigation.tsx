import { lazy, Suspense, useState } from "react";
import { Navigation } from "../workspace/Navigation";
import { analyses, utilities, type Operation, type Entry } from "../workspace/catalog";
import { TOOLS } from "../tools/registry";
import { setState, useStore } from "../state/store";
import { openProfiles, useProfilesOpen } from "../editors/profile/host";
import { openTransitFeeds, useTransitFeedsOpen } from "../editors/transit/host";
import { openTimetable, useTimetableOpen } from "../editors/timetable/host";
import { closeSidePanels } from "../editors/sidePanels";

const Operations = lazy(() => import("./OperationsDialog").then(m => ({ default: m.OperationsDialog })));

export function ToolNavigation({ searching, onClose }: { searching: boolean; onClose: () => void }) {
  const [operation, open] = useState<Operation | null>(null);
  const tool = useStore(s => s.tool);
  const profiles = useProfilesOpen();
  const feeds = useTransitFeedsOpen();
  const timetable = useTimetableOpen();
  const data = useStore(s => s.setupOpen);
  const active = profiles ? "profiles" : feeds ? "feeds" : timetable ? "timetable" : data ? "data" : tool;
  const entries: Entry[] = [
    ...analyses(TOOLS, entry => {
      closeSidePanels();
      setState({ tool: entry.id, sidebarOpen: true, hoverInfo: null, setupOpen: false });
    }),
    { group: "Data", id: "data", label: "Dataset setup", description: "Load street networks, travel profiles and transit feeds.", run: () => {
      closeSidePanels();
      setState({ setupOpen: true });
    }},
    ...utilities(open, openProfiles, openTransitFeeds, () => openTimetable({ kind: "list" })).map(entry => ({
      ...entry,
      run: () => {
        if (data) setState({ setupOpen: false });
        entry.run();
      },
    })),
  ];
  return <>
    <Navigation entries={entries} active={active} searching={searching} onClose={onClose} />
    {operation && <Suspense fallback={<div role="status">Opening…</div>}>
      <Operations {...operation} onClose={() => open(null)}/>
    </Suspense>}
  </>;
}
