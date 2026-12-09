// Whether the basemap under the data is light or dark. Map data colours
// follow the basemap, not the colour theme of the panels: a dark basemap
// needs lighter categorical hues and ramps that run from dark to bright.
//
// Kept in a module variable so the pure styling functions (features,
// network, cells) can read it without depending on the store.

export type Tone = "light" | "dark";

let tone: Tone = "light";

export function getMapTone(): Tone {
  return tone;
}

export function setMapTone(next: Tone) {
  tone = next;
}
