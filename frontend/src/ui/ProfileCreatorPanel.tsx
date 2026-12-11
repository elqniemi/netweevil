/** The profile creator in the web console: the API it is connected to, and files in `.netweevil/profiles/`. */

import { useEffect, useMemo, useRef } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { apiRequest } from "../api/client";
import type { JobRecord, WorkspaceInfo } from "../api/types";
import { ProfileCreator } from "../editors/profile/ProfileCreator";
import { LAST_PROFILE, closeProfiles, selectionWith, selectionWithout, type LoadedProfiles, type ProfileHost } from "../editors/profile/host";
import { downloadText } from "../geo/export";
import { getState, setState, useStore } from "../state/store";
import { useWorkspace } from "./SetupPanel";

async function call<T>(method: "GET" | "POST" | "DELETE", path: string, body?: unknown): Promise<T> {
  return (await apiRequest<T>(getState().apiBase, path, { tool: "profiles", method, body })).data;
}

/** Loads a changed selection with the dataset and waits for the job that does it. */
async function activate(active: NonNullable<WorkspaceInfo["active"]>, profiles: LoadedProfiles): Promise<void> {
  const { updated_at: _, ...selection } = active;
  let job = await call<JobRecord>("POST", "/v1/workspace/activate", { ...selection, ...profiles });
  while (job.state === undefined || job.state === "running") {
    await new Promise((resolve) => setTimeout(resolve, 500));
    job = await call<JobRecord>("GET", `/v1/workspace/jobs/${encodeURIComponent(job.job_id)}`);
  }
  if (job.state === "failed") throw new Error(job.error ?? job.message);
}

export function ProfileCreatorPanel() {
  const queryClient = useQueryClient();
  const info = useWorkspace().data;
  const dataset = useStore((s) => s.service?.dataset.dataset_id ?? null);
  const tool = useStore((s) => s.tool);
  // Choosing an analysis elsewhere shows it in place of the creator.
  const before = useRef(tool);
  useEffect(() => {
    if (before.current !== tool) closeProfiles();
  }, [tool]);

  const host = useMemo<ProfileHost>(() => {
    const refresh = () => queryClient.refetchQueries({ queryKey: ["workspace"] });
    const select = async (change: (active: LoadedProfiles, info: WorkspaceInfo) => LoadedProfiles) => {
      const now = await call<WorkspaceInfo>("GET", "/v1/workspace");
      if (!now.active) throw new Error("Load a street network first.");
      await activate(now.active, change(now.active, now));
      await Promise.all([refresh(), queryClient.refetchQueries({ queryKey: ["service"] })]);
    };
    return {
      call,
      files: info?.profiles ?? [],
      dataset,
      refresh,
      use: async (path, profileId) => {
        await select((active, now) => selectionWith(active, now.profiles, path, profileId));
        setState({ profileId });
      },
      unload: (path) =>
        select((active) => {
          const rest = selectionWithout(active, path);
          if (!rest) throw new Error(LAST_PROFILE);
          return rest;
        }),
      routeEnds: () => {
        const { routes, activeRoute } = getState();
        const route = routes[activeRoute];
        return route?.origin && route.destination ? { origin: [route.origin.lon, route.origin.lat], destination: [route.destination.lon, route.destination.lat] } : null;
      },
      storedIn: "Profiles are files in .netweevil/profiles/ on the computer that runs the API. The command line reads the same files.",
      download: (name, text) => downloadText(name, text, "application/yaml"),
    };
  }, [info, dataset, queryClient]);
  return <ProfileCreator host={host} />;
}
