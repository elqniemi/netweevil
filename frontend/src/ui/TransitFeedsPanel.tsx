/** The transit feed panel in the web console: the API it is connected to, which downloads and polls on the server. */

import { useEffect, useMemo, useRef } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { apiRequest } from "../api/client";
import type { JobRecord } from "../api/types";
import { closeTransitFeeds, type TransitFeedsHost, type WorkspaceFeed } from "../editors/transit/host";
import type { CatalogImportResult } from "../editors/transit/model";
import { TransitFeeds } from "../editors/transit/TransitFeeds";
import { flyTo, getState, useStore } from "../state/store";
import { useWorkspace } from "./SetupPanel";

async function call<T>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T> {
  return (await apiRequest<T>(getState().apiBase, path, { tool: "transit-feeds", method, body })).data;
}

export function TransitFeedsPanel() {
  const queryClient = useQueryClient();
  const info = useWorkspace().data;
  const dataset = useStore((s) => s.service?.dataset.dataset_id ?? null);
  const tool = useStore((s) => s.tool);
  // Choosing an analysis elsewhere shows it in place of the panel.
  const before = useRef(tool);
  useEffect(() => {
    if (before.current !== tool) closeTransitFeeds();
  }, [tool]);

  const host = useMemo<TransitFeedsHost>(() => {
    const refresh = () => Promise.all([queryClient.refetchQueries({ queryKey: ["workspace"] }), queryClient.refetchQueries({ queryKey: ["service"] })]);
    return {
      app: "console",
      call,
      feeds: (info?.transit_feeds ?? []) as unknown as WorkspaceFeed[],
      datasetId: dataset,
      mapExtent: () => getState().viewport?.bbox ?? null,
      refresh,
      prepareCatalog: async () => undefined,
      importFeeds: async (request, progress) => {
        const started = await call<{ job_id: string }>("POST", "/v1/transit-catalog/import", request);
        let job: JobRecord;
        for (;;) {
          job = await call<JobRecord>("GET", `/v1/workspace/jobs/${encodeURIComponent(started.job_id)}`);
          if (job.state !== "running") break;
          progress({ text: [job.stage, job.message].filter(Boolean).join(": "), percent: typeof job.percent === "number" ? job.percent : null });
          await new Promise((resolve) => setTimeout(resolve, 700));
        }
        await refresh();
        if (job.state === "failed") throw new Error(job.error ?? job.message);
        return (job.result ?? { feeds: [], failed: [] }) as unknown as CatalogImportResult;
      },
      keys: null,
      proxy: null,
      live: { kind: "server" },
      showArea: ([west, south, east, north]) => {
        const span = Math.max(east - west, (north - south) * 1.5, 0.001);
        flyTo((west + east) / 2, (south + north) / 2, Math.max(3, Math.min(15, Math.log2(360 / span))));
      },
      storedIn: "Keys stay on the server.",
    };
  }, [info, dataset, queryClient]);
  return <TransitFeeds host={host} />;
}
