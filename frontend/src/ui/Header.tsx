import { Brand, FindTool } from "../workspace/Navigation";
import { useRef, useState } from "react";
import type { ServiceInfo } from "../api/types";
import { BASEMAP_LABELS, BASEMAP_TITLES } from "../map/basemaps";
import { setState, useStore, type Basemap, type ThemeChoice } from "../state/store";
import { useTheme } from "../state/theme";
import { fmtNumber } from "./format";
import { Icon } from "./icons";
import { Menu, useDismiss } from "./Menu";
import { PlaceSearch } from "./PlaceSearch";

const THEME_LABELS: Record<ThemeChoice, string> = { system: "Match system", light: "Light", dark: "Dark" };

interface Props {
  onSearch: () => void;
  service: ServiceInfo | null;
  error: string | null;
  loading: boolean;
  /** API is up but no dataset is loaded yet. */
  setupNeeded?: boolean;
}

export function Header({ onSearch, service, error, loading, setupNeeded }: Props) {
  const apiBase = useStore((s) => s.apiBase);
  const basemap = useStore((s) => s.basemap);
  const [editingBase, setEditingBase] = useState(false);
  const [draftBase, setDraftBase] = useState(apiBase);
  const [showInfo, setShowInfo] = useState(false);
  const theme = useStore((s) => s.theme);
  const resolved = useTheme();
  const infoRef = useRef<HTMLDivElement | null>(null);
  useDismiss(infoRef, showInfo, () => setShowInfo(false));

  // A working connection shows only the dataset name, which opens its
  // details; the other states need attention and say so.
  const status = loading ? "connecting" : setupNeeded ? "setup" : error ? "offline" : "online";
  const label = status === "online" && service ? service.dataset.dataset_id : status === "offline" ? "Cannot reach the API" : status === "setup" ? "No dataset loaded" : "Connecting…";

  return (
    <header className="header">
      <Brand />
      <div ref={infoRef}>
        <button
          type="button"
          className={`status status-${status}`}
          onClick={() => (status === "setup" ? setState({ setupOpen: true }) : setShowInfo((v) => !v))}
          title={status === "setup" ? "Open Setup" : status === "online" ? "Dataset details" : "Connection details"}
          aria-expanded={status === "setup" ? undefined : showInfo}
        >
          <span className="status-label">{label}</span>
          {status === "setup" && <span className="status-action">Open Setup</span>}
          {status !== "setup" && status !== "connecting" && <Icon name="chevron-down" size={12} />}
        </button>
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
      </div>
      <FindTool onClick={onSearch} />
      <PlaceSearch service={service} />
      <div className="header-spacer" />
      <div className="header-controls">
        <Menu
          label={`Basemap: ${BASEMAP_LABELS[basemap]}`}
          title={BASEMAP_TITLES[basemap]}
          align="right"
          selected={basemap}
          items={(Object.keys(BASEMAP_LABELS) as Basemap[]).map((id) => ({
            id, label: BASEMAP_LABELS[id], onSelect: () => setState({ basemap: id }),
          }))}
        >
          Map <Icon name="chevron-down" size={12} />
        </Menu>
        <Menu
          buttonClass="icon-btn"
          label={`Theme: ${THEME_LABELS[theme]}`}
          title="Theme"
          align="right"
          selected={theme}
          items={(Object.keys(THEME_LABELS) as ThemeChoice[]).map((id) => ({ id, label: THEME_LABELS[id], onSelect: () => setState({ theme: id }) }))}
        >
          <Icon name={theme === "system" ? "system" : resolved === "dark" ? "moon" : "sun"} size={16} />
        </Menu>
      </div>
    </header>
  );
}
