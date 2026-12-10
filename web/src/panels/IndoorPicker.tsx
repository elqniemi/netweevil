/** Site and level of the indoor analyses; the chosen level is drawn on the map. */

import { useEffect, useState } from "react";
import { PALETTE, extractFeatures } from "../geo/features";
import { engine } from "../state/engine";
import { messageOf } from "../state/extras";
import { getForm, setForm, setState, useStore, type ToolId } from "../state/store";
import { INDOOR_LEVEL_KEY, INDOOR_SITE_KEY } from "../tools/registry";

interface SiteSummary {
  site_id: string;
  label: string;
  levels: string[];
  bbox: [number, number, number, number];
}

const INDOOR_TOOLS: ToolId[] = ["indoor_route", "door_to_door"];

function featureColor(type: string): string {
  switch (type) {
    case "barrier":
      return PALETTE.ink;
    case "portal":
      return PALETTE.ochre;
    case "vertical":
      return PALETTE.violet;
    case "poi":
      return PALETTE.blue;
    case "entrance":
      return PALETTE.green;
    default:
      return PALETTE.grey;
  }
}

function setAll(key: string, value: unknown) {
  for (const tool of INDOOR_TOOLS) setForm(tool, key, value);
}

export function IndoorPicker({ tool }: { tool: ToolId }) {
  const form = useStore((s) => s.form[tool]);
  const stored = useStore((s) => s.indoorSites);
  const [sites, setSites] = useState<SiteSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const siteId = typeof form?.[INDOOR_SITE_KEY] === "string" ? (form[INDOOR_SITE_KEY] as string) : "";
  const level = typeof form?.[INDOOR_LEVEL_KEY] === "string" ? (form[INDOOR_LEVEL_KEY] as string) : "";
  const site = sites?.find((entry) => entry.site_id === siteId) ?? null;

  const choose = (next: SiteSummary, fit = true) => {
    setAll(INDOOR_SITE_KEY, next.site_id);
    setAll(INDOOR_LEVEL_KEY, next.levels[0] ?? "");
    if (fit) setState((prev) => ({ fitBounds: { bbox: next.bbox, n: (prev.fitBounds?.n ?? 0) + 1 } }));
  };

  useEffect(() => {
    let cancelled = false;
    engine()
      .call<SiteSummary[]>("GET", "/v1/indoor/sites")
      .then((reply) => {
        if (cancelled) return;
        setSites(reply.data);
        const current = getForm(tool)[INDOOR_SITE_KEY];
        if (reply.data.length && !reply.data.some((entry) => entry.site_id === current)) choose(reply.data[0]);
      })
      .catch((failure) => !cancelled && setError(messageOf(failure)));
    return () => {
      cancelled = true;
    };
    // The list is read again when a site is imported or deleted.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stored.join(",")]);

  useEffect(() => {
    if (!siteId || !level) return;
    let cancelled = false;
    engine()
      .call("GET", `/v1/indoor/sites/${encodeURIComponent(siteId)}/geojson?level=${encodeURIComponent(level)}`)
      .then((reply) => {
        if (cancelled) return;
        const features = extractFeatures(reply.data);
        for (const feature of features.features) {
          const type = String(feature.properties.feature_type ?? "");
          feature.properties._color = featureColor(type);
          feature.properties._radius = type === "entrance" ? 6 : 3;
        }
        setState({ reference: features });
        setError(null);
      })
      .catch((failure) => !cancelled && setError(messageOf(failure)));
    return () => {
      cancelled = true;
      setState({ reference: null });
    };
  }, [siteId, level]);

  if (error && !sites) return <p className="note">{error}</p>;
  if (!sites) return null;
  if (!sites.length) return <p className="note">No indoor site is stored. Import one under Data, in Indoor sites.</p>;
  return (
    <div className="fields">
      <label className="field">
        <span>Site</span>
        <select
          value={siteId}
          onChange={(event) => {
            const next = sites.find((entry) => entry.site_id === event.target.value);
            if (next) choose(next);
          }}
        >
          {sites.map((entry) => (
            <option key={entry.site_id} value={entry.site_id}>
              {entry.label || entry.site_id}
            </option>
          ))}
        </select>
      </label>
      {site && (
        <label className="field">
          <span>Level</span>
          <select value={level} onChange={(event) => setAll(INDOOR_LEVEL_KEY, event.target.value)}>
            {site.levels.map((entry) => (
              <option key={entry} value={entry}>
                {entry}
              </option>
            ))}
          </select>
        </label>
      )}
      {error && <p className="hint hint-error field-wide">{error}</p>}
    </div>
  );
}
