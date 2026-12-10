/** Sections of the Data panel beside networks and timetables: traffic sets, indoor sites, demand layers and storage. */

import { useCallback, useEffect, useRef, useState } from "react";
import { formatBytes } from "../engine/budget";
import { cleanLeftovers, deleteDataset, deleteFeed, engine, readExport, refreshWorkspace, storageEstimate } from "../state/engine";
import {
  chooseTraffic,
  cleanStorage,
  deleteIndoorSite,
  deleteTraffic,
  demandPresets,
  distributeDemand,
  readFeatureFile,
  tablesOfError,
  extractDemand,
  importIndoorSite,
  importTraffic,
  listIndoorSites,
  listTraffic,
  messageOf,
  storageReport,
  synthesizeTraffic,
  type DemandExtractReply,
  type DemandPreset,
  type IndoorSite,
  type StorageItem,
  type StorageReport,
  type TrafficSet,
} from "../state/extras";
import { setState, useStore } from "../state/store";
import { fmtNumber } from "../ui/format";
import { Icon } from "../ui/icons";

/** A section that opens on request, so the panel stays short. */
export function Fold({ id, title, count, children }: { id: string; title: string; count?: number | string; children: React.ReactNode }) {
  const key = `data:${id}`;
  const open = useStore((s) => s.openGroups[key] === true);
  return (
    <div className="group">
      <button type="button" className="group-head" aria-expanded={open} onClick={() => setState((prev) => ({ openGroups: { ...prev.openGroups, [key]: !open } }))}>
        <Icon name={open ? "chevron-down" : "chevron-right"} size={14} />
        <span>{title}</span>
        {count !== undefined && count !== 0 && count !== "" && <span className="count">{count}</span>}
      </button>
      {open && <div className="group-body">{children}</div>}
    </div>
  );
}

function Status({ text, failed }: { text: string | null; failed?: boolean }) {
  if (!text) return null;
  return (
    <p className={failed ? "hint hint-error" : "hint"} role="status">
      {text}
    </p>
  );
}

function useAction() {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const run = useCallback(async (work: () => Promise<string | null | void>) => {
    setBusy(true);
    setMessage(null);
    try {
      const said = await work();
      setFailed(false);
      setMessage(said ?? null);
    } catch (error) {
      setFailed(true);
      setMessage(messageOf(error));
    } finally {
      setBusy(false);
    }
  }, []);
  return { busy, message, failed, run };
}

function ConfirmButton({ label, onConfirm, disabled }: { label: string; onConfirm: () => void; disabled?: boolean }) {
  const [asking, setAsking] = useState(false);
  if (!asking) {
    return (
      <button type="button" className="icon-btn" aria-label={`Delete ${label}`} disabled={disabled} onClick={() => setAsking(true)}>
        <Icon name="trash" size={14} />
      </button>
    );
  }
  return (
    <span className="confirm">
      <button
        type="button"
        className="btn btn-danger btn-small"
        onClick={() => {
          setAsking(false);
          onConfirm();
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

// --- Traffic sets -----------------------------------------------------------------------

export function TrafficSets() {
  const workspace = useStore((s) => s.workspace);
  const active = workspace?.active ?? null;
  const [sets, setSets] = useState<TrafficSet[]>([]);
  const input = useRef<HTMLInputElement | null>(null);
  const action = useAction();
  const refresh = useCallback(() => listTraffic().then(setSets).catch(() => setSets([])), []);
  useEffect(() => {
    void refresh();
  }, [refresh, workspace]);
  const datasetId = active?.dataset_id ?? null;
  const mine = sets.filter((set) => !datasetId || set.dataset_id === datasetId);
  return (
    <Fold id="traffic" title="Traffic sets" count={sets.length}>
      <p className="hint">Speeds by time of day for the roads of a dataset. With a set in use, requests that have a departure time follow it.</p>
      {mine.length > 0 && (
        <ul className="list">
          {mine.map((set) => {
            const used = active?.traffic === set.traffic_id;
            return (
              <li key={set.traffic_id} className={`item${used ? " item-active" : ""}`}>
                <div className="item-main">
                  <span className="item-title">{set.traffic_id}</span>
                  <span className="meta">
                    {fmtNumber(set.matched_edge_count)} road segments · {set.bucket_minutes} min steps · {set.timezone}
                  </span>
                </div>
                {used ? (
                  <button type="button" className="btn btn-quiet btn-small" disabled={action.busy} onClick={() => action.run(async () => void (await chooseTraffic(null)))}>
                    Stop using
                  </button>
                ) : (
                  <button type="button" className="btn btn-small" disabled={action.busy || !active || set.dataset_id !== datasetId} onClick={() => action.run(async () => void (await chooseTraffic(set.traffic_id)))}>
                    Use
                  </button>
                )}
                <ConfirmButton
                  label={set.traffic_id}
                  disabled={action.busy}
                  onConfirm={() =>
                    action.run(async () => {
                      await deleteTraffic(set.traffic_id);
                      await refresh();
                    })
                  }
                />
              </li>
            );
          })}
        </ul>
      )}
      <div className="row-actions">
        <button type="button" className="btn btn-small" disabled={action.busy || !datasetId} onClick={() => input.current?.click()} title="A .yml or .json traffic document, chosen together with the CSV files it names">
          <Icon name="upload" size={14} />
          Add traffic files
        </button>
        <input
          ref={input}
          type="file"
          hidden
          multiple
          accept=".yml,.yaml,.json,.csv"
          onChange={(event) => {
            const files = [...(event.target.files ?? [])];
            event.target.value = "";
            if (!files.length || !datasetId) return;
            void action.run(async () => {
              const set = await importTraffic(files, datasetId);
              await refresh();
              return `${set.traffic_id}: ${fmtNumber(set.matched_feature_count)} of ${fmtNumber(set.feature_count)} roads of the file are in this dataset.`;
            });
          }}
        />
        <button
          type="button"
          className="btn btn-quiet btn-small"
          disabled={action.busy || !datasetId}
          title="Writes made-up rush hour speeds for the main roads, to try traffic-aware routing. Not observed data."
          onClick={() =>
            action.run(async () => {
              const made = await synthesizeTraffic(datasetId!, `${datasetId}-example`.replace(/[^a-z0-9_-]/gi, "-"));
              await refresh();
              return `Made example speeds for ${fmtNumber(made.feature_count)} roads. These are invented rush hours, not measurements.`;
            })
          }
        >
          Make example speeds
        </button>
      </div>
      {!datasetId && <p className="hint">Load a street network first: a traffic set belongs to one.</p>}
      <Status text={action.message} failed={action.failed} />
    </Fold>
  );
}

// --- Indoor sites -----------------------------------------------------------------------

export function IndoorSites() {
  const workspace = useStore((s) => s.workspace);
  const [sites, setSites] = useState<IndoorSite[]>([]);
  const [file, setFile] = useState<File | null>(null);
  const [name, setName] = useState("");
  const [lon, setLon] = useState("");
  const [lat, setLat] = useState("");
  const [rotation, setRotation] = useState("");
  const action = useAction();
  const refresh = useCallback(
    () =>
      listIndoorSites()
        .then((list) => {
          setSites(list);
          setState({ indoorSites: list.map((site) => String(site.site_id)) });
        })
        .catch(() => setSites([])),
    [],
  );
  useEffect(() => {
    void refresh();
  }, [refresh, workspace]);
  const nameValid = /^[a-z0-9][a-z0-9_-]*$/.test(name);
  const isOsm = !!file && /\.(osm|pbf)$/i.test(file.name);
  const anchorGiven = lon.trim() !== "" && lat.trim() !== "";
  const anchorValid = !anchorGiven || (Number.isFinite(Number(lon)) && Number.isFinite(Number(lat)) && Math.abs(Number(lon)) <= 180 && Math.abs(Number(lat)) <= 90);
  return (
    <Fold id="indoor" title="Indoor sites" count={sites.length}>
      <p className="hint">Buildings with levels, rooms and doors, for routes inside and from door to door. Sources: an indoor document (.json) or OpenStreetMap data with indoor tags (.osm, .osm.pbf).</p>
      {sites.length > 0 && (
        <ul className="list">
          {sites.map((site) => (
            <li key={String(site.site_id)} className="item">
              <div className="item-main">
                <span className="item-title">{String(site.site_id)}</span>
                {Array.isArray(site.levels) && <span className="meta">{site.levels.length} levels</span>}
              </div>
              <ConfirmButton
                label={String(site.site_id)}
                disabled={action.busy}
                onConfirm={() =>
                  action.run(async () => {
                    await deleteIndoorSite(String(site.site_id));
                    await refresh();
                  })
                }
              />
            </li>
          ))}
        </ul>
      )}
      <div className="fields">
        <label className="field field-wide">
          <span>Source file</span>
          <input
            type="file"
            accept=".json,.osm,.pbf"
            onChange={(event) => {
              const picked = event.target.files?.[0] ?? null;
              setFile(picked);
              if (picked && !name) setName(picked.name.toLowerCase().replace(/\.(osm\.pbf|json|osm|pbf)$/, "").replace(/[^a-z0-9_-]+/g, "-").replace(/^-+|-+$/g, ""));
            }}
          />
        </label>
        {file && (
          <>
            <label className="field field-wide">
              <span>Name</span>
              <input type="text" value={name} aria-invalid={!nameValid} onChange={(event) => setName(event.target.value.toLowerCase())} />
              {!nameValid && <small className="hint hint-error">Use lower case letters, digits and dashes.</small>}
            </label>
            {!isOsm && (
              <>
                <label className="field">
                  <span>Longitude of the origin</span>
                  <input type="text" inputMode="decimal" value={lon} placeholder="from the file" aria-invalid={!anchorValid} onChange={(event) => setLon(event.target.value)} />
                </label>
                <label className="field">
                  <span>Latitude of the origin</span>
                  <input type="text" inputMode="decimal" value={lat} placeholder="from the file" aria-invalid={!anchorValid} onChange={(event) => setLat(event.target.value)} />
                </label>
                <label className="field">
                  <span>Rotation (degrees)</span>
                  <input type="text" inputMode="decimal" value={rotation} placeholder="0" onChange={(event) => setRotation(event.target.value)} />
                </label>
                <p className="hint field-wide">A document in local metres needs the place of its origin on the globe, unless the file gives one.</p>
              </>
            )}
          </>
        )}
      </div>
      <div className="row-actions">
        <button
          type="button"
          className="btn btn-small"
          disabled={!file || !nameValid || !anchorValid || action.busy}
          onClick={() =>
            action.run(async () => {
              await importIndoorSite(file!, name, { ...(anchorGiven ? { anchor: [Number(lon), Number(lat)] as [number, number] } : {}), ...(rotation.trim() !== "" && Number.isFinite(Number(rotation)) ? { rotation_deg: Number(rotation) } : {}) });
              await refresh();
              setFile(null);
              return `Imported ${name}. It is under Indoor in the list of analyses.`;
            })
          }
        >
          Import the site
        </button>
      </div>
      <Status text={action.message} failed={action.failed} />
    </Fold>
  );
}

// --- Demand layers ------------------------------------------------------------------------

async function download(name: string): Promise<void> {
  const file = await readExport(name);
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

export function DemandLayers() {
  const [presets, setPresets] = useState<DemandPreset[]>([]);
  const [chosen, setChosen] = useState<string[]>([]);
  const [file, setFile] = useState<File | null>(null);
  const [customName, setCustomName] = useState("");
  const [customFilter, setCustomFilter] = useState("");
  const [resolution, setResolution] = useState("9");
  const [layerId, setLayerId] = useState("demand");
  const [result, setResult] = useState<DemandExtractReply | null>(null);
  const action = useAction();
  useEffect(() => {
    void demandPresets()
      .then((list) => {
        setPresets(list);
        setChosen((current) => (current.length ? current : list.slice(0, 1).map((preset) => preset.name)));
      })
      .catch(() => undefined);
  }, []);
  const custom = customName.trim() && customFilter.trim() ? [{ name: customName.trim(), filters: customFilter.split(/[;\n]+/).map((part) => part.trim()).filter(Boolean), weight: "count", areas_only: false }] : [];
  const customHalf = (customName.trim() === "") !== (customFilter.trim() === "");
  const layerValid = layerId === "" || /^[a-z0-9][a-z0-9_-]*$/.test(layerId);
  const ready = !!file && (chosen.length > 0 || custom.length > 0) && !customHalf && layerValid;
  return (
    <Fold id="demand" title="Demand from map data">
      <p className="hint">Counts homes, jobs, shops and other places in an OpenStreetMap (.osm.pbf) or Overture (.parquet) file and writes them as weighted points and as a cell layer. Location-allocation, vehicle routing and accessibility take either as input.</p>
      <div className="fields">
        <label className="field field-wide">
          <span>Source file</span>
          <input type="file" accept=".pbf,.parquet" onChange={(event) => setFile(event.target.files?.[0] ?? null)} />
          <small className="hint">The file the street network was imported from works. It is read again; nothing is uploaded.</small>
        </label>
        <fieldset className="field field-wide checks">
          <legend>What to count</legend>
          <div className="checks-grid">
            {presets.map((preset) => (
              <label key={preset.name} className="check" title={`${preset.description} (${preset.filters.join("; ")})`}>
                <input type="checkbox" checked={chosen.includes(preset.name)} onChange={(event) => setChosen(event.target.checked ? [...chosen, preset.name] : chosen.filter((name) => name !== preset.name))} />
                <span>{preset.name.replace(/_/g, " ")}</span>
              </label>
            ))}
          </div>
        </fieldset>
        <label className="field">
          <span>Own layer: name</span>
          <input type="text" value={customName} placeholder="none" onChange={(event) => setCustomName(event.target.value)} />
        </label>
        <label className="field">
          <span>Own layer: tags</span>
          <input type="text" value={customFilter} placeholder="amenity=pharmacy,doctors" aria-invalid={customHalf} onChange={(event) => setCustomFilter(event.target.value)} />
        </label>
        {customHalf && <p className="hint hint-error field-wide">An own layer needs a name and at least one tag, such as shop or amenity=school.</p>}
        <label className="field">
          <span>Cell size</span>
          <select value={resolution} onChange={(event) => setResolution(event.target.value)}>
            <option value="">no cells</option>
            <option value="7">7 (5.2 km², district)</option>
            <option value="8">8 (0.74 km², neighbourhood)</option>
            <option value="9">9 (0.11 km², block)</option>
            <option value="10">10 (0.015 km², street segment)</option>
          </select>
        </label>
        {resolution !== "" && (
          <label className="field">
            <span>Cell layer name</span>
            <input type="text" value={layerId} aria-invalid={!layerValid} placeholder="not stored" onChange={(event) => setLayerId(event.target.value.toLowerCase())} />
          </label>
        )}
      </div>
      <div className="row-actions">
        <button
          type="button"
          className="btn btn-small"
          disabled={!ready || action.busy}
          onClick={() =>
            action.run(async () => {
              const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
              const reply = await extractDemand(file!, { presets: chosen, custom, resolution: resolution === "" ? null : Number(resolution), layerId: resolution !== "" && layerId ? layerId : null, pointsFile: `demand-${stamp}.csv` });
              setResult(reply);
              return null;
            })
          }
        >
          {action.busy ? "Reading the file" : "Extract"}
        </button>
      </div>
      <Status text={action.message} failed={action.failed} />
      {result && (
        <div className="estimate">
          <dl className="pairs">
            {result.layers.map((layer) => (
              <FragmentRow key={layer.layer} label={layer.layer.replace(/_/g, " ")} value={`${fmtNumber(layer.features)} places, weight ${fmtNumber(Math.round(layer.weight))}`} />
            ))}
            <FragmentRow label="Points" value={fmtNumber(result.point_count)} />
            {result.cells && <FragmentRow label="Cells" value={`${fmtNumber(result.cells.count)}${result.cells.stored ? `, stored as layer ${result.cells.stored.layer_id}` : ""}`} />}
          </dl>
          <div className="row-actions">
            {result.files.map((entry) => (
              <button key={entry.name} type="button" className="btn btn-quiet btn-small" onClick={() => void download(entry.name)}>
                <Icon name="download" size={14} />
                {entry.name} ({formatBytes(entry.bytes)})
              </button>
            ))}
          </div>
          <p className="hint">The points file loads into the Demand table of location-allocation and the Jobs table of vehicle routing with their File button.</p>
        </div>
      )}
      <OwnDemand />
    </Fold>
  );
}

/** Totals of areas or points from a file of the user, spread over cells and stored as a cell layer. */
function OwnDemand() {
  const [file, setFile] = useState<File | null>(null);
  const [value, setValue] = useState("");
  const [resolution, setResolution] = useState("9");
  const [layerId, setLayerId] = useState("own_demand");
  const [table, setTable] = useState("");
  const [report, setReport] = useState<{ features: number; skipped: number; source_total: number; cells: number } | null>(null);
  const action = useAction();
  const layerValid = /^[a-z0-9][a-z0-9_-]*$/.test(layerId);
  return (
    <>
      <h3 className="section-title">From your own areas or points</h3>
      <p className="hint">Reads polygons or points with a number, such as the population of districts, and spreads each number over the cells the feature covers. The total stays the same.</p>
      <div className="fields">
        <label className="field field-wide">
          <span>Areas or points</span>
          <input type="file" accept=".geojson,.json,.csv,.gpkg,.parquet" onChange={(event) => setFile(event.target.files?.[0] ?? null)} />
          <small className="hint">GeoJSON, CSV with lon and lat, GeoPackage or GeoParquet.</small>
        </label>
        {file && /\.gpkg$/i.test(file.name) && (
          <label className="field">
            <span>Table of the GeoPackage</span>
            <input type="text" value={table} placeholder="the only one" onChange={(event) => setTable(event.target.value)} />
          </label>
        )}
        <label className="field">
          <span>Column with the number</span>
          <input type="text" value={value} placeholder="1 per feature" onChange={(event) => setValue(event.target.value)} />
        </label>
        <label className="field">
          <span>Size of the cells</span>
          <select value={resolution} onChange={(event) => setResolution(event.target.value)}>
            <option value="7">7 (5.2 km², district)</option>
            <option value="8">8 (0.74 km², neighbourhood)</option>
            <option value="9">9 (0.11 km², block)</option>
            <option value="10">10 (0.015 km², street segment)</option>
          </select>
        </label>
        <label className="field">
          <span>Store as cell layer</span>
          <input type="text" value={layerId} aria-invalid={!layerValid} onChange={(event) => setLayerId(event.target.value.toLowerCase())} />
        </label>
      </div>
      <div className="row-actions">
        <button
          type="button"
          className="btn btn-small"
          disabled={!file || !layerValid || action.busy}
          onClick={() =>
            action.run(async () => {
              const features = await readFeatureFile(file!, table.trim() ? { table: table.trim() } : {}).catch((error: unknown) => {
                const tables = tablesOfError(messageOf(error));
                throw tables ? new Error(`The file has several tables (${tables.join(", ")}). Write the name of one in the field above.`) : error;
              });
              const body: Record<string, unknown> = { features: { type: "FeatureCollection", features: features.features }, resolution: Number(resolution), store_layer: { layer_id: layerId, column: value.trim() || "weight" } };
              if (value.trim()) body.value = value.trim();
              const reply = (await distributeDemand(body)) as { report: { features: number; skipped: number; source_total: number }; cells?: unknown[] };
              await engine().rescan();
              setReport({ ...reply.report, cells: reply.cells?.length ?? 0 });
              return features.lines_skipped ? `${fmtNumber(features.lines_skipped)} lines in the file were left out.` : null;
            })
          }
        >
          {action.busy ? "Reading the file" : "Spread over cells"}
        </button>
      </div>
      <Status text={action.message} failed={action.failed} />
      {report && (
        <dl className="pairs">
          <FragmentRow label="Features" value={`${fmtNumber(report.features)}${report.skipped ? `, ${fmtNumber(report.skipped)} without a number` : ""}`} />
          <FragmentRow label="Total" value={fmtNumber(Math.round(report.source_total * 100) / 100)} />
          <FragmentRow label="Cells" value={`${fmtNumber(report.cells)}, stored as layer ${layerId}`} />
        </dl>
      )}
    </>
  );
}

function FragmentRow({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt>{label}</dt>
      <dd>{value}</dd>
    </>
  );
}

// --- Storage -------------------------------------------------------------------------------

const KIND_LABEL: Record<StorageItem["kind"], string> = {
  dataset: "Street network",
  timetable: "Timetable",
  traffic: "Traffic set",
  indoor: "Indoor site",
  export: "Result file",
  upload: "Working file",
  cell_layer: "Cell layer",
  run: "Stored runs and reports",
};

export function Storage() {
  const workspace = useStore((s) => s.workspace);
  const jobs = useStore((s) => s.jobs);
  const importing = jobs.some((job) => job.state === "running" && job.kind === "import");
  const [report, setReport] = useState<StorageReport | null>(null);
  const [quota, setQuota] = useState<{ usedBytes: number; quotaBytes: number } | null>(null);
  const [persistent, setPersistent] = useState<boolean | null>(null);
  const action = useAction();
  const refresh = useCallback(async () => {
    setReport(await storageReport().catch(() => null));
    setQuota(await storageEstimate());
    setPersistent((await navigator.storage.persisted?.().catch(() => null)) ?? null);
  }, []);
  useEffect(() => {
    void refresh();
  }, [refresh, workspace]);
  const remove = (item: StorageItem) =>
    action.run(async () => {
      if (item.kind === "dataset") await deleteDataset(item.id);
      else if (item.kind === "timetable") await deleteFeed(item.id);
      else if (item.kind === "traffic") await deleteTraffic(item.id);
      else if (item.kind === "indoor") await deleteIndoorSite(item.id);
      else if (item.kind === "export") await cleanStorage({ export: item.id });
      else if (item.kind === "upload") await cleanStorage({ uploads: true });
      else if (item.kind === "run") await cleanStorage({ runs: true });
      else if (item.kind === "cell_layer") await engine().call("DELETE", `/v1/h3/layers/${encodeURIComponent(item.id.replace(/\.json$/, ""))}`);
      await refreshWorkspace().catch(() => undefined);
      await refresh();
      return `Deleted ${item.id}.`;
    });
  const items = [...(report?.items ?? [])].sort((a, b) => b.bytes - a.bytes);
  return (
    <Fold id="storage" title="Storage" count={report ? formatBytes(report.total_bytes) : undefined}>
      {quota && quota.quotaBytes > 0 && (
        <p className="hint">
          This site uses {formatBytes(quota.usedBytes)} of the about {formatBytes(quota.quotaBytes)} the browser allows it. The data is in the browser's private storage for this site, on this computer.
        </p>
      )}
      {persistent === false && (
        <div className="row-actions">
          <button
            type="button"
            className="btn btn-small"
            disabled={action.busy}
            onClick={() =>
              action.run(async () => {
                const granted = await navigator.storage.persist?.();
                setPersistent(granted ?? false);
                return granted ? "The browser will keep this data until you delete it." : "The browser did not agree. It may remove the data when the device runs short of space; some browsers agree only after the site is bookmarked or installed.";
              })
            }
          >
            Ask the browser to keep the data
          </button>
        </div>
      )}
      {persistent === true && <p className="hint">The browser keeps this data until you delete it.</p>}
      {persistent === false && <p className="hint">The browser may remove this data when the device runs short of space.</p>}
      {items.length > 0 && (
        <ul className="list">
          {items.map((item) => (
            <li key={`${item.kind}:${item.id}`} className="item">
              <div className="item-main">
                <span className="item-title">{item.kind === "run" ? KIND_LABEL.run : item.id}</span>
                <span className="meta">
                  {item.kind === "run" ? "" : `${KIND_LABEL[item.kind]} · `}
                  {formatBytes(item.bytes)}
                </span>
              </div>
              {item.kind === "export" && (
                <button type="button" className="icon-btn" aria-label={`Download ${item.id}`} onClick={() => void download(item.id)}>
                  <Icon name="download" size={14} />
                </button>
              )}
              <ConfirmButton label={item.kind === "run" ? "stored runs" : item.id} disabled={action.busy} onConfirm={() => void remove(item)} />
            </li>
          ))}
        </ul>
      )}
      {report && items.length === 0 && <p className="placeholder">Nothing is stored.</p>}
      {report && report.leftover.files > 0 && (
        <div className="row-actions">
          <span className="hint">
            {formatBytes(report.leftover.bytes)} in {report.leftover.files} {report.leftover.files === 1 ? "file" : "files"} of an import that did not finish.
          </span>
          <button
            type="button"
            className="btn btn-small"
            disabled={action.busy || importing}
            title={importing ? "An import is running; its files are not finished yet." : undefined}
            onClick={() =>
              action.run(async () => {
                const cleaned = await cleanLeftovers();
                await refresh();
                return cleaned ? `Removed ${cleaned.removed_files} files, ${formatBytes(cleaned.freed_bytes)}.` : "An import is running in another tab; nothing was removed.";
              })
            }
          >
            Remove them
          </button>
        </div>
      )}
      <Status text={action.message} failed={action.failed} />
    </Fold>
  );
}
