/**
 * The console's icons: one 16 px grid, 1.5 px stroke, `currentColor`.
 * Icon-only buttons carry their own `aria-label`; the SVGs are hidden from
 * assistive technology.
 */

type IconName = "close" | "swap" | "chevron-left" | "chevron-right" | "chevron-up" | "chevron-down" | "check";

const PATHS: Record<IconName, string> = {
  close: "M4 4l8 8M12 4l-8 8",
  swap: "M3 5.5h9.5M10 3l2.5 2.5L10 8M13 10.5H3.5M6 8l-2.5 2.5L6 13",
  "chevron-left": "M10 3.5L5.5 8l4.5 4.5",
  "chevron-right": "M6 3.5L10.5 8 6 12.5",
  "chevron-up": "M3.5 10L8 5.5l4.5 4.5",
  "chevron-down": "M3.5 6L8 10.5 12.5 6",
  check: "M3.5 8.5l3 3 6-7",
};

export function Icon({ name, size = 14 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth={1.5} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} />
    </svg>
  );
}
