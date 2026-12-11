import { useState } from "react";
import { routeColor } from "../geo/features";
import { cancelSimulation, closeZoneFromMap, controlSimulation, progressLine, showSimulationFrame, type SimulationCommand } from "../state/simulation";
import { clearMap, useStore } from "../state/store";
import { fmtDuration, fmtMs, fmtNumber } from "./format";
import { Icon } from "./icons";

/** The result panel of a simulation that still runs or is paused: where it stands and the commands it takes. */
export function SimulationRun() {
  const view = useStore((s) => s.simulation);
  const corners = useStore((s) => s.points.zone?.length ?? 0);
  const [stepS, setStepS] = useState(60);
  const [factor, setFactor] = useState(1);
  const [closed, setClosed] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const status = view.status;
  const paused = status?.state === "paused";
  const started = paused || status?.state === "running";
  const progress = status ? progressLine(status) : null;

  const act = async (work: () => Promise<unknown>) => {
    setError(null);
    try {
      await work();
    } catch (failure) {
      setError((failure as Error).message);
    }
  };
  const send = (command: SimulationCommand) => void act(() => controlSimulation(command));

  return (
    <section className="results" aria-label="Result">
      <header className="results-head">
        <span className="results-title">Simulation</span>
        <span className="state sim-state" role="status">
          {status?.state ?? "preparing"}
        </span>
        <span className="spacer" />
        {started && (
          <div className="sim-controls">
            {paused ? (
              <>
                <label className="sim-value">
                  <input type="number" min={1} step={10} value={stepS} aria-label="Step (s)" title="Simulated seconds of one step" onChange={(event) => setStepS(Number(event.target.value))} />
                  <span>s</span>
                </label>
                <button type="button" className="btn btn-small" disabled={!(stepS > 0)} onClick={() => send({ command: "step", seconds: stepS })}>
                  Step
                </button>
                <button type="button" className="btn btn-small" onClick={() => send({ command: "resume" })}>
                  <Icon name="play" size={14} />
                  Resume
                </button>
              </>
            ) : (
              <button type="button" className="btn btn-small" onClick={() => send({ command: "pause" })}>
                <Icon name="pause" size={14} />
                Pause
              </button>
            )}
            <button type="button" className="btn btn-small" title="End the run and keep what it has computed so far" onClick={() => cancelSimulation()}>
              Cancel run
            </button>
          </div>
        )}
        <button type="button" className="icon-btn" aria-label="Remove the result" title="Stop the simulation and remove it" onClick={clearMap}>
          <Icon name="close" />
        </button>
      </header>
      <div className="sim-bar">
        <div className="bar">
          <div className={`bar-fill${!progress || progress.percent === null ? " bar-unknown" : ""}`} style={progress?.percent == null ? undefined : { width: `${Math.max(1, Math.min(100, progress.percent))}%` }} />
        </div>
        <span className="sim-time">{status ? `${fmtDuration(status.sim_time_s)} / ${fmtDuration(status.duration_s)}` : ""}</span>
      </div>
      {paused && view.frameCount > 1 && (
        <div className="sim-bar">
          <span className="sim-look">Look back</span>
          <input type="range" min={0} max={view.frameCount - 1} value={view.frameIndex} aria-label="Recorded moment" onChange={(event) => showSimulationFrame(Number(event.target.value))} />
          <span className="sim-time">{fmtDuration(view.timeS)}</span>
        </div>
      )}
      <div className="results-body">
        {status && (
          <div className="summary">
            <dl className="figures">
              <Figure label="Simulated time" value={fmtDuration(status.sim_time_s)} />
              <Figure label="Active" value={fmtNumber(status.agents_active)} />
              <Figure label="Arrived" value={fmtNumber(status.agents_arrived)} />
              <Figure label="Pending" value={fmtNumber(status.agents_pending)} />
              <Figure label="Computing time" value={fmtMs(status.wall_time_ms)} />
              <Figure label="Speed factor for all roads" value={String(status.global_speed_factor)} />
            </dl>
            {started && (
              <div className="sim-controls">
                <label className="sim-value">
                  <input type="number" step={0.1} min={0.05} max={5} value={factor} aria-label="Speed factor for all roads" title="Speed factor for all roads, for example for weather" onChange={(event) => setFactor(Number(event.target.value))} />
                </label>
                <button type="button" className="btn btn-small" disabled={!(factor > 0)} onClick={() => send({ command: "set_global_speed_factor", factor })}>
                  Set speed factor
                </button>
                <button type="button" className="btn btn-small" disabled={corners < 3} title={corners < 3 ? "Place at least 3 zone corners on the map first, under Zone corners" : "Close the area of the zone corners to all traffic"} onClick={() => void act(async () => setClosed([...closed, await closeZoneFromMap()]))}>
                  Close zone from map
                </button>
                {closed.length > 0 && (
                  <button
                    type="button"
                    className="btn btn-small"
                    onClick={() =>
                      void act(async () => {
                        await controlSimulation({ command: "remove_zone", zone_id: closed[closed.length - 1] });
                        setClosed(closed.slice(0, -1));
                      })
                    }
                  >
                    Open the last closed zone
                  </button>
                )}
              </div>
            )}
            {error && <p className="run-error">{error}</p>}
            {status.fleets.length > 0 && (
              <ul className="runs" aria-label="Fleets">
                {status.fleets.map((fleet, index) => (
                  <li key={fleet.fleet_id} className="sim-fleet">
                    <span className="swatch" style={{ background: routeColor(index + 1) }} />
                    <span className="run-label">{fleet.fleet_id}</span>
                    <span className="run-figures">
                      {fmtNumber(fleet.arrived)} of {fmtNumber(fleet.requested)} arrived · {fmtNumber(fleet.reroutes)} reroutes
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </section>
  );
}

function Figure({ label, value }: { label: string; value: string }) {
  return (
    <div className="figure">
      <dt>{label}</dt>
      <dd>{value}</dd>
    </div>
  );
}
