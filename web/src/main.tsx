import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { setFeatureFileReader } from "./editors/SchemaForm";
import { chooseFiles, engine, importDataset, importFeed, loadDataset, measureMemory, readExport, setMemoryLimit, startEngine } from "./state/engine";
import { readFeatureFile, readPointFile, storageReport } from "./state/extras";
import { arrowTable, planExport, runTool, startLiveRunner } from "./state/run";
import { applySharedLink } from "./state/share";
import { getState, setState } from "./state/store";
import "./styles/tokens.css";
import "./styles/app.css";
import "./styles/view3d.css";
import "./editors/transit/transit.css";
// The edit pickers of the transit tools use the timetable editor's styles.
import "./editors/timetable/timetable.css";
import "../../frontend/src/workspace/navigation.css";
import "./ui/inputs.css";
import "./ui/outcomes.css";

applySharedLink();
createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
// Tables read GeoPackage and GeoParquet files through the engine.
setFeatureFileReader(async (file) => JSON.stringify(await readPointFile(file)));
startLiveRunner();
void startEngine();

// Tests and the browser's console reach the engine and the state through this.
(window as unknown as { netweevil: unknown }).netweevil = { engine, getState, setState, chooseFiles, importDataset, importFeed, loadDataset, setMemoryLimit, runTool, readExport, storageReport, planExport, arrowTable, measureMemory, readFeatureFile };

if ("serviceWorker" in navigator && import.meta.env.PROD) {
  void navigator.serviceWorker.register("./sw.js").then((registration) => {
    registration.addEventListener("updatefound", () => {
      const worker = registration.installing;
      worker?.addEventListener("statechange", () => {
        if (worker.state === "installed" && navigator.serviceWorker.controller) setState({ updateReady: true });
      });
    });
  });
}
