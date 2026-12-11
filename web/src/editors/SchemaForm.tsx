/**
 * Renders a form description (`schema.ts`) over a JSON value: fields,
 * folding groups, tagged variants and tables with rows that can be added,
 * duplicated, pasted from a spreadsheet, loaded from a file and placed on
 * the map.
 */

import { createContext, useContext, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { releaseClickTarget, setClickTarget, setEditLayer, useMapEdit, clickTarget } from "../state/mapEdit";
import { Icon } from "../ui/icons";
import {
  EMPTY_CONTEXT,
  fieldsOf,
  fromText,
  getPath,
  isObj,
  issueAt,
  joinPath,
  normalise,
  optionsOf,
  parseRows,
  round6,
  rowsFromGeojson,
  rowsToText,
  setPath,
  tableRows,
  tableValue,
  toText,
  unknownKeys,
  type EditorContext,
  type Issue,
  type Obj,
  type ObjectSpec,
  type PairsSpec,
  type ScalarSpec,
  type Spec,
  type TableSpec,
  type VariantSpec,
} from "./schema";

export interface CustomControlProps {
  /** The object the control belongs to. */
  parent: Obj;
  onParent: (next: Obj) => void;
  /** Path of the parent from the root of the document. */
  path: string;
  /** Unique per form instance; map layers of the control start with it. */
  scope: string;
  context: EditorContext;
  issue: string | null;
}

export type CustomControls = Record<string, (props: CustomControlProps) => ReactNode>;

interface FormEnvironment {
  context: EditorContext;
  issues: Issue[];
  controls: CustomControls;
  /** Prefix of map layer ids, so two open forms do not share layers. */
  scope: string;
  /** The road nearest to a place, for tables whose rows are roads. */
  pickRoad?: RoadPicker;
}

export type RoadPicker = (lon: number, lat: number) => Promise<{ wayId: number; name: string | null } | null>;

const Environment = createContext<FormEnvironment>({ context: EMPTY_CONTEXT, issues: [], controls: {}, scope: "form" });

/** The surroundings of the form a custom control is rendered in. */
let featureFileReader: ((file: File) => Promise<string>) | null = null;

/** Sets how tables read files that only the engine can parse (GeoPackage, GeoParquet): the file as GeoJSON text. */
export function setFeatureFileReader(reader: ((file: File) => Promise<string>) | null): void {
  featureFileReader = reader;
}

export function useFormEnvironment(): FormEnvironment {
  return useContext(Environment);
}

const same = (a: unknown, b: unknown) => a === b || JSON.stringify(a) === JSON.stringify(b);

/** Text of a control: what the user typed while it means the stored value, else the stored value. */
function useBuffer(spec: ScalarSpec, value: unknown, onChange: (next: unknown) => void) {
  const [text, setText] = useState(() => toText(spec, value));
  const seen = useRef(value);
  if (!same(seen.current, value)) {
    seen.current = value;
    if (!same(normalise(spec, fromText(spec, text)), value)) setText(toText(spec, value));
  }
  const edit = (next: string) => {
    setText(next);
    const parsed = normalise(spec, fromText(spec, next));
    seen.current = parsed;
    onChange(parsed);
  };
  return [text, edit] as const;
}

function placeholderOf(spec: ScalarSpec): string | undefined {
  if (spec.kind === "number") return spec.placeholder ?? (spec.default !== undefined ? String(spec.default) : undefined);
  if (spec.kind === "clock") return spec.placeholder ?? "HH:MM";
  if (spec.kind === "text" || spec.kind === "numbers" || spec.kind === "strings") return spec.placeholder;
  return undefined;
}

/** One control without its label: used in fields and in table cells. */
export function ScalarInput({ spec, value, onChange, invalid, label, compact }: { spec: ScalarSpec; value: unknown; onChange: (next: unknown) => void; invalid: boolean; label: string; compact?: boolean }) {
  const { context } = useContext(Environment);
  const [text, edit] = useBuffer(spec, value, onChange);
  if (spec.kind === "check") {
    const checked = value === undefined ? spec.default : value === true;
    return <input type="checkbox" aria-label={compact ? label : undefined} checked={checked} onChange={(event) => onChange(event.target.checked === spec.default ? undefined : event.target.checked)} />;
  }
  if (spec.kind === "select") {
    const options = optionsOf(spec, context);
    const current = value === undefined || value === null ? (spec.default ?? "") : String(value);
    const known = options.some((option) => option.value === current);
    return (
      <select aria-label={compact ? label : undefined} aria-invalid={invalid} value={current} onChange={(event) => onChange(normalise(spec, event.target.value === "" ? undefined : event.target.value))}>
        {spec.default === undefined && <option value="">{spec.emptyLabel ?? ""}</option>}
        {!known && current !== "" && <option value={current}>{current}</option>}
        {options.map((option) => (
          <option key={option.value} value={option.value}>
            {option.label}
          </option>
        ))}
      </select>
    );
  }
  return (
    <input
      type="text"
      inputMode={spec.kind === "number" ? "decimal" : spec.kind === "clock" ? "numeric" : undefined}
      aria-label={compact ? label : undefined}
      aria-invalid={invalid}
      value={text}
      placeholder={placeholderOf(spec)}
      spellCheck={false}
      autoComplete="off"
      onChange={(event) => edit(event.target.value)}
    />
  );
}

function labelOf(spec: Spec): string {
  return "unit" in spec && spec.unit ? `${spec.label} (${spec.unit})` : spec.label;
}

function ScalarField({ spec, parent, onParent, base }: { spec: ScalarSpec; parent: Obj; onParent: (next: Obj) => void; base: string }) {
  const { issues } = useContext(Environment);
  const value = getPath(parent, spec.key);
  const message = issueAt(issues, joinPath(base, spec.key));
  const set = (next: unknown) => onParent(setPath(parent, spec.key, next));
  if (spec.kind === "check") {
    return (
      <label className="check field-wide">
        <ScalarInput spec={spec} value={value} onChange={set} invalid={false} label={spec.label} />
        <span>{spec.label}</span>
        {spec.hint && <small className="hint">{spec.hint}</small>}
      </label>
    );
  }
  return (
    <label className={spec.wide ? "field field-wide" : "field"}>
      <span>{labelOf(spec)}</span>
      <ScalarInput spec={spec} value={value} onChange={set} invalid={!!message} label={spec.label} />
      {message ? <small className="hint hint-error">{message}</small> : spec.hint ? <small className="hint">{spec.hint}</small> : null}
    </label>
  );
}

function PairsField({ spec, parent, onParent, base }: { spec: PairsSpec; parent: Obj; onParent: (next: Obj) => void; base: string }) {
  const { issues } = useContext(Environment);
  const value = getPath(parent, spec.key);
  const entries = isObj(value) ? Object.entries(value) : [];
  const message = issueAt(issues, joinPath(base, spec.key));
  const write = (next: [string, unknown][]) => onParent(setPath(parent, spec.key, next.length ? Object.fromEntries(next) : undefined));
  const text = spec.values === "text";
  const read = (typed: string): unknown => (text || typed === "" || !Number.isFinite(Number(typed)) ? typed : Number(typed));
  return (
    <div className="field field-wide">
      <span>{spec.label}</span>
      {entries.map(([name, amount], index) => (
        <div className="ed-pair" key={index}>
          <input type="text" aria-label={spec.nameLabel} placeholder={spec.nameLabel} value={name} onChange={(event) => write(entries.map((entry, i) => (i === index ? [event.target.value, entry[1]] : entry)))} />
          <input
            type="text"
            inputMode={text ? undefined : "decimal"}
            aria-label={spec.valueLabel}
            placeholder={spec.valueLabel}
            value={amount === undefined || amount === null ? "" : String(amount)}
            onChange={(event) => write(entries.map((entry, i) => (i === index ? [entry[0], read(event.target.value)] : entry)))}
          />
          <button type="button" className="icon-btn" aria-label={`Remove ${name || "entry"}`} onClick={() => write(entries.filter((_, i) => i !== index))}>
            <Icon name="close" size={14} />
          </button>
        </div>
      ))}
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" onClick={() => write([...entries, text ? ["", ""] : [`${spec.nameLabel.toLowerCase()}${entries.length + 1}`, 1]])}>
          <Icon name="plus" size={14} />
          Add
        </button>
      </div>
      {message ? <small className="hint hint-error">{message}</small> : spec.hint ? <small className="hint">{spec.hint}</small> : null}
    </div>
  );
}

function countUnder(issues: Issue[], path: string): number {
  return issues.filter((issue) => issue.path === path || issue.path.startsWith(`${path}.`)).length;
}

function Fold({ title, open, onToggle, count, problems, children }: { title: string; open: boolean; onToggle: () => void; count?: string; problems: number; children: ReactNode }) {
  return (
    <div className="group ed-fold field-wide">
      <button type="button" className="group-head" aria-expanded={open} onClick={onToggle}>
        <Icon name={open ? "chevron-down" : "chevron-right"} size={14} />
        <span>{title}</span>
        {problems > 0 ? <span className="count count-error">{problems === 1 ? "1 problem" : `${problems} problems`}</span> : count ? <span className="count">{count}</span> : null}
      </button>
      {open && children}
    </div>
  );
}

function ObjectField({ spec, parent, onParent, base }: { spec: ObjectSpec; parent: Obj; onParent: (next: Obj) => void; base: string }) {
  const { issues } = useContext(Environment);
  const path = joinPath(base, spec.key);
  const value = getPath(parent, spec.key);
  const present = isObj(value);
  const [open, setOpen] = useState(!spec.folded && present);
  const own = issues.filter((issue) => issue.path === path).map((issue) => issue.message);
  const set = (next: Obj) => onParent(setPath(parent, spec.key, spec.optional || Object.keys(next).length ? next : undefined));
  const used = present ? Object.keys(value).length : 0;
  return (
    <Fold title={spec.label} open={open} onToggle={() => setOpen(!open)} count={spec.optional ? (present ? "on" : "") : used ? `${used} set` : ""} problems={countUnder(issues, path)}>
      <div className="ed-nested">
        {spec.hint && <p className="hint">{spec.hint}</p>}
        {spec.optional && (
          <label className="check">
            <input
              type="checkbox"
              checked={present}
              onChange={(event) => {
                onParent(setPath(parent, spec.key, event.target.checked ? (spec.init?.() ?? {}) : undefined));
              }}
            />
            <span>Use {spec.label.toLowerCase()}</span>
          </label>
        )}
        {(present || !spec.optional) && <SchemaFields specs={fieldsOf(spec)} value={present ? value : {}} onChange={set} base={path} />}
        {own.map((message) => (
          <p className="hint hint-error" key={message}>
            {message}
          </p>
        ))}
      </div>
    </Fold>
  );
}

function VariantField({ spec, parent, onParent, base }: { spec: VariantSpec; parent: Obj; onParent: (next: Obj) => void; base: string }) {
  const { issues } = useContext(Environment);
  const path = joinPath(base, spec.key);
  const value = getPath(parent, spec.key);
  const tag = isObj(value) ? String(value[spec.tag] ?? "") : (spec.default ?? "");
  const option = spec.options.find((entry) => entry.value === tag);
  const message = issueAt(issues, path);
  const choose = (next: string) => {
    if (next === "") return onParent(setPath(parent, spec.key, undefined));
    const chosen = spec.options.find((entry) => entry.value === next);
    onParent(setPath(parent, spec.key, { [spec.tag]: next, ...(chosen?.init?.() ?? {}) }));
  };
  return (
    <div className="ed-variant field-wide">
      <label className="field field-wide">
        <span>{spec.label}</span>
        <select value={tag} aria-invalid={!!message} onChange={(event) => choose(event.target.value)}>
          {(spec.optional || (!option && spec.default === undefined)) && <option value="">{spec.optional ? "none" : ""}</option>}
          {spec.options.map((entry) => (
            <option key={entry.value} value={entry.value}>
              {entry.label}
            </option>
          ))}
          {!option && tag !== "" && <option value={tag}>{tag}</option>}
        </select>
        {message ? <small className="hint hint-error">{message}</small> : spec.hint ? <small className="hint">{spec.hint}</small> : null}
      </label>
      {!option && spec.other?.includes(tag) && <p className="hint">The form has no fields for "{tag}". It is kept as written and can be edited as JSON.</p>}
      {option && option.fields.length > 0 && (
        <SchemaFields specs={option.fields} tag={spec.tag} value={isObj(value) ? value : { [spec.tag]: tag }} onChange={(next) => onParent(setPath(parent, spec.key, { ...next, [spec.tag]: tag }))} base={path} />
      )}
    </div>
  );
}

const PAGE_ROWS = 40;

function TableField({ spec, parent, onParent, base }: { spec: TableSpec; parent: Obj; onParent: (next: Obj) => void; base: string }) {
  const { issues, scope, pickRoad } = useContext(Environment);
  useMapEdit();
  const path = joinPath(base, spec.key);
  const rows = useMemo(() => tableRows(spec, getPath(parent, spec.key)), [spec, parent]);
  const [shown, setShown] = useState(PAGE_ROWS);
  const [opened, setOpened] = useState<number | null>(null);
  const [pasting, setPasting] = useState(false);
  const [pasteText, setPasteText] = useState("");
  const [notice, setNotice] = useState<string | null>(null);
  const [columnName, setColumnName] = useState("");
  const fileInput = useRef<HTMLInputElement | null>(null);
  const id = useId();
  const layerId = `${scope}:${path}`;

  // The newest rows and writer, for callbacks the map keeps.
  const live = useRef({ rows, parent, onParent });
  live.current = { rows, parent, onParent };
  const write = (next: Obj[]) => live.current.onParent(setPath(live.current.parent, spec.key, tableValue(spec, next)));
  const setRow = (index: number, row: Obj) => write(live.current.rows.map((entry, i) => (i === index ? row : entry)));
  const init = (offset: number) => spec.init(live.current.rows.length + offset, live.current.rows);
  const full = spec.maxRows !== undefined && rows.length >= spec.maxRows;

  const bindings = spec.points ?? [];
  const positions = JSON.stringify(bindings.map((binding) => rows.map((row) => [getPath(row, binding.lon), getPath(row, binding.lat), binding.mark ? undefined : row.id])));
  useEffect(() => {
    bindings.forEach((binding, b) => {
      const indices: number[] = [];
      const points = live.current.rows.flatMap((row, index) => {
        const lon = getPath(row, binding.lon);
        const lat = getPath(row, binding.lat);
        if (typeof lon !== "number" || typeof lat !== "number") return [];
        indices.push(index);
        return [{ lon, lat, label: binding.mark ?? String(index + 1) }];
      });
      setEditLayer(`${layerId}:${b}`, {
        color: binding.color ?? (b === 0 ? "primary" : "secondary"),
        points,
        move: (pointIndex, lon, lat) => {
          const index = indices[pointIndex];
          const row = live.current.rows[index];
          if (row) setRow(index, setPath(setPath(row, binding.lon, round6(lon)), binding.lat, round6(lat)));
        },
      });
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [positions, layerId]);
  useEffect(
    () => () => {
      bindings.forEach((_, b) => setEditLayer(`${layerId}:${b}`, null));
      releaseClickTarget(layerId);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [layerId],
  );

  const placing = clickTarget()?.id === layerId;
  const togglePlacing = () => {
    if (placing) return releaseClickTarget(layerId);
    if (spec.pick && pickRoad) {
      const key = spec.pick.key;
      setClickTarget({
        id: layerId,
        instruction: `Click a road to add it as a ${spec.noun}.`,
        click: (lon, lat) => {
          void pickRoad(lon, lat).then((road) => {
            if (!road) return setNotice("No road is near that click.");
            if (live.current.rows.some((row) => row[key] === road.wayId)) return setNotice(`Way ${road.wayId}${road.name ? ` (${road.name})` : ""} is already in the table.`);
            write([...live.current.rows, { ...init(0), [key]: road.wayId }]);
            setNotice(`Added way ${road.wayId}${road.name ? ` (${road.name})` : ""}.`);
          });
        },
      });
      return;
    }
    const first = bindings[0];
    const second = bindings[1];
    setClickTarget({
      id: layerId,
      instruction: second ? `Click the map for the ${first.noun ?? "first point"}, then for the ${second.noun ?? "second point"} of each ${spec.noun}.` : `Click the map to add a ${spec.noun}.`,
      click: (lon, lat) => {
        const current = live.current.rows;
        const place = (row: Obj, binding: typeof first) => setPath(setPath(row, binding.lon, round6(lon)), binding.lat, round6(lat));
        const open = second ? current.findIndex((row) => typeof getPath(row, first.lon) === "number" && typeof getPath(row, second.lon) !== "number") : -1;
        if (second && open >= 0) return setRow(open, place(current[open], second));
        if (spec.maxRows !== undefined && current.length >= spec.maxRows) {
          if (spec.maxRows === 1) setRow(0, place(current[0], first));
          return;
        }
        write([...current, place(init(0), first)]);
      },
    });
  };

  const addRows = (added: Obj[], what: string) => {
    if (!added.length) return setNotice(`No rows were found in ${what}.`);
    const room = spec.maxRows === undefined ? added.length : Math.max(0, spec.maxRows - live.current.rows.length);
    write([...live.current.rows, ...added.slice(0, room)]);
    setShown((count) => Math.max(count, PAGE_ROWS));
    return room < added.length ? `${room} of ${added.length} rows added; the table takes at most ${spec.maxRows}.` : null;
  };
  const paste = (text: string, what: string) => {
    const parsed = parseRows(text, spec.columns, init);
    const limit = addRows(parsed.rows, what);
    if (parsed.rows.length) {
      const ignored = parsed.ignored.length ? ` Columns not used: ${parsed.ignored.join(", ")}.` : "";
      setNotice(limit ?? `${parsed.rows.length} ${parsed.rows.length === 1 ? "row" : "rows"} added from ${what}.${ignored}`);
    }
  };
  const loadFile = async (file: File | undefined) => {
    if (!file) return;
    try {
      const binary = /\.(gpkg|parquet)$/i.test(file.name);
      if (binary && !featureFileReader) throw new Error("GeoPackage and Parquet files need the engine, which has not started.");
      // The engine reads GeoPackage and GeoParquet tables and returns their points as GeoJSON.
      const text = binary ? await featureFileReader!(file) : await file.text();
      if (binary || /\.(geojson|json)$/i.test(file.name)) {
        if (!bindings.length) throw new Error("This table takes CSV files; a GeoJSON file holds places.");
        const added = rowsFromGeojson(text, spec.columns, bindings[0], init);
        const limit = addRows(added, file.name);
        if (added.length) setNotice(limit ?? `${added.length} ${added.length === 1 ? "row" : "rows"} added from ${file.name}.`);
      } else paste(text, file.name);
    } catch (error) {
      setNotice(`${file.name} could not be read: ${(error as Error).message}`);
    }
  };

  const tableIssue = issueAt(issues, path);
  const rowProblems = (index: number) => countUnder(issues, joinPath(path, index));
  const firstCell = issues.find((issue) => issue.path.startsWith(`${path}.`));
  const visible = rows.slice(0, shown);
  const detail = spec.detail ?? [];
  const named = new Set([...spec.columns, ...detail].map((column) => column.key.split(".")[0]));
  const extraKeys = spec.extraColumns ? [...new Set(rows.flatMap((row) => Object.keys(row)))].filter((key) => !named.has(key)) : [];
  const columns: ScalarSpec[] = [...spec.columns.filter((column) => !column.when || rows.some((row) => column.when!(row))), ...extraKeys.map((key): ScalarSpec => ({ kind: "number", key, label: key }))];
  // The detail of a row names only the keys that neither it nor a column edits.
  const inColumns = new Set([...spec.columns, ...columns].map((column) => column.key.split(".")[0]));
  const canPlace = bindings.length > 0 || (!!spec.pick && !!pickRoad);
  const addColumn = () => {
    const name = columnName.trim().replace(/[^A-Za-z0-9_]+/g, "_");
    if (!name || named.has(name) || !rows.length) return;
    write(rows.map((row, index) => (index === 0 ? { ...row, [name]: 0 } : row)));
    setColumnName("");
  };

  return (
    <div
      className="ed-table field-wide"
      onDragOver={(event) => {
        if ([...event.dataTransfer.types].includes("Files")) event.preventDefault();
      }}
      onDrop={(event) => {
        if (spec.fixedRows) return;
        const file = [...event.dataTransfer.files].find((entry) => /\.(csv|tsv|txt|geojson|json|gpkg|parquet)$/i.test(entry.name));
        if (!file) return;
        event.preventDefault();
        event.stopPropagation();
        void loadFile(file);
      }}
    >
      <div className="ed-table-head">
        <span className="ed-table-title" id={id}>
          {spec.label}
        </span>
        <span className="count">{rows.length || ""}</span>
        <span className="spacer" />
        {canPlace && (
          <button type="button" className="btn btn-quiet btn-small" aria-pressed={placing} onClick={togglePlacing} disabled={full && spec.maxRows !== 1 && !placing} title={spec.pick ? "Add rows by clicking roads on the map" : "Add rows by clicking the map"}>
            <Icon name="pin" size={14} />
            {placing ? "Done" : "Map"}
          </button>
        )}
        {!spec.fixedRows && (
          <>
        <button type="button" className="btn btn-quiet btn-small" disabled={full} onClick={() => write([...rows, init(0)])}>
              <Icon name="plus" size={14} />
              Add
            </button>
            <button type="button" className="btn btn-quiet btn-small" aria-expanded={pasting} disabled={full} onClick={() => setPasting(!pasting)} title="Paste rows copied from a spreadsheet">
              Paste
            </button>
            <button type="button" className="btn btn-quiet btn-small" disabled={full} onClick={() => fileInput.current?.click()} title={bindings.length ? "Load rows from a CSV, GeoJSON or GeoPackage file" : "Load rows from a CSV file"}>
              <Icon name="upload" size={14} />
              File
            </button>
            <input ref={fileInput} type="file" hidden accept={bindings.length ? ".csv,.tsv,.txt,.geojson,.json,.gpkg,.parquet" : ".csv,.tsv,.txt"} onChange={(event) => void loadFile(event.target.files?.[0]).then(() => (event.target.value = ""))} />
          </>
        )}
      </div>
      {spec.hint && rows.length === 0 && <p className="hint">{spec.hint}</p>}
      {pasting && (
        <div className="ed-paste">
          <textarea
            className="code"
            rows={4}
            autoFocus
            spellCheck={false}
            aria-label={`Rows to add to ${spec.label}`}
            placeholder={`${spec.columns.map((column) => column.key.split(".").slice(-1)[0]).join("\t")}\n…`}
            value={pasteText}
            onChange={(event) => setPasteText(event.target.value)}
          />
          <p className="hint">One row per line, cells separated by tabs or commas. A first line with column names decides the order; without one the cells are read in the order of the table.</p>
          <div className="row-actions">
            <button
              type="button"
              className="btn btn-small"
              disabled={pasteText.trim() === ""}
              onClick={() => {
                paste(pasteText, "the pasted text");
                setPasteText("");
                setPasting(false);
              }}
            >
              Add rows
            </button>
            <button type="button" className="btn btn-quiet btn-small" onClick={() => setPasting(false)}>
              Cancel
            </button>
          </div>
        </div>
      )}
      {notice && (
        <p className="hint" role="status">
          {notice}
        </p>
      )}
      {rows.length > 0 && (
        <div className="ed-grid-wrap">
          <table className="ed-grid" aria-labelledby={id}>
            <thead>
              <tr>
                <th className="ed-num" aria-label="Row" />
                {columns.map((column) => (
                  <th key={column.key} title={column.hint} className={`ed-col-${column.kind}`}>
                    {labelOf(column)}
                  </th>
                ))}
                <th aria-label="Row actions" />
              </tr>
            </thead>
            <tbody>
              {visible.map((row, index) => {
                const problems = rowProblems(index);
                const isOpen = opened === index;
                return [
                  <tr key={index} className={problems ? "ed-row-error" : undefined}>
                    <td className="ed-num">{index + 1}</td>
                    {columns.map((column) => {
                      const message = issueAt(issues, joinPath(joinPath(path, index), column.key)) ?? (spec.scalar ? issueAt(issues, joinPath(path, index)) : null);
                      if (column.when && !column.when(row)) return <td key={column.key} />;
                      return (
                        <td key={column.key} title={message ?? undefined} className={`ed-col-${column.kind}`}>
                          <ScalarInput compact spec={column} value={getPath(row, column.key)} invalid={!!message} label={`${column.label}, row ${index + 1}`} onChange={(next) => setRow(index, setPath(row, column.key, next))} />
                        </td>
                      );
                    })}
                    <td className="ed-actions">
                      {detail.length > 0 && (
                        <button type="button" className="icon-btn" aria-expanded={isOpen} aria-label={`More settings of ${spec.noun} ${index + 1}`} title="More settings" onClick={() => setOpened(isOpen ? null : index)}>
                          <Icon name={isOpen ? "chevron-up" : "settings"} size={14} />
                        </button>
                      )}
                      {!spec.fixedRows && (
                        <>
                      <button type="button" className="icon-btn" disabled={full} aria-label={`Duplicate ${spec.noun} ${index + 1}`} title="Duplicate" onClick={() => write([...rows.slice(0, index + 1), duplicate(row, rows), ...rows.slice(index + 1)])}>
                        <Icon name="copy" size={14} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label={`Remove ${spec.noun} ${index + 1}`}
                        title="Remove"
                        onClick={() => {
                          setOpened(null);
                          write(rows.filter((_, i) => i !== index));
                        }}
                      >
                        <Icon name="close" size={14} />
                      </button>
                        </>
                      )}
                    </td>
                  </tr>,
                  isOpen && (
                    <tr key={`${index}-detail`} className="ed-detail">
                      <td colSpan={columns.length + 2}>
                        <SchemaFields specs={detail} value={row} onChange={(next) => setRow(index, next)} base={joinPath(path, index)} elsewhere={inColumns} />
                      </td>
                    </tr>
                  ),
                ];
              })}
            </tbody>
          </table>
        </div>
      )}
      {rows.length > shown && (
        <button type="button" className="btn btn-quiet btn-small" onClick={() => setShown(shown + 200)}>
          Show {Math.min(200, rows.length - shown)} more of {rows.length}
        </button>
      )}
      {spec.extraColumns && rows.length > 0 && (
        <div className="ed-pair">
          <input type="text" aria-label="Name of a new value column" placeholder="New value column, e.g. shade_fraction" value={columnName} onChange={(event) => setColumnName(event.target.value)} />
          <button type="button" className="btn btn-quiet btn-small" disabled={columnName.trim() === ""} onClick={addColumn}>
            Add column
          </button>
        </div>
      )}
      {rows.length > 0 && (
        <div className="row-actions">
          <button type="button" className="btn btn-quiet btn-small" onClick={() => void navigator.clipboard?.writeText(rowsToText(spec.columns, rows)).then(() => setNotice("Copied. Paste into a spreadsheet to edit there."))}>
            <Icon name="copy" size={14} />
            Copy rows
          </button>
          {!spec.fixedRows && (
            <button
              type="button"
              className="btn btn-quiet btn-small"
              onClick={() => {
                setOpened(null);
                write([]);
              }}
            >
              Remove all
            </button>
          )}
        </div>
      )}
      {tableIssue && <p className="hint hint-error">{tableIssue}</p>}
      {!tableIssue && firstCell && <p className="hint hint-error">{describeCell(spec, path, firstCell)}</p>}
    </div>
  );
}

function describeCell(spec: TableSpec, path: string, issue: Issue): string {
  const rest = issue.path.slice(path.length + 1);
  const match = /^(\d+)\.?(.*)$/.exec(rest);
  if (!match) return issue.message;
  const column = [...spec.columns, ...(spec.detail ?? [])].find((entry) => match[2] === entry.key || match[2].startsWith(`${entry.key}.`));
  return `Row ${Number(match[1]) + 1}${column ? `, ${column.label}` : ""}: ${issue.message}`;
}

/** A copy of a row with an id that no other row has. */
function duplicate(row: Obj, rows: Obj[]): Obj {
  const copy = JSON.parse(JSON.stringify(row)) as Obj;
  for (const key of ["id", "type_id", "name"]) {
    if (typeof copy[key] !== "string") continue;
    const used = new Set(rows.map((entry) => entry[key]));
    const stem = (copy[key] as string).replace(/_copy\d*$/, "");
    let candidate = `${stem}_copy`;
    for (let n = 2; used.has(candidate); n++) candidate = `${stem}_copy${n}`;
    copy[key] = candidate;
    break;
  }
  return copy;
}

/** The fields of one object. */
export function SchemaFields({ specs, value, onChange, base, tag, elsewhere }: { specs: Spec[]; value: Obj; onChange: (next: Obj) => void; base: string; tag?: string; /** Keys of the value that another part of the form edits, such as the columns of a table row. */ elsewhere?: ReadonlySet<string> }) {
  const { controls, context, issues, scope } = useContext(Environment);
  // The key that says which variant this is has its own control above the fields.
  const extra = unknownKeys(specs, value).filter((key) => key !== tag && !elsewhere?.has(key));
  return (
    <div className="fields ed-fields">
      {specs.map((spec) => {
        if (spec.when && !spec.when(value)) return null;
        switch (spec.kind) {
          case "object":
            return <ObjectField key={spec.key} spec={spec} parent={value} onParent={onChange} base={base} />;
          case "variant":
            return <VariantField key={spec.key} spec={spec} parent={value} onParent={onChange} base={base} />;
          case "table":
            return <TableField key={spec.key} spec={spec} parent={value} onParent={onChange} base={base} />;
          case "pairs":
            return <PairsField key={spec.key} spec={spec} parent={value} onParent={onChange} base={base} />;
          case "custom": {
            const render = controls[spec.control];
            return render ? (
              <div className="field-wide" key={spec.key}>
                {render({ parent: value, onParent: onChange, path: base, scope, context, issue: issueAt(issues, joinPath(base, spec.key)) })}
              </div>
            ) : null;
          }
          default:
            return <ScalarField key={spec.key} spec={spec} parent={value} onParent={onChange} base={base} />;
        }
      })}
      {extra.length > 0 && (
        <p className="hint field-wide">
          Kept as written, and editable as JSON: {extra.join(", ")}.
        </p>
      )}
    </div>
  );
}

export function SchemaForm({ specs, value, onChange, context, issues, controls, scope, pickRoad, base = "", elsewhere }: { specs: Spec[]; value: Obj; onChange: (next: Obj) => void; context: EditorContext; issues: Issue[]; controls?: CustomControls; scope: string; pickRoad?: RoadPicker; /** Path of the value in the document, when the form shows a part of it. */ base?: string; elsewhere?: ReadonlySet<string> }) {
  const environment = useMemo(() => ({ context, issues, controls: controls ?? {}, scope, pickRoad }), [context, issues, controls, scope, pickRoad]);
  return (
    <Environment.Provider value={environment}>
      <SchemaFields specs={specs} value={value} onChange={onChange} base={base} elsewhere={elsewhere} />
    </Environment.Provider>
  );
}
