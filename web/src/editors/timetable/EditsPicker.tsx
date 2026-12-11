/**
 * The stored timetable edits a transit tool applies, in order, each with
 * its variant. The value is the text form of `edits` of a request:
 * `more_buses, lelylijn:via_drachten`. Empty means no edit, and the
 * request has no `edits`.
 */

import { useEffect, useState } from "react";
import { openTimetable } from "./host";
import { parseEditUses, type EditSummary } from "./model";

export { parseEditUses, withEdits } from "./model";

export function EditsPicker({ value, onChange, list }: { value: unknown; onChange: (next: string) => void; list: () => Promise<EditSummary[]> }) {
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
  const options = (edits ?? []).flatMap((edit) => (edit.variants.length ? edit.variants.map((variant) => ({ value: `${edit.edit_id}:${variant.variant_id}`, label: `${edit.label || edit.edit_id}: ${variant.label || variant.variant_id}` })) : [{ value: edit.edit_id, label: edit.label || edit.edit_id }]));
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
            return (
              <li key={`${use}:${index}`}>
                <span className="tt-picker-name">{edits?.find((edit) => edit.edit_id === id.split("@")[0])?.label || id}</span>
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
          <option value="">{chosen.length ? "Apply another edit…" : edits?.length ? "No edit: the timetable as it is" : "No stored edit"}</option>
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
      {error && <p className="hint tt-error">{error}</p>}
    </div>
  );
}
