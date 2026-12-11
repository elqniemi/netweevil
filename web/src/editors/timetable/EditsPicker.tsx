/**
 * The stored timetable edits a transit tool applies, in order, each with
 * its variant. The value is the text form of `edits` of a request:
 * `more_buses, lelylijn:via_drachten`. Empty means no edit, and the
 * request has no `edits`.
 */

import { useEffect, useState } from "react";
import { openTimetable } from "./host";
import { editFits, parseEditUses, type EditSummary, type RequestFeeds } from "./model";
import { useFeedChoice, useFeedSets } from "../transit/host";
import { choiceFeedIds } from "../transit/model";

export { parseEditUses, withEdits } from "./model";

/**
 * Which stored edits fit the feeds that the transit tools use: the tool's
 * feed, or the several feeds or the feed set chosen in the feed choice.
 */
export function useChoiceFits(feedId: string | null): (edit: EditSummary) => boolean {
  const choice = useFeedChoice();
  const sets = useFeedSets();
  const request: RequestFeeds = { feedIds: choiceFeedIds(choice, feedId, sets), feedSet: choice.kind === "set" ? choice.feedSet : null };
  return (edit) => editFits(edit, request, sets);
}

/** Which stored edits fit the feeds of one transit mode of a form: `feed_id`, `feed_ids` or `feed_set`. */
export function useRowFits(row: Record<string, unknown>): (edit: EditSummary) => boolean {
  const sets = useFeedSets();
  const feedSet = typeof row.feed_set === "string" && row.feed_set ? row.feed_set : null;
  const ids = Array.isArray(row.feed_ids) ? row.feed_ids.filter((id): id is string => typeof id === "string" && id !== "") : [];
  const feedIds = feedSet ? (sets[feedSet]?.feed_ids ?? []) : ids.length ? ids : typeof row.feed_id === "string" && row.feed_id ? [row.feed_id] : [];
  return (edit) => editFits(edit, { feedIds, feedSet }, sets);
}

/**
 * `fits` limits the offered edits to those whose base fits the feeds of the
 * request; a chosen edit that does not fit stays listed with a note.
 */
export function EditsPicker({ value, onChange, list, fits }: { value: unknown; onChange: (next: string) => void; list: () => Promise<EditSummary[]>; fits?: (edit: EditSummary) => boolean }) {
  const chosen = parseEditUses(value);
  const [edits, setEdits] = useState<EditSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () =>
    list().then(
      (found) => (setEdits(found), setError(null)),
      (cause: Error) => setError(cause.message),
    );
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const set = (next: string[]) => onChange(next.join(", "));
  const fitting = (edits ?? []).filter((edit) => !fits || fits(edit));
  const hidden = (edits?.length ?? 0) - fitting.length;
  const options = fitting.flatMap((edit) => (edit.variants.length ? edit.variants.map((variant) => ({ value: `${edit.edit_id}:${variant.variant_id}`, label: `${edit.label || edit.edit_id}: ${variant.label || variant.variant_id}` })) : [{ value: edit.edit_id, label: edit.label || edit.edit_id }]));
  const variantsOf = (use: string) => {
    const id = use.split(/[:@]/)[0];
    return edits?.find((edit) => edit.edit_id === id)?.variants ?? [];
  };
  return (
    <div className="tt-picker">
      {chosen.length > 0 && (
        <ol className="tt-picker-list">
          {chosen.map((use, index) => {
            const [id, variant] = use.split(":");
            const variants = variantsOf(use);
            const stored = edits?.find((edit) => edit.edit_id === id.split("@")[0]);
            const misfit = !!stored && !!fits && !fits(stored);
            return (
              <li key={`${use}:${index}`}>
                <span className="tt-picker-name">{stored?.label || id}</span>
                {misfit && <small className="hint tt-error">made for other feeds</small>}
                {variants.length > 0 && (
                  <select className="tt-input tt-small" aria-label={`Variant of ${id}`} value={variant ?? ""} onChange={(event) => set(chosen.map((entry, i) => (i === index ? (event.target.value ? `${id}:${event.target.value}` : id) : entry)))}>
                    <option value="">default variant</option>
                    {variants.map((entry) => (
                      <option key={entry.variant_id} value={entry.variant_id}>
                        {entry.label || entry.variant_id}
                      </option>
                    ))}
                  </select>
                )}
                <button type="button" className="icon-btn" aria-label={`Do not apply ${id}`} onClick={() => set(chosen.filter((_, i) => i !== index))}>
                  ×
                </button>
              </li>
            );
          })}
        </ol>
      )}
      <div className="tt-bar">
        <select className="tt-input tt-grow" aria-label="Apply a timetable edit" value="" onFocus={() => void load()} onChange={(event) => event.target.value && set([...chosen, event.target.value])}>
          <option value="">{chosen.length ? "Apply another edit…" : fitting.length ? "No edit: the timetable as it is" : "No stored edit for these feeds"}</option>
          {options
            .filter((option) => !chosen.includes(option.value))
            .map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
        </select>
        <button type="button" className="btn btn-quiet btn-small" onClick={() => openTimetable({ kind: "list" })} title="Open the timetable editor">
          Edit
        </button>
      </div>
      {hidden > 0 && <p className="hint">{hidden === 1 ? "1 stored edit is" : `${hidden} stored edits are`} for other feeds.</p>}
      {error && <p className="hint tt-error">{error}</p>}
    </div>
  );
}
