import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { chooseFiles, engine, importDataset, importFeed, loadDataset, setMemoryLimit, startEngine } from "./state/engine";
import { runTool, startLiveRunner } from "./state/run";
import { applySharedLink } from "./state/share";
import { getState, setState } from "./state/store";
import "./styles/tokens.css";
import "./styles/app.css";

applySharedLink();
createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
startLiveRunner();
void startEngine();

// Tests and the browser's console reach the engine and the state through this.
(window as unknown as { netweevil: unknown }).netweevil = { engine, getState, setState, chooseFiles, importDataset, importFeed, loadDataset, setMemoryLimit, runTool };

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
