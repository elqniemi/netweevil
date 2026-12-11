/** The transit feed panel in the browser app: the engine in the page, downloads and keys in the browser's storage. */

import { useEffect, useMemo, useReducer, useRef } from "react";
import { closeTransitFeeds, type TransitFeedsHost, type WorkspaceFeed } from "../editors/transit/host";
import { TransitFeeds } from "../editors/transit/TransitFeeds";
import { proxyAddress, setProxyAddress } from "../state/feedFetch";
import { importCatalogFeeds, keyStore, livePoller, prepareCatalog } from "../state/feedJobs";
import { engine, refreshWorkspace } from "../state/engine";
import { getState, setState, useStore } from "../state/store";

export function TransitFeedsPanel() {
  const workspace = useStore((s) => s.workspace);
  const dataset = useStore((s) => s.service?.dataset.dataset_id ?? null);
  const tool = useStore((s) => s.tool);
  const panel = useStore((s) => s.panel);
  const [, redraw] = useReducer((value: number) => value + 1, 0);
  useEffect(() => livePoller.subscribe(redraw), []);
  // Choosing an analysis or the stored data elsewhere shows it in place of the panel.
  const before = useRef({ tool, panel });
  useEffect(() => {
    if (before.current.tool !== tool || before.current.panel !== panel) closeTransitFeeds();
  }, [tool, panel]);

  const host = useMemo<TransitFeedsHost>(
    () => ({
      app: "browser",
      call: async <T,>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown) => (await engine().call<T>(method, path, body)).data,
      feeds: (workspace?.transit_feeds ?? []) as unknown as WorkspaceFeed[],
      datasetId: dataset,
      mapExtent: () => getState().viewport?.bbox ?? null,
      refresh: refreshWorkspace,
      prepareCatalog,
      importFeeds: importCatalogFeeds,
      keys: keyStore,
      proxy: { get: proxyAddress, set: setProxyAddress },
      live: {
        kind: "page",
        running: () => livePoller.running(),
        intervalS: () => livePoller.intervalS(),
        start: (intervalS) => livePoller.start(intervalS),
        stop: () => livePoller.stop(),
        problem: () => livePoller.problem(),
      },
      showArea: (bbox) => setState((prev) => ({ fitBounds: { bbox, n: (prev.fitBounds?.n ?? 0) + 1 } })),
      storedIn: "Keys stay in this browser's storage. They go only to the publisher's own server, and never into exports, logs or results.",
    }),
    [workspace, dataset],
  );
  return <TransitFeeds host={host} />;
}
