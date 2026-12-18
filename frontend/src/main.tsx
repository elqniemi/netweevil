import { Profiler, StrictMode, type ProfilerOnRenderCallback } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "./App";
import { pointsAsGeojson } from "./api/points";
import { setFeatureFileReader } from "./editors/SchemaForm";
import { serverPointReader } from "./ui/PointFileLoad";
import "./styles.css";
import "./editors/transit/transit.css";
// The edit pickers of the transit tools use the timetable editor's styles.
import "./editors/timetable/timetable.css";
import "./workspace/navigation.css";
import "./ui/inputs.css";
import "./ui/outcomes.css";

// The tables of the request forms (vehicle routing places, location-allocation
// demand and sites) read GeoPackage and GeoParquet points through the API.
setFeatureFileReader(async (file) => JSON.stringify(pointsAsGeojson((await serverPointReader(file, {})).points)));

const queryClient = new QueryClient({
  defaultOptions: { queries: { refetchOnWindowFocus: false, retry: 0 } },
});

// Development only: commit counts and render time, read by scripted checks
// through `window.__netweevilProfile` (see frontend/README.md).
const profile = { commits: 0, actualMs: 0, maxMs: 0 };
const onRender: ProfilerOnRenderCallback = (_id, _phase, actualDuration) => {
  profile.commits += 1;
  profile.actualMs += actualDuration;
  if (actualDuration > profile.maxMs) profile.maxMs = actualDuration;
};
const app = (
  <QueryClientProvider client={queryClient}>
    <App />
  </QueryClientProvider>
);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    {import.meta.env.DEV ? (
      <Profiler id="app" onRender={onRender}>
        {app}
      </Profiler>
    ) : (
      app
    )}
  </StrictMode>,
);

// Development hook for scripted checks from the browser console.
if (import.meta.env.DEV) {
  void Promise.all([import("./state/store"), import("./state/run")]).then(([store, run]) => {
    (window as unknown as { __netweevil: unknown }).__netweevil = { ...store, ...run };
    (window as unknown as { __netweevilProfile: typeof profile }).__netweevilProfile = profile;
  });
}
