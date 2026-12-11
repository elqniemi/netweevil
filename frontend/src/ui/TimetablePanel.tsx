/** The timetable editor in the web console: the API it is connected to, and edits in `.netweevil/transit_edits/`. */

import { useEffect, useMemo, useRef } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { joinUrl } from "../api/client";
import { HostError, closeTimetable, type TimetableHost } from "../editors/timetable/host";
import { TimetableEditor } from "../editors/timetable/TimetableEditor";
import { getForm, getState, setFormValue, setState, useStore } from "../state/store";

/** The transit tools that take `edits`; the editor sets them all. */
const TRANSIT_TOOLS = ["transit_route", "transit_directions", "transit_service_area"] as const;

async function send(method: string, path: string, body?: unknown): Promise<Response> {
  const text = body === undefined ? undefined : JSON.stringify(body);
  let response: Response;
  try {
    response = await fetch(joinUrl(getState().apiBase, path), { method, headers: text ? { "content-type": "application/json" } : undefined, body: text });
  } catch (cause) {
    throw new HostError(`Network error: ${(cause as Error).message}`, 0);
  }
  if (!response.ok) {
    const raw = await response.text();
    let message = raw || `HTTP ${response.status}`;
    try {
      const parsed = JSON.parse(raw) as { error?: unknown; message?: unknown };
      const found = parsed.error ?? parsed.message;
      if (typeof found === "string") message = found;
      else if (found && typeof found === "object" && typeof (found as { message?: unknown }).message === "string") message = (found as { message: string }).message;
    } catch {
      /* not JSON */
    }
    throw new HostError(message, response.status);
  }
  return response;
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const response = await send(method, path, body);
  const text = await response.text();
  return (text ? JSON.parse(text) : null) as T;
}

interface Job {
  job_id: string;
  state?: string;
  message?: string;
  error?: string;
  result?: unknown;
}

/** Starts a workspace job and waits for its end. */
async function runJob(path: string, body: unknown): Promise<Job> {
  let job = await call<Job>("POST", path, body);
  while (job.state === undefined || job.state === "running") {
    await new Promise((resolve) => setTimeout(resolve, 500));
    job = await call<Job>("GET", `/v1/workspace/jobs/${encodeURIComponent(job.job_id)}`);
  }
  if (job.state === "failed") throw new Error(job.error ?? job.message ?? "The job failed.");
  return job;
}

export function TimetablePanel() {
  const queryClient = useQueryClient();
  const service = useStore((s) => s.service);
  const feedId = useStore((s) => s.feedId);
  const tool = useStore((s) => s.tool);
  // Choosing an analysis elsewhere shows it in place of the editor.
  const before = useRef(tool);
  useEffect(() => {
    if (before.current !== tool) closeTimetable();
  }, [tool]);

  const host = useMemo<TimetableHost>(
    () => ({
      call: (method, path, body) => call(method, path, body),
      file: async (method, path, body, headers) => {
        const response = await send(method, path, body);
        return { blob: await response.blob(), headers: Object.fromEntries(headers.map((name) => [name, response.headers.get(name)])) };
      },
      job: runJob,
      feeds: service?.loaded_transit_feeds?.map((feed) => feed.feed_id) ?? [],
      feedId,
      profiles: service?.loaded_profiles.map((profile) => profile.profile_id) ?? [],
      streets: !!service,
      mapBounds: () => getState().viewport.bbox,
      routeEnds: () => {
        const { routes, activeRoute } = getState();
        const route = routes[activeRoute];
        return route?.origin && route.destination ? { origin: [route.origin.lon, route.origin.lat], destination: [route.destination.lon, route.destination.lat] } : null;
      },
      departure: () => {
        const value = getForm("transit_route").datetime;
        return typeof value === "string" && value ? value : null;
      },
      useInTools: (edits) => {
        const text = edits.map((use) => `${use.edit_id}${use.variant ? `:${use.variant}` : ""}`).join(", ");
        for (const id of TRANSIT_TOOLS) setFormValue(id, "edits", text);
        closeTimetable();
        setState({ tool: "transit_route", sidebarOpen: true });
      },
      build: async (body) => {
        const job = await runJob("/v1/transit-edits/apply/build", { ...body, load: true });
        await Promise.all([queryClient.refetchQueries({ queryKey: ["service"] }), queryClient.refetchQueries({ queryKey: ["workspace"] })]);
        return job.message ?? `Built the feed ${String(body.output_feed_id)}. It is loaded for the transit tools.`;
      },
      buildTracks: async () => {
        const job = await runJob("/v1/workspace/rail-tracks", undefined);
        return job.message ?? "The rail tracks are built.";
      },
      storedIn: ".netweevil/transit_edits/ on the computer that runs the API",
      download: (name, data) => {
        const blob = typeof data === "string" ? new Blob([data], { type: "application/json" }) : data;
        const url = URL.createObjectURL(blob);
        const link = document.createElement("a");
        link.href = url;
        link.download = name;
        document.body.appendChild(link);
        link.click();
        link.remove();
        setTimeout(() => URL.revokeObjectURL(url), 10_000);
      },
    }),
    [service, feedId, queryClient],
  );
  return <TimetableEditor host={host} />;
}
