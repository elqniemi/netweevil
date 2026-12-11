/** The profile creator in the browser app: the engine in the page, and files in the app's own storage. */

import { useEffect, useMemo, useRef } from "react";
import { ProfileCreator } from "../editors/profile/ProfileCreator";
import { LAST_PROFILE, closeProfiles, selectionWith, selectionWithout, type ProfileHost } from "../editors/profile/host";
import { downloadText } from "../geo/export";
import { changeSelection, engine, refreshWorkspace } from "../state/engine";
import { getState, setState, useStore } from "../state/store";

const LOAD_FAILED = "The profile could not be loaded. The list of jobs says why.";

export function ProfileCreatorPanel() {
  const workspace = useStore((s) => s.workspace);
  const dataset = useStore((s) => s.service?.dataset.dataset_id ?? null);
  const tool = useStore((s) => s.tool);
  const panel = useStore((s) => s.panel);
  // Choosing an analysis or the stored data elsewhere shows it in place of the creator.
  const before = useRef({ tool, panel });
  useEffect(() => {
    if (before.current.tool !== tool || before.current.panel !== panel) closeProfiles();
  }, [tool, panel]);

  const host = useMemo<ProfileHost>(
    () => ({
      call: async <T,>(method: "GET" | "POST" | "DELETE", path: string, body?: unknown) => (await engine().call<T>(method, path, body)).data,
      files: workspace?.profiles ?? [],
      dataset,
      refresh: refreshWorkspace,
      use: async (path, profileId) => {
        const { profiles: files, active } = await refreshWorkspace();
        if (!active) throw new Error("Load a street network first.");
        if (!(await changeSelection(selectionWith(active, files, path, profileId)))) throw new Error(LOAD_FAILED);
        setState({ profileId });
      },
      unload: async (path) => {
        const { active } = await refreshWorkspace();
        const rest = active && selectionWithout(active, path);
        if (!rest) throw new Error(LAST_PROFILE);
        if (!(await changeSelection(rest))) throw new Error(LOAD_FAILED);
      },
      routeEnds: () => {
        const { routes, activeRoute } = getState();
        const route = routes[activeRoute];
        return route?.origin && route.destination ? { origin: [route.origin.lon, route.origin.lat], destination: [route.destination.lon, route.destination.lat] } : null;
      },
      storedIn: "Profiles stay in this browser's storage. Export them to keep a copy or to move them to another computer.",
      download: (name, text) => downloadText(name, text, "application/yaml"),
    }),
    [workspace, dataset],
  );
  return <ProfileCreator host={host} />;
}
