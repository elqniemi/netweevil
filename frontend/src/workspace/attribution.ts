// The Attribution Information of the license (LICENSE, Exhibit B). Section 14
// of the Common Public Attribution License asks a graphical user interface
// that is built on NetWeevil to show it. The web console and the browser app
// show it in the attribution of the map.

export const ATTRIBUTION = {
  phrase: "Powered by NetWeevil",
  copyright: "Copyright (c) 2026 Elmeri Niemi",
  url: "https://github.com/elqniemi/netweevil",
  /** The logo in the `public` folder of each app: a copy of `docs/assets/brand/logo.svg`. */
  logo: "netweevil-logo.svg",
} as const;

/**
 * The attribution as HTML for the attribution control of the map. `base` is
 * the address of the static files of the app, with a slash at its end.
 */
export function attributionHtml(base: string): string {
  const logo = `<img class="nw-attribution-logo" src="${base}${ATTRIBUTION.logo}" alt="" width="14" height="14">`;
  return `<a href="${ATTRIBUTION.url}" target="_blank" rel="noreferrer">${logo}${ATTRIBUTION.phrase}</a> · ${ATTRIBUTION.copyright}`;
}
