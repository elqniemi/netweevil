/**
 * One document of a request (a cost model, a vehicle routing problem) as a
 * form, with the same document as JSON beside it. Both show the stored
 * value, so an edit in one is in the other at once.
 */

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { CONTROLS } from "../editors/controls";
import { contextFor, fromForm, readDocument, toForm, validateDocument, type EditorDef } from "../editors/defs";
import { describePath, type EditorContext, type Issue, type Obj } from "../editors/schema";
import { SchemaForm } from "../editors/SchemaForm";
import { clickTarget, setClickTarget, useMapEdit } from "../state/mapEdit";
import { pickRoad } from "../state/roads";
import { useStore } from "../state/store";
import { Icon } from "./icons";
import { useCellLayers } from "./useCellLayers";

/** What forms can choose from: the loaded profiles, transit feeds and stored cell layers. */
export function useEditorContext(): EditorContext {
  const service = useStore((s) => s.service);
  const layers = useCellLayers(!!service).data;
  return useMemo(
    () => ({
      profiles: service?.loaded_profiles.map((profile) => profile.profile_id) ?? [],
      feeds: service?.loaded_transit_feeds.map((feed) => feed.feed_id) ?? [],
      layers: (layers ?? []).map((layer) => ({ layer_id: layer.layer_id, columns: layer.columns.map((column) => column.name) })),
    }),
    [service, layers],
  );
}

interface Props {
  def: EditorDef;
  label: string;
  hint?: string;
  /** The stored value: the document, or JSON text of it. */
  value: unknown;
  onChange: (doc: unknown) => void;
  /** Unique among the forms on screen; names the form's map layers. */
  scope: string;
  /** Shown above the form: importing a file, a note about the source. */
  children?: ReactNode;
  /** Whether the form may be widened over the map. Tables need the room. */
  wide?: boolean;
}

export function StructuredField({ def, label, hint, value, onChange, scope, children, wide }: Props) {
  const context = useEditorContext();
  const [view, setView] = useState<"form" | "json">("form");
  const [text, setText] = useState<string | null>(null);
  const [textError, setTextError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState(false);
  // Placing on the map needs the map: a widened form steps aside while a table or an area takes clicks.
  const placing = useMapEdit() >= 0 && clickTarget() !== null;
  useEffect(() => {
    if (placing) setExpanded(false);
  }, [placing]);
  useEffect(() => {
    if (!expanded) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setExpanded(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [expanded]);
  const { doc, error } = readDocument(value);
  const issues = useMemo(() => validateDocument(def, doc, context), [def, doc, context]);
  const formContext = useMemo(() => contextFor(def, doc, context), [def, doc, context]);
  const form = useMemo(() => toForm(def, doc), [def, doc]);
  const shownText = text ?? (typeof value === "string" ? value : doc === undefined ? "" : JSON.stringify(doc, null, 2));
  const editText = (next: string) => {
    setText(next);
    if (next.trim() === "") {
      setTextError(null);
      onChange(undefined);
      return;
    }
    try {
      const parsed = JSON.parse(next) as unknown;
      setTextError(null);
      onChange(parsed);
    } catch (cause) {
      setTextError((cause as Error).message);
    }
  };
  const show = (next: "form" | "json") => {
    // Leaving the JSON view drops text that never became a document.
    setText(null);
    setTextError(null);
    setView(next);
  };
  const broken = error ?? textError;
  return (
    <div className={`structured field-wide${expanded ? " structured-wide" : ""}`}>
      <div className="structured-head">
        <span className="structured-title">{label}</span>
        {issues.length > 0 && view === "json" && <span className="count count-error">{issues.length === 1 ? "1 problem" : `${issues.length} problems`}</span>}
        <span className="spacer" />
        <div className="segmented" role="group" aria-label={`${label}: form or JSON`}>
          <button type="button" className={view === "form" ? "is-active" : ""} aria-pressed={view === "form"} onClick={() => show("form")}>
            Form
          </button>
          <button type="button" className={view === "json" ? "is-active" : ""} aria-pressed={view === "json"} onClick={() => show("json")}>
            JSON
          </button>
        </div>
        {wide && (
          <button type="button" className="icon-btn" aria-pressed={expanded} aria-label={expanded ? `Return ${label} to the side panel` : `Widen ${label} over the map`} title={expanded ? "Back to the side panel" : "Widen over the map"} onClick={() => setExpanded(!expanded)}>
            <Icon name={expanded ? "close" : "expand"} />
          </button>
        )}
      </div>
      {hint && <p className="hint">{hint}</p>}
      {children}
      {view === "form" ? (
        error ? (
          <p className="hint hint-error">The JSON of this field cannot be read ({error}). Open the JSON view to correct it.</p>
        ) : (
          <SchemaForm specs={def.specs} value={form} onChange={(next: Obj) => onChange(fromForm(def, next))} context={formContext} issues={issues} controls={CONTROLS} scope={scope} pickRoad={pickRoad} />
        )
      ) : (
        <>
          <textarea className="code" rows={expanded ? 24 : 10} spellCheck={false} aria-label={`${label} as JSON`} aria-invalid={!!broken} value={shownText} onChange={(event) => editText(event.target.value)} />
          {broken && <p className="hint hint-error">Not valid JSON yet: {broken}. The form keeps the last valid version.</p>}
          {!broken && <IssueList def={def} issues={issues} />}
        </>
      )}
    </div>
  );
}

/** The problems of a document in the words of its form, for the JSON view where no field can carry them. */
function IssueList({ def, issues }: { def: EditorDef; issues: Issue[] }) {
  if (!issues.length) return null;
  return (
    <ul className="structured-issues">
      {issues.slice(0, 6).map((issue) => (
        <li key={`${issue.path}:${issue.message}`} className="hint hint-error">
          {[describePath(def.specs, issue.path), issue.message].filter(Boolean).join(": ")}
        </li>
      ))}
      {issues.length > 6 && <li className="hint">and {issues.length - 6} more</li>}
    </ul>
  );
}

/** Over the map while a form takes map clicks: what a click does, and the way out. */
export function PlacingBanner() {
  useMapEdit();
  const target = clickTarget();
  useEffect(() => {
    if (!target) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setClickTarget(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [target]);
  if (!target) return null;
  return (
    <div className="placing-banner" role="status">
      <span>{target.instruction}</span>
      <button type="button" className="btn btn-small" onClick={() => setClickTarget(null)}>
        Done
      </button>
    </div>
  );
}
