// Colour theme of the console and the basemap tone that follows from it.
//
// The choice ("system", "light" or "dark") is kept in the store. The resolved
// theme is written to `<html data-theme>`, which selects the token values in
// styles.css. A copy of the choice under THEME_KEY lets the inline script in
// index.html set the attribute before the first paint.

import { useEffect, useSyncExternalStore } from "react";
import { setMapTone, type Tone } from "../geo/tone";
import { getState, setState, useStore, type Basemap, type ThemeChoice } from "./store";

export const THEME_KEY = "netweevil-theme";

const darkQuery = typeof window !== "undefined" && typeof window.matchMedia === "function" ? window.matchMedia("(prefers-color-scheme: dark)") : null;

function subscribeSystem(listener: () => void) {
  darkQuery?.addEventListener("change", listener);
  return () => darkQuery?.removeEventListener("change", listener);
}

function systemTheme(): Tone {
  return darkQuery?.matches ? "dark" : "light";
}

export function resolveTheme(choice: ThemeChoice, system: Tone): Tone {
  return choice === "system" ? system : choice;
}

/** The basemap that is drawn: "auto" follows the theme. */
export function effectiveBasemap(basemap: Basemap, theme: Tone): Exclude<Basemap, "auto"> {
  if (basemap === "auto") return theme === "dark" ? "dark" : "positron";
  return basemap;
}

export function basemapTone(basemap: Basemap, theme: Tone): Tone {
  return effectiveBasemap(basemap, theme) === "dark" ? "dark" : "light";
}

/** The resolved theme, following the store choice and the system setting. */
export function useTheme(): Tone {
  const choice = useStore((s) => s.theme);
  const system = useSyncExternalStore(subscribeSystem, systemTheme, () => "light" as Tone);
  return resolveTheme(choice, system);
}

/**
 * Applies the theme to the document and keeps the map tone in step with the
 * basemap. Call once, from the app root. `onToneChange` runs after the tone
 * changed, so drawn results can be recoloured.
 */
export function useThemeSync(onToneChange: () => void): Tone {
  const theme = useTheme();
  const choice = useStore((s) => s.theme);
  const basemap = useStore((s) => s.basemap);
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try {
      localStorage.setItem(THEME_KEY, choice);
    } catch {
      // Storage may be unavailable; the theme still applies for this visit.
    }
  }, [theme, choice]);
  const tone = basemapTone(basemap, theme);
  useEffect(() => {
    setMapTone(tone);
    if (getState().mapTone !== tone) {
      setState({ mapTone: tone });
      onToneChange();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tone]);
  return theme;
}
