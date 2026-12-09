import { useState } from "react";
import type { ServiceInfo } from "../api/types";
import { BASEMAP_LABELS } from "../map/basemaps";
import { setState, useStore, type Basemap } from "../state/store";
import { fmtNumber } from "./format";
import { PlaceSearch } from "./PlaceSearch";

interface Props {
  service: ServiceInfo | null;
  error: string | null;
  loading: boolean;
  /** API is up but no dataset is loaded yet. */
  setupNeeded?: boolean;
}

export function Header({ service, error, loading, setupNeeded }: Props) {
  const apiBase = useStore((s) => s.apiBase);
  const basemap = useStore((s) => s.basemap);
  const [editingBase, setEditingBase] = useState(false);
  const [draftBase, setDraftBase] = useState(apiBase);
  const [showInfo, setShowInfo] = useState(false);

  // A working connection shows only the dataset name, which opens its
  // details; the other states need attention and say so.
  const status = loading ? "connecting" : setupNeeded ? "setup" : error ? "offline" : "online";
  const label = status === "online" && service ? service.dataset.dataset_id : status === "offline" ? "Cannot reach the API" : status === "setup" ? "No dataset loaded" : "Connecting…";

  return (
    <header className="header">
      <div className="brand">NetWeevil</div>
      <button
        type="button"
        className={`status status-${status}`}
        onClick={() => (status === "setup" ? setState({ setupOpen: true }) : setShowInfo((v) => !v))}
        title={status === "setup" ? "Open Setup" : status === "online" ? "Dataset details" : "Connection details"}
        aria-expanded={status === "setup" ? undefined : showInfo}
      >
        {label}
        {status === "setup" && <span className="status-action">Open Setup</span>}
      </button>
      <PlaceSearch service={service} />
      <div className="header-spacer" />
      <div className="segmented" role="group" aria-label="Basemap">
        {(Object.keys(BASEMAP_LABELS) as Basemap[]).map((id) => (
          <button key={id} type="button" className={basemap === id ? "is-active" : ""} aria-pressed={basemap === id} onClick={() => setState({ basemap: id })}>
            {BASEMAP_LABELS[id]}
          </button>
        ))}
      </div>
      {showInfo && (
        <div className="popover service-popover">
          {error && <p className="error-text">{error}</p>}
          <div className="api-base">
            <span className="muted">API address</span>
            {editingBase ? (
              <form
                className="api-base-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  setState({ apiBase: draftBase.trim() });
                  setEditingBase(false);
                }}
              >
                <input type="text" value={draftBase} onChange={(e) => setDraftBase(e.target.value)} placeholder="Same as this page" aria-label="API address" autoFocus />
                <button type="submit" className="btn btn-small">
                  Use
                </button>
              </form>
            ) : (
              <>
                <span>{apiBase ? <code>{apiBase}</code> : "Same as this page"}</span>
                <button
                  type="button"
                  className="btn btn-ghost btn-small"
                  onClick={() => {
                    setDraftBase(apiBase);
                    setEditingBase(true);
                  }}
                >
                  Change
                </button>
              </>
            )}
          </div>
          {service && (
            <dl className="kv">
              <dt>Dataset</dt>
              <dd>
                <code>{service.dataset.dataset_id}</code>
              </dd>
              <dt>Source</dt>
              <dd>
                <code>{service.dataset.source_path}</code>
              </dd>
              <dt>Nodes / edges / turns</dt>
              <dd>
                {fmtNumber(service.dataset.node_count ?? 0)} / {fmtNumber(service.dataset.edge_count ?? 0)} / {fmtNumber(service.dataset.turn_count ?? 0)}
              </dd>
              <dt>Components</dt>
              <dd>
                {fmtNumber(service.dataset.connected_components?.component_count ?? 0)} (largest {fmtNumber(service.dataset.connected_components?.largest_component_node_count ?? 0)} nodes)
              </dd>
              <dt>Engine</dt>
              <dd>
                {service.engine.route_engine} / {service.engine.batch_engine}
                <br />
                {service.engine.acceleration}
              </dd>
              <dt>Profiles</dt>
              <dd>
                {service.loaded_profiles.map((p) => (
                  <div key={p.profile_id}>
                    {p.profile_id} <span className="muted">({p.mode})</span>
                  </div>
                ))}
              </dd>
              <dt>Transit feeds</dt>
              <dd>
                {service.loaded_transit_feeds.length === 0 && <span className="muted">None</span>}
                {service.loaded_transit_feeds.map((f) => (
                  <div key={f.feed_id}>
                    {f.feed_id} <span className="muted">({fmtNumber(f.stop_count)} stops, {fmtNumber(f.trip_count)} trips, {f.agency_timezone})</span>
                  </div>
                ))}
              </dd>
              <dt>Analyses</dt>
              <dd className="muted">{service.capabilities.analyses.join(", ")}</dd>
            </dl>
          )}
        </div>
      )}
    </header>
  );
}
