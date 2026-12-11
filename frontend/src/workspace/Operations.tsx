import { useEffect, useRef, useState } from "react";
import { prepareRequest, batchExamples, comparisonBody, operationPath, streetScenario, type Change, type Operation } from "./operationModel";
import "./operations.css";

export interface DialogProps {
  onClose: () => void;
  initialGroup?: "planner" | "all";
  operationId?: string;
}

type Analysis = {
  label: string;
  path: string;
  requests: { label: string; body: unknown }[];
  error: string | null;
};

export interface Host {
  current: string;
  profile?: string;
  analysis: (path: string) => Analysis | undefined;
  catalog: () => Promise<Operation[]>;
  send: (method: string, path: string, body?: unknown, contentType?: string) => Promise<Blob>;
  parse: (text: string) => unknown;
}

const planner = "Scenario planner";
const compare = "compareRoadChanges";
const pretty = (value: unknown) => JSON.stringify(value, null, 2);
const message = (e: unknown) => e instanceof Error ? e.message : String(e);

export function Operations({ onClose, initialGroup, operationId, host }: DialogProps & { host: Host }) {
  const ref = useRef<HTMLDialogElement>(null);
  const [catalog, setCatalog] = useState<Operation[]>([]);
  const [problem, setProblem] = useState("");
  const [group, setGroup] = useState(initialGroup === "planner" ? planner : "");
  const [query, setQuery] = useState("");
  const [id, setId] = useState(operationId ?? (initialGroup === "planner" ? compare : ""));
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  useEffect(() => {
    let stopped = false;
    host.catalog().then((items) => {
      if (!stopped) setCatalog(items);
    }).catch((e) => setProblem(message(e)));
    return () => { stopped = true; };
  }, [host.catalog]);

  const selected = catalog.find((item) => item.id === id);
  const needle = query.trim().toLowerCase();
  const options = [{ id: compare, title: "Compare scenarios", group: planner, path: "", method: "" }, ...catalog]
    .filter((item) => (!group || item.group === group) && [item.title, item.group, item.path, item.method, item.id].join(" ").toLowerCase().includes(needle));
  const groups = [...new Set(catalog.map((item) => item.group))].sort();
  const bodyRef = useRef<HTMLDivElement>(null);
  function open(next: string) {
    setId(next);
    bodyRef.current?.scrollTo(0, 0);
    bodyRef.current?.focus();
  }
  return <dialog ref={ref} className="nw-ops" onCancel={(event) => { event.preventDefault(); if (!busy) onClose(); }}
    onKeyDown={(event) => event.stopPropagation()} aria-label={group || "All operations"}>
    <div className="ops-bar">
      <h2>{group || "All operations"}</h2>
      <button type="button" disabled={busy} onClick={onClose}>Close</button>
    </div>
    <div className="ops-content">
      <div className="ops-nav">
        <label>Find an operation<input type="search" value={query} onChange={(e) => setQuery(e.target.value)} /></label>
        <select aria-label="Operation group" value={group} onChange={(e) => setGroup(e.target.value)}>
          <option value="">All operations</option>
          {groups.map((name) => <option key={name}>{name}</option>)}
        </select>
        <div className="ops-list">
          {options.map((item) => <button key={item.id} disabled={busy} type="button" aria-current={id === item.id ? "page" : undefined}
            onClick={() => open(item.id)}>{item.title}</button>)}
          {!options.length && <p>No matches. Try a different group or search term.</p>}
        </div>
      </div>
      <div className="ops-main" ref={bodyRef} tabIndex={-1}>
        {problem ? <p role="alert">{problem}</p> : id === compare ? <Planner host={host} busy={busy} setBusy={setBusy} /> :
          selected ? <OperationForm key={id} op={selected} host={host} busy={busy} setBusy={setBusy} /> :
          catalog.length ? <>
            <h3>Choose an operation</h3>
            <p>Search by task or endpoint. Select a group to browse its tools.</p>
            <div className="ops-groups">{groups.map((name) => <button key={name} onClick={() => {
              setGroup(name); setQuery(""); open(name === planner ? compare : catalog.find((item) => item.group === name)!.id);
            }}>{name}</button>)}</div>
          </> : <p role="status">Loading operations…</p>}
      </div>
    </div>
  </dialog>;
}

interface FormProps { host: Host; busy: boolean; setBusy: (busy: boolean) => void }

function useReply(setBusy: FormProps["setBusy"]) {
  const [error, setError] = useState("");
  const [reply, setReply] = useState<{ text: string; blob: Blob; data?: unknown }>();
  async function run(action: () => Promise<Blob>) {
    setBusy(true);
    setError("");
    setReply(undefined);
    try {
      const blob = await action();
      const json = blob.type.includes("json");
      const readable = json || blob.type.startsWith("text/");
      const data = json && blob.size && blob.size < 2_000_000 ? JSON.parse(await blob.text()) : undefined;
      const text = data !== undefined ? pretty(data) : readable ? await blob.slice(0, 50000).text() : "";
      setReply({ text, blob, data });
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  return { error, reply, run };
}

function Output({ result, id }: { result: ReturnType<typeof useReply>; id: string }) {
  const { reply, error } = result;
  const [href, setHref] = useState("");
  useEffect(() => {
    if (!reply) return;
    const url = URL.createObjectURL(reply.blob);
    setHref(url);
    return () => URL.revokeObjectURL(url);
  }, [reply]);
  if (error) return <p role="alert">{error}</p>;
  if (!reply) return null;
  const { text, blob } = reply;
  const ext = blob.type.includes("json") ? "json" : blob.type.includes("arrow") ? "arrow" : blob.type.split(";")[0].split("/")[1] || "bin";
  return <section className="ops-output">
    <div className="ops-actions">
      <strong role="status">{blob.size ? "Result" : "Done"}</strong>
      {blob.size > 0 && <a href={href} download={id + "." + ext}>Download ({blob.size.toLocaleString()} bytes)</a>}
    </div>
    {text && <pre tabIndex={0}>{text.slice(0, 50000)}{text.length > 50000 || (reply.data === undefined && blob.size > 50000) ? "\n… Download the full result." : ""}</pre>}
  </section>;
}

type Saved = { id: string; label?: string; version: number };
type Comparison = {
  indicators?: { name: string; unit?: string; group?: string; category?: string; baseline: number | null; values: { scenario: string; value: number | null }[] }[];
  scenarios?: { id: string; changed_edges?: number; warnings?: string[]; error?: { error: string }; scenario?: { changed_edges: number; warnings?: string[] } }[];
};

function Indicators({ value }: { value?: Comparison }) {
  if (!value?.scenarios?.length) return null;
  const number = (n: number | null) => n == null ? "—" : n.toLocaleString(undefined, { maximumFractionDigits: 2 });
  return <section>
    {value.scenarios.map((scenario) => <p key={scenario.id}>
      <strong>{scenario.id}</strong> · {scenario.error?.error ?? `${scenario.scenario?.changed_edges ?? scenario.changed_edges ?? 0} directed edges changed`}
      {(scenario.scenario?.warnings ?? scenario.warnings)?.map((warning) => <span key={warning}> {warning}</span>)}
    </p>)}
    {Boolean(value.indicators?.length) && <div className="ops-table"><table>
      <thead><tr><th>Measure</th><th>Baseline</th>{value.scenarios.map((item) => <th key={item.id}>{item.id}</th>)}</tr></thead>
      <tbody>{value.indicators!.map((item, index) => <tr key={index}>
        <th>{[item.name.replaceAll("_", " "), item.group, item.category, item.unit].filter(Boolean).join(" · ")}</th>
        <td>{number(item.baseline)}</td>
        {value.scenarios!.map((scenario) => <td key={scenario.id}>{number(item.values.find((row) => row.scenario === scenario.id)?.value ?? null)}</td>)}
      </tr>)}</tbody>
    </table></div>}
  </section>;
}

function Planner({ host, busy, setBusy }: FormProps) {
  const [kind, setKind] = useState<Change>("close");
  const [id, setId] = useState("road_change");
  const [names, setNames] = useState("");
  const [amount, setAmount] = useState("30");
  const [saved, setSaved] = useState<Saved[]>([]);
  const [loadError, setLoadError] = useState("");
  const [selection, setSelection] = useState<string[]>([]);
  const [revision, setRevision] = useState(0);
  const result = useReply(setBusy);
  const [input] = useState(() => {
    const unsupported = ["/v1/h3/aggregate", "/v1/height", "/v1/scenario-batch", "/v1/traffic/live?wait=true"];
    const active = unsupported.includes(host.current) ? undefined : host.analysis(host.current);
    if (active?.path === "/v1/simulation") return { ...active, path: "/v1/simulation/run" };
    return active ?? host.analysis("/v1/route")!;
  });
  const [index, setIndex] = useState(0);
  useEffect(() => {
    let stopped = false;
    host.send("GET", "/v1/planner/scenarios").then((response) => response.text()).then((text) => {
      if (!stopped) setSaved(JSON.parse(text));
    }).catch((e) => { if (!stopped) setLoadError(message(e)); });
    return () => { stopped = true; };
  }, [host.send, revision]);
  function draft() {
    if (!id.trim()) throw new Error("Name the scenario.");
    return streetScenario(id.trim(), names, kind, Number(amount));
  }
  function execute(action: "save" | "check" | "compare") {
    void result.run(async () => {
      if (action === "save") {
        const response = await host.send("POST", "/v1/planner/scenarios", { document: draft(), expected_version: 0 });
        setRevision((n) => n + 1);
        return response;
      }
      const scenarios: unknown[] = names.trim() ? [draft(), ...selection.filter((name) => name !== id.trim())] : selection;
      if (!scenarios.length) throw new Error("Enter a street or select a saved scenario.");
      if (action === "check") return host.send("POST", "/v1/planner/resolve", { plan: { id: "preview", scenarios } });
      return host.send("POST", input.path, comparisonBody(input.requests[index]?.body, scenarios, input.path));
    });
  }
  return <>
    <h3>Compare scenarios</h3>
    <p>Test a street change against the original network. The dataset stays unchanged.</p>
    <fieldset disabled={busy}>
      <label>Scenario ID<input value={id} onChange={(e) => setId(e.target.value)} /></label>
      <label>Street names, one per line<textarea rows={2} value={names} onChange={(e) => setNames(e.target.value)} /></label>
      <div className="ops-fields">
        <label>Change<select value={kind} onChange={(e) => {
          setKind(e.target.value as Change); setAmount(e.target.value === "traffic" ? "50" : "30");
        }}>
          <option value="close">Close streets</option>
          <option value="set_edges">Set speed limit</option>
          <option value="traffic">Change traffic speed</option>
        </select></label>
        {kind !== "close" && <label>{kind === "traffic" ? "Speed (% of normal)" : "Limit (km/h)"}
          <input type="number" min="1" value={amount} onChange={(e) => setAmount(e.target.value)} /></label>}
      </div>
      <div className="ops-actions"><button onClick={() => execute("save")}>Save as new scenario</button></div>
      {loadError && <p role="alert">{loadError}</p>}
      {saved.length > 0 && <div><strong>Include saved scenarios</strong>
        {saved.map((doc) => <label key={doc.id} className="ops-check">
          <input type="checkbox" checked={selection.includes(doc.id)} onChange={(e) => setSelection(e.target.checked ? [...selection, doc.id] : selection.filter((v) => v !== doc.id))} />
          {doc.label || doc.id} (v{doc.version})
        </label>)}
      </div>}
      <h4>{input.label}</h4>
      {input.requests.length > 1 && <label>Input<select value={index} onChange={(e) => setIndex(Number(e.target.value))}>
        {input.requests.map((req, i) => <option key={i} value={i}>{req.label}</option>)}
      </select></label>}
      {!input.requests.length && <p>Set up {input.label} on the map first. {input.error}</p>}
      <div className="ops-actions">
        <button onClick={() => execute("check")}>Check changes</button>
        <button className="ops-primary" disabled={!input.requests.length} onClick={() => execute("compare")}>Compare with baseline</button>
      </div>
    </fieldset>
    {busy && <p role="status">Working…</p>}
    <Indicators value={result.reply?.data as Comparison} />
    <Output result={result} id="scenario" />
  </>;
}

function OperationForm({ op, host, busy, setBusy }: FormProps & { op: Operation }) {
  const [values, setValues] = useState<Record<string, string>>({});
  const [type, setType] = useState(op.bodyTypes[0]);
  const [examples] = useState(() => {
    const fromMap = ["routeBarebonesBatch", "arrowRoutes", "transitBatch"].includes(op.id)
      ? batchExamples(op.id, host.analysis(op.id === "transitBatch" ? "/v1/transit-route" : "/v1/route")?.requests ?? [])
      : host.analysis(op.path)?.requests.map((item) => ({ label: "Map · " + item.label, value: item.body })) ?? [];
    return [...fromMap, ...op.examples];
  });
  const [source, setSource] = useState(examples.length ? "0" : "");
  const [text, setText] = useState(() => examples.length ? pretty(examples[0].value) : op.required ? "{}" : "");
  const [file, setFile] = useState<File>();
  const [preparing, setPreparing] = useState(false);
  const result = useReply(setBusy);
  const json = type === "application/json";
  function submit() {
    if (preparing) return;
    void result.run(async () => {
      const path = operationPath(op, values);
      let body: unknown = file;
      if (json && text.trim()) {
        try { body = JSON.parse(text); } catch { body = host.parse(text); }
      } else if (json) {
        body = undefined;
      }
      if (op.required && body === undefined) throw new Error(json ? "Enter the request." : "Select a file.");
      const destructive = op.method === "DELETE" || op.id === "activateSelection" || op.id === "reloadSelection" || op.method === "PUT" || values.overwrite === "true" || op.id === "restoreDatasetState";
      if (destructive && !window.confirm(`${op.title}?\n${path}`)) throw new Error("Cancelled.");
      return host.send(op.method, path, body, type);
    });
  }
  return <>
    <h3>{op.title}</h3>
    <code>{op.method} {op.path}</code>
    {op.description && <details><summary>How it works</summary><p>{op.description}</p></details>}
    <form onSubmit={(event) => { event.preventDefault(); submit(); }}>
      <fieldset disabled={busy}>
        {op.params.length > 0 && <div className="ops-fields">
          {op.params.map((p) => {
            const props = {
              value: values[p.name] ?? "", required: p.required,
              onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLSelectElement>) => setValues({ ...values, [p.name]: event.target.value }),
            };
            const choices = p.schema.enum ?? (p.schema.type === "boolean" ? ["true", "false"] : null);
            const numeric = p.schema.type === "number" || p.schema.type === "integer";
            return <label key={p.name}>{p.name.replaceAll("_", " ")}{p.required ? " *" : ""}
              {choices ? <select {...props}><option value="">{p.required ? "Choose…" : String(p.schema.default ?? "Default")}</option>
                {choices.map((choice) => <option key={choice} value={choice}>{choice}</option>)}</select> :
                <input {...props} type={numeric ? "number" : "text"} step={p.schema.type === "integer" ? "1" : "any"}
                  min={p.schema.minimum} max={p.schema.maximum} placeholder={String(p.example ?? p.schema.default ?? "")} />}
              {p.description && <small>{p.description}</small>}
            </label>;
          })}
        </div>}
        {op.bodyTypes.length > 1 && <label>Input format<select value={type} onChange={(e) => { setType(e.target.value); setPreparing(false); }}>
          {op.bodyTypes.map((name) => <option key={name}>{name}</option>)}
        </select></label>}
        {json ? <>
          {["matchTrace", "dispatch", "demandDistribute", "routeBarebonesBatch", "arrowRoutes"].includes(op.id) &&
            <PrepareRequest onToggle={setPreparing} id={op.id} profile={host.profile} onReady={(value) => { setSource(""); setText(pretty(value)); }} />}
          {examples.length > 0 && <label>Start from<select value={source} onChange={(e) => { setSource(e.target.value); setText(pretty(examples[Number(e.target.value)].value)); }}>
            <option value="" disabled>Replace request…</option>
            {examples.map((item, index) => <option key={index} value={index}>{item.label}</option>)}
          </select></label>}
          <label>Request (JSON or YAML)<textarea className="ops-code" rows={10} value={text} onChange={(e) => { setSource(""); setText(e.target.value); }} required={op.required} spellCheck={false} /></label>
          {op.fields.length > 0 && <details><summary>Request fields</summary>
            {op.fields.map(({ name, required, schema }) => <p key={name}>
              <strong>{name}</strong> {required ? "(required)" : ""} {schema.enum?.join(", ") ?? schema.type} {schema.description}
            </p>)}
          </details>}
        </> : type ? <label>Input file<input type="file" required={op.required} onChange={(e) => {
          const selected = e.target.files?.[0];
          setFile(selected);
          if (selected && op.id === "uploadFile") setValues({ ...values, name: selected.name });
        }} /></label> : null}
        <div className="ops-actions"><button className="ops-primary" disabled={preparing} type="submit">{busy ? "Working…" : op.method === "DELETE" ? "Delete…" : "Run operation"}</button></div>
      </fieldset>
    </form>
    <Output result={result} id={op.id} />
  </>;
}

function PrepareRequest({ id, profile, onReady, onToggle }: { onToggle: (open: boolean) => void; id: string; profile?: string; onReady: (value: unknown) => void }) {
  const [rows, setRows] = useState("");
  const [field, setField] = useState("");
  const [resolution, setResolution] = useState(9);
  const [error, setError] = useState("");
  const demand = id === "demandDistribute";
  const dispatch = id === "dispatch";
  const trace = id === "matchTrace";
  const label = demand ? "GeoJSON FeatureCollection" : dispatch ? "Vehicle positions" : trace ? "GPS observations in travel order" : "Route endpoints";
  const details = useRef<HTMLDetailsElement>(null);
  return <details ref={details} onToggle={(e) => onToggle(e.currentTarget.open)}>
    <summary>{demand ? "Use a GeoJSON file" : "Paste coordinates"}</summary>
    <div className="ops-prepare">
      {demand && <input aria-label="GeoJSON file" type="file" accept=".geojson,.json" onChange={async (event) => {
        const file = event.target.files?.[0];
        if (file) try { setRows(await file.text()); } catch (e) { setError(message(e)); }
      }} />}
      <label>{label}
        {!demand && <small>{trace || dispatch ? "One longitude, latitude pair per line." : "One route per line. Enter start longitude, latitude, end longitude, latitude."}</small>}
        <textarea value={rows} rows={4} onChange={(e) => setRows(e.target.value)} />
      </label>
      {dispatch && <label>Pickup positions<textarea value={field} rows={3} onChange={(e) => setField(e.target.value)} /></label>}
      {demand && <div className="ops-fields">
        <label>Value property<input value={field} placeholder="Count each feature once" onChange={(e) => setField(e.target.value)} /></label>
        <label>H3 resolution<input type="number" min={0} max={15} value={resolution} onChange={(e) => setResolution(Number(e.target.value))} /></label>
      </div>}
      <button type="button" onClick={() => {
        try {
          onReady(prepareRequest(id, rows, field, resolution, profile));
          setError("");
          details.current!.open = false;
        } catch (e) { setError(message(e)); }
      }}>Use these inputs</button>
      {error && <p role="alert">{error}</p>}
    </div>
  </details>;
}
