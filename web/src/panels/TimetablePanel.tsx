/** The timetable editor in the browser app: the engine in the page, and edits in the app's own storage. */

import { useEffect, useMemo, useRef } from "react";
import { HostError, closeTimetable, type TimetableHost } from "../editors/timetable/host";
import { TimetableEditor } from "../editors/timetable/TimetableEditor";
import { EngineError } from "../engine/client";
import { engine, loadDataset, refreshService, refreshWorkspace } from "../state/engine";
import { getForm, getState, setForm, setState, useStore } from "../state/store";

/** The transit tools that take `edits`; the editor sets them all. */
const TRANSIT_TOOLS = ["transit_route", "transit_directions", "transit_service_area"] as const;

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  try {
    return (await engine().call<T>(method, path, body)).data;
  } catch (cause) {
    if (cause instanceof EngineError) throw new HostError(cause.message, cause.status);
    throw cause;
  }
}

/** Asks for a file, as a file input would. */
function chooseFile(accept: string): Promise<File | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = accept;
    input.onchange = () => resolve(input.files?.[0] ?? null);
    input.oncancel = () => resolve(null);
    input.click();
  });
}

interface Job {
  state: string;
  message?: string;
  error?: string;
  result?: unknown;
}

/** Jobs run to their end inside the request in the browser; the record says how it went. */
async function runJob(path: string, body: unknown): Promise<Job> {
  const started = await call<{ job_id: string }>("POST", path, body);
  const job = await call<Job>("GET", `/v1/workspace/jobs/${encodeURIComponent(started.job_id)}`);
  if (job.state !== "done" && job.state !== "succeeded") throw new Error(job.error ?? job.message ?? "The job failed.");
  return job;
}

export function TimetablePanel() {
  const service = useStore((s) => s.service);
  const feedId = useStore((s) => s.feedId);
  const tool = useStore((s) => s.tool);
  const panel = useStore((s) => s.panel);
  // Choosing an analysis or the stored data elsewhere shows it in place of the editor.
  const before = useRef({ tool, panel });
  useEffect(() => {
    if (before.current.tool !== tool || before.current.panel !== panel) closeTimetable();
  }, [tool, panel]);

  const host = useMemo<TimetableHost>(
    () => ({
      call: (method, path, body) => call(method, path, body),
      file: async (method, path, body, headers) => {
        try {
          const reply = await engine().call(method, path, body);
          return { blob: new Blob([reply.raw], { type: reply.contentType ?? "application/zip" }), headers: Object.fromEntries(headers.map((name) => [name, reply.hints[name.toLowerCase()] ?? null])) };
        } catch (cause) {
          if (cause instanceof EngineError) throw new HostError(cause.message, cause.status);
          throw cause;
        }
      },
      job: runJob,
      feeds: service?.loaded_transit_feeds.map((feed) => feed.feed_id) ?? [],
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
        for (const id of TRANSIT_TOOLS) setForm(id, "edits", text);
        closeTimetable();
        setState({ tool: "transit_route" });
      },
      build: async (body) => {
        // The browser loads the new feed itself, after the engine has seen the file.
        await runJob("/v1/transit-edits/apply/build", { ...body, load: false });
        const output = String(body.output_feed_id);
        await engine().rescan();
        const workspace = await refreshWorkspace();
        const active = workspace.active ?? workspace.saved;
        if (active) await loadDataset({ ...active, transit_feeds: [...active.transit_feeds.filter((id) => id !== output), output] }, { fit: false });
        await refreshService();
        return `Built the feed ${output}. It is loaded for the transit tools.`;
      },
      buildTracks: async () => {
        const file = await chooseFile(".pbf,.osm.pbf");
        if (!file) return "No file was chosen.";
        const name = `rail-tracks-${file.name}`;
        await engine().mount(name, file);
        try {
          const job = await runJob("/v1/workspace/rail-tracks", { source: name });
          return job.message ?? "The rail tracks are built.";
        } finally {
          await engine().unmount(name);
        }
      },
      storedIn: "this browser's storage (export them to keep a copy)",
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
    [service, feedId],
  );
  return <TimetableEditor host={host} />;
}
