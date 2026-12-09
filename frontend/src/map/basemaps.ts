import type { StyleSpecification } from "maplibre-gl";
import type { Basemap } from "../state/store";

// Key-free basemaps. The light and dark styles are vector styles from
// OpenFreeMap; OSM is the standard raster tile layer.
const GLYPHS = "https://tiles.openfreemap.org/fonts/{fontstack}/{range}.pbf";

export function basemapStyle(basemap: Exclude<Basemap, "auto">): string | StyleSpecification {
  switch (basemap) {
    case "positron":
      return "https://tiles.openfreemap.org/styles/positron";
    case "dark":
      return "https://tiles.openfreemap.org/styles/dark";
    case "osm":
      return rasterStyle(["https://tile.openstreetmap.org/{z}/{x}/{y}.png"], "© OpenStreetMap contributors");
  }
}

function rasterStyle(tiles: string[], attribution: string): StyleSpecification {
  return {
    version: 8,
    // Marker and stop labels are drawn by the console on top of the raster tiles.
    glyphs: GLYPHS,
    sources: { base: { type: "raster", tiles, tileSize: 256, attribution, maxzoom: 19 } },
    layers: [{ id: "base", type: "raster", source: "base" }],
  };
}

/** Header labels. "Auto" is the light basemap in the light theme and the dark one in the dark theme. */
export const BASEMAP_LABELS: Record<Basemap, string> = {
  auto: "Auto",
  positron: "Light",
  dark: "Dark",
  osm: "OSM",
};

export const BASEMAP_TITLES: Record<Basemap, string> = {
  auto: "Light or dark basemap, following the theme",
  positron: "Light basemap (OpenFreeMap Positron)",
  dark: "Dark basemap (OpenFreeMap Dark)",
  osm: "OpenStreetMap standard tiles",
};
