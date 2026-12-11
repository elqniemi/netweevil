/**
 * The timetable editor: stored edits, and one edit with its changes, its
 * variants and what they do. Every change is checked by the engine while
 * it is typed (`apply/map`), and the report of each change is shown at the
 * change. The web console and the browser app share this file; each gives
 * a `TimetableHost`.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { Icon } from "../../ui/icons";
import { SchemaForm } from "../SchemaForm";
import { EMPTY_CONTEXT, validate, type Issue } from "../schema";
import { CompareRoute, FleetView } from "./Effect";
import { HostError, closeTimetable, editPath, takeTimetableRequest, useTimetableRequest, type TimetableHost, type TimetableRequest } from "./host";
import { LineStops, placeOf } from "./LineStops";
import { clearMaps, showVariantMaps, variantColor } from "./mapLayer";
import {
  OPS,
  OP_BY_ID,
  OP_GROUPS,
  SHARED,
  addChange,
  addVariant,
  baseSelection,
  changeSummary,
  changesOf,
  clone,
  freshId,
  idFrom,
  isEditDocument,
  isEditId,
  isObj,
  isScenarioDocument,
  looseIssues,
  moveChange,
  newEdit,
  partsOf,
  removeChange,
  removeVariant,
  replaceChange,
  reportFor,
  requestEdits,
  stripStored,
  toggleWithout,
  updateVariant,
  useText,
  variantIds,
  withChanges,
  type EditChange,
  type EditIssue,
  type EditReport,
  type EditSummary,
  type EditUse,
  type Scope,
  type Selection,
  type TransitEdit,
} from "./model";
import { RouteSearch, SelectionEditor, TIMETABLE_CONTROLS } from "./SelectionEditor";
import { ELSEWHERE, OP_SPECS, checkChange } from "./specs";
import "./timetable.css";

// --- The edit being edited ---------------------------------------------------------------

interface Draft {
  doc: TransitEdit;
  /** Stored version it was read at; 0 for an edit that is not stored. */
  stored: number;
  /** The document as stored, to tell whether it changed. */
  savedText: string | null;
  /** Changes with every edit that is opened, so controls start afresh. */
  key: number;
}

type Result = { report: EditReport; map: unknown } | { error: string };

const scopeKey = (scope: Scope) => (scope.kind === "shared" ? "shared" : `v:${scope.variantId}`);
const docText = (doc: TransitEdit) => JSON.stringify(stripStored(doc));

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

export function TimetableEditor({ host }: { host: TimetableHost }) {
  const [list, setList] = useState<EditSummary[] | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [message, setMessage] = useState<{ text: string; error?: boolean } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const keyRef = useRef(0);
  const hostRef = useRef(host);
  hostRef.current = host;

  const refresh = useCallback(async () => {
    try {
      setList(await hostRef.current.call<EditSummary[]>("GET", "/v1/transit-edits"));
      setListError(null);
    } catch (cause) {
      setListError(errorText(cause));
    }
  }, []);

  const show = useCallback((doc: TransitEdit, stored: number) => {
    keyRef.current += 1;
    setDraft({ doc, stored, savedText: stored ? docText(doc) : null, key: keyRef.current });
  }, []);

  const act = useCallback(async (what: string, work: () => Promise<string | null | void>) => {
    setBusy(what);
    setMessage(null);
    try {
      const text = await work();
      if (text) setMessage({ text });
    } catch (cause) {
      setMessage({ text: errorText(cause), error: true });
    } finally {
      setBusy(null);
    }
  }, []);

  const openStored = useCallback(
    (editId: string, version?: number) =>
      act("Opening", async () => {
        const doc = await hostRef.current.call<TransitEdit>("GET", editPath(editId, version ? `?version=${version}` : ""));
        const latest = (await hostRef.current.call<EditSummary[]>("GET", "/v1/transit-edits").catch(() => null))?.find((entry) => entry.edit_id === editId)?.version ?? doc.version ?? 1;
        show(doc, latest);
      }),
    [act, show],
  );

  const handle = useCallback(
    (request: TimetableRequest | null) => {
      if (!request || request.kind === "list") return;
      if (request.kind === "edit") void openStored(request.editId, request.version);
      if (request.kind === "scenario")
        void act("Converting the scenario", async () => {
          const doc = await hostRef.current.call<TransitEdit>("POST", "/v1/transit-edits/convert/scenario", { scenario_id: request.scenarioId });
          show(doc, 0);
          return "The scenario is an edit now. Save it to keep it.";
        });
    },
    [act, openStored, show],
  );

  const asked = useTimetableRequest();
  useEffect(() => {
    void refresh();
    handle(takeTimetableRequest());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => {
    if (asked) handle(takeTimetableRequest());
  }, [asked, handle]);

  return (
    <aside className="tt" aria-label="Timetable edits">
      <header className="tt-head">
        {draft ? (
          <button
            type="button"
            className="icon-btn"
            aria-label="Back to the edits"
            onClick={() => {
              if (draft.savedText !== docText(draft.doc) && !window.confirm("The edit has changes that are not saved. Leave it?")) return;
              setDraft(null);
              setMessage(null);
              void refresh();
            }}
          >
            ←
          </button>
        ) : null}
        <h2>{draft ? draft.doc.label || draft.doc.edit_id || "New edit" : "Timetable edits"}</h2>
        <button type="button" className="icon-btn" aria-label="Close the timetable editor" onClick={closeTimetable}>
          <Icon name="close" size={16} />
        </button>
      </header>
      {message && (
        <p className={`tt-message${message.error ? " tt-error" : ""}`} role={message.error ? "alert" : "status"}>
          {message.text}
        </p>
      )}
      {busy && <p className="tt-message">{busy}…</p>}
      {draft ? (
        <EditView key={draft.key} host={host} draft={draft} setDraft={setDraft} list={list ?? []} refresh={refresh} act={act} show={show} busy={!!busy} />
      ) : (
        <ListView host={host} list={list} listError={listError} refresh={refresh} act={act} show={show} openStored={openStored} />
      )}
    </aside>
  );
}

// --- The stored edits --------------------------------------------------------------------

function ListView({
  host,
  list,
  listError,
  refresh,
  act,
  show,
  openStored,
}: {
  host: TimetableHost;
  list: EditSummary[] | null;
  listError: string | null;
  refresh: () => Promise<void>;
  act: (what: string, work: () => Promise<string | null | void>) => Promise<void>;
  show: (doc: TransitEdit, stored: number) => void;
  openStored: (editId: string, version?: number) => Promise<void>;
}) {
  const [label, setLabel] = useState("");
  const [base, setBase] = useState<string[]>(() => (host.feedId ? [host.feedId] : host.feeds.slice(0, 1)));
  const [compare, setCompare] = useState<{ base: string; changed: string } | null>(null);
  const file = useRef<HTMLInputElement | null>(null);
  const taken = (list ?? []).map((entry) => entry.edit_id);
  const uniqueId = (wanted: string) => {
    const id = isEditId(wanted) ? wanted : idFrom(wanted) || "edit";
    return taken.includes(id) ? freshId(`${id}_`, taken) : id;
  };

  const create = () => {
    const name = label.trim() || "New edit";
    show(newEdit(uniqueId(idFrom(name) || "edit"), name, { feed_ids: base }), 0);
  };

  const importFile = (picked: File | undefined) =>
    picked &&
    act("Reading the file", async () => {
      const value = JSON.parse(await picked.text());
      if (isScenarioDocument(value)) {
        const doc = await host.call<TransitEdit>("POST", "/v1/transit-edits/convert/scenario", { scenario: value });
        show({ ...doc, edit_id: uniqueId(doc.edit_id) }, 0);
        return `${picked.name} was a scenario of the GTFS editor; it is an edit now. Save it to keep it.`;
      }
      if (!isEditDocument(value)) throw new Error("The file is neither a timetable edit nor a scenario of the GTFS editor.");
      const doc = stripStored(value);
      show({ ...doc, edit_id: uniqueId(doc.edit_id || idFrom(picked.name.replace(/\.json$/i, ""))) }, 0);
      return `Read ${picked.name}. Save it to keep it.`;
    });

  return (
    <div className="tt-body">
      <section className="tt-section">
        <h3>New edit</h3>
        <div className="tt-bar">
          <input className="tt-input tt-grow" aria-label="Name of the new edit" placeholder="Name, such as More buses 2027" value={label} onChange={(event) => setLabel(event.target.value)} onKeyDown={(event) => event.key === "Enter" && create()} />
          <button type="button" className="btn btn-primary btn-small" onClick={create} disabled={!host.feeds.length}>
            <Icon name="plus" size={14} /> New edit
          </button>
        </div>
        {host.feeds.length === 0 ? (
          <p className="hint">Load a transit feed first; an edit changes the timetable of loaded feeds.</p>
        ) : (
          <div className="tt-row">
            <span className="tt-key">On</span>
            <div className="tt-chips">
              {host.feeds.map((feed) => {
                const on = base.includes(feed);
                return (
                  <button key={feed} type="button" className={`tt-chip${on ? " on" : ""}`} aria-pressed={on} onClick={() => setBase(on ? base.filter((id) => id !== feed) : [...base, feed])}>
                    {feed}
                  </button>
                );
              })}
            </div>
          </div>
        )}
        <div className="tt-bar">
          <button type="button" className="btn btn-quiet btn-small" onClick={() => file.current?.click()} title="A timetable edit, or a scenario of the GTFS editor, as JSON">
            <Icon name="upload" size={14} /> Import a document
          </button>
          <input
            ref={file}
            type="file"
            hidden
            accept=".json,application/json"
            onChange={(event) => {
              void importFile(event.target.files?.[0]);
              event.target.value = "";
            }}
          />
          {host.feeds.length > 1 && (
            <button type="button" className="btn btn-quiet btn-small" onClick={() => setCompare(compare ? null : { base: host.feeds[0], changed: host.feeds[1] })}>
              From two feeds
            </button>
          )}
        </div>
        {compare && (
          <div className="tt-bar">
            <label className="tt-field">
              Base
              <select className="tt-input" value={compare.base} onChange={(event) => setCompare({ ...compare, base: event.target.value })}>
                {host.feeds.map((feed) => (
                  <option key={feed}>{feed}</option>
                ))}
              </select>
            </label>
            <label className="tt-field">
              Changed
              <select className="tt-input" value={compare.changed} onChange={(event) => setCompare({ ...compare, changed: event.target.value })}>
                {host.feeds.map((feed) => (
                  <option key={feed}>{feed}</option>
                ))}
              </select>
            </label>
            <button
              type="button"
              className="btn btn-small"
              disabled={compare.base === compare.changed}
              onClick={() =>
                void act("Comparing the feeds", async () => {
                  const editId = uniqueId(idFrom(`${compare.changed}_vs_${compare.base}`));
                  const reply = await host.call<{ edit: TransitEdit; summary: Record<string, unknown> }>("POST", "/v1/transit-edits/convert/compare", { base_feed_id: compare.base, changed_feed_id: compare.changed, edit_id: editId, label: `${compare.changed} as an edit of ${compare.base}` });
                  show(reply.edit, 0);
                  setCompare(null);
                  return `The differences are ${reply.edit.changes?.length ?? 0} changes. Save the edit to keep it.`;
                })
              }
            >
              Make the edit
            </button>
          </div>
        )}
      </section>
      <section className="tt-section">
        <h3>Stored edits</h3>
        {listError && <p className="hint tt-error">{listError}</p>}
        {list && list.length === 0 && <p className="hint">No edit is stored yet. They are kept in {host.storedIn}.</p>}
        <ul className="tt-list">
          {(list ?? []).map((entry) => (
            <li key={entry.edit_id}>
              <button type="button" className="tt-list-main" onClick={() => void openStored(entry.edit_id)}>
                <strong>{entry.label || entry.edit_id}</strong>
                <span className="hint">
                  {entry.edit_id} · version {entry.version} · {entry.change_count} {entry.change_count === 1 ? "change" : "changes"}
                  {entry.variants.length ? ` · variants ${entry.variants.map((variant) => variant.label || variant.variant_id).join(", ")}` : ""}
                  {entry.feed_ids.length ? ` · on ${entry.feed_ids.join(", ")}` : entry.feed_set ? ` · on ${entry.feed_set}` : ""}
                </span>
              </button>
              <span className="tt-row-tools">
                <button type="button" className="btn btn-quiet btn-small" title="Apply this edit in the transit tools" onClick={() => host.useInTools([{ edit_id: entry.edit_id, ...(entry.default_variant ? { variant: entry.default_variant } : {}) }])}>
                  Use
                </button>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label={`Duplicate ${entry.edit_id}`}
                  title="Duplicate"
                  onClick={() =>
                    void act("Duplicating", async () => {
                      const doc = stripStored(await host.call<TransitEdit>("GET", editPath(entry.edit_id)));
                      show({ ...doc, edit_id: uniqueId(`${entry.edit_id}_copy`), label: `${doc.label || entry.edit_id} (copy)` }, 0);
                      return "A copy; save it to keep it.";
                    })
                  }
                >
                  <Icon name="copy" size={14} />
                </button>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label={`Delete ${entry.edit_id}`}
                  title="Delete"
                  onClick={() => {
                    if (!window.confirm(`Delete the edit ${entry.edit_id} with all its versions?`)) return;
                    void act("Deleting", async () => {
                      await host.call("DELETE", editPath(entry.edit_id));
                      await refresh();
                      return `Deleted ${entry.edit_id}.`;
                    });
                  }}
                >
                  ×
                </button>
              </span>
            </li>
          ))}
        </ul>
      </section>
    </div>
  );
}

// --- One edit ----------------------------------------------------------------------------

type Tab = "changes" | "effect" | "document";

function EditView({
  host,
  draft,
  setDraft,
  list,
  refresh,
  act,
  show,
  busy,
}: {
  host: TimetableHost;
  draft: Draft;
  setDraft: Dispatch<SetStateAction<Draft | null>>;
  list: EditSummary[];
  refresh: () => Promise<void>;
  act: (what: string, work: () => Promise<string | null | void>) => Promise<void>;
  show: (doc: TransitEdit, stored: number) => void;
  busy: boolean;
}) {
  const doc = draft.doc;
  const dirty = draft.savedText !== docText(doc);
  const setDoc = useCallback((next: TransitEdit | ((current: TransitEdit) => TransitEdit)) => setDraft((current) => (current ? { ...current, doc: typeof next === "function" ? next(current.doc) : next } : current)), [setDraft]);
  const variants = doc.variants ?? [];
  const [active, setActive] = useState<string | null>(() => doc.default_variant ?? variants[0]?.variant_id ?? null);
  const activeVariant = variants.find((variant) => variant.variant_id === active) ?? null;
  useEffect(() => {
    if (active && !variants.some((variant) => variant.variant_id === active)) setActive(variants[0]?.variant_id ?? null);
    if (!active && variants.length) setActive(variants[0].variant_id);
  }, [active, variants]);
  const [tab, setTab] = useState<Tab>("changes");
  const [stack, setStack] = useState<string[]>([]);
  const [opened, setOpened] = useState<string | null>(null);
  const [addTo, setAddTo] = useState<"variant" | "shared">("variant");
  const [conflict, setConflict] = useState<string | null>(null);
  const [filling, setFilling] = useState(false);
  const [placeNew, setPlaceNew] = useState<string | null>(null);
  const scope = `tt:${draft.key}`;
  const feedId = doc.base?.feed_ids?.[0] ?? host.feedId;
  const feeds = baseSelection(doc, host.feedId);
  const stackUses: EditUse[] = stack.map((text) => {
    const [id, variant] = text.split(":");
    return { edit_id: id, ...(variant ? { variant } : {}) };
  });
  const variantColorOf = (variantId: string | null) => variantColor(Math.max(0, variants.findIndex((variant) => variant.variant_id === variantId)));
  const color = variantColorOf(active);

  // --- The engine's view of the edit, refreshed while it is typed --------------------------
  const [results, setResults] = useState<Record<string, Result>>({});
  const [checking, setChecking] = useState(false);
  const shownLayers = useRef<string[]>([]);
  const text = docText(doc);
  const stackText = stack.join(",");
  useEffect(() => {
    let live = true;
    const timer = setTimeout(() => {
      setChecking(true);
      const ids = variantIds(doc);
      void Promise.all(
        ids.map(async (variantId): Promise<[string, Result]> => {
          try {
            const reply = await host.call<{ report: EditReport; map: unknown }>("POST", "/v1/transit-edits/apply/map", { ...feeds, edits: requestEdits(stackUses, doc, variantId) });
            return [variantId ?? "", reply];
          } catch (cause) {
            return [variantId ?? "", { error: errorText(cause) }];
          }
        }),
      ).then((entries) => {
        if (!live) return;
        setResults(Object.fromEntries(entries));
        setChecking(false);
      });
    }, 600);
    return () => {
      live = false;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [text, stackText, host.feedId]);
  useEffect(() => {
    shownLayers.current = showVariantMaps(
      scope,
      Object.entries(results).flatMap(([key, result]) => ("map" in result ? [{ key: key || "base", map: result.map, color: variantColorOf(key || null), active: (key || null) === active }] : [])),
      shownLayers.current,
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [results, active, scope]);
  useEffect(() => () => clearMaps(shownLayers.current), []);

  const result = results[active ?? ""];
  const report = result && "report" in result ? result.report : null;
  const parts = partsOf(doc, active);
  const names = new Set(parts.map((part) => part.name));
  const nameOf = (scopeOf: Scope, index: number) => parts.find((part) => scopeKey(part.scope) === scopeKey(scopeOf) && part.index === index)?.name ?? null;

  // --- Changing the document -------------------------------------------------------------------
  const targetScope = (): Scope => (activeVariant && (addTo === "variant" || !variants.length) ? { kind: "variant", variantId: activeVariant.variant_id } : SHARED);
  const add = (change: EditChange, place = false) => {
    const into = targetScope();
    const { edit, id } = addChange(doc, into, change);
    setDoc(edit);
    setOpened(`${scopeKey(into)}:${changesOf(edit, into).length - 1}`);
    if (place) setPlaceNew(id);
    setTab("changes");
  };
  const lineIds = () => [...(doc.changes ?? []), ...variants.flatMap((variant) => variant.changes ?? [])].map((change) => String(change.line_id ?? "")).filter(Boolean);
  const quickFrequency = () => {
    const bounds = host.mapBounds();
    const select: Selection = { modes: ["bus"], ...(bounds ? { area: { bbox: bounds.map((value) => Math.round(value * 1e5) / 1e5) as [number, number, number, number], stops: "any" } } : {}) };
    add({ op: "set_headway", label: "Buses every 10 minutes", select, windows: [{ start: "07:00", end: "19:00", headway_min: 10 }] });
  };
  const quickLine = () => {
    const lineId = freshId("N", lineIds());
    add({ op: "add_line", line_id: lineId, short_name: lineId, mode: "bus", stops: [], services: [{ days: "weekdays", windows: [{ start: "06:00", end: "22:00", headway_min: 15 }] }] }, true);
  };

  const fill = () => {
    setFilling(true);
    void act("Finding the ways", async () => {
      try {
        const reply = await host.call<{ edit: TransitEdit; way_count: number; length_m: number; issues: EditIssue[] }>("POST", "/v1/transit-edits/convert/fill", { ...feeds, edit: stripStored(doc) });
        setDoc((current) => ({ ...reply.edit, ...(current.version ? { version: current.version } : {}), ...(current.created_at ? { created_at: current.created_at, updated_at: current.updated_at } : {}) }));
        const issues = reply.issues.map((issue) => issue.message).join(" ");
        return `Wrote ${reply.way_count} ${reply.way_count === 1 ? "way" : "ways"}, ${(reply.length_m / 1000).toFixed(1)} km.${issues ? ` ${issues}` : ""}`;
      } finally {
        setFilling(false);
      }
    });
  };

  // --- Storing ----------------------------------------------------------------------------------
  const put = async (target: TransitEdit, expected: number) => {
    const reply = await host.call<{ edit: TransitEdit; is_new_version: boolean; base_recorded: boolean }>("PUT", editPath(target.edit_id, `?expected_version=${expected}`), stripStored(target));
    const saved = reply.edit;
    keyRefresh(saved);
    await refresh();
    return reply.is_new_version ? `Saved as version ${saved.version}.` : "Nothing had changed since the last version.";
  };
  const keyRefresh = (saved: TransitEdit) => setDraft((current) => (current ? { ...current, doc: saved, stored: saved.version ?? 1, savedText: docText(saved) } : current));
  const save = () =>
    act("Saving", async () => {
      if (!isEditId(doc.edit_id)) throw new Error("The id of the edit may have letters, digits, _ and - only.");
      try {
        setConflict(null);
        return await put(doc, draft.stored);
      } catch (cause) {
        if (cause instanceof HostError && cause.status === 409) {
          setConflict(cause.message);
          return null;
        }
        throw cause;
      }
    });
  const storedSummary = list.find((entry) => entry.edit_id === doc.edit_id) ?? null;

  const exportGtfs = (content: "full" | "changes") =>
    act("Writing the GTFS zip", async () => {
      const { blob, headers } = await host.file("POST", "/v1/transit-edits/apply/export", { ...feeds, edits: requestEdits(stackUses, doc, active), content }, ["x-netweevil-left-out"]);
      host.download(`${doc.edit_id}${active ? `-${active}` : ""}-${content}.gtfs.zip`, blob);
      const leftOut = headers["x-netweevil-left-out"];
      return leftOut ? `Written. Left out: ${leftOut}.` : "Written.";
    });
  const build = () =>
    act("Building the feed", async () => {
      const output = idFrom(`${doc.edit_id}${active ? `_${active}` : ""}`);
      return host.build({ ...feeds, edits: requestEdits(stackUses, doc, active), output_feed_id: output, label: `${doc.label || doc.edit_id}${activeVariant ? ` (${activeVariant.label || activeVariant.variant_id})` : ""}`, load: true });
    });

  const otherStored = list.filter((entry) => entry.edit_id !== doc.edit_id);

  return (
    <div className="tt-body">
      <section className="tt-section tt-meta">
        <div className="tt-bar">
          <input className="tt-input tt-grow" aria-label="Name of the edit" value={doc.label ?? ""} placeholder="Name" onChange={(event) => setDoc({ ...doc, label: event.target.value })} />
          <input className="tt-input tt-id" aria-label="Id of the edit" value={doc.edit_id} disabled={draft.stored > 0} title={draft.stored > 0 ? "The id of a stored edit stays" : "Letters, digits, _ and -"} onChange={(event) => setDoc({ ...doc, edit_id: event.target.value })} />
        </div>
        <div className="tt-bar">
          <button type="button" className="btn btn-primary btn-small" disabled={busy || !dirty} onClick={() => void save()}>
            {draft.stored ? (dirty ? "Save a new version" : `Saved, version ${draft.stored}`) : "Save"}
          </button>
          {storedSummary && storedSummary.versions.length > 1 && (
            <select
              className="tt-input tt-small"
              aria-label="Open a version"
              value=""
              onChange={(event) => {
                // Read now: the select goes back to its empty value before the request ends.
                const version = event.target.value;
                if (!version) return;
                void act("Opening the version", async () => {
                  const old = await host.call<TransitEdit>("GET", editPath(doc.edit_id, `?version=${version}`));
                  setDoc({ ...old, version: draft.stored });
                  return `Version ${version} is open. Save it to make it the newest version again.`;
                });
              }}
            >
              <option value="">Versions…</option>
              {storedSummary.versions.map((version) => (
                <option key={version} value={version}>
                  version {version}
                </option>
              ))}
            </select>
          )}
          <button type="button" className="btn btn-quiet btn-small" disabled={dirty || !draft.stored} title={dirty || !draft.stored ? "Save the edit first" : "Apply this edit in the transit tools"} onClick={() => host.useInTools([{ edit_id: doc.edit_id, ...(active ? { variant: active } : {}) }])}>
            Use in transit tools
          </button>
          <ExportMenu
            onJson={() => host.download(`${doc.edit_id}.json`, `${JSON.stringify(stripStored(doc), null, 2)}\n`)}
            onGtfs={(content) => void exportGtfs(content)}
            onBuild={() => void build()}
            onDuplicate={() => show({ ...stripStored(clone(doc)), edit_id: freshId(`${doc.edit_id}_`, list.map((entry) => entry.edit_id)), label: `${doc.label || doc.edit_id} (copy)` }, 0)}
            onDelete={
              draft.stored
                ? () => {
                    if (!window.confirm(`Delete the edit ${doc.edit_id} with all its versions?`)) return;
                    void act("Deleting", async () => {
                      await host.call("DELETE", editPath(doc.edit_id));
                      setDraft(null);
                      await refresh();
                      return `Deleted ${doc.edit_id}.`;
                    });
                  }
                : null
            }
          />
        </div>
        {conflict && (
          <div className="tt-conflict" role="alert">
            <p>Someone saved this edit after you opened it. {conflict}</p>
            <div className="tt-bar">
              <button
                type="button"
                className="btn btn-small"
                onClick={() =>
                  void act("Opening the stored edit", async () => {
                    // The stored version, and the list read again so that its versions show.
                    const latest = await host.call<TransitEdit>("GET", editPath(doc.edit_id));
                    setConflict(null);
                    await refresh();
                    show(latest, latest.version ?? 1);
                  })
                }
              >
                Open the stored one
              </button>
              <button
                type="button"
                className="btn btn-small"
                onClick={() =>
                  void act("Saving", async () => {
                    const latest = await host.call<TransitEdit>("GET", editPath(doc.edit_id));
                    setConflict(null);
                    return put(doc, latest.version ?? 1);
                  })
                }
              >
                Save mine over it
              </button>
              <button
                type="button"
                className="btn btn-small"
                onClick={() =>
                  void act("Saving a copy", async () => {
                    const copy = { ...doc, edit_id: freshId(`${doc.edit_id}_`, list.map((entry) => entry.edit_id)) };
                    setConflict(null);
                    return put(copy, 0);
                  })
                }
              >
                Save mine as a copy
              </button>
            </div>
          </div>
        )}
        <div className="tt-row">
          <span className="tt-key">On</span>
          <div className="tt-chips">
            {doc.base?.feed_set ? (
              <span className="tt-chip on">{doc.base.feed_set}</span>
            ) : (
              [...new Set([...host.feeds, ...(doc.base?.feed_ids ?? [])])].map((feed) => {
                const on = (doc.base?.feed_ids ?? []).includes(feed);
                return (
                  <button key={feed} type="button" className={`tt-chip${on ? " on" : ""}${host.feeds.includes(feed) ? "" : " tt-missing"}`} title={host.feeds.includes(feed) ? undefined : "This feed is not loaded"} onClick={() => setDoc({ ...doc, base: { ...doc.base, feed_ids: on ? (doc.base?.feed_ids ?? []).filter((id) => id !== feed) : [...(doc.base?.feed_ids ?? []), feed] } })}>
                    {feed}
                  </button>
                );
              })
            )}
          </div>
        </div>
        {otherStored.length > 0 && (
          <div className="tt-row">
            <span className="tt-key" title="Stored edits that apply first, in this order">On top of</span>
            <div className="tt-chips">
              {stack.map((entry, index) => (
                <button key={entry} type="button" className="tt-chip on" title="Remove" onClick={() => setStack(stack.filter((other) => other !== entry))}>
                  {index + 1}. {entry} ×
                </button>
              ))}
              <select className="tt-input tt-small" aria-label="Apply a stored edit first" value="" onChange={(event) => event.target.value && setStack([...stack, event.target.value])}>
                <option value="">{stack.length ? "and…" : "no other edit"}</option>
                {otherStored.flatMap((entry) =>
                  (entry.variants.length ? entry.variants.map((variant) => `${entry.edit_id}:${variant.variant_id}`) : [entry.edit_id])
                    .filter((value) => !stack.includes(value))
                    .map((value) => (
                      <option key={value} value={value}>
                        {value}
                      </option>
                    )),
                )}
              </select>
            </div>
          </div>
        )}
      </section>

      <Variants doc={doc} setDoc={setDoc} active={active} setActive={setActive} results={results} />

      <nav className="tt-tabs" aria-label="Parts of the edit">
        {(
          [
            ["changes", "Changes"],
            ["effect", "Effect"],
            ["document", "Document"],
          ] as const
        ).map(([value, label]) => (
          <button key={value} type="button" className={`tt-tab${tab === value ? " on" : ""}`} aria-pressed={tab === value} onClick={() => setTab(value)}>
            {label}
          </button>
        ))}
        <span className="tt-check-state">{checking ? "Checking…" : result && "error" in result ? "The engine could not apply it" : report ? reportLine(report) : ""}</span>
      </nav>

      {tab === "changes" && (
        <>
          <section className="tt-section tt-add">
            <div className="tt-bar">
              <button type="button" className="btn btn-small" onClick={quickFrequency} title="A frequency for the buses in the part of the map on screen">
                Frequency
              </button>
              <button type="button" className="btn btn-small" onClick={quickLine}>
                New line
              </button>
              <CopyLine host={host} feedId={feedId} onAdd={add} taken={lineIds()} />
              <OpMenu onPick={(op) => add(OP_BY_ID[op].init(), op === "add_line")} />
              {activeVariant && (
                <select className="tt-input tt-small" aria-label="Add new changes to" value={addTo} onChange={(event) => setAddTo(event.target.value as "variant" | "shared")}>
                  <option value="variant">to {activeVariant.label || activeVariant.variant_id} only</option>
                  <option value="shared">to all variants</option>
                </select>
              )}
            </div>
          </section>
          {result && "error" in result && <p className="hint tt-error tt-pad">{result.error}</p>}
          <ChangeList
            title={variants.length ? "In all variants" : "Changes"}
            scope={SHARED}
            {...{ doc, setDoc, host, opened, setOpened, report, nameOf, active, color, feedId, scopeId: scope, fill, filling, placeNew, setPlaceNew }}
          />
          {activeVariant && (
            <ChangeList
              title={`Only in ${activeVariant.label || activeVariant.variant_id}`}
              scope={{ kind: "variant", variantId: activeVariant.variant_id }}
              {...{ doc, setDoc, host, opened, setOpened, report, nameOf, active, color, feedId, scopeId: scope, fill, filling, placeNew, setPlaceNew }}
            />
          )}
          {looseIssues(report, doc.edit_id, names).length > 0 && (
            <section className="tt-section">
              <h3>About the whole stack</h3>
              <IssueList issues={looseIssues(report, doc.edit_id, names)} />
            </section>
          )}
        </>
      )}
      {tab === "effect" && (
        <>
          <section className="tt-section">
            <h3>By variant</h3>
            <table className="tt-table">
              <thead>
                <tr>
                  <th>Variant</th>
                  <th>Changed runs</th>
                  <th>New runs</th>
                  <th>Removed runs</th>
                  <th>Issues</th>
                </tr>
              </thead>
              <tbody>
                {variantIds(doc).map((variantId) => {
                  const entry = results[variantId ?? ""];
                  const rep = entry && "report" in entry ? entry.report : null;
                  const sum = (key: "changed_runs" | "added_runs" | "removed_runs") => rep?.changes.reduce((total, change) => total + change[key], 0) ?? 0;
                  return (
                    <tr key={variantId ?? ""}>
                      <th>
                        <span className="tt-swatch" style={{ background: variantColorOf(variantId) }} /> {variantId ? (variants.find((variant) => variant.variant_id === variantId)?.label || variantId) : "the edit"}
                      </th>
                      <td>{rep ? sum("changed_runs") : "–"}</td>
                      <td>{rep ? sum("added_runs") : "–"}</td>
                      <td>{rep ? sum("removed_runs") : "–"}</td>
                      <td>{rep ? rep.issues.length + rep.conflicts.length : entry && "error" in entry ? "error" : "–"}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </section>
          <FleetView host={host} feeds={feeds} edits={requestEdits(stackUses, doc, active)} label={activeVariant ? activeVariant.label || activeVariant.variant_id : doc.label || doc.edit_id} />
          <CompareRoute host={host} feeds={feeds} edits={requestEdits(stackUses, doc, active)} scope={scope} color={color} />
        </>
      )}
      {tab === "document" && <DocumentText doc={doc} setDoc={setDoc} />}
    </div>
  );
}

function reportLine(report: EditReport): string {
  const errors = report.issues.filter((issue) => issue.severity === "error").length;
  const warnings = report.issues.length - errors + report.conflicts.length;
  const runs = report.changes.reduce((total, change) => total + change.changed_runs + change.added_runs + change.removed_runs, 0);
  return [`${runs.toLocaleString("en-GB")} runs affected`, errors ? `${errors} ${errors === 1 ? "error" : "errors"}` : "", warnings ? `${warnings} ${warnings === 1 ? "warning" : "warnings"}` : ""].filter(Boolean).join(", ");
}

function ExportMenu({ onJson, onGtfs, onBuild, onDuplicate, onDelete }: { onJson: () => void; onGtfs: (content: "full" | "changes") => void; onBuild: () => void; onDuplicate: () => void; onDelete: (() => void) | null }) {
  const [open, setOpen] = useState(false);
  const item = (label: string, run: () => void, title?: string) => (
    <button
      type="button"
      title={title}
      onClick={() => {
        setOpen(false);
        run();
      }}
    >
      {label}
    </button>
  );
  return (
    <span className="tt-menu">
      <button type="button" className="btn btn-quiet btn-small" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon name="download" size={14} /> Export and more
      </button>
      {open && (
        <span className="tt-menu-list" role="menu">
          {item("The edit as JSON", onJson)}
          {item("GTFS zip, the whole feed", () => onGtfs("full"), "The edited feed as GTFS")}
          {item("GTFS zip, the changed parts", () => onGtfs("changes"), "Only the routes, trips and stops the edit changes")}
          {item("Build and load as a separate feed", onBuild, "A feed of its own that the transit tools can use without edits")}
          {item("Duplicate", onDuplicate)}
          {onDelete && item("Delete", onDelete)}
        </span>
      )}
    </span>
  );
}

function OpMenu({ onPick }: { onPick: (op: string) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <span className="tt-menu">
      <button type="button" className="btn btn-quiet btn-small" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon name="plus" size={14} /> Other change
      </button>
      {open && (
        <span className="tt-menu-list tt-op-menu" role="menu">
          {OP_GROUPS.map((group) => (
            <span key={group.id} className="tt-menu-group">
              <strong>{group.label}</strong>
              {OPS.filter((info) => info.group === group.id).map((info) => (
                <button
                  key={info.op}
                  type="button"
                  title={info.description}
                  onClick={() => {
                    setOpen(false);
                    onPick(info.op);
                  }}
                >
                  {info.label}
                </button>
              ))}
            </span>
          ))}
        </span>
      )}
    </span>
  );
}

// --- Copying a line ----------------------------------------------------------------------

interface Pattern {
  route_id: string;
  headsign: string;
  run_count: number;
  stops: { stop_id: string; name: string; lon: number; lat: number; arrival_offset_s: number; departure_offset_s: number }[];
}

function CopyLine({ host, feedId, onAdd, taken }: { host: TimetableHost; feedId: string | null; onAdd: (change: EditChange, place?: boolean) => void; taken: string[] }) {
  const [open, setOpen] = useState(false);
  const [route, setRoute] = useState<{ route_id: string; short_name: string; long_name: string; mode: string } | null>(null);
  const [patterns, setPatterns] = useState<Pattern[] | null>(null);
  const [chosen, setChosen] = useState(0);
  const [skipped, setSkipped] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!route || !feedId) return;
    let live = true;
    setPatterns(null);
    host
      .call<Pattern[]>("GET", `/v1/transit-feeds/${encodeURIComponent(feedId)}/patterns?route_id=${encodeURIComponent(route.route_id)}`)
      .then((found) => live && (setPatterns(found), setChosen(0), setSkipped(new Set())))
      .catch((cause) => live && setError(errorText(cause)));
    return () => {
      live = false;
    };
  }, [host, feedId, route]);
  const pattern = patterns?.[chosen];
  const close = () => {
    setOpen(false);
    setRoute(null);
    setPatterns(null);
  };
  if (!open)
    return (
      <button type="button" className="btn btn-small" onClick={() => setOpen(true)} disabled={!feedId}>
        Copy a line
      </button>
    );
  const name = route?.short_name || route?.route_id || "";
  const lineId = freshId(`${idFrom(name) || "copy"}_x`, taken);
  return (
    <div className="tt-popover">
      <div className="tt-bar">
        <strong>Copy a line</strong>
        <button type="button" className="icon-btn" aria-label="Close" onClick={close}>
          ×
        </button>
      </div>
      {!route && <RouteSearch host={host} feedId={feedId} onPick={setRoute} />}
      {error && <p className="hint tt-error">{error}</p>}
      {route && (
        <p>
          <strong>{name}</strong> {route.long_name} <button type="button" className="tt-link" onClick={() => setRoute(null)}>other line</button>
        </p>
      )}
      {route && !patterns && !error && <p className="hint">Reading the stop patterns…</p>}
      {patterns && patterns.length > 1 && (
        <select className="tt-input" aria-label="Stop pattern" value={chosen} onChange={(event) => (setChosen(Number(event.target.value)), setSkipped(new Set()))}>
          {patterns.map((entry, index) => (
            <option key={index} value={index}>
              to {entry.headsign || entry.stops[entry.stops.length - 1]?.name}, {entry.stops.length} stops, {entry.run_count} runs
            </option>
          ))}
        </select>
      )}
      {pattern && (
        <>
          <p className="hint">Untick the stops that an express copy passes.</p>
          <ol className="tt-pattern">
            {pattern.stops.map((stop, index) => (
              <li key={`${stop.stop_id}:${index}`}>
                <label className="tt-check">
                  <input type="checkbox" disabled={index === 0 || index === pattern.stops.length - 1} checked={!skipped.has(stop.stop_id)} onChange={() => setSkipped((current) => new Set(current.has(stop.stop_id) ? [...current].filter((id) => id !== stop.stop_id) : [...current, stop.stop_id]))} />
                  {stop.name}
                </label>
              </li>
            ))}
          </ol>
          <div className="tt-bar">
            <button
              type="button"
              className="btn btn-primary btn-small"
              onClick={() => {
                onAdd({ op: "copy_line", label: skipped.size ? `Express ${name}` : `Copy of ${name}`, select: { route_ids: [route!.route_id] }, line_id: lineId, short_name: `${name}${skipped.size ? "X" : "b"}`, ...(skipped.size ? { skip_stop_ids: [...skipped] } : {}) });
                close();
              }}
            >
              {skipped.size ? "Add the express copy" : "Add the copy"}
            </button>
            <button
              type="button"
              className="btn btn-small"
              title="A new line with these stops, to change as you like"
              onClick={() => {
                const stops = pattern.stops
                  .filter((stop) => !skipped.has(stop.stop_id))
                  .map((stop, index, all) => {
                    const before = all[index - 1];
                    return { stop_id: stop.stop_id, ...(before ? { travel_s: Math.max(1, stop.arrival_offset_s - before.departure_offset_s) } : {}), ...(index > 0 && index < all.length - 1 && stop.departure_offset_s > stop.arrival_offset_s ? { dwell_s: stop.departure_offset_s - stop.arrival_offset_s } : {}) };
                  });
                const mode = route!.mode || "bus";
                onAdd({ op: "add_line", line_id: lineId, short_name: `${name}b`, long_name: route!.long_name, mode, stops, services: [{ days: "weekdays", windows: [{ start: "06:00", end: "22:00", headway_min: 15 }] }] });
                close();
              }}
            >
              Start a new line from it
            </button>
          </div>
        </>
      )}
    </div>
  );
}

// --- Variants ------------------------------------------------------------------------------

function Variants({ doc, setDoc, active, setActive, results }: { doc: TransitEdit; setDoc: (next: TransitEdit) => void; active: string | null; setActive: (id: string | null) => void; results: Record<string, Result> }) {
  const variants = doc.variants ?? [];
  const activeVariant = variants.find((variant) => variant.variant_id === active);
  const create = (copyOf?: string) => {
    const id = freshId("v", variants.map((variant) => variant.variant_id));
    setDoc(addVariant(doc, id, copyOf ? `${variants.find((variant) => variant.variant_id === copyOf)?.label || copyOf} (copy)` : `Variant ${variants.length + 1}`, copyOf));
    setActive(id);
  };
  return (
    <section className="tt-section tt-variants">
      <div className="tt-bar">
        <span className="tt-key">Variants</span>
        {variants.length === 0 && <span className="hint">none; one timetable</span>}
        {variants.map((variant, index) => {
          const result = results[variant.variant_id];
          const failed = result && "error" in result;
          return (
            <button key={variant.variant_id} type="button" className={`tt-chip${variant.variant_id === active ? " on" : ""}`} aria-pressed={variant.variant_id === active} onClick={() => setActive(variant.variant_id)} title={failed ? (result as { error: string }).error : undefined}>
              <span className="tt-swatch" style={{ background: variantColor(index) }} />
              {variant.label || variant.variant_id}
              {doc.default_variant === variant.variant_id ? " (default)" : ""}
              {failed ? " !" : ""}
            </button>
          );
        })}
        <button type="button" className="btn btn-quiet btn-small" onClick={() => create()} title="An alternative with its own changes; the changes above are in every variant">
          <Icon name="plus" size={14} /> Variant
        </button>
        {activeVariant && (
          <button type="button" className="btn btn-quiet btn-small" onClick={() => create(activeVariant.variant_id)}>
            <Icon name="copy" size={14} /> Copy of this one
          </button>
        )}
      </div>
      {activeVariant && (
        <div className="tt-bar">
          <input className="tt-input" aria-label="Name of the variant" value={activeVariant.label ?? ""} placeholder={activeVariant.variant_id} onChange={(event) => setDoc(updateVariant(doc, activeVariant.variant_id, { label: event.target.value }))} />
          <label className="tt-check">
            <input type="radio" name="tt-default-variant" checked={doc.default_variant === activeVariant.variant_id} onChange={() => setDoc({ ...doc, default_variant: activeVariant.variant_id })} /> Default
          </label>
          <button
            type="button"
            className="btn btn-quiet btn-small"
            onClick={() => {
              if (!window.confirm(`Remove the variant ${activeVariant.label || activeVariant.variant_id} with its own changes?`)) return;
              setDoc(removeVariant(doc, activeVariant.variant_id));
            }}
          >
            Remove variant
          </button>
        </div>
      )}
    </section>
  );
}

// --- Changes --------------------------------------------------------------------------------

interface ListProps {
  title: string;
  scope: Scope;
  doc: TransitEdit;
  setDoc: (next: TransitEdit | ((current: TransitEdit) => TransitEdit)) => void;
  host: TimetableHost;
  opened: string | null;
  setOpened: (key: string | null) => void;
  report: EditReport | null;
  nameOf: (scope: Scope, index: number) => string | null;
  active: string | null;
  color: string;
  feedId: string | null;
  scopeId: string;
  fill: () => void;
  filling: boolean;
  placeNew: string | null;
  setPlaceNew: (id: string | null) => void;
}

function ChangeList(props: ListProps) {
  const { title, scope, doc, setDoc, opened, setOpened, report, nameOf, active } = props;
  const changes = changesOf(doc, scope);
  const variant = doc.variants?.find((entry) => entry.variant_id === active) ?? null;
  if (!changes.length && scope.kind === "shared" && doc.variants?.length) return null;
  return (
    <section className="tt-section">
      <h3>{title}</h3>
      {changes.length === 0 && <p className="hint">{scope.kind === "shared" ? "No change yet. Start with Frequency, New line or Copy a line." : "No change of its own yet."}</p>}
      <ol className="tt-changes">
        {changes.map((change, index) => {
          const key = `${scopeKey(scope)}:${index}`;
          const name = nameOf(scope, index);
          const leftOut = scope.kind === "shared" && !!variant && !!change.id && (variant.without ?? []).includes(change.id);
          const found = name ? reportFor(report, doc.edit_id, name) : null;
          const errors = found ? found.issues.filter((issue) => issue.severity === "error").length : 0;
          const warnings = found ? found.issues.length - errors + found.conflicts.length : 0;
          const isOpen = opened === key;
          return (
            <li key={key} className={`tt-change${isOpen ? " open" : ""}${leftOut ? " left-out" : ""}`}>
              <div className="tt-change-head">
                <button type="button" className="tt-change-title" aria-expanded={isOpen} onClick={() => setOpened(isOpen ? null : key)}>
                  <span className="tt-op">{change.label || OP_BY_ID[change.op]?.label || change.op}</span>
                  <span className="tt-summary">{changeSummary(change)}</span>
                  <span className="tt-badges">
                    {leftOut && <span className="tt-tag">left out here</span>}
                    {found?.effect && <span className="tt-tag" title="Runs changed, added and removed">{effectText(found.effect)}</span>}
                    {errors > 0 && <span className="tt-tag tt-tag-error">{errors} {errors === 1 ? "error" : "errors"}</span>}
                    {warnings > 0 && <span className="tt-tag tt-tag-warn">{warnings} {warnings === 1 ? "warning" : "warnings"}</span>}
                  </span>
                </button>
                <span className="tt-row-tools">
                  {scope.kind === "shared" && variant && (
                    <button type="button" className="btn btn-quiet btn-small" title={leftOut ? "Use this change in the variant again" : "This variant does without this change"} onClick={() => setDoc(toggleWithout(doc, variant.variant_id, index))}>
                      {leftOut ? "Take in" : "Leave out"}
                    </button>
                  )}
                  {scope.kind === "shared" && variant && (
                    <button
                      type="button"
                      className="btn btn-quiet btn-small"
                      title="Move this change into the variant: the other variants no longer have it"
                      onClick={() => {
                        let next = removeChange(doc, SHARED, index);
                        next = withChanges(next, { kind: "variant", variantId: variant.variant_id }, [...changesOf(next, { kind: "variant", variantId: variant.variant_id }), change]);
                        setDoc(next);
                        setOpened(null);
                      }}
                    >
                      Only here
                    </button>
                  )}
                  <button type="button" className="icon-btn" aria-label="Apply earlier" title="Apply earlier" disabled={index === 0} onClick={() => setDoc(moveChange(doc, scope, index, -1))}>
                    ↑
                  </button>
                  <button type="button" className="icon-btn" aria-label="Apply later" title="Apply later" disabled={index === changes.length - 1} onClick={() => setDoc(moveChange(doc, scope, index, 1))}>
                    ↓
                  </button>
                  <button type="button" className="icon-btn" aria-label={`Remove change ${index + 1}`} onClick={() => setDoc(removeChange(doc, scope, index))}>
                    ×
                  </button>
                </span>
              </div>
              {found && (found.issues.length > 0 || found.conflicts.length > 0) && (
                <IssueList
                  issues={[...found.issues, ...found.conflicts.map((conflict) => ({ severity: "warning" as const, code: conflict.code, message: `${conflict.message} (with ${conflict.with_edit_id})`, edit_id: conflict.edit_id, route_id: conflict.route_id, stop_id: conflict.stop_id }))]}
                />
              )}
              {isOpen && <ChangeForm {...props} change={change} index={index} />}
            </li>
          );
        })}
      </ol>
    </section>
  );
}

function effectText(effect: { changed_runs: number; added_runs: number; removed_runs: number }): string {
  const parts = [effect.added_runs ? `+${effect.added_runs}` : "", effect.removed_runs ? `−${effect.removed_runs}` : "", effect.changed_runs ? `~${effect.changed_runs}` : ""].filter(Boolean);
  return parts.length ? `${parts.join(" ")} runs` : "no runs";
}

function IssueList({ issues }: { issues: Pick<EditIssue, "severity" | "message" | "route_id" | "stop_id" | "code">[] }) {
  return (
    <ul className="tt-issues">
      {issues.map((issue, index) => (
        <li key={index} className={`tt-issue tt-${issue.severity}`}>
          {issue.message}
          {issue.route_id ? <em> route {issue.route_id}</em> : null}
          {issue.stop_id ? <em> stop {issue.stop_id}</em> : null}
        </li>
      ))}
    </ul>
  );
}

function ChangeForm({ scope, setDoc, host, color, feedId, scopeId, fill, filling, placeNew, setPlaceNew, change, index }: ListProps & { change: EditChange; index: number }) {
  const info = OP_BY_ID[change.op];
  const specs = OP_SPECS[change.op] ?? [];
  const write = (next: EditChange) => setDoc((current) => replaceChange(current, scope, index, next));
  const issues: Issue[] = useMemo(() => [...validate(specs, change, EMPTY_CONTEXT), ...checkChange(change)], [specs, change]);
  const formScope = `${scopeId}:${scopeKey(scope)}:${index}`;
  const autoPlace = !!change.id && placeNew === change.id;
  useEffect(() => {
    if (autoPlace) setPlaceNew(null);
  }, [autoPlace, setPlaceNew]);
  if (!info)
    return (
      <div className="tt-form">
        <p className="hint">The editor does not know the operation {change.op}; edit it in the document.</p>
      </div>
    );
  return (
    <div className="tt-form">
      <p className="hint">{info.description}</p>
      <label className="tt-field tt-wide">
        Note
        <input className="tt-input tt-grow" value={change.label ?? ""} placeholder={info.label} onChange={(event) => write(withOptional(change, "label", event.target.value || undefined))} />
      </label>
      {info.selects && <SelectionEditor host={host} value={change.select} onChange={(select) => write({ ...change, select })} scope={`${formScope}:select`} feedId={feedId} label={change.op === "join_lines" ? "Trips that go on" : "Trips"} />}
      {change.op === "join_lines" && <SelectionEditor host={host} value={change.with} onChange={(select) => write({ ...change, with: select })} scope={`${formScope}:with`} feedId={feedId} label="As these trips" />}
      {info.draws && <LineStops host={host} change={change} onChange={write} scope={formScope} color={color} feedId={feedId} mode={String(change.mode ?? modeOfSelection(change) ?? "bus")} onFill={fill} filling={filling} autoPlace={autoPlace} />}
      {change.op === "add_line" && !!change.geojson && (
        <p className="hint">
          The line and its stops come from GeoJSON.{" "}
          <button type="button" className="tt-link" onClick={() => write(withOptional(change, "geojson", undefined))}>
            Remove the GeoJSON
          </button>
        </p>
      )}
      {specs.length > 0 && <SchemaForm specs={specs} value={change} onChange={(next) => write(next as EditChange)} context={EMPTY_CONTEXT} issues={issues} controls={TIMETABLE_CONTROLS} scope={formScope} elsewhere={ELSEWHERE} />}
      {issues.length > 0 && <IssueList issues={issues.map((issue) => ({ severity: "error", code: "", message: issue.message }))} />}
      {change.op === "add_line" && Array.isArray(change.stops) && change.stops.some((stop) => !placeOf(stop, feedId)) && <p className="hint">Some stops have no place yet; they are looked up in the feed.</p>}
    </div>
  );
}

function modeOfSelection(change: EditChange): string | null {
  const select = change.select;
  return isObj(select) && Array.isArray(select.modes) && select.modes.length === 1 ? String(select.modes[0]) : null;
}

function withOptional(change: EditChange, key: string, value: unknown): EditChange {
  const next = { ...change } as EditChange;
  if (value === undefined) delete next[key];
  else next[key] = value;
  return next;
}

// --- The document as JSON ---------------------------------------------------------------------

function DocumentText({ doc, setDoc }: { doc: TransitEdit; setDoc: (next: TransitEdit) => void }) {
  const [text, setText] = useState(() => JSON.stringify(doc, null, 2));
  const [error, setError] = useState<string | null>(null);
  const seen = useRef(doc);
  if (seen.current !== doc) {
    seen.current = doc;
    try {
      if (JSON.stringify(JSON.parse(text)) !== JSON.stringify(doc)) setText(JSON.stringify(doc, null, 2));
    } catch {
      /* the text is being typed */
    }
  }
  return (
    <section className="tt-section">
      <p className="hint">The edit as the API stores it. Changes here go to the form, and the other way round.</p>
      <textarea
        className="tt-json"
        spellCheck={false}
        value={text}
        aria-label="The edit as JSON"
        onChange={(event) => {
          setText(event.target.value);
          try {
            const value = JSON.parse(event.target.value);
            if (!isEditDocument(value)) throw new Error("not an edit document");
            setError(null);
            seen.current = value;
            setDoc(value);
          } catch (cause) {
            setError(errorText(cause));
          }
        }}
      />
      {error && <p className="hint tt-error">{error}</p>}
      <p className="hint">Request form of this edit in other tools: {useText({ edit_id: doc.edit_id })}</p>
    </section>
  );
}
