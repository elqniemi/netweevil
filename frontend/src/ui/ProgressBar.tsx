/** The progress bar of running analyses and jobs, with the line under it and Cancel. */

import { useEffect, useState } from "react";
import type { RunProgressState } from "../state/store";
import { fmtDuration, fmtNumber } from "./format";

/**
 * A bar that fills when the share is known and slides when it is not.
 * `percent` is 0..100 or null.
 */
export function ProgressBar({ label, percent, text, className }: { label: string; percent: number | null; text?: string; className?: string }) {
  const share = percent === null || !Number.isFinite(percent) ? null : Math.max(0, Math.min(100, percent));
  return (
    <div
      className={`progress${share === null ? " is-indeterminate" : ""}${className ? ` ${className}` : ""}`}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={share === null ? undefined : Math.round(share)}
      aria-valuetext={text}
    >
      <div className="progress-bar" style={share === null ? undefined : { width: `${share}%` }} />
    </div>
  );
}

/** The parts of the line under the bar: stage, count, share and elapsed time. */
export function progressParts(progress: Pick<RunProgressState, "label" | "stage" | "message" | "done" | "total" | "percent" | "cancelling">, elapsedS: number): string[] {
  const parts: string[] = [];
  if (progress.cancelling) parts.push("Cancelling");
  else {
    const stage = progress.message || progress.stage || progress.label;
    parts.push(stage ? stage.charAt(0).toUpperCase() + stage.slice(1) : "Running");
  }
  if (progress.total > 0) parts.push(`${fmtNumber(progress.done)} of ${fmtNumber(progress.total)}`);
  if (progress.percent !== null) parts.push(`${progress.percent < 10 && progress.percent > 0 ? progress.percent.toFixed(1) : Math.round(progress.percent)} %`);
  parts.push(fmtDuration(Math.max(0, elapsedS)));
  return parts;
}

/** The time now, again every `everyMs` while the component is shown. */
export function useNow(everyMs = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), everyMs);
    return () => clearInterval(timer);
  }, [everyMs]);
  return now;
}

/** False until `delayMs` after the component is first shown. */
function useShownAfter(delayMs: number): boolean {
  const [shown, setShown] = useState(delayMs <= 0);
  useEffect(() => {
    if (shown) return;
    const timer = setTimeout(() => setShown(true), delayMs);
    return () => clearTimeout(timer);
  }, [delayMs, shown]);
  return shown;
}

/**
 * Progress of the running analysis: the bar, what runs, how far, for how
 * long, and Cancel. It appears only after `delayMs`, so a quick request
 * (a route while dragging a marker) does not make the panel jump.
 */
export function RunProgress({ progress, onCancel, delayMs = 400 }: { progress: RunProgressState; onCancel?: () => void; delayMs?: number }) {
  const shown = useShownAfter(delayMs);
  const now = useNow();
  if (!shown) return null;
  const elapsedS = (now - progress.startedAt) / 1000;
  const parts = progressParts(progress, elapsedS);
  const text = parts.join(", ");
  return (
    <div className="run-progress">
      <ProgressBar label={progress.label || "Analysis"} percent={progress.percent} text={text} />
      <div className="run-progress-line">
        {/* Not a live region: the elapsed time changes every second. The bar's value text carries the same line. */}
        <span className="run-progress-text">
          {parts.map((part, index) => (
            <span key={index}>{part}</span>
          ))}
        </span>
        {onCancel && (
          <button type="button" className="btn btn-small" onClick={onCancel} disabled={progress.cancelling}>
            Cancel
          </button>
        )}
      </div>
    </div>
  );
}
