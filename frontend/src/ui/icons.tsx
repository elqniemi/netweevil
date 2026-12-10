/**
 * The console's icons: one 16 px grid, 1.5 px stroke, `currentColor`.
 * Icon-only buttons carry their own `aria-label`; the SVGs are hidden from
 * assistive technology. Add an icon only when a control has no room for a
 * word or when the mark is a convention (close, search, chevrons).
 */

export type IconName =
  | "close"
  | "swap"
  | "chevron-left"
  | "chevron-right"
  | "chevron-up"
  | "chevron-down"
  | "check"
  | "search"
  | "download"
  | "fit"
  | "sun"
  | "moon"
  | "system"
  | "plus"
  | "upload"
  | "settings"
  | "copy"
  | "pin"
  | "area"
  | "expand";

const PATHS: Record<IconName, string> = {
  close: "M4 4l8 8M12 4l-8 8",
  swap: "M3 5.5h9.5M10 3l2.5 2.5L10 8M13 10.5H3.5M6 8l-2.5 2.5L6 13",
  "chevron-left": "M10 3.5L5.5 8l4.5 4.5",
  "chevron-right": "M6 3.5L10.5 8 6 12.5",
  "chevron-up": "M3.5 10L8 5.5l4.5 4.5",
  "chevron-down": "M3.5 6L8 10.5 12.5 6",
  check: "M3.5 8.5l3 3 6-7",
  search: "M7 12a5 5 0 1 0 0-10 5 5 0 0 0 0 10zM10.7 10.7l3.3 3.3",
  download: "M8 2.5v8M4.8 7.5L8 10.7l3.2-3.2M3 13.5h10",
  // Four corners: zoom the map to the extent of the result.
  fit: "M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10",
  sun: "M8 5.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 0 0 0-5.6zM8 1.5v1.3M8 13.2v1.3M1.5 8h1.3M13.2 8h1.3M3.4 3.4l.9.9M11.7 11.7l.9.9M3.4 12.6l.9-.9M11.7 4.3l.9-.9",
  moon: "M13.5 9.6A5.8 5.8 0 0 1 6.4 2.5a5.8 5.8 0 1 0 7.1 7.1z",
  system: "M2.5 3.5h11v7h-11zM6 13.5h4M8 10.5v3",
  plus: "M8 3v10M3 8h10",
  upload: "M8 11V3M4.8 6L8 2.8 11.2 6M3 13.5h10",
  // Two sliders: further settings of a table row.
  settings: "M2.5 5h6M12 5h1.5M2.5 11h1.5M7.5 11h6M10.2 3.2v3.6M5.8 9.2v3.6",
  copy: "M5.5 5.5h7v8h-7zM3.5 10.5v-8h7",
  pin: "M8 14s4.5-4.2 4.5-7.5a4.5 4.5 0 1 0-9 0C3.5 9.8 8 14 8 14zM8 8a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3z",
  // A dashed outline: an area drawn on the map.
  area: "M2.5 2.5h3M8 2.5h3M13.5 2.5v3M13.5 8v3M13.5 13.5h-3M8 13.5H5M2.5 13.5v-3M2.5 8V5",
  // Arrows to two corners: widen a form over the map.
  expand: "M9.5 2.5h4v4M13.5 2.5L9 7M6.5 13.5h-4v-4M2.5 13.5L7 9",
};

export function Icon({ name, size = 14 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth={1.5} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} />
    </svg>
  );
}
