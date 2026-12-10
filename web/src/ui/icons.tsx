/**
 * The app's icons, in the style of the console's set: one 16 px grid,
 * 1.5 px stroke, `currentColor`. Icon-only buttons carry their own
 * `aria-label`; the SVGs are hidden from assistive technology.
 */

const PATHS = {
  close: "M4 4l8 8M12 4l-8 8",
  swap: "M3 5.5h9.5M10 3l2.5 2.5L10 8M13 10.5H3.5M6 8l-2.5 2.5L6 13",
  "chevron-left": "M10 3.5L5.5 8l4.5 4.5",
  "chevron-right": "M6 3.5L10.5 8 6 12.5",
  "chevron-up": "M3.5 10L8 5.5l4.5 4.5",
  "chevron-down": "M3.5 6L8 10.5 12.5 6",
  check: "M3.5 8.5l3 3 6-7",
  search: "M12 7A5 5 0 112 7a5 5 0 0110 0zM10.6 10.6L14 14",
  plus: "M8 3v10M3 8h10",
  minus: "M3 8h10",
  download: "M8 2.5v8M4.5 7.5L8 11l3.5-3.5M3 13.5h10",
  upload: "M8 11V3M4.5 6L8 2.5 11.5 6M3 13.5h10",
  trash: "M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.5 8.5h6l.5-8.5M6.8 7v4M9.2 7v4",
  play: "M5 3.5v9l7.5-4.5z",
  pause: "M5.5 3.5v9M10.5 3.5v9",
  stop: "M4.5 4.5h7v7h-7z",
  settings: "M2.5 5h6M12 5h1.5M2.5 11h1.5M7.5 11h6M10.2 3.2v3.6M5.8 9.2v3.6",
  layers: "M8 2.5l5.5 3-5.5 3-5.5-3zM2.5 8.5l5.5 3 5.5-3M2.5 11.5l5.5 3 5.5-3",
  fit: "M2.5 6V3.5a1 1 0 011-1H6M10 2.5h2.5a1 1 0 011 1V6M13.5 10v2.5a1 1 0 01-1 1H10M6 13.5H3.5a1 1 0 01-1-1V10",
  area: "M2.5 2.5h3M8 2.5h3M13.5 2.5v3M13.5 8v3M13.5 13.5h-3M8 13.5H5M2.5 13.5v-3M2.5 8V5",
  jobs: "M2.5 4h1M6 4h7.5M2.5 8h1M6 8h7.5M2.5 12h1M6 12h7.5",
  panel: "M2.5 3.5h11v9h-11zM6.5 3.5v9",
  alert: "M8 2.5l6 10.5H2zM8 6.5v3M8 11.3v.2",
  info: "M14 8A6 6 0 112 8a6 6 0 0112 0zM8 7.2v3.6M8 5v.3",
  file: "M4 2.5h5l3 3v8H4zM9 2.5v3h3",
  copy: "M5.5 5.5h7v8h-7zM3.5 10.5v-8h7",
  pin: "M8 14s4.5-4.2 4.5-7.5a4.5 4.5 0 10-9 0C3.5 9.8 8 14 8 14zM8 8a1.5 1.5 0 100-3 1.5 1.5 0 000 3z",
  link: "M6.8 9.2a2.5 2.5 0 003.5 0l2-2a2.5 2.5 0 00-3.5-3.5l-.8.8M9.2 6.8a2.5 2.5 0 00-3.5 0l-2 2a2.5 2.5 0 003.5 3.5l.8-.8",
  tool: "M3 12.5c2.5 0 2.5-9 5-9s2.5 9 5 9M3 12.5h.01M13 12.5h.01",
  expand: "M9.5 2.5h4v4M13.5 2.5L9 7M6.5 13.5h-4v-4M2.5 13.5L7 9",
  code: "M5.5 4.5L2 8l3.5 3.5M10.5 4.5L14 8l-3.5 3.5",
  refresh: "M13 8a5 5 0 11-1.5-3.5M13 2.5v3h-3",
} as const;

export type IconName = keyof typeof PATHS;

export function Icon({ name, size = 16 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth={1.5} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} />
    </svg>
  );
}
