/** Timetable scenarios: new stops and lines, built into a timetable that the transit analyses can use. */

import { useCallback, useEffect, useState } from "react";
import type { GtfsScenario, ScenarioInfo, ScenarioResponse } from "../api/types";
import { EDITORS, validateDocument } from "../editors/defs";
import { openTimetable } from "../editors/timetable/host";
import { engine, loadDataset, refreshService, refreshWorkspace } from "../state/engine";
import { messageOf } from "../state/extras";
import { getState, useStore } from "../state/store";
import { StructuredField } from "../ui/StructuredField";
import { fmtNumber } from "../ui/format";
import { Icon } from "../ui/icons";
import { GtfsLineDrawing } from "./GtfsLineDrawing";

const scenarioPath = (id: string, rest = "") => `/v1/gtfs-editor/scenarios/${encodeURIComponent(id)}${rest}`;
const FORM_SCOPE = "gtfs.scenario";
const validId = (id: string) => /^[a-z0-9][a-z0-9_-]*$/.test(id);

function today(): string {
  return new Date().toISOString().slice(0, 10);
}

export function GtfsEditorPanel() {
  const feeds = useStore((s) => s.workspace?.transit_feeds ?? []);
  const [list, setList] = useState<ScenarioInfo[]>([]);
  const [scenario, setScenario] = useState<GtfsScenario | null>(null);
  const [info, setInfo] = useState<ScenarioInfo | null>(null);
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const [newId, setNewId] = useState("");
  const [base, setBase] = useState("");
  /** A line waits for its way along the streets: the document is not complete yet. */
  const [pending, setPending] = useState(false);
  const loaded = useStore((s) => s.service?.loaded_transit_feeds);

  const act = useCallback(async (label: string, work: () => Promise<string | null>) => {
    setBusy(label);
    setMessage(null);
    try {
      const said = await work();
      setFailed(false);
      setMessage(said);
    } catch (error) {
      setFailed(true);
      setMessage(messageOf(error));
    } finally {
      setBusy(null);
    }
  }, []);

  const reload = useCallback(async () => {
    const reply = await engine().call<ScenarioInfo[]>("GET", "/v1/gtfs-editor/scenarios");
    setList(Array.isArray(reply.data) ? reply.data : []);
  }, []);

  const show = (response: ScenarioResponse) => {
    setScenario(response.scenario);
    setInfo(response.info);
    setDirty(false);
  };

  const open = useCallback(async (id: string) => {
    const reply = await engine().call<ScenarioResponse>("GET", scenarioPath(id));
    show(reply.data);
  }, []);

  useEffect(() => {
    void reload().catch(() => undefined);
  }, [reload]);

  const change = useCallback((edit: (scenario: GtfsScenario) => GtfsScenario) => {
    setScenario((current) => (current ? edit(current) : current));
    setDirty(true);
  }, []);

  const issues = scenario ? validateDocument(EDITORS.gtfs_scenario, scenario) : [];

  const save = async (): Promise<GtfsScenario> => {
    const reply = await engine().call<ScenarioResponse>("PUT", scenarioPath(scenario!.scenario_id), scenario);
    show(reply.data);
    await reload();
    return reply.data.scenario;
  };

  const build = () =>
    act("Building the timetable", async () => {
      const saved = dirty ? await save() : scenario!;
      const started = await engine().call<{ job_id?: string }>("POST", scenarioPath(saved.scenario_id, "/build"), { load: false });
      void started;
      const after = await engine().call<ScenarioResponse>("GET", scenarioPath(saved.scenario_id));
      show(after.data);
      const built = after.data.info.built;
      if (!built) throw new Error(after.data.info.validation_error ?? "The timetable was not built.");
      await engine().rescan();
      const workspace = await refreshWorkspace();
      const active = workspace.active ?? workspace.saved;
      // The built timetable replaces its base among the loaded ones.
      if (active) {
        const kept = active.transit_feeds.filter((id) => id !== built.feed_id && id !== saved.base_feed_id);
        await loadDataset({ ...active, transit_feeds: [...kept, built.feed_id] }, { fit: false });
      }
      await refreshService();
      return `Built ${built.feed_id}: ${fmtNumber(built.stop_count)} stops, ${fmtNumber(built.route_count)} routes, ${fmtNumber(built.trip_count)} trips. It is loaded for the transit analyses.`;
    });

  if (!scenario) {
    const idOk = validId(newId);
    return (
      <>
        <section className="section" aria-label="Timetable edits">
          <p className="hint">The timetable editor changes existing service too: frequencies, stops, running times, variants of lines.</p>
          <div className="row-actions">
            <button type="button" className="btn btn-small" onClick={() => openTimetable({ kind: "list" })}>
              Open the timetable editor
            </button>
          </div>
        </section>
        <section className="section">
          <h2 className="section-title">Scenarios</h2>
          {list.length === 0 && <p className="hint">No scenario is stored yet.</p>}
          {list.length > 0 && (
            <ul className="plain-list">
              {list.map((entry) => (
                <li key={entry.scenario_id} className="row-actions">
                  <button type="button" className="btn btn-quiet btn-small" disabled={!!busy} onClick={() => void act("Opening", async () => (await open(entry.scenario_id), null))}>
                    {entry.label}
                  </button>
                  <span className="meta">
                    {fmtNumber(entry.stop_count)} new stops, {fmtNumber(entry.line_count)} lines{entry.base_feed_id ? `, on ${entry.base_feed_id}` : ""}
                    {entry.built ? ", built" : ""}
                  </span>
                  <button type="button" className="btn btn-quiet btn-small" title="Convert the scenario to a timetable edit" onClick={() => openTimetable({ kind: "scenario", scenarioId: entry.scenario_id })}>
                    As an edit
                  </button>
                </li>
              ))}
            </ul>
          )}
        </section>
        <section className="section" aria-label="New scenario">
          <h2 className="section-title">New scenario</h2>
          <div className="fields">
            <label className="field">
              <span>Id</span>
              <input type="text" value={newId} placeholder="tram-extension" aria-invalid={newId !== "" && !idOk} onChange={(event) => setNewId(event.target.value.toLowerCase())} />
            </label>
            <label className="field">
              <span>Based on</span>
              <select value={base} onChange={(event) => setBase(event.target.value)}>
                <option value="">no timetable (new lines only)</option>
                {feeds.map((feed) => (
                  <option key={feed.feed_id} value={feed.feed_id}>
                    {feed.feed_id}
                  </option>
                ))}
              </select>
            </label>
          </div>
          {newId !== "" && !idOk && <p className="hint hint-error">An id has lower-case letters, digits, hyphens and underscores.</p>}
          <div className="row-actions">
            <button
              type="button"
              className="btn btn-small"
              disabled={!idOk || !!busy}
              onClick={() =>
                act("Creating", async () => {
                  const document: GtfsScenario = {
                    schema_version: 1,
                    scenario_id: newId,
                    label: newId,
                    base_feed_id: base || null,
                    output_feed_id: base ? `${base}_${newId}` : newId,
                    agency: { name: newId, url: "", timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC" },
                    service_start_date: today(),
                    service_days: 7,
                    stops: [],
                    lines: [],
                    removed_route_ids: [],
                    created_at: "",
                    updated_at: "",
                  };
                  const reply = await engine().call<ScenarioResponse>("POST", "/v1/gtfs-editor/scenarios", document);
                  show(reply.data);
                  setNewId("");
                  await reload();
                  return null;
                })
              }
            >
              Create
            </button>
          </div>
        </section>
        {message && (
          <p className={failed ? "hint hint-error section" : "hint section"} role="status">
            {message}
          </p>
        )}
      </>
    );
  }

  const summary = info?.summary;
  // A built timetable takes the place of its base and has the same stops.
  const stopFeed = scenario.base_feed_id ? ([scenario.base_feed_id, scenario.output_feed_id].find((id) => id && loaded?.some((feed) => feed.feed_id === id)) ?? null) : null;
  return (
    <>
      <section className="section">
        <div className="row-actions">
          <button
            type="button"
            className="btn btn-quiet btn-small"
            disabled={!!busy}
            onClick={() => {
              if (dirty && !window.confirm("Leave without saving the changes?")) return;
              setScenario(null);
              setInfo(null);
              setMessage(null);
              void reload().catch(() => undefined);
            }}
          >
            <Icon name="chevron-left" size={14} />
            Scenarios
          </button>
          <span className="meta">
            {scenario.scenario_id}
            {scenario.base_feed_id ? `, on ${scenario.base_feed_id}` : ""}
            {dirty ? ", not saved" : ""}
          </span>
        </div>
      </section>
      <GtfsLineDrawing key={scenario.scenario_id} scenario={scenario} feedId={stopFeed} formScope={FORM_SCOPE} change={change} onPending={setPending} />
      <section className="section">
        <StructuredField
          def={EDITORS.gtfs_scenario}
          label="Scenario"
          value={scenario}
          scope={FORM_SCOPE}
          wide
          onChange={(doc) => {
            if (!doc || typeof doc !== "object") return;
            // The ids and the base are fixed once the scenario exists.
            setScenario({ ...(doc as GtfsScenario), scenario_id: scenario.scenario_id, schema_version: scenario.schema_version, base_feed_id: scenario.base_feed_id, output_feed_id: scenario.output_feed_id });
            setDirty(true);
          }}
        />
        {summary && !dirty && (
          <p className="hint">
            As saved: {fmtNumber(summary.trip_count)} trips, {fmtNumber(summary.stop_time_count)} stop times.
          </p>
        )}
        {info?.validation_error && !dirty && <p className="hint hint-error">{info.validation_error}</p>}
        {scenario.base_feed_id && !stopFeed && <p className="hint">Timetable {scenario.base_feed_id} is not loaded; load it to see its stops on the map.</p>}
      </section>
      <div className="run-bar">
        <button type="button" className="btn btn-primary" disabled={!!busy || pending || issues.length > 0 || getState().service === null} onClick={() => void build()}>
          {busy === "Building the timetable" ? "Building" : "Build and load"}
        </button>
        <button type="button" className="btn" disabled={!!busy || pending || !dirty || issues.length > 0} onClick={() => void act("Saving", async () => (await save(), "Saved."))}>
          Save
        </button>
        <button
          type="button"
          className="btn btn-quiet"
          disabled={!!busy || dirty}
          title="The scenario as a GTFS zip"
          onClick={() =>
            act("Writing the zip", async () => {
              const reply = await engine().call("GET", scenarioPath(scenario.scenario_id, "/export"));
              const url = URL.createObjectURL(new Blob([reply.raw], { type: "application/zip" }));
              const link = document.createElement("a");
              link.href = url;
              link.download = `${scenario.scenario_id}.gtfs.zip`;
              link.click();
              setTimeout(() => URL.revokeObjectURL(url), 10_000);
              return null;
            })
          }
        >
          <Icon name="download" size={14} />
          GTFS zip
        </button>
        <button
          type="button"
          className="btn btn-quiet"
          disabled={!!busy}
          onClick={() => {
            if (!window.confirm(`Delete the scenario ${scenario.scenario_id}? A timetable built from it stays until it is deleted under Data.`)) return;
            void act("Deleting", async () => {
              await engine().call("DELETE", scenarioPath(scenario.scenario_id));
              setScenario(null);
              setInfo(null);
              await reload();
              return "Deleted.";
            });
          }}
        >
          <Icon name="trash" size={14} />
          Delete
        </button>
      </div>
      {issues.length > 0 && <p className="hint section">Fix the marked fields to save or build.</p>}
      {message && (
        <p className={failed ? "hint hint-error section" : "hint section"} role="status">
          {message}
        </p>
      )}
    </>
  );
}
