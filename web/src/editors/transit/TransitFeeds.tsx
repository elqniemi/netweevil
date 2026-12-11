/**
 * The feed panel: the feed catalogue (search, licence, keys, download and
 * import), the feeds of the workspace with their origin and credit, feed
 * sets, links between feeds on the map with corrections, the state of the
 * live data sources, and the credits of the catalogues. The web console and
 * the browser app show the same panel through a `TransitFeedsHost`.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { setEditLayer } from "../../state/mapEdit";
import { closeTransitFeeds, loadFeedSets, setFeedsTab, takeFocus, useFeedSets, useFeedsTab, type FeedsTab, type ImportProgress, type TransitFeedsHost, type WorkspaceFeed } from "./host";
import {
  CATALOGUE_NOTICES,
  CATALOGUE_NOTICE_TEXT,
  DEFAULT_IMPORT,
  EMPTY_FILTERS,
  REASON_COLOR,
  REASON_TEXT,
  ageText,
  catalogFeedPath,
  catalogPath,
  correctionOf,
  feedSetId,
  formatSize,
  importRequest,
  licenceText,
  setCorrection,
  type CatalogFeedDetail,
  type CatalogFilters,
  type CatalogImportForm,
  type CatalogImportResult,
  type CatalogSearch,
  type LinkCorrections,
  type LinkReason,
  type RealtimeStatus,
  type StopLink,
} from "./model";

const TABS: { id: FeedsTab; label: string }[] = [
  { id: "catalog", label: "Catalogue" },
  { id: "feeds", label: "Feeds and sets" },
  { id: "links", label: "Links" },
  { id: "live", label: "Live data" },
  { id: "credits", label: "Credits" },
];

const KINDS = ["", "gtfs", "gtfs-rt", "gtfs-flex", "gbfs", "netex", "siri"];

export function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

export function TransitFeeds({ host }: { host: TransitFeedsHost }) {
  const tab = useFeedsTab();
  return (
    <aside className="tf" aria-label="Transit feeds">
      <header className="tf-head">
        <h2>Transit feeds</h2>
        <span className="spacer" />
        <button type="button" className="btn btn-quiet btn-small" onClick={closeTransitFeeds}>
          Close
        </button>
      </header>
      <nav className="tf-tabs" role="tablist">
        {TABS.map((entry) => (
          <button key={entry.id} type="button" role="tab" aria-selected={tab === entry.id} className={tab === entry.id ? "tf-tab tf-tab-on" : "tf-tab"} onClick={() => setFeedsTab(entry.id)}>
            {entry.label}
          </button>
        ))}
      </nav>
      <div className="tf-body">
        {tab === "catalog" && <CatalogTab host={host} />}
        {tab === "feeds" && <FeedsTab host={host} />}
        {tab === "links" && <LinksTab host={host} />}
        {tab === "live" && <LiveTab host={host} />}
        {tab === "credits" && <CreditsTab host={host} />}
      </div>
    </aside>
  );
}

// --- Catalogue ---------------------------------------------------------------------------

function CatalogTab({ host }: { host: TransitFeedsHost }) {
  const [filters, setFilters] = useState<CatalogFilters>(EMPTY_FILTERS);
  const [useExtent, setUseExtent] = useState(false);
  const [found, setFound] = useState<CatalogSearch | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [selected, setSelected] = useState<string | null>(() => takeFocus());
  const [prepared, setPrepared] = useState(false);

  const search = useCallback(
    async (next: CatalogFilters, offset = 0) => {
      setBusy(true);
      setError(null);
      try {
        if (!prepared) {
          await host.prepareCatalog();
          setPrepared(true);
        }
        const reply = await host.call<CatalogSearch>("GET", catalogPath(next, 50, offset));
        setFound((before) => (offset > 0 && before ? { ...reply, feeds: [...before.feeds, ...reply.feeds] } : reply));
      } catch (cause) {
        setError(messageOf(cause));
      }
      setBusy(false);
    },
    [host, prepared],
  );

  useEffect(() => {
    void search(filters);
    // The first search runs once; later ones on submit.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const submit = (event?: React.FormEvent) => {
    event?.preventDefault();
    const next = { ...filters, bbox: useExtent ? host.mapExtent() : null };
    setFilters(next);
    void search(next);
  };

  return (
    <div className="tf-split">
      <form className="tf-filters" onSubmit={submit}>
        <label className="field tf-wide">
          <span>Search</span>
          <input type="search" value={filters.q} placeholder="city, operator or feed id" onChange={(event) => setFilters({ ...filters, q: event.target.value })} />
        </label>
        <label className="field">
          <span>Country</span>
          <input value={filters.country} placeholder="FI" maxLength={2} size={3} onChange={(event) => setFilters({ ...filters, country: event.target.value })} />
        </label>
        <label className="field">
          <span>Kind</span>
          <select value={filters.kind} onChange={(event) => setFilters({ ...filters, kind: event.target.value })}>
            {KINDS.map((kind) => (
              <option key={kind} value={kind}>
                {kind || "any"}
              </option>
            ))}
          </select>
        </label>
        <label className="tf-check">
          <input type="checkbox" checked={useExtent} onChange={(event) => setUseExtent(event.target.checked)} />
          <span>In the map view</span>
        </label>
        <label className="tf-check">
          <input type="checkbox" checked={filters.realtime} onChange={(event) => setFilters({ ...filters, realtime: event.target.checked })} />
          <span>Has live data</span>
        </label>
        <label className="tf-check">
          <input type="checkbox" checked={filters.usable} onChange={(event) => setFilters({ ...filters, usable: event.target.checked })} />
          <span>Can be imported</span>
        </label>
        <button type="submit" className="btn btn-primary btn-small" disabled={busy}>
          {busy ? "Searching" : "Search"}
        </button>
      </form>
      {error && <p className="tf-error tf-pad">{error}</p>}
      {found && (
        <p className="hint tf-pad">
          {found.total} feeds{found.unknown_extent ? `; ${found.unknown_extent} of them have no known area and are left out of the map search` : ""}. {found.credits}
        </p>
      )}
      <ul className="tf-list" aria-label="Catalogue feeds">
        {found?.feeds.map((feed) => (
          <li key={feed.id}>
            <button type="button" className={selected === feed.id ? "tf-row tf-row-on" : "tf-row"} onClick={() => setSelected(feed.id)}>
              <strong>{feed.id}</strong>
              <span>{[feed.provider, feed.country, feed.kind !== "gtfs" ? feed.kind : ""].filter(Boolean).join(" · ")}</span>
              <span className="hint">
                {[`licence ${feed.license}`, feed.realtime_sources ? `${feed.realtime_sources} live` : "", feed.needs_key ? "needs a key" : "", feed.feed_ids.length ? `in workspace as ${feed.feed_ids.join(", ")}` : "", feed.usable ? "" : `not importable: ${feed.reason ?? ""}`].filter(Boolean).join(" · ")}
              </span>
            </button>
          </li>
        ))}
      </ul>
      {found && found.feeds.length < found.total && (
        <button type="button" className="btn btn-quiet btn-small tf-pad" disabled={busy} onClick={() => void search(filters, found.feeds.length)}>
          More
        </button>
      )}
      {selected && <CatalogDetail key={selected} host={host} id={selected} onClose={() => setSelected(null)} onImported={() => void search(filters)} />}
    </div>
  );
}

function CatalogDetail({ host, id, onClose, onImported }: { host: TransitFeedsHost; id: string; onClose: () => void; onImported: () => void }) {
  const [detail, setDetail] = useState<CatalogFeedDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [form, setForm] = useState<CatalogImportForm>({ ...DEFAULT_IMPORT, clip: host.datasetId != null });
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [result, setResult] = useState<CatalogImportResult | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [accepted, setAccepted] = useState(false);
  // The feed is read again after an import, not on every change of the
  // workspace: during an import the workers that answer are replaced.
  const [reads, setReads] = useState(0);
  const hostRef = useRef(host);
  hostRef.current = host;

  useEffect(() => {
    let active = true;
    hostRef.current.call<CatalogFeedDetail>("GET", catalogFeedPath(id)).then(
      (reply) => active && setDetail(reply),
      (cause) => active && setError(messageOf(cause)),
    );
    return () => {
      active = false;
    };
  }, [id, reads]);

  const run = async () => {
    if (!detail) return;
    setError(null);
    setResult(null);
    setProgress({ text: "Starting", percent: null });
    try {
      const request = importRequest([detail.id], form, host.datasetId);
      const reply = await host.importFeeds(request, setProgress, file ? { [detail.id]: file } : undefined);
      setResult(reply);
      if (reply.failed.length) setError(reply.failed.map((failure) => `${failure.catalog_id}: ${failure.error}`).join("\n"));
      onImported();
      setReads((count) => count + 1);
    } catch (cause) {
      setError(messageOf(cause));
    }
    setProgress(null);
  };

  if (!detail) {
    return <section className="tf-detail">{error ? <p className="tf-error">{error}</p> : <p className="hint">Reading {id}</p>}</section>;
  }
  const license = detail.license_details;
  const notes = [...(detail.options?.not_applied ?? []), detail.reason ?? ""].filter(Boolean);
  const importable = detail.usable || (form.mirror && detail.mirrored);
  const size = detail.download?.size_bytes;
  return (
    <section className="tf-detail" aria-label={`Feed ${detail.id}`}>
      <div className="tf-detail-head">
        <h3>{detail.id}</h3>
        <span className="spacer" />
        {detail.bbox && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => host.showArea(detail.bbox as [number, number, number, number])}>
            Show area
          </button>
        )}
        <button type="button" className="btn btn-quiet btn-small" onClick={onClose}>
          Back
        </button>
      </div>
      <dl className="tf-facts">
        <dt>Publisher</dt>
        <dd>{license?.publisher?.name ?? detail.provider ?? "not known"}</dd>
        <dt>Licence</dt>
        <dd>
          {licenceText(detail.license)}
          {license?.url && (
            <>
              {" "}
              <a href={license.url} target="_blank" rel="noreferrer noopener">
                terms
              </a>
            </>
          )}
        </dd>
        <dt>Attribution</dt>
        <dd>{license?.attribution_text ?? detail.attribution ?? "none given; credit the publisher"}</dd>
        <dt>Size</dt>
        <dd>{size != null ? `${formatSize(size)} (last download)` : "not known until the download"}</dd>
        <dt>Address</dt>
        <dd className="tf-wrap">{detail.url ?? "none"}</dd>
        {detail.operators?.length ? (
          <>
            <dt>Operators</dt>
            <dd>{detail.operators.slice(0, 12).join(", ") + (detail.operators.length > 12 ? `, and ${detail.operators.length - 12} more` : "")}</dd>
          </>
        ) : null}
        <dt>Live data</dt>
        <dd>
          {detail.realtime?.length
            ? detail.realtime.map((source, index) => (
                <div key={index} className="tf-wrap">
                  {source.url ?? "address with a key"} {source.entities?.length ? `(${source.entities.join(", ")})` : ""}
                  {!source.usable && <span className="hint"> · not used: {source.reason}</span>}
                  {source.needs_key && <span className="hint"> · needs a key</span>}
                </div>
              ))
            : "none"}
        </dd>
        <dt>Source</dt>
        <dd>{detail.provenance ? `${detail.provenance.source}${detail.provenance.record ? ` (${detail.provenance.record})` : ""}` : "catalogue"}</dd>
        {detail.feed_ids.length > 0 && (
          <>
            <dt>In workspace</dt>
            <dd>{detail.feed_ids.join(", ")}</dd>
          </>
        )}
      </dl>
      {notes.length > 0 && (
        <ul className="tf-notes-list">
          {notes.map((note) => (
            <li key={note} className="hint">
              {note}
            </li>
          ))}
        </ul>
      )}
      {detail.needs_key && <KeyEntry host={host} detail={detail} />}
      {detail.kind === "gtfs" && (
        <div className="tf-import">
          <h3>Download and import</h3>
          <div className="tf-grid">
            <label className="field">
              <span>Feed id</span>
              <input value={form.name} placeholder={detail.feed_ids[0] ?? `${detail.region}_${detail.name}`} onChange={(event) => setForm({ ...form, name: event.target.value })} />
            </label>
            <label className="field">
              <span>First service day</span>
              <input type="date" value={form.serviceStart} onChange={(event) => setForm({ ...form, serviceStart: event.target.value })} />
            </label>
            <label className="field">
              <span>Days</span>
              <input type="number" min={1} max={366} value={form.serviceDays ?? ""} placeholder="7" onChange={(event) => setForm({ ...form, serviceDays: event.target.value ? Number(event.target.value) : null })} />
            </label>
          </div>
          <label className="tf-check">
            <input type="checkbox" checked={form.clip && host.datasetId != null} disabled={!host.datasetId} onChange={(event) => setForm({ ...form, clip: event.target.checked })} />
            <span>{host.datasetId ? `Only the stops near ${host.datasetId}` : "Load a street network to keep only the stops near it"}</span>
          </label>
          {form.clip && host.datasetId && (
            <label className="field">
              <span>Margin (m)</span>
              <input type="number" min={0} value={form.bufferM} onChange={(event) => setForm({ ...form, bufferM: Number(event.target.value) || 0 })} />
            </label>
          )}
          <label className="tf-check">
            <input type="checkbox" checked={form.extendCalendar} onChange={(event) => setForm({ ...form, extendCalendar: event.target.checked })} />
            <span>Continue the weekly calendar after its last date (the added days are not from the publisher)</span>
          </label>
          {detail.mirrored && (
            <label className="tf-check">
              <input type="checkbox" checked={form.mirror} onChange={(event) => setForm({ ...form, mirror: event.target.checked })} />
              <span>Allow the copy of the Transitous project when the publisher fails (its terms do not allow commercial use)</span>
            </label>
          )}
          <label className="tf-check">
            <input type="checkbox" checked={form.force} onChange={(event) => setForm({ ...form, force: event.target.checked })} />
            <span>Download again, also when the file is current</span>
          </label>
          {host.app === "browser" && (
            <label className="field tf-wide">
              <span>Or a file you downloaded yourself</span>
              <input type="file" accept=".zip" onChange={(event) => setFile(event.target.files?.[0] ?? null)} />
            </label>
          )}
          <p className="tf-licence">
            Licence of this feed: <strong>{licenceText(detail.license)}</strong>. You must follow it; the attribution goes with every result.
          </p>
          <label className="tf-check">
            <input type="checkbox" checked={accepted} onChange={(event) => setAccepted(event.target.checked)} />
            <span>I have read the licence</span>
          </label>
          <div className="row-actions">
            <button type="button" className="btn btn-primary btn-small" disabled={!accepted || !importable || progress != null} onClick={() => void run()}>
              {file ? "Import the file" : "Download and import"}
            </button>
            {progress && (
              <span className="hint" role="status">
                {progress.text}
                {progress.percent != null ? ` ${Math.round(progress.percent)}%` : ""}
              </span>
            )}
          </div>
          {progress?.percent != null && <progress max={100} value={progress.percent} />}
        </div>
      )}
      {error && <pre className="tf-error tf-pre">{error}</pre>}
      {result?.feeds.map((feed) => (
        <div key={feed.feed_id} className="tf-done">
          <strong>{feed.feed_id}</strong>: {feed.stop_count} stops, {feed.route_count} routes, {feed.trip_count} trips, {feed.service_days} days from {feed.service_start_date}
          {feed.loaded ? ", loaded" : ""}.
          {feed.notes.map((note) => (
            <div key={note} className="hint">
              {note}
            </div>
          ))}
          {feed.rebuild.length > 0 && <div className="hint">Build again: {feed.rebuild.join(", ")}</div>}
        </div>
      ))}
    </section>
  );
}

function KeyEntry({ host, detail }: { host: TransitFeedsHost; detail: CatalogFeedDetail }) {
  const keys = host.keys;
  const [parts, setParts] = useState<{ name: string; saved: boolean }[] | null>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [message, setMessage] = useState<string | null>(null);
  const read = useCallback(() => {
    if (!keys) return;
    keys.parts(detail.id).then(
      (reply) => setParts(reply.parts),
      (cause) => setMessage(messageOf(cause)),
    );
  }, [keys, detail.id]);
  useEffect(read, [read]);
  if (!keys) {
    return (
      <div className="tf-key">
        <h3>Key</h3>
        <p className="hint">
          This feed needs your own key{detail.key_help ? `; ${detail.key_help}` : ""}. The server reads it from the environment variable <code>{detail.key_variable}</code> or from <code>.netweevil/transit_catalog/credentials.toml</code>; the page never sends a key.
        </p>
      </div>
    );
  }
  return (
    <form
      className="tf-key"
      autoComplete="off"
      onSubmit={(event) => {
        event.preventDefault();
        keys.save(detail.id, values).then(
          () => {
            setValues({});
            setMessage("Saved in this browser.");
            read();
          },
          (cause) => setMessage(messageOf(cause)),
        );
      }}
    >
      <h3>Key</h3>
      <p className="hint">
        This feed needs your own key{detail.key_help ? `; ${detail.key_help}` : ""}. {host.storedIn}
      </p>
      {(parts ?? [{ name: "key", saved: false }]).map((part) => (
        <label key={part.name} className="field">
          <span>
            {part.name}
            {part.saved ? " (saved)" : ""}
          </span>
          <input type="password" autoComplete="off" spellCheck={false} value={values[part.name] ?? ""} placeholder={part.saved ? "unchanged" : ""} onChange={(event) => setValues({ ...values, [part.name]: event.target.value })} />
        </label>
      ))}
      <div className="row-actions">
        <button type="submit" className="btn btn-small" disabled={!Object.values(values).some((value) => value.trim())}>
          Save key
        </button>
        {parts?.some((part) => part.saved) && (
          <button
            type="button"
            className="btn btn-quiet btn-small"
            onClick={() =>
              keys.remove(detail.id).then(
                () => {
                  setMessage("Removed.");
                  read();
                },
                (cause) => setMessage(messageOf(cause)),
              )
            }
          >
            Remove key
          </button>
        )}
        {message && <span className="hint">{message}</span>}
      </div>
    </form>
  );
}

// --- Feeds of the workspace and feed sets ----------------------------------------------------

function originLine(feed: WorkspaceFeed): string {
  const origin = feed.origin;
  if (!origin) return "imported from a file";
  const source = origin.source === "transitous_mirror" ? "the Transitous mirror" : "the publisher";
  return `catalog:${origin.catalog_id}, downloaded ${origin.downloaded_at.slice(0, 10)} from ${source}, ${formatSize(origin.size_bytes)}`;
}

function FeedsTab({ host }: { host: TransitFeedsHost }) {
  const sets = useFeedSets();
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ id: string; label: string; feedIds: string[]; isNew: boolean } | null>(null);
  useEffect(() => {
    loadFeedSets(host.call, true).catch((cause) => setError(messageOf(cause)));
  }, [host]);
  const save = async () => {
    if (!editing) return;
    const id = feedSetId(editing.id);
    if (!id) return setError("Give the set a name.");
    if (editing.feedIds.length < 1) return setError("Choose at least one feed.");
    try {
      await host.call("PUT", `/v1/transit-feed-sets/${encodeURIComponent(id)}`, { ...(editing.label.trim() ? { label: editing.label.trim() } : {}), feed_ids: editing.feedIds });
      await loadFeedSets(host.call, true);
      setEditing(null);
      setError(null);
    } catch (cause) {
      setError(messageOf(cause));
    }
  };
  const remove = async (id: string) => {
    try {
      await host.call("DELETE", `/v1/transit-feed-sets/${encodeURIComponent(id)}`);
      await loadFeedSets(host.call, true);
    } catch (cause) {
      setError(messageOf(cause));
    }
  };
  return (
    <div className="tf-pad tf-stack">
      <section>
        <h3>Feeds</h3>
        {host.feeds.length === 0 && <p className="hint">No timetable yet. Import one from the catalogue or from a file.</p>}
        <ul className="tf-plain">
          {host.feeds.map((feed) => (
            <li key={feed.feed_id}>
              <strong>{feed.feed_id}</strong> {feed.loaded ? "" : <span className="hint">(not loaded)</span>}
              <div className="hint">
                {feed.stop_count} stops, {feed.route_count} routes, {feed.service_days} days from {feed.service_start_date}
              </div>
              <div className="hint tf-wrap">{originLine(feed)}</div>
              {feed.origin && (
                <div className="hint">
                  Licence {feed.origin.license === "unknown" ? "unknown" : feed.origin.license}
                  {feed.origin.attribution ? `; credit: ${feed.origin.attribution}` : ""}
                </div>
              )}
            </li>
          ))}
        </ul>
      </section>
      <section>
        <h3>Feed sets</h3>
        <p className="hint">A feed set names feeds that are searched as one network. The transit tools can use it.</p>
        <ul className="tf-plain">
          {Object.entries(sets).map(([id, set]) => (
            <li key={id} className="tf-set">
              <span>
                <strong>{set.label ?? id}</strong> <span className="hint">({id})</span>: {set.feed_ids.join(", ")}
              </span>
              <span className="row-actions">
                <button type="button" className="btn btn-quiet btn-small" onClick={() => setEditing({ id, label: set.label ?? "", feedIds: set.feed_ids, isNew: false })}>
                  Change
                </button>
                <button type="button" className="btn btn-quiet btn-small" onClick={() => void remove(id)}>
                  Remove
                </button>
              </span>
            </li>
          ))}
        </ul>
        {!editing && (
          <button type="button" className="btn btn-small" disabled={host.feeds.length === 0} onClick={() => setEditing({ id: "", label: "", feedIds: host.feeds.filter((feed) => feed.loaded).map((feed) => feed.feed_id), isNew: true })}>
            New feed set
          </button>
        )}
        {editing && (
          <div className="tf-edit">
            <div className="tf-grid">
              <label className="field">
                <span>Name</span>
                <input value={editing.id} disabled={!editing.isNew} placeholder="north" onChange={(event) => setEditing({ ...editing, id: event.target.value })} />
              </label>
              <label className="field">
                <span>Label</span>
                <input value={editing.label} placeholder="Bus and rail" onChange={(event) => setEditing({ ...editing, label: event.target.value })} />
              </label>
            </div>
            <div className="tf-checks">
              {host.feeds.map((feed) => (
                <label key={feed.feed_id} className="tf-check">
                  <input
                    type="checkbox"
                    checked={editing.feedIds.includes(feed.feed_id)}
                    onChange={(event) => setEditing({ ...editing, feedIds: event.target.checked ? [...editing.feedIds, feed.feed_id] : editing.feedIds.filter((id) => id !== feed.feed_id) })}
                  />
                  <span>{feed.feed_id}</span>
                </label>
              ))}
            </div>
            <div className="row-actions">
              <button type="button" className="btn btn-primary btn-small" onClick={() => void save()}>
                Save set
              </button>
              <button type="button" className="btn btn-quiet btn-small" onClick={() => setEditing(null)}>
                Cancel
              </button>
            </div>
          </div>
        )}
        {error && <p className="tf-error">{error}</p>}
      </section>
      {host.proxy && <ProxySetting host={host} />}
    </div>
  );
}

function ProxySetting({ host }: { host: TransitFeedsHost }) {
  const proxy = host.proxy!;
  const [address, setAddress] = useState(proxy.get() ?? "");
  const [message, setMessage] = useState<string | null>(null);
  return (
    <section>
      <h3>Downloads</h3>
      <p className="hint">
        The page asks each publisher's server directly. Many servers do not allow requests from other web pages. For those, download the file yourself and choose it under Catalogue, or run the local feed proxy on this computer: <code>python3 scripts/feed_proxy.py --origin {globalThis.location?.origin}</code>. Your keys go only to the publisher's own host.
      </p>
      <div className="row-actions">
        <label className="field">
          <span>Local feed proxy</span>
          <input value={address} placeholder="http://127.0.0.1:8737" onChange={(event) => setAddress(event.target.value)} />
        </label>
        <button
          type="button"
          className="btn btn-small"
          onClick={() => {
            try {
              proxy.set(address || null);
              setMessage(address ? "Requests go through the proxy." : "Requests go straight to the servers.");
            } catch (cause) {
              setMessage(messageOf(cause));
            }
          }}
        >
          {address ? "Use" : "Turn off"}
        </button>
        {message && <span className="hint">{message}</span>}
      </div>
    </section>
  );
}

// --- Links between feeds ----------------------------------------------------------------

interface StopPoint {
  stop_id: string;
  name?: string;
  stop_name?: string;
  lon: number;
  lat: number;
}

const LINK_LAYER = "transit-feed-links";

function stopCoordinates(stop: Record<string, unknown>): StopPoint | null {
  const lon = Number(stop.lon ?? stop.stop_lon ?? (stop.coordinate as number[] | undefined)?.[0]);
  const lat = Number(stop.lat ?? stop.stop_lat ?? (stop.coordinate as number[] | undefined)?.[1]);
  if (!Number.isFinite(lon) || !Number.isFinite(lat)) return null;
  return { stop_id: String(stop.stop_id), name: (stop.name ?? stop.stop_name) as string | undefined, lon, lat };
}

function LinksTab({ host }: { host: TransitFeedsHost }) {
  const loaded = host.feeds.filter((feed) => feed.loaded).map((feed) => feed.feed_id);
  const sets = useFeedSets();
  const [feedIds, setFeedIds] = useState<string[]>(loaded.slice(0, 2));
  const [distance, setDistance] = useState(400);
  const [links, setLinks] = useState<StopLink[] | null>(null);
  const [count, setCount] = useState(0);
  const [diagnostics, setDiagnostics] = useState<string[]>([]);
  const [corrections, setCorrections] = useState<LinkCorrections>({ schema_version: 1, links: [] });
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [shown, setShown] = useState<Set<LinkReason>>(new Set(["correction", "same_id", "same_station", "same_name", "nearby"]));
  const stops = useRef(new Map<string, Map<string, StopPoint>>());

  useEffect(() => {
    host.call<LinkCorrections>("GET", "/v1/transit-links/corrections").then(setCorrections, () => undefined);
    return () => setEditLayer(LINK_LAYER, null);
  }, [host]);

  const stopsOf = async (feedId: string) => {
    let known = stops.current.get(feedId);
    if (!known) {
      const reply = await host.call<{ stops?: Record<string, unknown>[] } | Record<string, unknown>[]>("GET", `/v1/transit-feeds/${encodeURIComponent(feedId)}/stops?limit=100000`);
      const list = Array.isArray(reply) ? reply : (reply.stops ?? []);
      known = new Map();
      for (const stop of list) {
        const point = stopCoordinates(stop);
        if (point) known.set(point.stop_id, point);
      }
      stops.current.set(feedId, known);
    }
    return known;
  };

  const find = async () => {
    setBusy(true);
    setError(null);
    try {
      const reply = await host.call<{ link_count: number; links: StopLink[]; diagnostics: string[] }>("POST", "/v1/transit-links", { feed_ids: feedIds, max_transfer_distance_m: distance, limit: 2000 });
      for (const feedId of feedIds) await stopsOf(feedId).catch(() => undefined);
      setLinks(reply.links);
      setCount(reply.link_count);
      setDiagnostics(reply.diagnostics);
    } catch (cause) {
      setError(messageOf(cause));
    }
    setBusy(false);
  };

  const point = (stop: { feed_id: string; stop_id: string }) => stops.current.get(stop.feed_id)?.get(stop.stop_id) ?? null;

  useEffect(() => {
    if (!links) return;
    const lines = links
      .filter((link) => shown.has(link.reason))
      .flatMap((link) => {
        const a = point(link.from);
        const b = point(link.to);
        return a && b ? [{ coordinates: [[a.lon, a.lat], [b.lon, b.lat]] as [number, number][], color: REASON_COLOR[link.reason], width: 3 }] : [];
      });
    setEditLayer(LINK_LAYER, { color: "#334155", points: [], lines });
  }, [links, shown]);

  const saveCorrections = async (next: LinkCorrections) => {
    try {
      await host.call("PUT", "/v1/transit-links/corrections", next);
      setCorrections(next);
      await find();
    } catch (cause) {
      setError(messageOf(cause));
    }
  };

  const byReason = useMemo(() => {
    const counts = new Map<LinkReason, number>();
    for (const link of links ?? []) counts.set(link.reason, (counts.get(link.reason) ?? 0) + 1);
    return counts;
  }, [links]);

  if (loaded.length < 2) return <p className="hint tf-pad">Links join stops of different feeds. Load at least two timetables.</p>;
  return (
    <div className="tf-pad tf-stack">
      <p className="hint">The search links stops of different feeds so that a journey can change between them. Each link has a reason; a correction adds, changes or forbids one.</p>
      <div className="tf-checks">
        {loaded.map((id) => (
          <label key={id} className="tf-check">
            <input type="checkbox" checked={feedIds.includes(id)} onChange={(event) => setFeedIds(event.target.checked ? [...feedIds, id] : feedIds.filter((value) => value !== id))} />
            <span>{id}</span>
          </label>
        ))}
      </div>
      {Object.keys(sets).length > 0 && (
        <label className="field">
          <span>Or the feeds of a set</span>
          <select value="" onChange={(event) => event.target.value && setFeedIds(sets[event.target.value].feed_ids.filter((id) => loaded.includes(id)))}>
            <option value="">choose</option>
            {Object.keys(sets).map((id) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="row-actions">
        <label className="field">
          <span>Longest walk (m)</span>
          <input type="number" min={10} value={distance} onChange={(event) => setDistance(Number(event.target.value) || 400)} />
        </label>
        <button type="button" className="btn btn-primary btn-small" disabled={busy || feedIds.length < 2} onClick={() => void find()}>
          {busy ? "Finding links" : "Show links on the map"}
        </button>
      </div>
      {error && <p className="tf-error">{error}</p>}
      {links && (
        <>
          <div className="tf-legend">
            {(Object.keys(REASON_TEXT) as LinkReason[]).map((reason) => (
              <label key={reason} className="tf-check">
                <input
                  type="checkbox"
                  checked={shown.has(reason)}
                  onChange={(event) => {
                    const next = new Set(shown);
                    if (event.target.checked) next.add(reason);
                    else next.delete(reason);
                    setShown(next);
                  }}
                />
                <span className="tf-swatch" style={{ background: REASON_COLOR[reason] }} />
                <span>
                  {REASON_TEXT[reason]} ({byReason.get(reason) ?? 0})
                </span>
              </label>
            ))}
          </div>
          <p className="hint">
            {count} links{count > links.length ? `, the first ${links.length} shown` : ""}.
          </p>
          {diagnostics.map((line) => (
            <p key={line} className="hint">
              {line}
            </p>
          ))}
          <table className="tf-table">
            <thead>
              <tr>
                <th>From</th>
                <th>To</th>
                <th>Walk</th>
                <th>Reason</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {links
                .filter((link) => shown.has(link.reason))
                .slice(0, 300)
                .map((link) => {
                  const correction = correctionOf(corrections, link.from, link.to);
                  return (
                    <tr key={`${link.from.feed_id}/${link.from.stop_id}>${link.to.feed_id}/${link.to.stop_id}`}>
                      <td title={`${link.from.feed_id} ${link.from.stop_id}`}>{link.from_name}</td>
                      <td title={`${link.to.feed_id} ${link.to.stop_id}`}>{link.to_name}</td>
                      <td>
                        {Math.round(link.distance_m)} m, {Math.round(link.time_s / 60)} min
                      </td>
                      <td>{REASON_TEXT[link.reason]}</td>
                      <td className="row-actions">
                        <button
                          type="button"
                          className="btn btn-quiet btn-small"
                          title="No transfer between these two stops"
                          onClick={() => void saveCorrections(setCorrection(corrections, link.from, link.to, { forbidden: true }))}
                        >
                          Forbid
                        </button>
                        <button
                          type="button"
                          className="btn btn-quiet btn-small"
                          title="Set the walking time"
                          onClick={() => {
                            const text = globalThis.prompt?.("Walking time in minutes", String(Math.round(link.time_s / 60)));
                            const minutes = Number(text);
                            if (text && Number.isFinite(minutes) && minutes >= 0) void saveCorrections(setCorrection(corrections, link.from, link.to, { time_s: Math.round(minutes * 60) }));
                          }}
                        >
                          Time
                        </button>
                        {correction && (
                          <button type="button" className="btn btn-quiet btn-small" onClick={() => void saveCorrections(setCorrection(corrections, link.from, link.to, null))}>
                            Undo
                          </button>
                        )}
                      </td>
                    </tr>
                  );
                })}
            </tbody>
          </table>
        </>
      )}
      <AddCorrection feeds={feedIds} onAdd={(from, to, timeS) => void saveCorrections(setCorrection(corrections, from, to, { time_s: timeS }))} />
      {corrections.links.length > 0 && (
        <section>
          <h3>Corrections</h3>
          <ul className="tf-plain">
            {corrections.links.map((link) => (
              <li key={`${link.from.feed_id}/${link.from.stop_id}>${link.to.feed_id}/${link.to.stop_id}`} className="tf-set">
                <span>
                  {link.from.feed_id}:{link.from.stop_id} – {link.to.feed_id}:{link.to.stop_id} {link.forbidden ? "forbidden" : link.time_s != null ? `${Math.round(link.time_s / 60)} min` : ""}
                </span>
                <button type="button" className="btn btn-quiet btn-small" onClick={() => void saveCorrections(setCorrection(corrections, link.from, link.to, null))}>
                  Remove
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}

function AddCorrection({ feeds, onAdd }: { feeds: string[]; onAdd: (from: { feed_id: string; stop_id: string }, to: { feed_id: string; stop_id: string }, timeS: number) => void }) {
  const [from, setFrom] = useState({ feed_id: feeds[0] ?? "", stop_id: "" });
  const [to, setTo] = useState({ feed_id: feeds[1] ?? "", stop_id: "" });
  const [minutes, setMinutes] = useState(3);
  const stop = (value: { feed_id: string; stop_id: string }, set: (next: { feed_id: string; stop_id: string }) => void, label: string) => (
    <div className="tf-grid">
      <label className="field">
        <span>{label} feed</span>
        <select value={value.feed_id} onChange={(event) => set({ ...value, feed_id: event.target.value })}>
          {feeds.map((id) => (
            <option key={id} value={id}>
              {id}
            </option>
          ))}
        </select>
      </label>
      <label className="field">
        <span>{label} stop id</span>
        <input value={value.stop_id} onChange={(event) => set({ ...value, stop_id: event.target.value })} />
      </label>
    </div>
  );
  return (
    <details className="tf-edit">
      <summary>Add a link</summary>
      {stop(from, setFrom, "From")}
      {stop(to, setTo, "To")}
      <div className="row-actions">
        <label className="field">
          <span>Walk (min)</span>
          <input type="number" min={0} value={minutes} onChange={(event) => setMinutes(Number(event.target.value) || 0)} />
        </label>
        <button type="button" className="btn btn-small" disabled={!from.stop_id || !to.stop_id || from.feed_id === to.feed_id} onClick={() => onAdd(from, to, Math.round(minutes * 60))}>
          Add
        </button>
      </div>
    </details>
  );
}

// --- Live data ---------------------------------------------------------------------------

function LiveTab({ host }: { host: TransitFeedsHost }) {
  const [status, setStatus] = useState<RealtimeStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [interval, setIntervalS] = useState(host.live.kind === "page" ? host.live.intervalS() : 60);
  const [, setTick] = useState(0);
  const read = useCallback(() => {
    host.call<RealtimeStatus>("GET", "/v1/transit-realtime").then(
      (reply) => {
        setStatus(reply);
        setError(null);
      },
      (cause) => setError(messageOf(cause)),
    );
  }, [host]);
  useEffect(() => {
    read();
    const timer = setInterval(() => {
      read();
      setTick((value) => value + 1);
    }, 5000);
    return () => clearInterval(timer);
  }, [read]);
  const live = host.live;
  return (
    <div className="tf-pad tf-stack">
      {live.kind === "server" ? (
        <p className="hint">{status?.polling ? `The server reads the live data sources every ${status.interval_s ?? "?"} s.` : "The server does not read live data. Start it with netweevil api serve --transit-realtime."}</p>
      ) : (
        <div className="tf-stack">
          <p className="hint">This page reads the live data sources of the loaded feeds while it is open, straight from each publisher's server. A server that refuses requests from other web pages is shown below; the local feed proxy (Feeds and sets) can read it.</p>
          <div className="row-actions">
            <label className="field">
              <span>Every (s)</span>
              <input type="number" min={30} value={interval} onChange={(event) => setIntervalS(Math.max(30, Number(event.target.value) || 60))} />
            </label>
            {live.running() ? (
              <button type="button" className="btn btn-small" onClick={() => live.stop()}>
                Stop
              </button>
            ) : (
              <button type="button" className="btn btn-primary btn-small" onClick={() => live.start(interval).then(read, (cause) => setError(messageOf(cause)))}>
                Read live data
              </button>
            )}
          </div>
          {live.problem() && <p className="tf-error">{live.problem()}</p>}
        </div>
      )}
      {error && <p className="tf-error">{error}</p>}
      {status && status.feeds.length === 0 && <p className="hint">No loaded feed has a live data source{status.polling ? "" : " yet"}.</p>}
      {status?.feeds.map((feed) => (
        <section key={feed.feed_id}>
          <h3>
            {feed.feed_id} <span className={feed.usable ? "tf-ok" : "hint"}>{feed.usable ? "in use" : feed.reason ?? "not in use"}</span>
          </h3>
          <p className="hint">
            {feed.data_time ? `Data of ${new Date(feed.data_time).toLocaleTimeString()} (${ageText(feed.age_s)} old)` : "No data yet"} · {feed.changed_run_count} runs changed
          </p>
          <table className="tf-table">
            <thead>
              <tr>
                <th>Source</th>
                <th>Last answer</th>
                <th>Age</th>
                <th>Entities</th>
                <th>Match</th>
                <th>Errors</th>
              </tr>
            </thead>
            <tbody>
              {feed.sources.map((source) => (
                <tr key={source.source}>
                  <td className="tf-wrap">{source.source}</td>
                  <td>{source.last_success ? new Date(source.last_success).toLocaleTimeString() : "none"}</td>
                  <td>{ageText(source.age_s)}</td>
                  <td>{source.entity_count}</td>
                  <td>{source.match_rate != null ? `${Math.round(source.match_rate * 100)}%` : ""}</td>
                  <td className="tf-wrap">{source.consecutive_failures ? `${source.consecutive_failures}: ${source.last_error ?? ""}` : ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      ))}
    </div>
  );
}

// --- Credits ---------------------------------------------------------------------------

function CreditsTab({ host }: { host: TransitFeedsHost }) {
  const credited = host.feeds.filter((feed) => feed.origin);
  return (
    <div className="tf-pad tf-stack">
      <section>
        <h3>Feed catalogue</h3>
        <p className="hint">The catalogue of transit feeds is built from these sources.</p>
        <table className="tf-table">
          <thead>
            <tr>
              <th>Source</th>
              <th>Licence of the data</th>
              <th>What NetWeevil uses</th>
            </tr>
          </thead>
          <tbody>
            {CATALOGUE_NOTICES.map((notice) => (
              <tr key={notice.source}>
                <td>
                  {notice.source}
                  {notice.urls.map((url) => (
                    <div key={url}>
                      <a href={url} target="_blank" rel="noreferrer noopener">
                        {url.replace(/^https:\/\//, "")}
                      </a>
                    </div>
                  ))}
                </td>
                <td>{notice.licenseUrl ? <a href={notice.licenseUrl} target="_blank" rel="noreferrer noopener">{notice.license}</a> : notice.license}</td>
                <td>{notice.uses}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {CATALOGUE_NOTICE_TEXT.map((text) => (
          <p key={text} className="tf-para">
            {text}
          </p>
        ))}
      </section>
      <section>
        <h3>Feeds in this workspace</h3>
        {credited.length === 0 && <p className="hint">No feed from the catalogue yet.</p>}
        <ul className="tf-plain">
          {credited.map((feed) => (
            <li key={feed.feed_id}>
              <strong>{feed.feed_id}</strong>: {feed.origin?.attribution ?? feed.origin?.catalog_id} ({feed.origin?.license === "unknown" ? "licence unknown" : feed.origin?.license})
            </li>
          ))}
        </ul>
      </section>
    </div>
  );
}
