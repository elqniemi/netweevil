import { openProfiles } from "../editors/profile/host";
import { openTransitFeeds } from "../editors/transit/host";
import type { FeedOrigin } from "../editors/transit/model";
import { useEffect, useRef, useState } from "react";
import { formatBytes, type FeedTimetable } from "../engine/budget";
import {
  COMPACT_IMPORT_AVAILABLE,
  COMPACTION_LEVELS,
  type CompactionMode,
  attachFile,
  addProfile,
  changeSelection,
  checkFeedImport,
  checkImport,
  chooseFiles,
  chooseSample,
  deleteDataset,
  deleteFeed,
  forgetFile,
  idFromFileName,
  importDataset,
  importFeed,
  loadDataset,
  profileTemplates,
  type ImportCheck,
  type ProfileTemplate,
} from "../state/engine";
import { setState, useStore, type PendingFile } from "../state/store";
import { fmtNumber } from "./format";
import { Icon } from "./icons";
import { JobRow } from "./JobRow";
import { DemandLayers, IndoorSites, Storage, TrafficSets } from "../panels/DataExtras";

function Estimate({ check, subject }: { check: ImportCheck; subject: string }) {
  const { estimate, verdict } = check;
  const tone = verdict.kind === "too-large" ? "error" : verdict.kind === "tight" ? "warn" : "plain";
  return (
    <div className={`estimate estimate-${tone}`} role={tone === "error" ? "alert" : undefined}>
      <dl className="pairs">
        <dt>Memory while importing</dt>
        <dd>about {formatBytes(estimate.peakBytes)}</dd>
        <dt>Memory when loaded</dt>
        <dd>about {formatBytes(estimate.loadedBytes)}</dd>
        <dt>Storage</dt>
        <dd>about {formatBytes(estimate.storedBytes)}</dd>
        <dt>Limit</dt>
        <dd>{formatBytes(check.ceilingBytes)}</dd>
      </dl>
      {verdict.kind === "too-large" && <p>This {subject} is expected to need more memory than the limit allows.</p>}
      {verdict.kind === "tight" && <p>This will use most of the memory limit. Close other tabs first if the computer is short on memory.</p>}
      {check.unloadsDataset && verdict.kind !== "too-large" && <p>The loaded dataset is set aside while this runs and loaded again afterwards.</p>}
    </div>
  );
}

function DatasetImportForm({ file }: { file: PendingFile }) {
  const area = useStore((s) => s.area);
  const existing = useStore((s) => s.workspace?.datasets ?? []);
  const [name, setName] = useState(() => idFromFileName(file.name));
  const [scope, setScope] = useState<"all" | "area">("all");
  const [templates, setTemplates] = useState<ProfileTemplate[]>([]);
  const [chosen, setChosen] = useState<string[]>(["car"]);
  const [busy, setBusy] = useState(false);
  const [compact, setCompact] = useState<number | null>(null);
  const [compactMode, setCompactMode] = useState<CompactionMode>("tolerance");
  const [mapping, setMapping] = useState<string | null>(null);
  const [dem, setDem] = useState<string | null>(null);
  const isPackage = file.kind === "geopackage";
  useEffect(() => {
    void profileTemplates().then((list) => {
      setTemplates(list);
      setChosen((current) => current.filter((id) => list.some((entry) => entry.template_id === id)).concat(list.some((entry) => entry.template_id === "car") ? [] : list.slice(0, 1).map((entry) => entry.template_id)));
    });
  }, []);
  const bbox = scope === "area" ? (area?.bbox ?? null) : null;
  // Read so the check below is redone when the limit changes in Settings.
  useStore((s) => s.memoryLimit);
  const check = checkImport(file.size, scope === "area" ? 0.25 : 1, compact, compactMode);
  const nameTaken = existing.some((dataset) => dataset.dataset_id === name);
  const nameValid = /^[a-z0-9][a-z0-9_-]*$/.test(name);
  const blocked = busy || !nameValid || nameTaken || chosen.length === 0 || (scope === "area" && !bbox) || (scope === "all" && check.verdict.kind === "too-large") || (isPackage && !mapping);
  const canClip = file.kind === "osm";
  const start = async () => {
    setBusy(true);
    const ok = await importDataset({ fileName: file.name, name, templates: chosen, clip: bbox, compactToleranceM: compact, compactMode, mappingFileName: mapping, demFileName: dem });
    setBusy(false);
    if (ok) setState({ area: null, panel: "tool" });
  };
  return (
    <form
      className="import"
      onSubmit={(event) => {
        event.preventDefault();
        if (!blocked) void start();
      }}
    >
      <div className="import-head">
        <Icon name="file" />
        <div className="import-file">
          <span className="file-name">{file.name}</span>
          <span className="meta">{formatBytes(file.size)} · {isPackage ? "street network (GeoPackage)" : "street network"}</span>
        </div>
        <button type="button" className="icon-btn" aria-label="Remove this file" onClick={() => forgetFile(file.name)}>
          <Icon name="close" size={14} />
        </button>
      </div>
      <div className="fields">
        <label className="field field-wide">
          <span>Name</span>
          <input type="text" value={name} aria-invalid={!nameValid || nameTaken} onChange={(event) => setName(event.target.value.toLowerCase())} />
          {!nameValid && <small className="hint hint-error">Use lower case letters, digits and dashes.</small>}
          {nameValid && nameTaken && <small className="hint hint-error">A dataset with this name is already stored.</small>}
        </label>
        {canClip && (
          <fieldset className="field field-wide checks">
            <legend>Area</legend>
            <label className="check">
              <input type="radio" name={`scope-${file.name}`} checked={scope === "all"} onChange={() => setScope("all")} />
              <span>The whole file</span>
            </label>
            <label className="check">
              <input type="radio" name={`scope-${file.name}`} checked={scope === "area"} onChange={() => setScope("area")} />
              <span>Only a drawn area</span>
            </label>
            {scope === "area" && (
              <div className="area-pick">
                <button type="button" className="btn btn-small" onClick={() => setState({ area: { purpose: "clip", active: true, bbox: null } })}>
                  <Icon name="area" size={14} />
                  {bbox ? "Draw again" : "Draw on the map"}
                </button>
                <span className="hint">{area?.active ? "Drag a rectangle on the map." : bbox ? `${(bbox[2] - bbox[0]).toFixed(3)}° × ${(bbox[3] - bbox[1]).toFixed(3)}° selected` : "Move the map to where the file's data is, then draw."}</span>
              </div>
            )}
          </fieldset>
        )}
        {isPackage && (
          <label className="field field-wide">
            <span>Mapping file</span>
            <input
              type="file"
              accept=".yml,.yaml"
              onChange={(event) => {
                const picked = event.target.files?.[0];
                setMapping(picked ? attachFile(picked) : null);
              }}
            />
            <small className="hint">A .yml file that names the tables and columns holding the network. The GeoPackage keeps its file name, which the mapping may refer to.</small>
          </label>
        )}
        {COMPACT_IMPORT_AVAILABLE && (
          <label className="field field-wide">
            <span>Detail</span>
            <select
              value={compact == null ? "" : `${compactMode}:${compact}`}
              onChange={(event) => {
                const [mode, tolerance] = event.target.value.split(":");
                setCompact(event.target.value === "" ? null : Number(tolerance));
                setCompactMode(mode === "junction" ? "junction" : "tolerance");
              }}
            >
              <option value="">Full: every node of the source</option>
              {COMPACTION_LEVELS.map((level) => (
                <option key={`${level.mode}:${level.toleranceM}`} value={`${level.mode}:${level.toleranceM}`}>
                  {level.label}
                </option>
              ))}
            </select>
            <small className="hint">Compaction removes nodes that only shape a line. Routes and costs stay the same within the tolerance; the loaded dataset holds less memory.</small>
          </label>
        )}
        <label className="field field-wide">
          <span>Terrain heights (optional)</span>
          <input
            type="file"
            accept=".tif,.tiff,.hgt,.asc"
            onChange={(event) => {
              const picked = event.target.files?.[0];
              setDem(picked ? attachFile(picked) : null);
            }}
          />
          <small className="hint">An elevation raster (GeoTIFF) that covers the area. With one, the Heights analysis works and routes report climb.</small>
        </label>
        <fieldset className="field field-wide checks">
          <legend>Travel profiles</legend>
          <div className="checks-grid">
            {templates.map((template) => (
              <label key={template.template_id} className="check" title={template.description}>
                <input type="checkbox" checked={chosen.includes(template.template_id)} onChange={(event) => setChosen(event.target.checked ? [...chosen, template.template_id] : chosen.filter((id) => id !== template.template_id))} />
                <span>{plainLabel(template.label)}</span>
              </label>
            ))}
          </div>
          <small className="hint">Each profile adds to the memory the loaded dataset holds. More can be added later.</small>
        </fieldset>
      </div>
      <Estimate check={check} subject="import" />
      {scope === "area" && <p className="hint">The estimate assumes the area holds a quarter of the file; it is checked again once the area has been cut out.</p>}
      <button type="submit" className="btn btn-primary" disabled={blocked}>
        Import
      </button>
    </form>
  );
}

/** Template labels say "(default)" after the mode; the mode is what the user picks. */
function plainLabel(label: string): string {
  return label.replace(/\s*\((?:[^()]*,\s*)?default\)\s*$/i, "").replace(/\s*\(([^()]*),\s*default\)\s*$/i, " ($1)");
}

function today(): string {
  return new Date().toISOString().slice(0, 10);
}

function FeedImportForm({ file }: { file: PendingFile }) {
  const existing = useStore((s) => s.workspace?.transit_feeds ?? []);
  const hasDataset = useStore((s) => !!s.service);
  const [name, setName] = useState(() => idFromFileName(file.name));
  const [start, setStart] = useState(today);
  const [days, setDays] = useState(7);
  const [timetable, setTimetable] = useState<FeedTimetable>("connections");
  const [busy, setBusy] = useState(false);
  // The loaded dataset, or the only stored one: its area is the region of the import.
  const clipDataset = useStore((s) => s.workspace?.active?.dataset_id ?? (s.workspace?.datasets.length === 1 ? s.workspace.datasets[0].dataset_id : null));
  const [clip, setClip] = useState(true);
  const [marginM, setMarginM] = useState(2000);
  const [trips, setTrips] = useState<"touching" | "inside" | "whole">("touching");
  const [advanced, setAdvanced] = useState(false);
  useStore((s) => s.memoryLimit);
  const clipping = clip && !!clipDataset;
  const check = checkFeedImport(file.size, { timetable, serviceDays: days, clipped: clipping });
  const nameTaken = existing.some((feed) => feed.feed_id === name);
  const nameValid = /^[a-z0-9][a-z0-9_-]*$/.test(name);
  const blocked = busy || !nameValid || nameTaken || (timetable === "connections" && (!/^\d{4}-\d{2}-\d{2}$/.test(start) || !(days >= 1))) || check.verdict.kind === "too-large";
  return (
    <form
      className="import"
      onSubmit={async (event) => {
        event.preventDefault();
        if (blocked) return;
        setBusy(true);
        await importFeed({ fileName: file.name, name, timetable, serviceStart: start, serviceDays: days, clip: clipping ? { dataset: clipDataset!, bufferM: marginM, trips } : null });
        setBusy(false);
      }}
    >
      <div className="import-head">
        <Icon name="file" />
        <div className="import-file">
          <span className="file-name">{file.name}</span>
          <span className="meta">{formatBytes(file.size)} · timetable (GTFS)</span>
        </div>
        <button type="button" className="icon-btn" aria-label="Remove this file" onClick={() => forgetFile(file.name)}>
          <Icon name="close" size={14} />
        </button>
      </div>
      <div className="fields">
        <label className="field field-wide">
          <span>Name</span>
          <input type="text" value={name} aria-invalid={!nameValid || nameTaken} onChange={(event) => setName(event.target.value.toLowerCase())} />
          {!nameValid && <small className="hint hint-error">Use lower case letters, digits and dashes.</small>}
          {nameValid && nameTaken && <small className="hint hint-error">A timetable with this name is already stored.</small>}
        </label>
        <label className="field field-wide">
          <span>Service days</span>
          <select value={timetable} onChange={(event) => setTimetable(event.target.value as FeedTimetable)}>
            <option value="connections">A window of days, all features</option>
            <option value="patterns">The whole calendar, for very large feeds</option>
          </select>
          {timetable === "patterns" && <small className="hint">Without fares, alternative journeys, location-allocation and the GTFS editor.</small>}
        </label>
        {timetable === "connections" && (
          <>
            <label className="field">
              <span>First service day</span>
              <input type="date" value={start} onChange={(event) => setStart(event.target.value)} />
            </label>
            <label className="field">
              <span>Days</span>
              <input type="number" min={1} max={60} step={1} value={days} onChange={(event) => setDays(Number(event.target.value))} />
            </label>
          </>
        )}
      </div>
      {clipDataset && (
        <div className="fields">
          <label className="check field-wide">
            <input type="checkbox" checked={clip} onChange={(event) => setClip(event.target.checked)} />
            <span>Keep only the area of {clipDataset}</span>
          </label>
          {clip && (
            <div className="group field-wide">
              <button type="button" className="group-head" aria-expanded={advanced} onClick={() => setAdvanced(!advanced)}>
                <Icon name={advanced ? "chevron-down" : "chevron-right"} size={14} />
                <span>Advanced</span>
              </button>
              {advanced && (
                <div className="fields">
                  <label className="field">
                    <span>Margin around the area (m)</span>
                    <input type="number" min={0} max={200000} step={500} value={marginM} onChange={(event) => setMarginM(Number(event.target.value))} />
                  </label>
                  <label className="field field-wide">
                    <span>Trips that leave the area</span>
                    <select value={trips} onChange={(event) => setTrips(event.target.value as typeof trips)}>
                      <option value="touching">Keep the part in the area and one stop outside</option>
                      <option value="inside">Keep only the stops in the area</option>
                      <option value="whole">Keep all stops of the trip</option>
                    </select>
                  </label>
                </div>
              )}
            </div>
          )}
        </div>
      )}
      <p className="hint">
        {timetable === "connections"
          ? "Only the chosen days are read, which keeps memory down. Pick days the feed's calendar covers."
          : "Each trip is stored one time for all days of the feed's calendar, which keeps memory down."}
        {clipping ? " A national feed is cut to the area while it is read, so it does not have to fit in memory whole." : ""}
      </p>
      <Estimate check={check} subject="timetable" />
      {!hasDataset && <p className="hint">Open a street network as well: transit routes walk to and from stops on it.</p>}
      <button type="submit" className="btn btn-primary" disabled={blocked}>
        Import
      </button>
    </form>
  );
}

function UnsupportedFile({ file }: { file: PendingFile }) {
  const reason =
    "This file type is not recognised. Street networks are .osm.pbf files, timetables are GTFS .zip files, and points are .csv or .geojson files loaded from an analysis.";
  return (
    <div className="import">
      <div className="import-head">
        <Icon name="file" />
        <div className="import-file">
          <span className="file-name">{file.name}</span>
          <span className="meta">{formatBytes(file.size)}</span>
        </div>
        <button type="button" className="icon-btn" aria-label="Remove this file" onClick={() => forgetFile(file.name)}>
          <Icon name="close" size={14} />
        </button>
      </div>
      <p className="hint hint-error">{reason}</p>
    </div>
  );
}

export function FileButton({ label, primary }: { label: string; primary?: boolean }) {
  const input = useRef<HTMLInputElement | null>(null);
  return (
    <>
      <button type="button" className={`btn${primary ? " btn-primary" : ""}`} onClick={() => input.current?.click()}>
        <Icon name="upload" size={14} />
        {label}
      </button>
      <input
        ref={input}
        type="file"
        hidden
        multiple
        accept=".pbf,.zip,.parquet,.gpkg"
        onChange={(event) => {
          chooseFiles([...(event.target.files ?? [])]);
          event.target.value = "";
        }}
      />
    </>
  );
}

export function SampleButton() {
  const [state, setStatus] = useState<"idle" | "busy" | "failed">("idle");
  return (
    <>
      <button
        type="button"
        className="btn"
        disabled={state === "busy"}
        onClick={async () => {
          setStatus("busy");
          try {
            await chooseSample();
            setStatus("idle");
          } catch {
            setStatus("failed");
          }
        }}
      >
        Use the sample area
      </button>
      {state === "failed" && <span className="hint hint-error">The sample could not be downloaded.</span>}
    </>
  );
}

function ConfirmDelete({ label, onConfirm }: { label: string; onConfirm: () => Promise<void> }) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  if (!asking) {
    return (
      <button type="button" className="icon-btn" aria-label={`Delete ${label}`} onClick={() => setAsking(true)}>
        <Icon name="trash" size={14} />
      </button>
    );
  }
  return (
    <span className="confirm">
      <button
        type="button"
        className="btn btn-danger btn-small"
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          await onConfirm().catch(() => undefined);
          setBusy(false);
          setAsking(false);
        }}
      >
        Delete
      </button>
      <button type="button" className="btn btn-quiet btn-small" onClick={() => setAsking(false)}>
        Keep
      </button>
    </span>
  );
}

function Stored() {
  const workspace = useStore((s) => s.workspace);
  const service = useStore((s) => s.service);
  const [templates, setTemplates] = useState<ProfileTemplate[]>([]);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    void profileTemplates().then(setTemplates).catch(() => undefined);
  }, []);
  if (!workspace) return null;
  const active = workspace.active;
  const loadedModes = new Set(workspace.profiles.filter((profile) => profile.active).map((profile) => profile.mode));
  const addable = templates.filter((template) => !loadedModes.has(template.mode));
  const run = async (work: () => Promise<unknown>) => {
    setBusy(true);
    await work().catch(() => undefined);
    setBusy(false);
  };
  return (
    <>
      <section className="section">
        <h2 className="section-title">Street networks</h2>
        {workspace.datasets.length === 0 && <p className="placeholder">None stored yet.</p>}
        <ul className="list">
          {workspace.datasets.map((dataset) => (
            <li key={dataset.dataset_id} className={`item${dataset.active ? " item-active" : ""}`}>
              <div className="item-main">
                <span className="item-title">{dataset.dataset_id}</span>
                <span className="meta">
                  {dataset.edge_count !== null ? `${fmtNumber(dataset.edge_count)} road segments · ` : ""}
                  {formatBytes(dataset.source_size_bytes)} file
                </span>
              </div>
              {dataset.active ? (
                <span className="state">Loaded</span>
              ) : (
                <button
                  type="button"
                  className="btn btn-small"
                  disabled={busy}
                  onClick={() =>
                    run(async () => {
                      const profile = workspace.profiles.find((entry) => entry.source === "workspace" && !entry.error);
                      if (!profile) return;
                      await loadDataset({ dataset_id: dataset.dataset_id, default_profile: profile.path, profiles: [], transit_feeds: [] });
                    })
                  }
                >
                  Load
                </button>
              )}
              <ConfirmDelete label={dataset.dataset_id} onConfirm={() => deleteDataset(dataset.dataset_id)} />
            </li>
          ))}
        </ul>
      </section>
      {active && service && (
        <section className="section">
          <h2 className="section-title">Travel profiles</h2>
          <ul className="list">
            {service.loaded_profiles.map((profile) => (
              <li key={profile.profile_id} className="item">
                <div className="item-main">
                  <span className="item-title">{profile.profile_id}</span>
                  {profile.profile_id === service.default_profile_id && <span className="meta">default</span>}
                </div>
                {workspace.profiles.some((file) => file.active && file.profile_id === profile.profile_id) && (
                  <button type="button" className="btn btn-quiet btn-small" aria-label={`Edit ${profile.profile_id}`} onClick={() => openProfiles({ kind: "file", path: workspace.profiles.find((file) => file.active && file.profile_id === profile.profile_id)!.path })}>
                    Edit
                  </button>
                )}
              </li>
            ))}
          </ul>
          {addable.length > 0 && (
            <div className="row-actions">
              {addable.map((template) => (
                <button key={template.template_id} type="button" className="btn btn-quiet btn-small" disabled={busy} title={template.description} onClick={() => run(() => addProfile(template.template_id))}>
                  <Icon name="plus" size={14} />
                  {plainLabel(template.label)}
                </button>
              ))}
            </div>
          )}
        </section>
      )}
      <section className="section">
        {!(active && service) && <h2 className="section-title">Travel profiles</h2>}
        <div className="row-actions">
          <button type="button" className="btn btn-small" onClick={() => openProfiles({ kind: "list" })}>
            Create or edit profiles
          </button>
        </div>
      </section>
      <section className="section">
        <h2 className="section-title">Timetables</h2>
        {workspace.transit_feeds.length === 0 && <p className="placeholder">None stored. Add a GTFS zip to route by public transport.</p>}
        <ul className="list">
          {workspace.transit_feeds.map((feed) => (
            <li key={feed.feed_id} className={`item${feed.loaded ? " item-active" : ""}`}>
              <div className="item-main">
                <span className="item-title">{feed.feed_id}</span>
                <span className="meta">
                  {fmtNumber(feed.stop_count)} stops · {fmtNumber(feed.trip_count)} trips · from {feed.service_start_date}, {feed.service_days} {feed.service_days === 1 ? "day" : "days"}
                  {feed.timetable === "patterns" && " · stored as trip patterns"}
                </span>
                {(feed as { origin?: FeedOrigin }).origin && (
                  <span className="meta">
                    catalog:{(feed as { origin?: FeedOrigin }).origin!.catalog_id} · licence {(feed as { origin?: FeedOrigin }).origin!.license}
                    {(feed as { origin?: FeedOrigin }).origin!.attribution ? ` · ${(feed as { origin?: FeedOrigin }).origin!.attribution}` : ""}
                  </span>
                )}
              </div>
              {feed.loaded ? (
                <button type="button" className="btn btn-quiet btn-small" disabled={busy || !active} onClick={() => run(() => changeSelection({ transit_feeds: active!.transit_feeds.filter((id) => id !== feed.feed_id) }))}>
                  Unload
                </button>
              ) : (
                <button type="button" className="btn btn-small" disabled={busy || !active} onClick={() => run(() => changeSelection({ transit_feeds: [...active!.transit_feeds, feed.feed_id] }))}>
                  Load
                </button>
              )}
              <ConfirmDelete label={feed.feed_id} onConfirm={() => deleteFeed(feed.feed_id)} />
            </li>
          ))}
        </ul>
        <div className="row-actions">
          <button type="button" className="btn btn-small" onClick={() => openTransitFeeds("catalog")}>
            Feed catalogue
          </button>
          <button type="button" className="btn btn-quiet btn-small" disabled={workspace.transit_feeds.length === 0} onClick={() => openTransitFeeds("feeds")}>
            Feeds, sets, links and live data
          </button>
        </div>
      </section>
      <div className="groups">
        <TrafficSets />
        <IndoorSites />
        <DemandLayers />
        <Storage />
      </div>
    </>
  );
}

/** Imports and loads in progress, where the user started them. */
function Activity() {
  const jobs = useStore((s) => s.jobs);
  const [now, setNow] = useState(Date.now());
  const shown = jobs.filter((job) => job.state === "running" || job.state === "failed");
  const running = shown.some((job) => job.state === "running");
  useEffect(() => {
    if (!running) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [running]);
  if (!shown.length) return null;
  return (
    <ul className="activity" aria-label="In progress">
      {shown.map((job) => (
        <JobRow key={job.id} job={job} now={now} />
      ))}
    </ul>
  );
}

export function DataPanel() {
  const pending = useStore((s) => s.pendingFiles);
  return (
    <div className="panel-body">
      <div className="panel-scroll">
        <Activity />
        {pending.map((file) =>
          file.kind === "osm" || file.kind === "overture" || file.kind === "geopackage" ? <DatasetImportForm key={file.name} file={file} /> : file.kind === "gtfs" ? <FeedImportForm key={file.name} file={file} /> : <UnsupportedFile key={file.name} file={file} />,
        )}
        <section className="section">
          <div className="row-actions">
            <FileButton label="Add a file" />
            <SampleButton />
          </div>
          <p className="hint">Street networks: OpenStreetMap .osm.pbf. Timetables: GTFS .zip. You can also drop files anywhere on the page. Files stay on this computer.</p>
        </section>
        <Stored />
      </div>
    </div>
  );
}
