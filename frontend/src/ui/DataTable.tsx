import { memo, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { TransitTimeContext } from "../api/time";
import type { TableData } from "../geo/export";
import { fieldLabel, fmtValue } from "./format";
import { Icon } from "./icons";

// --- Sortable table ---

type SortState = { column: string; direction: 1 | -1 } | null;

function compareValues(a: unknown, b: unknown): number {
  if (a === b) return 0;
  if (a === undefined || a === null || a === "") return 1;
  if (b === undefined || b === null || b === "") return -1;
  if (typeof a === "number" && typeof b === "number") return a - b;
  return String(a).localeCompare(String(b), undefined, { numeric: true });
}

function useSorted(rows: Record<string, unknown>[], sort: SortState) {
  return useMemo(() => {
    if (!sort) return rows;
    const indexed = rows.map((row, index) => ({ row, index }));
    indexed.sort((x, y) => compareValues(x.row[sort.column], y.row[sort.column]) * sort.direction || x.index - y.index);
    return indexed.map((x) => x.row);
  }, [rows, sort]);
}

export interface DataTableProps {
  timeContexts?: (TransitTimeContext | undefined)[];
  table: TableData;
  /** Index (in the unsorted rows) that is highlighted, and a click handler. */
  activeRow?: number | null;
  onRowClick?: (index: number) => void;
  /** Swatch colour for the row, by unsorted index. */
  rowColor?: (index: number) => string | null;
}

/** Above this many rows only the rows in view are drawn. */
const VIRTUAL_FROM = 120;
const OVERSCAN = 10;
/** The window moves in steps of this many rows, so a scroll frame usually renders nothing. */
const WINDOW_STEP = 8;

function rowHeight(): number {
  const value = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--row-h"));
  return Number.isFinite(value) && value > 0 ? value : 26;
}

function cellText(column: string, value: unknown, context: TransitTimeContext | undefined): string {
  if (value === undefined || value === null) return "";
  return typeof value === "number" ? fmtValue(column, value, context) : String(value);
}

/**
 * A sortable table. Numeric columns are right-aligned. Long tables are
 * windowed: column widths are fixed from a sample of the rows, and only the
 * rows in view (plus a margin) are in the document.
 */
export function DataTable({ table, activeRow = null, onRowClick, rowColor, timeContexts }: DataTableProps) {
  const [sort, setSort] = useState<SortState>(null);
  const indexed = useMemo(() => table.rows.map((row, index) => ({ ...row, __index: index })), [table.rows]);
  const sorted = useSorted(indexed, sort);
  const toggle = (column: string) =>
    setSort((s) => (s && s.column === column ? (s.direction === 1 ? { column, direction: -1 } : null) : { column, direction: 1 }));

  const numeric = useMemo(() => {
    const out = new Set<string>();
    for (const c of table.columns) {
      const first = table.rows.find((row) => row[c] !== undefined && row[c] !== null && row[c] !== "");
      if (first && typeof first[c] === "number") out.add(c);
    }
    return out;
  }, [table]);

  const virtual = sorted.length > VIRTUAL_FROM;
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [view, setView] = useState({ top: 0, height: 400 });
  const rowH = useMemo(() => (virtual ? rowHeight() : 26), [virtual]);
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!virtual || !el) return;
    let frame = 0;
    const read = () => {
      frame = 0;
      // The position is kept in whole window steps, so most scroll frames change nothing.
      const top = Math.floor(el.scrollTop / (rowH * WINDOW_STEP)) * rowH * WINDOW_STEP;
      setView((prev) => (prev.top === top && prev.height === el.clientHeight ? prev : { top, height: el.clientHeight }));
    };
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(read);
    };
    read();
    el.addEventListener("scroll", schedule, { passive: true });
    const observer = new ResizeObserver(schedule);
    observer.observe(el);
    return () => {
      el.removeEventListener("scroll", schedule);
      observer.disconnect();
      if (frame) cancelAnimationFrame(frame);
    };
  }, [virtual, rowH]);

  // Fixed widths for a windowed table, from the header and a sample of the rows.
  const widths = useMemo(() => {
    if (!virtual) return null;
    const sample = table.rows.slice(0, 200);
    return table.columns.map((c) => {
      let chars = c.length + 2;
      sample.forEach((row, i) => {
        const length = cellText(c, row[c], timeContexts?.[i]).length;
        if (length > chars) chars = length;
      });
      return Math.round(Math.max(48, Math.min(300, chars * 7.6 + 22)));
    });
  }, [virtual, table, timeContexts]);

  const firstVisible = Math.floor(view.top / rowH / WINDOW_STEP) * WINDOW_STEP;
  const start = virtual ? Math.max(0, firstVisible - OVERSCAN) : 0;
  const end = virtual ? Math.min(sorted.length, firstVisible + WINDOW_STEP + Math.ceil(view.height / rowH) + OVERSCAN) : sorted.length;
  const span = table.columns.length + (rowColor ? 1 : 0);

  return (
    <div className="table-scroll" ref={scrollRef}>
      <table className={`${onRowClick ? "is-clickable" : ""}${virtual ? " is-virtual" : ""}`} style={widths ? { width: widths.reduce((a, w) => a + w, rowColor ? 22 : 0) } : undefined} aria-rowcount={sorted.length + 1}>
        {widths && (
          <colgroup>
            {rowColor && <col style={{ width: 22 }} />}
            {widths.map((w, i) => (
              <col key={i} style={{ width: w }} />
            ))}
          </colgroup>
        )}
        <thead>
          <tr>
            {rowColor && <th className="th-swatch" />}
            {table.columns.map((c) => (
              <th key={c} className={`${sort?.column === c ? "is-sorted" : ""}${numeric.has(c) ? " num" : ""}`} aria-sort={sort?.column === c ? (sort.direction === 1 ? "ascending" : "descending") : undefined}>
                <button type="button" className="th-sort" onClick={() => toggle(c)} title={`Sort by ${fieldLabel(c)} (${c})`}>
                  {fieldLabel(c) || c}
                  {sort?.column === c && <Icon name={sort.direction === 1 ? "chevron-up" : "chevron-down"} size={10} />}
                </button>
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {start > 0 && (
            <tr className="table-spacer" aria-hidden="true">
              <td colSpan={span} style={{ height: start * rowH }} />
            </tr>
          )}
          {sorted.slice(start, end).map((row, offset) => {
            const index = row.__index as number;
            const color = rowColor?.(index) ?? null;
            return (
              <tr
                key={index}
                className={activeRow === index ? "is-active" : ""}
                aria-rowindex={start + offset + 2}
                onClick={onRowClick ? () => onRowClick(index) : undefined}
                onKeyDown={
                  onRowClick
                    ? (e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          onRowClick(index);
                        }
                      }
                    : undefined
                }
                tabIndex={onRowClick ? 0 : undefined}
                aria-selected={onRowClick ? activeRow === index : undefined}
              >
                {rowColor && (
                  <td className="td-swatch">
                    <span className="row-swatch" style={{ background: color ?? "transparent" }} />
                  </td>
                )}
                <RowCells row={row} columns={table.columns} numeric={numeric} context={timeContexts?.[index]} />
              </tr>
            );
          })}
          {end < sorted.length && (
            <tr className="table-spacer" aria-hidden="true">
              <td colSpan={span} style={{ height: (sorted.length - end) * rowH }} />
            </tr>
          )}
        </tbody>
      </table>
    </div>
  );
}

/** The cells of one row. Memoised: a row that stays in the window is not rendered again when the window moves. */
const RowCells = memo(function RowCells({ row, columns, numeric, context }: { row: Record<string, unknown>; columns: string[]; numeric: Set<string>; context: TransitTimeContext | undefined }) {
  return (
    <>
      {columns.map((c) => {
        const text = cellText(c, row[c], context);
        return (
          <td key={c} className={numeric.has(c) ? "num" : undefined} title={typeof row[c] === "string" && text.length > 24 ? text : undefined}>
            {text}
          </td>
        );
      })}
    </>
  );
});
