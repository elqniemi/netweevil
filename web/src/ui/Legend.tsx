// What the colours of the shown result mean. It is derived from the drawn
// features, so it always matches the map, and it is absent when colour
// carries no meaning.

import { ramp, type FeatureCollection } from "../geo/features";
import type { NetworkLegend } from "../geo/network";
import { networkLegend } from "../state/run";
import { useStore, type ResultRecord } from "../state/store";
import { fieldLabel, fmtDistance, fmtDuration, fmtNumber } from "./format";

const RAMP_STOPS = [0, 0.25, 0.5, 0.75, 1];

function rampLegend(title: string, low: string, high: string): NetworkLegend {
  return { title, continuous: true, entries: RAMP_STOPS.map((stop, index) => ({ color: ramp(stop), label: index === 0 ? low : index === RAMP_STOPS.length - 1 ? high : "" })) };
}

function maxOf(collection: FeatureCollection, key: string): number {
  let max = 0;
  for (const feature of collection.features) {
    const value = feature.properties[key];
    if (typeof value === "number" && value > max) max = value;
  }
  return max;
}

/** The legend of a result, or null when its colours need no explaining. */
export function legendFor(result: ResultRecord | null, simulationEdges: FeatureCollection | null): NetworkLegend | null {
  if (simulationEdges?.features.length) {
    const key = simulationEdges.features.some((feature) => typeof feature.properties.traversals === "number") ? "traversals" : "mean_occupancy";
    return rampLegend(key === "traversals" ? "Vehicles per street" : "Mean occupancy", "0", fmtNumber(maxOf(simulationEdges, key)));
  }
  if (!result || result.error) return null;
  if (result.tool === "network") return networkLegend;
  const features = result.features.features;
  if (!features.length) return null;

  const first = features[0].properties;
  if (first._kind === "cells") {
    const key = typeof first._value_key === "string" ? first._value_key : null;
    if (!key) return null;
    const max = maxOf(result.features, key);
    return rampLegend(fieldLabel(key), "0", /_m$/.test(key) ? fmtDistance(max) : fmtNumber(max));
  }

  const bands = new Map<number, string>();
  let metric = "";
  for (const feature of features) {
    const limit = feature.properties.threshold_limit;
    if (typeof limit !== "number" || bands.has(limit)) continue;
    bands.set(limit, String(feature.properties._color ?? ""));
    metric ||= String(feature.properties.threshold_metric ?? "");
  }
  if (bands.size > 1) {
    const distance = /distance/.test(metric);
    return {
      title: distance ? "Reachable within" : "Reachable in",
      continuous: false,
      entries: [...bands.entries()].sort((a, b) => a[0] - b[0]).map(([limit, color]) => ({ color, label: distance ? fmtDistance(limit) : /time/.test(metric) ? fmtDuration(limit) : fmtNumber(limit) })),
    };
  }

  if (result.tool === "vrp") {
    const vehicles = new Map<number, string>();
    for (const feature of features) {
      const vehicle = feature.properties.vehicle;
      if (typeof vehicle === "number" && !vehicles.has(vehicle)) vehicles.set(vehicle, String(feature.properties._color ?? ""));
    }
    if (vehicles.size > 1) {
      return { title: "Vehicles", continuous: false, entries: [...vehicles.entries()].sort((a, b) => a[0] - b[0]).map(([vehicle, color]) => ({ color, label: `Vehicle ${vehicle}` })) };
    }
  }
  return null;
}

export function Legend() {
  const result = useStore((s) => s.result);
  const edges = useStore((s) => s.simulation.edges);
  // In 3D the results can be coloured by elevation; the panel of the 3D view shows that ramp.
  const byElevation = useStore((s) => s.mapStyle.view3d && s.mapStyle.elevationColor);
  const legend = legendFor(byElevation ? null : result, edges);
  if (!legend || !legend.entries.length) return null;
  const labelled = legend.entries.filter((entry) => entry.label);
  return (
    <div className="legend" role="group" aria-label={`Map legend: ${legend.title}`}>
      <div className="legend-title">{legend.title}</div>
      {legend.continuous ? (
        <>
          <div className="legend-ramp" style={{ background: `linear-gradient(to right, ${legend.entries.map((entry) => entry.color).join(", ")})` }} />
          <div className="legend-ends">
            <span>{labelled[0]?.label}</span>
            <span>{labelled[labelled.length - 1]?.label}</span>
          </div>
        </>
      ) : (
        <ul className="legend-list">
          {legend.entries.slice(0, 12).map((entry) => (
            <li key={entry.label}>
              <span className="swatch" style={{ background: entry.color }} />
              {entry.label}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
