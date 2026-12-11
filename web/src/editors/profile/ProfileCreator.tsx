/**
 * The profile creator: a list of profiles and starting points, and an
 * editor with the profile as a form and as YAML. The YAML text is the
 * document; the form reads it and writes its changes into it, so either
 * side can be edited and the two always agree.
 */

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { clickTarget, useMapEdit } from "../../state/mapEdit";
import { Icon } from "../../ui/icons";
import { EMPTY_CONTEXT, isObj, validate, type Issue, type Obj } from "../schema";
import { SchemaForm } from "../SchemaForm";
import { ClassTable, RuleLists, sectionControls } from "./controls";
import { closeProfiles, takeRequest, useProfileRequest, type ProfileFile, type ProfileHost, type ProfileTemplate } from "./host";
import { emptyProfile, fileNameOf, freeId, fromForm, isSimple, mergeIssues, rulesOf, toForm, type ProfileProblem, type RuleList } from "./model";
import { QuickCheck, checkProfile, readProfileFile, type CheckReply } from "./QuickCheck";
import { MODES, ROAD_CLASSES, SECTIONS, SMOOTHNESS, SURFACES, TOLLS, addSection, hasSection, removeSection, sectionHas, sectionValue, type Section } from "./sections";
import { joinYaml, lineOfPath, patchYaml, readYaml, splitYaml, writeYaml } from "./yaml";
import "./profile.css";

// --- The profile being edited -----------------------------------------------------------

interface Draft {
  /** Changes with every profile that is opened, so controls start afresh. */
  key: number;
  text: string;
  /** The last text that parsed, for the form while the YAML is being typed. */
  value: Obj;
  /** The saved text; null for a profile that is not saved yet. */
  saved: string | null;
  /** Path of the file it was read from or saved to; null for a new one. */
  path: string | null;
  /** What it started from, for the comparison. */
  start: { label: string; text: string } | null;
  /** Additions that stay on screen although they hold no value. */
  shown: string[];
  /** Whether a new profile was changed since it was started. */
  touched: boolean;
}

// Kept outside the component, so that closing the creator does not lose a draft.
let draft: Draft | null = null;
let draftKey = 0;
const listeners = new Set<() => void>();

function setDraft(next: Draft | null): void {
  draft = next;
  for (const listener of listeners) listener();
}

function useDraft(): Draft | null {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => draft,
    () => draft,
  );
}

function startDraft(text: string, options: { saved?: string | null; path?: string | null; start?: Draft["start"] } = {}): void {
  const read = readYaml(text);
  setDraft({ key: ++draftKey, text, value: read.value ?? {}, saved: options.saved ?? null, path: options.path ?? null, start: options.start ?? null, shown: [], touched: false });
}

const isDirty = (entry: Draft) => (entry.saved === null ? entry.touched : entry.text !== entry.saved);

function headerOf(value: Obj): Obj {
  return isObj(value.profile) ? value.profile : {};
}

/** The text of a copy: the same document under another id and name. */
function renamed(text: string, id: string, label: string): string {
  const value = readYaml(text).value;
  if (!value) return text;
  return patchYaml(text, value, { ...value, profile: { ...headerOf(value), id, label } });
}

const messageOf = (cause: unknown) => (cause as Error).message ?? String(cause);
const statusOf = (cause: unknown) => (cause as { status?: number }).status;

/** A question in the place of a browser dialog. */
interface Question {
  text: string;
  yes: string;
  danger?: boolean;
  run: () => void;
}

// --- The panel ----------------------------------------------------------------------------

export function ProfileCreator({ host }: { host: ProfileHost }) {
  const current = useDraft();
  const request = useProfileRequest();
  const [list, setList] = useState(false);
  const [templates, setTemplates] = useState<ProfileTemplate[]>([]);
  const [question, setQuestion] = useState<Question | null>(null);
  const [notice, setNotice] = useState<{ text: string; error?: boolean } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const used = useMemo(() => host.files.flatMap((file) => (file.profile_id ? [file.profile_id] : [])), [host.files]);

  useEffect(() => {
    let active = true;
    host.call<ProfileTemplate[]>("GET", "/v1/workspace/profile-templates").then(
      (found) => active && setTemplates(found),
      () => undefined,
    );
    return () => {
      active = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /** Runs `work` with its failure shown, and the controls that would disturb it off. */
  const attempt = async (what: string, work: () => Promise<void>) => {
    setBusy(what);
    setNotice(null);
    setQuestion(null);
    try {
      await work();
    } catch (cause) {
      setNotice({ text: messageOf(cause), error: true });
    }
    setBusy(null);
  };
  /** Replaces the draft, after asking when it has changes that are not saved. */
  const replace = (work: () => void) => {
    const go = () => {
      setQuestion(null);
      setNotice(null);
      work();
      setList(false);
    };
    if (draft && isDirty(draft)) {
      setQuestion({ text: `${String(headerOf(draft.value).label ?? "The open profile")} has changes that are not saved.`, yes: "Discard them", danger: true, run: go });
    } else go();
  };

  const edit = (file: ProfileFile) =>
    attempt("Opening", async () => {
      const text = await readProfileFile(host, file);
      replace(() => startDraft(text, { saved: text, path: file.path, start: { label: file.label ?? file.file_name, text } }));
    });
  const copy = (file: ProfileFile) =>
    attempt("Opening", async () => {
      const text = await readProfileFile(host, file);
      const label = file.label ?? file.profile_id ?? file.file_name;
      replace(() => startDraft(renamed(text, freeId(`${file.profile_id ?? "profile"}_copy`, used), `${label} (copy)`), { start: { label, text } }));
    });
  const fromTemplate = (template: ProfileTemplate) =>
    replace(() => {
      const id = String(headerOf(readYaml(template.yaml).value ?? {}).id ?? template.template_id);
      const free = freeId(id, used);
      const label = template.label.replace(/ \(([^)]*)default\)$/, "");
      startDraft(renamed(template.yaml, free, label), { start: { label: `${template.label} template`, text: template.yaml } });
    });
  const fromNothing = (mode: string) =>
    replace(() => {
      const template = templates.find((entry) => entry.mode === mode);
      startDraft(writeYaml(emptyProfile(mode, freeId(`my_${mode}`, used))), { start: template ? { label: `${template.label} template`, text: template.yaml } : null });
    });

  const load = (files: File[]) =>
    attempt("Reading", async () => {
      const texts = (await Promise.all(files.map(async (file) => splitYaml(await file.text()).map((text) => ({ text, name: file.name }))))).flat();
      if (!texts.length) throw new Error("The file holds no profile.");
      if (texts.length === 1) {
        const [{ text, name }] = texts;
        replace(() => startDraft(text, { start: { label: name, text } }));
        return;
      }
      // Several profiles at once are saved as they are.
      const failed: string[] = [];
      for (const { text, name } of texts) {
        const id = String(headerOf(readYaml(text).value ?? {}).id ?? name);
        await host.call("POST", "/v1/workspace/profiles", { yaml: text, file_name: fileNameOf(id) }).catch((cause) => failed.push(`${id}: ${messageOf(cause)}`));
      }
      await host.refresh();
      setNotice({ text: [`${texts.length - failed.length} of ${texts.length} profiles saved.`, ...failed].join(" "), error: failed.length > 0 });
    });

  const exportAll = () =>
    attempt("Exporting", async () => {
      const own = host.files.filter((file) => file.source === "workspace");
      host.download("netweevil-profiles.yml", joinYaml(await Promise.all(own.map((file) => readProfileFile(host, file)))));
    });

  const use = (file: ProfileFile) =>
    attempt("Loading the profile", async () => {
      await host.use(file.path, file.profile_id ?? "");
      setNotice({ text: `${file.label ?? file.profile_id} is loaded and selected in the analyses.` });
    });
  const remove = (file: ProfileFile) =>
    setQuestion({
      text: `Delete ${file.label ?? file.file_name}?${file.active ? " It is loaded, so it is taken out of the analyses first." : ""}`,
      yes: "Delete",
      danger: true,
      run: () =>
        void attempt("Deleting", async () => {
          if (file.active) await host.unload(file.path);
          await host.call("DELETE", `/v1/workspace/profiles/${encodeURIComponent(file.file_name)}`);
          await host.refresh();
          if (draft?.path === file.path) setDraft(null);
          setNotice({ text: `${file.label ?? file.file_name} is deleted.` });
        }),
    });

  // Another part of the app asked for a profile.
  useEffect(() => {
    const wanted = request && takeRequest();
    if (!wanted) return;
    if (wanted.kind === "list") return setList(true);
    const file = host.files.find((entry) => entry.path === wanted.path);
    if (file) void (wanted.kind === "file" ? edit(file) : copy(file));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [request]);

  // On a small screen the panel covers the map; it steps aside while a point is being placed.
  const placing = useMapEdit() >= 0 && clickTarget() !== null;
  const editing = current && !list;
  const bar = (
    <>
      {question && (
        <div className="pc-message" role="alertdialog" aria-label={question.text}>
          <span>{question.text}</span>
          <button type="button" className={`btn btn-small${question.danger ? " pc-danger" : ""}`} autoFocus onClick={question.run}>
            {question.yes}
          </button>
          <button type="button" className="btn btn-quiet btn-small" onClick={() => setQuestion(null)}>
            Cancel
          </button>
        </div>
      )}
      {busy && (
        <div className="pc-message" role="status">
          {busy}
        </div>
      )}
      {notice && !busy && (
        <div className={`pc-message${notice.error ? " pc-problem" : ""}`} role={notice.error ? "alert" : "status"}>
          <span>{notice.text}</span>
          <button type="button" className="icon-btn" aria-label="Dismiss" onClick={() => setNotice(null)}>
            <Icon name="close" size={14} />
          </button>
        </div>
      )}
    </>
  );
  const shared = { host, templates, busy: busy !== null, attempt, setQuestion, setNotice, bar };
  return (
    <section className={`structured pc${editing ? "" : " pc-narrow"}${placing ? " pc-placing" : ""}`} aria-label="Profiles">
      {editing ? (
        <Editor key={current.key} draft={current} {...shared} onList={() => setList(true)} onDelete={remove} onDuplicate={(text) => replace(() => startDraft(renamed(text, freeId(`${String(headerOf(readYaml(text).value ?? {}).id ?? "profile")}_copy`, used), `${String(headerOf(readYaml(text).value ?? {}).label ?? "Profile")} (copy)`), { start: { label: String(headerOf(readYaml(text).value ?? {}).label ?? "Profile"), text } }))} />
      ) : (
        <>
          <header className="pc-head">
            <h2>Profiles</h2>
            <span className="spacer" />
            <button type="button" className="icon-btn" aria-label="Close profiles" title="Close" onClick={closeProfiles}>
              <Icon name="close" />
            </button>
          </header>
          {bar}
          <ProfileList host={host} templates={templates} busy={busy !== null} draft={current} onContinue={() => setList(false)} onEdit={edit} onCopy={copy} onUse={use} onDelete={remove} onTemplate={fromTemplate} onEmpty={fromNothing} onLoad={load} onExport={exportAll} />
        </>
      )}
    </section>
  );
}

// --- The list -------------------------------------------------------------------------------

function ProfileList({ host, templates, busy, draft: open, onContinue, onEdit, onCopy, onUse, onDelete, onTemplate, onEmpty, onLoad, onExport }: { host: ProfileHost; templates: ProfileTemplate[]; busy: boolean; draft: Draft | null; onContinue: () => void; onEdit: (file: ProfileFile) => void; onCopy: (file: ProfileFile) => void; onUse: (file: ProfileFile) => void; onDelete: (file: ProfileFile) => void; onTemplate: (template: ProfileTemplate) => void; onEmpty: (mode: string) => void; onLoad: (files: File[]) => void; onExport: () => void }) {
  const input = useRef<HTMLInputElement | null>(null);
  const [mode, setMode] = useState("car");
  const own = host.files.filter((file) => file.source === "workspace");
  const examples = host.files.filter((file) => file.source === "examples");
  const modeLabel = (value: string | null) => MODES.find((entry) => entry.value === value)?.label ?? value ?? "";
  const row = (file: ProfileFile) => (
    <li key={file.path} className="pc-file">
      <div className="pc-file-name">
        <strong>{file.label ?? file.file_name}</strong>
        <span className="hint">{file.error ? <span className="pc-problem">{file.error}</span> : [modeLabel(file.mode), file.profile_id, file.is_default ? "loaded, default" : file.active ? "loaded" : ""].filter(Boolean).join(" · ")}</span>
      </div>
      <div className="row-actions">
        {file.source === "workspace" && (
          <button type="button" className="btn btn-quiet btn-small" disabled={busy} onClick={() => onEdit(file)}>
            Edit
          </button>
        )}
        {!file.error && (
          <button type="button" className="btn btn-quiet btn-small" disabled={busy} onClick={() => onCopy(file)} title="Start a new profile from this one">
            Copy and change
          </button>
        )}
        {!file.error && !file.active && host.dataset && (
          <button type="button" className="btn btn-quiet btn-small" disabled={busy} onClick={() => onUse(file)} title={`Load it with ${host.dataset}`}>
            Use
          </button>
        )}
        {file.source === "workspace" && (
          <button type="button" className="btn btn-quiet btn-small" disabled={busy} aria-label={`Delete ${file.label ?? file.file_name}`} onClick={() => onDelete(file)}>
            Delete
          </button>
        )}
      </div>
    </li>
  );
  return (
    <div className="pc-scroll pc-list">
      {open && (
        <button type="button" className="btn btn-primary" onClick={onContinue}>
          Back to {String(headerOf(open.value).label ?? "the open profile")}
          {isDirty(open) ? " (not saved)" : ""}
        </button>
      )}
      <div className="pc-block">
        <h3>New profile</h3>
        <p className="hint">Start from a template and change what differs.</p>
        <div className="row-actions">
          {templates.map((template) => (
            <button key={template.template_id} type="button" className="btn btn-small" disabled={busy} title={template.description} onClick={() => onTemplate(template)}>
              {template.label.replace(/ \(([^)]*)default\)$/, "")}
            </button>
          ))}
        </div>
        <div className="pc-empty">
          <label className="field">
            <span>Or start empty</span>
            <select value={mode} onChange={(event) => setMode(event.target.value)}>
              {MODES.map((entry) => (
                <option key={entry.value} value={entry.value}>
                  {entry.label}
                </option>
              ))}
            </select>
          </label>
          <button type="button" className="btn btn-small" disabled={busy} onClick={() => onEmpty(mode)}>
            Start empty
          </button>
          <button type="button" className="btn btn-small" disabled={busy} onClick={() => input.current?.click()} title="One profile opens here; several are saved at once">
            <Icon name="upload" size={14} />
            Load YAML file
          </button>
          <input
            ref={input}
            type="file"
            hidden
            multiple
            accept=".yml,.yaml"
            aria-label="YAML files"
            onChange={(event) => {
              const files = [...(event.target.files ?? [])];
              event.target.value = "";
              if (files.length) onLoad(files);
            }}
          />
        </div>
      </div>
      <div className="pc-block">
        <div className="pc-block-head">
          <h3>Your profiles</h3>
          <span className="spacer" />
          {own.length > 0 && (
            <button type="button" className="btn btn-quiet btn-small" disabled={busy} onClick={onExport} title="All profiles in one file; load it here or in the other app">
              <Icon name="download" size={14} />
              Export all
            </button>
          )}
        </div>
        {own.length ? <ul>{own.map(row)}</ul> : <p className="hint">None saved yet.</p>}
        <p className="hint">{host.storedIn}</p>
      </div>
      {examples.length > 0 && (
        <details className="pc-block">
          <summary>Examples ({examples.length})</summary>
          <ul>{examples.map(row)}</ul>
        </details>
      )}
    </div>
  );
}

// --- The editor -----------------------------------------------------------------------------

type View = "form" | "both" | "yaml";

interface EditorProps {
  draft: Draft;
  host: ProfileHost;
  templates: ProfileTemplate[];
  busy: boolean;
  bar: ReactNode;
  attempt: (what: string, work: () => Promise<void>) => Promise<void>;
  setQuestion: (question: Question | null) => void;
  setNotice: (notice: { text: string; error?: boolean } | null) => void;
  onList: () => void;
  onDelete: (file: ProfileFile) => void;
  onDuplicate: (text: string) => void;
}

/** Which of the rule sections shows a rule. */
function ruleSection(form: Obj, path: string): string {
  const match = /^(speed_rules|exclude_rules|factors)(?:\.(\d+))?/.exec(path);
  if (!match) return "";
  const rule = rulesOf(form, match[1] as RuleList)[Number(match[2])];
  if (isSimple(rule, "highway") && !isSimple(rule, "highway", "")) return "roads";
  return isSimple(rule, "surface") || isSimple(rule, "smoothness") || isSimple(rule, "toll", "yes") ? "surfaces" : "rules";
}

const everything: ReadonlySet<string> = new Set(SECTIONS.flatMap((section) => [section.base, ...section.keys]));

function Editor({ draft: current, host, templates, busy, bar, attempt, setQuestion, setNotice, onList, onDelete, onDuplicate }: EditorProps) {
  const [view, setView] = useState<View>(() => (window.innerWidth >= 1280 ? "both" : "form"));
  const [reply, setReply] = useState<CheckReply | null>(null);
  const [checking, setChecking] = useState(false);
  const [openSections, setOpen] = useState<Record<string, boolean>>({ basics: true, roads: true });
  const scroll = useRef<HTMLDivElement | null>(null);
  const area = useRef<HTMLTextAreaElement | null>(null);

  const read = useMemo(() => readYaml(current.text), [current.text]);
  const value = read.value ?? current.value;
  const form = useMemo(() => toForm(value), [value]);
  const header = headerOf(value);
  const mode = String(header.mode ?? "car");
  const id = String(header.id ?? "");
  const own = host.files.find((file) => file.path === current.path) ?? null;
  const dirty = isDirty(current);

  const write = useCallback((text: string, extra: Partial<Draft> = {}) => {
    if (!draft) return;
    const parsed = readYaml(text).value;
    setDraft({ ...draft, text, value: parsed ?? draft.value, touched: draft.touched || text !== draft.text, ...extra });
  }, []);
  /** Writes the form's change into the newest text; controls may call this after others have changed it. */
  const onForm = useCallback(
    (next: Obj, extra: Partial<Draft> = {}) => {
      if (!draft) return;
      const before = readYaml(draft.text).value;
      if (!before) return;
      write(patchYaml(draft.text, before, fromForm(before, toForm(before), next)), extra);
    },
    [write],
  );

  // The engine checks every version of the text, shortly after typing stops.
  useEffect(() => {
    if (read.problem) return;
    let active = true;
    setChecking(true);
    const timer = setTimeout(() => {
      checkProfile(host, current.text).then(
        (found) => {
          if (!active) return;
          setReply(found);
          setChecking(false);
        },
        (cause) => {
          if (!active) return;
          setReply({ valid: false, issues: [{ severity: "error", path: "", message: messageOf(cause) }], document: null, dataset: null });
          setChecking(false);
        },
      );
    }, 300);
    return () => {
      active = false;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [current.text, read.problem !== null, host.dataset]);

  const present = useCallback((section: Section) => !section.addition || current.shown.includes(section.id) || hasSection(section, value), [current.shown, value]);
  const formIssues = useMemo(() => {
    const found: Issue[] = [];
    for (const section of SECTIONS) {
      if (section.addition && !hasSection(section, value)) continue;
      found.push(...validate(section.specs.filter((spec) => spec.kind !== "custom"), sectionValue(section, form), EMPTY_CONTEXT, section.base));
    }
    return found;
  }, [form, value]);
  const problems = useMemo(() => mergeIssues(formIssues, reply?.issues ?? []), [formIssues, reply]);
  const errors = problems.filter((problem) => problem.severity === "error");
  const attributes = reply?.dataset?.attributes ?? [];
  const controls = useMemo(() => sectionControls(problems, attributes), [problems, attributes]);

  const blocked = read.problem ? "The YAML cannot be read yet" : errors.length ? "Correct the problems first" : null;
  const inSection = (section: Section) => problems.filter((problem) => (["roads", "surfaces", "rules"].includes(section.id) ? ruleSection(form, problem.path) === section.id : sectionHas(section, problem.path)));

  const goTo = (problem: ProfileProblem) => {
    const section = SECTIONS.find((entry) => inSection(entry).includes(problem));
    if (section) {
      setOpen((prev) => ({ ...prev, [section.id]: true }));
      requestAnimationFrame(() => scroll.current?.querySelector(`[data-section="${section.id}"]`)?.scrollIntoView({ block: "start", behavior: "smooth" }));
    }
    showLine(problem.line ?? lineOfPath(current.text, problem.path));
  };
  const showLine = (line: number | null) => {
    const element = area.current;
    if (!element || !line) return;
    const lines = current.text.split("\n");
    const from = lines.slice(0, line - 1).reduce((sum, entry) => sum + entry.length + 1, 0);
    element.setSelectionRange(from, from + (lines[line - 1]?.length ?? 0));
    element.scrollTop = (element.scrollHeight / lines.length) * Math.max(0, line - 4);
  };

  // --- Saving ---

  // A changed id is another profile: it gets a file of its own.
  const target = own && own.source === "workspace" && own.profile_id === id ? own : null;
  const fileName = target?.file_name ?? fileNameOf(id);
  const twin = host.files.find((file) => file.profile_id === id && file.file_name !== fileName && file.source === "workspace");
  const store = async (overwrite: boolean): Promise<ProfileFile | null> => {
    const text = current.text;
    try {
      const saved = await host.call<ProfileFile>("POST", "/v1/workspace/profiles", { yaml: text, file_name: fileName, overwrite });
      if (draft?.key === current.key) setDraft({ ...draft, saved: text, path: saved.path });
      await host.refresh();
      return saved;
    } catch (cause) {
      if (statusOf(cause) !== 409 || overwrite) throw cause;
      return null;
    }
  };
  const save = (use: boolean, overwrite = target !== null) =>
    void attempt(use ? "Saving and loading the profile" : "Saving", async () => {
      const loaded = !!target?.active;
      const saved = await store(overwrite);
      if (!saved) {
        setQuestion({ text: `A profile is already saved as ${fileName}.`, yes: "Replace it", danger: true, run: () => save(use, true) });
        return;
      }
      if (use) {
        await host.use(saved.path, id);
        setNotice({ text: `${String(header.label)} is saved, loaded and selected in the analyses.` });
      } else setNotice({ text: loaded ? `Saved. The analyses still use the version loaded before; choose "Save and use" to load this one.` : `Saved as ${saved.file_name}.` });
    });

  // --- Drawing ---

  const toggle = (section: Section, open: boolean) => setOpen((prev) => ({ ...prev, [section.id]: open }));
  const body = (section: Section) => {
    const props = { form, onForm, issues: problems };
    if (section.id === "roads")
      return (
        <>
          <ClassTable {...props} matchKey="highway" rows={ROAD_CLASSES} title="Road class" />
          {["foot", "bicycle"].includes(mode) && <p className="hint">The grey speeds are for cars. Set one for every class the profile uses.</p>}
        </>
      );
    if (section.id === "surfaces")
      return (
        <>
          <ClassTable {...props} matchKey="surface" rows={SURFACES} title="Surface" />
          <ClassTable {...props} matchKey="smoothness" rows={SMOOTHNESS} title="Smoothness" />
          <ClassTable {...props} matchKey="toll" rows={TOLLS} title="Tolls" />
        </>
      );
    if (section.id === "rules") return <RuleLists {...props} attributes={attributes} />;
    return (
      <SchemaForm
        specs={section.specs}
        value={sectionValue(section, form)}
        onChange={(next) => onForm(section.base === "" ? next : { ...form, [section.base]: Object.keys(next).length ? next : undefined })}
        context={EMPTY_CONTEXT}
        issues={problems}
        controls={controls}
        scope={`profile:${section.id}`}
        base={section.base}
        elsewhere={everything}
      />
    );
  };
  const shownSections = SECTIONS.filter((section) => present(section) && (!section.modes || section.addition || section.modes.includes(mode)));
  const additions = SECTIONS.filter((section) => section.addition && !present(section));
  const set = (patch: Partial<Draft>) => draft && setDraft({ ...draft, ...patch });

  return (
    <div className={`pc-editor pc-${view}`}>
      <header className="pc-head">
        <button type="button" className="icon-btn" aria-label="All profiles" title="All profiles" onClick={onList}>
          <Icon name="chevron-left" />
        </button>
        <h2>{String(header.label ?? "Profile")}</h2>
        <span className="hint">{dirty ? "not saved" : current.saved === null ? "new" : "saved"}</span>
        <span className="spacer" />
        <div className="segmented" role="tablist" aria-label="View">
          {(
            [
              ["form", "Form"],
              ["both", "Both"],
              ["yaml", "YAML"],
            ] as [View, string][]
          ).map(([entry, label]) => (
            <button key={entry} type="button" role="tab" aria-selected={view === entry} className={view === entry ? "is-active" : undefined} onClick={() => setView(entry)}>
              {label}
            </button>
          ))}
        </div>
        <button type="button" className="icon-btn" aria-label="Close profiles" title="Close; the draft is kept" onClick={closeProfiles}>
          <Icon name="close" />
        </button>
      </header>
      {bar}
      {read.problem ? (
        <div className="pc-message pc-problem" role="alert">
          <button type="button" className="pc-link" onClick={() => showLine(read.problem!.line)}>
            {read.problem.line ? `YAML line ${read.problem.line}: ` : "YAML: "}
            {read.problem.message}
          </button>
          <span className="hint">The form waits until the YAML can be read.</span>
        </div>
      ) : (
        problems.length > 0 && (
          <ul className="pc-problems" aria-label="Problems">
            {problems.slice(0, 8).map((problem) => (
              <li key={`${problem.path}:${problem.message}`} className={problem.severity === "error" ? "pc-problem" : "pc-warning"}>
                <button type="button" className="pc-link" onClick={() => goTo(problem)}>
                  {problem.path && !problem.message.startsWith(problem.path.split(".")[0]) && <code>{problem.path} </code>}
                  {problem.message}
                </button>
              </li>
            ))}
            {problems.length > 8 && <li className="hint">and {problems.length - 8} more</li>}
          </ul>
        )
      )}
      <div className="pc-panes">
        {view !== "yaml" && (
          <div className="pc-scroll pc-form" ref={scroll}>
            <fieldset disabled={read.problem !== null || busy}>
              {shownSections.map((section) => {
                const found = inSection(section);
                const wrong = found.filter((problem) => problem.severity === "error").length;
                const open = openSections[section.id] ?? false;
                return (
                  <div className="group ed-fold" key={section.id} data-section={section.id}>
                    <div className="pc-section-head">
                      <button type="button" className="group-head" aria-expanded={open} onClick={() => toggle(section, !open)}>
                        <Icon name={open ? "chevron-down" : "chevron-right"} size={14} />
                        <span>{section.title}</span>
                        {found.length > 0 && <span className={wrong ? "count count-error" : "count"}>{wrong ? (wrong === 1 ? "1 problem" : `${wrong} problems`) : found.length === 1 ? "1 note" : `${found.length} notes`}</span>}
                      </button>
                      {section.addition && (
                        <button
                          type="button"
                          className="btn btn-quiet btn-small"
                          aria-label={`Remove ${section.title}`}
                          onClick={() => {
                            onForm(removeSection(section, form), { shown: current.shown.filter((entry) => entry !== section.id) });
                          }}
                        >
                          Remove
                        </button>
                      )}
                    </div>
                    {open && (
                      <div className="pc-section">
                        {section.text && <p className="hint">{section.text}</p>}
                        {section.modes && !section.modes.includes(mode) && <p className="hint pc-warning">This has no effect for this travel mode.</p>}
                        {body(section)}
                      </div>
                    )}
                  </div>
                );
              })}
              {additions.length > 0 && (
                <div className="pc-additions">
                  <h3>Add to this profile</h3>
                  <ul>
                    {additions.map((section) => (
                      <li key={section.id}>
                        <button
                          type="button"
                          className="btn btn-small"
                          aria-label={`Add ${section.title}`}
                          onClick={() => {
                            onForm(addSection(section, form, mode), { shown: [...current.shown, section.id] });
                            toggle(section, true);
                          }}
                        >
                          <Icon name="plus" size={14} />
                          Add
                        </button>
                        <span>
                          <strong>{section.title}</strong>
                          <span className="hint">
                            {section.text}
                            {section.modes && !section.modes.includes(mode) ? " Has no effect for this travel mode." : ""}
                          </span>
                        </span>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </fieldset>
          </div>
        )}
        {view !== "form" && <textarea ref={area} className="code pc-yaml" aria-label="Profile as YAML" aria-invalid={read.problem !== null} spellCheck={false} disabled={busy} wrap="off" value={current.text} onChange={(event) => write(event.target.value)} />}
      </div>
      <QuickCheck host={host} text={current.text} blocked={blocked} start={current.start} templates={templates} />
      <footer className="pc-foot">
        <button type="button" className="btn btn-primary" disabled={busy || checking || !!blocked || !host.dataset} title={blocked ?? (host.dataset ? `Load it with ${host.dataset} and select it in the analyses` : "Load a street network first")} onClick={() => save(true)}>
          Save and use
        </button>
        <button type="button" className="btn" disabled={busy || checking || !!blocked} title={blocked ?? undefined} onClick={() => save(false)}>
          Save
        </button>
        <button type="button" className="btn btn-quiet" disabled={busy || !!read.problem} onClick={() => onDuplicate(current.text)}>
          Duplicate
        </button>
        <button type="button" className="btn btn-quiet" disabled={busy} onClick={() => host.download(fileNameOf(id || "profile"), current.text)}>
          Download
        </button>
        {current.saved !== null && dirty && (
          <button type="button" className="btn btn-quiet" disabled={busy} onClick={() => set({ text: current.saved!, value: readYaml(current.saved!).value ?? current.value, shown: [] })}>
            Undo changes
          </button>
        )}
        {own?.source === "workspace" && (
          <button type="button" className="btn btn-quiet" disabled={busy} onClick={() => onDelete(own)}>
            Delete
          </button>
        )}
        <span className="hint">
          {own && own.profile_id !== id ? `The id changed, so saving makes another profile, ${fileName}.` : dirty || current.saved === null ? `Saving writes ${fileName}.` : `Saved as ${fileName}.`}
          {twin ? ` ${twin.file_name} has the same id; only one of the two can be loaded.` : ""}
        </span>
      </footer>
    </div>
  );
}
