import { useState } from "react";
import { readPoints } from "./coordinates";

type Point = { lon: number; lat: number; z?: number; id?: string; weight?: number };

/** A single-point slot replaces its previous value. Sets append the pasted rows. */
export function PointEntry({ multiple, add, hasViewport, getBounds }: {
  multiple: boolean;
  add: (points: Point[]) => void;
  hasViewport: boolean;
  getBounds: () => number[] | null;
}) {
  const [count, setCount] = useState(20);
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  const submit = () => {
    try {
      const points = readPoints(text);
      if (!multiple && points.length !== 1) throw new Error("This field takes one point.");
      add(points);
      setError("");
      setText("");
    } catch (cause) {
      setError(cause instanceof SyntaxError ? "Check the point JSON." : (cause as Error).message);
    }
  };
  const generate = () => {
    const bounds = getBounds();
    if (!bounds) return;
    const [west, south, east, north] = bounds;
    add(Array.from({ length: multiple ? count : 1 }, () => ({
      lon: west + (0.1 + Math.random() * 0.8) * (east - west),
      lat: south + (0.1 + Math.random() * 0.8) * (north - south),
    })));
  };
  return (
    <details className="point-entry">
      <summary>{multiple ? "Paste or generate points" : "Enter coordinates"}</summary>
      <label>{multiple ? "One longitude, latitude pair per line, or a JSON array" : "Longitude, latitude"}
        <textarea rows={multiple ? 3 : 1} placeholder="6.56, 53.22" value={text} onChange={(event) => setText(event.target.value)} />
      </label>
      {error && <p role="alert">{error}</p>}
      <button type="button" className="btn btn-small" onClick={submit} disabled={!text.trim()}>{multiple ? "Add points" : "Set point"}</button>
      <div className="journey-actions">
        {multiple && <input type="number" min={1} max={5000} value={count} onChange={(event) => setCount(Number(event.target.value))} aria-label="Random point count" />}
        <button type="button" className="btn btn-small" onClick={generate} disabled={!hasViewport || !Number.isInteger(count) || count < 1 || count > 5000}>{multiple ? "Scatter in view" : "Random point in view"}</button>
      </div>
    </details>
  );
}
