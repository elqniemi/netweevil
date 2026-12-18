/**
 * "Load from file" for the points of a tool. The server reads the file
 * (`POST /v1/points/read`) and the points replace those of the slot. A large
 * set is kept in the store and shown as one line, not as rows.
 */

import { useRef, useState, type DragEvent } from "react";
import { PointFileError, POINT_FILE_ACCEPT, pointFileFormat, readPointFile } from "../api/points";
import { clearSlots, getState, nextPointId, pushTiming, setFilePoints, useStore, type InputPoint } from "../state/store";
import type { SlotDef } from "../tools/registry";
import { PointFileOptions, type FileReadOptions, type PointFileReader } from "../workspace/PointFileOptions";
import { slotPoints } from "../workspace/pointFiles";
import { fmtNumber } from "./format";
import { Icon } from "./icons";

/** Reads a point file through the API. The request is in the performance log like any other. */
export const serverPointReader: PointFileReader = async (file, options) => {
  try {
    const { answer, timing } = await readPointFile(getState().apiBase, file, options);
    pushTiming(timing);
    return { points: answer.points, warnings: answer.warnings, format: answer.format };
  } catch (error) {
    if (error instanceof PointFileError && error.timing) pushTiming(error.timing);
    throw error;
  }
};

/** Notes shown at most; the rest are counted. */
const SHOWN_NOTES = 5;

export function PointFileLoad({ slot }: { slot: SlotDef }) {
  const info = useStore((s) => s.pointFiles[slot.id]);
  const input = useRef<HTMLInputElement | null>(null);
  const [options, setOptions] = useState<FileReadOptions>({});
  const [last, setLast] = useState<File | null>(null);
  const [reading, setReading] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [over, setOver] = useState(false);
  const label = slot.label.toLowerCase();

  const load = async (file: File | undefined) => {
    if (!file || reading) return;
    setLast(file);
    setError("");
    if (!pointFileFormat(file.name)) {
      setError(`${file.name} is not a point file. Use ${POINT_FILE_ACCEPT.split(",").join(", ")}.`);
      return;
    }
    setReading(file.name);
    try {
      const answer = await serverPointReader(file, options);
      if (!answer.points.length) throw new Error(`${file.name} has no points.`);
      const read = slotPoints(answer.points, { prefix: slot.id, max: slot.max, weighted: slot.weighted, label: slot.label, nextId: nextPointId });
      setFilePoints(slot.id, read.points as InputPoint[], { name: file.name, count: read.points.length, format: answer.format ?? "", notes: [...answer.warnings, ...read.notes] });
    } catch (cause) {
      setError((cause as Error).message);
    } finally {
      setReading(null);
      if (input.current) input.current.value = "";
    }
  };

  const drop = (event: DragEvent) => {
    event.preventDefault();
    setOver(false);
    void load(event.dataTransfer.files?.[0]);
  };

  return (
    <div
      className={`point-file${over ? " is-over" : ""}`}
      onDragOver={(event) => {
        if (![...event.dataTransfer.types].includes("Files")) return;
        event.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={drop}
    >
      <div className="point-file-row">
        <button type="button" className="btn btn-small" onClick={() => input.current?.click()} disabled={!!reading} title="GeoJSON, CSV, GeoPackage or GeoParquet. You can also drop a file here.">
          <Icon name="upload" />
          Load from file
        </button>
        {last && !reading && (
          <button type="button" className="btn btn-ghost btn-small" onClick={() => void load(last)} title={`Read ${last.name} again with the file options`}>
            Read again
          </button>
        )}
        <input ref={input} type="file" hidden accept={POINT_FILE_ACCEPT} aria-label={`${slot.label} file`} onChange={(event) => void load(event.target.files?.[0])} />
      </div>
      <PointFileOptions value={options} onChange={setOptions} fileName={last?.name ?? null} />
      {reading && <p className="muted" role="status">Reading {reading}…</p>}
      {error && <p className="error-text" role="alert">{error}</p>}
      {info && !reading && (
        <div className="point-file-summary" role="status">
          <span>
            {fmtNumber(info.count)} {label} from {info.name}
          </span>
          <button type="button" className="btn btn-ghost btn-small" onClick={() => clearSlots([slot.id])}>
            Clear
          </button>
        </div>
      )}
      {info && !reading && info.notes.length > 0 && (
        <ul className="point-file-notes">
          {info.notes.slice(0, SHOWN_NOTES).map((note, index) => (
            <li key={index}>{note}</li>
          ))}
          {info.notes.length > SHOWN_NOTES && <li>and {info.notes.length - SHOWN_NOTES} more warnings</li>}
        </ul>
      )}
    </div>
  );
}
