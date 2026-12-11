// The 3D switch over the map and the panel of the 3D view. Controls and
// wording are those of the console's map toolbar (frontend/src/ui/MapTools.tsx).

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { elevatedData } from "../geo/elevation";
import { PALETTE, extractFeatures, featureBounds, styleFeatures, type FeatureCollection } from "../geo/features";
import type { ThreeDView } from "../map/threeD";
import { DEFAULT_MAP_STYLE, setMapStyle, setRouteEnd, setState, useStore, type MapStyle, type RouteInput } from "../state/store";
import { Icon } from "./icons";

const MAX_REFERENCE_BYTES = 50 * 1024 * 1024;

/** The features of a GeoJSON file, coloured as a reference layer. */
export function referenceFeatures(name: string, text: string): FeatureCollection {
  const data: unknown = JSON.parse(text);
  if (!data || typeof data !== "object" || !["FeatureCollection", "Feature"].includes(String((data as { type?: string }).type))) throw new Error(`${name} must contain GeoJSON features.`);
  const features = styleFeatures(extractFeatures(data), { tool: "network" });
  if (!features.features.length) throw new Error(`${name} has no supported geometries.`);
  for (const feature of features.features) {
    Object.assign(feature.properties, { _reference: true, overlay: name, _color: name.toLowerCase().includes("exit") ? PALETTE.green : PALETTE.violet, _radius: 5, _fill: 0.35 });
  }
  return features;
}

export function MapTools({ error, drawn }: ThreeDView) {
  const style = useStore((s) => s.mapStyle);
  const [open, setOpen] = useState(false);
  const { view3d } = style;
  return (
    <>
      <div className="map-tools">
        <div className="map-tool-row" role="toolbar" aria-label="Map">
          {view3d && (
            <button type="button" className={`map-tool-btn${open ? " is-active" : ""}`} aria-expanded={open} title="Layer style" onClick={() => setOpen((value) => !value)}>
              Style
            </button>
          )}
          <button
            type="button"
            className={`map-tool-btn${view3d ? " is-active" : ""}`}
            aria-pressed={view3d}
            title="Render paths and points at their source elevations"
            onClick={() => {
              setMapStyle({ view3d: !view3d });
              setOpen(!view3d && window.innerWidth >= 860);
            }}
          >
            3D
          </button>
        </div>
        {view3d && open && <StylePanel style={style} drawn={drawn} onClose={() => setOpen(false)} />}
      </div>
      {view3d && error && (
        <div className="map-3d-error" role="alert">
          3D could not start. The flat map is still available. {error}
        </div>
      )}
    </>
  );
}

function StylePanel({ style, drawn, onClose }: { style: MapStyle; drawn: FeatureCollection; onClose: () => void }) {
  const terrain = useStore((s) => s.terrain);
  const layers = useStore((s) => s.referenceLayers);
  const [importError, setImportError] = useState<string | null>(null);
  const set = (patch: Partial<MapStyle>) => setMapStyle(patch);
  const elevations = useMemo(() => elevatedData(drawn, { verticalExaggeration: 1, altitudeSlice: false, minAltitude: 0, maxAltitude: 0 }), [drawn]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => event.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const importReferences = async (files: File[]) => {
    setImportError(null);
    try {
      const added = await Promise.all(
        files.map(async (file) => {
          if (file.size > MAX_REFERENCE_BYTES) throw new Error(`${file.name} exceeds the 50 MB overlay limit. Use the network explorer for full networks.`);
          return { name: file.name, features: referenceFeatures(file.name, await file.text()) };
        }),
      );
      setState((prev) => ({ referenceLayers: [...prev.referenceLayers.filter((old) => !added.some((layer) => layer.name === old.name)), ...added] }));
    } catch (failure) {
      setImportError(failure instanceof Error ? failure.message : String(failure));
    }
  };
  const fitReferences = () => {
    const bbox = featureBounds({ type: "FeatureCollection", features: layers.flatMap((layer) => layer.features.features) });
    if (bbox) setState((prev) => ({ fitBounds: { bbox, n: (prev.fitBounds?.n ?? 0) + 1 } }));
  };
  const { source, status } = terrain;
  return (
    <div className="style-panel" role="group" aria-label="3D view">
      <Section title="3D network and routes">
        <Check label="DEM terrain" checked={style.terrainEnabled} disabled={!style.terrainEnabled && !source} onChange={(terrainEnabled) => set({ terrainEnabled })} />
        {source && (
          <p className="style-note">
            {source.name} · {gridSize(source.resolutionM)} grid{source.verticalDatum ? ` · ${source.verticalDatum}` : ""}. Terrain uses the same exaggeration as the network. The overlay remains visible through terrain.
          </p>
        )}
        {status && (
          <p className="style-note" role="status">
            {status}
          </p>
        )}
        {style.terrainEnabled && terrain.error && (
          <p className="style-note" role="status">
            {terrain.error}
          </p>
        )}
        <Slider label="Exaggeration" value={style.verticalExaggeration} min={1} max={20} step={0.5} format={(v) => `${v}×`} onChange={(verticalExaggeration) => set({ verticalExaggeration })} />
        <Slider label="Tilt" value={style.pitch} min={0} max={80} step={1} format={(v) => `${v}°`} onChange={(pitch) => set({ pitch })} />
        <p className="style-note">Drag with the right mouse button, or with two fingers, to turn and tilt. The compass turns the map back to north.</p>
        <Check label="X-ray basemap for underground paths" checked={style.xray} onChange={(xray) => set({ xray })} />
        {style.xray && <Slider label="Basemap" value={style.basemapOpacity} min={0} max={1} step={0.05} format={(v) => `${Math.round(v * 100)}%`} onChange={(basemapOpacity) => set({ basemapOpacity })} />}
        <Check label="Colour by elevation" checked={style.elevationColor} onChange={(elevationColor) => set({ elevationColor })} />
        {style.elevationColor && elevations.min !== null && elevations.max !== null && (
          <div className="elevation-ramp">
            <span>{elevations.min.toFixed(1)} m</span>
            <i />
            <span>{elevations.max.toFixed(1)} m</span>
          </div>
        )}
        <Check label="Slice by source altitude" checked={style.altitudeSlice} onChange={(altitudeSlice) => set({ altitudeSlice })} />
        {style.altitudeSlice && (
          <>
            <div className="altitude-inputs">
              <NumberField label="Min m" value={style.minAltitude} onChange={(minAltitude) => minAltitude !== undefined && set({ minAltitude })} />
              <NumberField label="Max m" value={style.maxAltitude} onChange={(maxAltitude) => maxAltitude !== undefined && set({ maxAltitude })} />
            </div>
            {style.minAltitude > style.maxAltitude && (
              <p className="style-note" role="alert">
                Minimum must be below maximum. No paths match this slice.
              </p>
            )}
            <p className="style-note">Lines are clipped to the slice. Surfaces that intersect it are shown whole.</p>
          </>
        )}
        <p className="style-note">Heights are source metres, not floor numbers or depth below terrain. Below-datum paths stay visible. Exaggeration affects display only.</p>
        {source && <p className="style-note">Points and straight lines without a height of their own take the ground height of the imported file. Areas lie on the terrain while it is shown, and at 0 m otherwise.</p>}
        {elevations.unknown > 0 && <p className="style-note">{elevations.unknown.toLocaleString()} geometries have missing or incomplete elevation. Missing coordinates draw at 0 m and use grey in elevation colours.</p>}
      </Section>
      <Section title="Local reference layers">
        <label className="btn btn-small file-button">
          Load GeoJSON
          <input
            type="file"
            className="sr-only"
            accept=".geojson,.json,application/geo+json"
            multiple
            onChange={(event) => {
              void importReferences([...(event.target.files ?? [])]);
              event.target.value = "";
            }}
          />
        </label>
        <p className="style-note">Platforms, exits or other shapes with source heights, drawn in the 3D view. Layers are purple; files named "exit" are green.</p>
        {layers.map((layer) => (
          <div className="reference-layer" key={layer.name}>
            <span>
              {layer.name} · {layer.features.features.length.toLocaleString()}
            </span>
            <button type="button" className="icon-btn" aria-label={`Remove ${layer.name}`} onClick={() => setState((prev) => ({ referenceLayers: prev.referenceLayers.filter((entry) => entry.name !== layer.name) }))}>
              <Icon name="close" size={12} />
            </button>
          </div>
        ))}
        {layers.length > 0 && (
          <button type="button" className="btn btn-quiet btn-small" onClick={fitReferences}>
            Fit reference layers
          </button>
        )}
        {importError && (
          <p className="hint hint-error" role="alert">
            {importError}
          </p>
        )}
      </Section>
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" onClick={() => setMapStyle({ ...DEFAULT_MAP_STYLE, view3d: true })}>
          Reset
        </button>
      </div>
    </div>
  );
}

function gridSize(metres: number): string {
  return metres >= 10 ? `${Math.round(metres).toLocaleString()} m` : `${metres.toFixed(1)} m`;
}

/** Fixed altitudes of a route's ends, shown in 3D or when one is set: they choose between levels at one place. */
export function AltitudeFields({ route, index }: { route: RouteInput; index: number }) {
  const view3d = useStore((s) => s.mapStyle.view3d);
  if (!view3d && route.origin?.z === undefined && route.destination?.z === undefined) return null;
  return (
    <>
      <div className="altitude-inputs">
        {(["origin", "destination"] as const).map((end) => (
          <NumberField
            key={end}
            label={`${end === "origin" ? "A" : "B"} altitude m`}
            step={0.1}
            placeholder="auto snap"
            disabled={!route[end]}
            value={route[end]?.z}
            onChange={(z) => {
              const { z: _, ...point } = route[end]!;
              setRouteEnd(index, end, z === undefined ? point : { ...point, z });
            }}
          />
        ))}
      </div>
      <p className="hint">Moving a marker clears its fixed elevation.</p>
    </>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="style-section">
      <div className="style-section-title">{title}</div>
      {children}
    </div>
  );
}

function Check({ label, checked, disabled, onChange }: { label: string; checked: boolean; disabled?: boolean; onChange: (value: boolean) => void }) {
  return (
    <label className="check">
      <input type="checkbox" checked={checked} disabled={disabled} onChange={(event) => onChange(event.target.checked)} />
      <span>{label}</span>
    </label>
  );
}

function NumberField({ label, value, step = 1, placeholder, disabled, onChange }: { label: string; value: number | undefined; step?: number; placeholder?: string; disabled?: boolean; onChange: (value: number | undefined) => void }) {
  return (
    <label className="field">
      <span>{label}</span>
      <input type="number" step={step} placeholder={placeholder} disabled={disabled} value={value ?? ""} onChange={(event) => onChange(event.target.value === "" ? undefined : Number(event.target.value))} />
    </label>
  );
}

function Slider({ label, value, min, max, step, format, onChange }: { label: string; value: number; min: number; max: number; step: number; format: (value: number) => string; onChange: (value: number) => void }) {
  return (
    <label className="style-slider">
      <span>{label}</span>
      <input type="range" min={min} max={max} step={step} value={value} onChange={(event) => onChange(Number(event.target.value))} />
      <output>{format(value)}</output>
    </label>
  );
}
