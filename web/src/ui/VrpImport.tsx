/** Fills the vehicle routing form from a problem file: VROOM JSON, a request of this API, VRPLIB or Solomon. */

import { useRef, useState } from "react";
import { isObj, type Obj } from "../editors/schema";
import { looksLikeVroom, vroomHasPlaces, vroomToRequest } from "../editors/vroom";
import { engine } from "../state/engine";
import { getForm, setForm, useStore } from "../state/store";
import { Icon } from "./icons";

/** A problem read from a benchmark file. Its positions are in the file's own units, not on the map. */
export interface InstanceSource {
  name: string;
  /** The file, kept so that the engine solves it with the distances it defines. */
  text: string;
}

export function instanceSource(): InstanceSource | null {
  const source = getForm("vrp").instance;
  return isObj(source) && typeof source.text === "string" ? (source as unknown as InstanceSource) : null;
}

async function readProblem(file: File): Promise<{ problem: Obj; instance: InstanceSource | null; notes: string[] }> {
  const text = await file.text();
  const trimmed = text.trimStart();
  if (trimmed.startsWith("{")) {
    const parsed = JSON.parse(text) as unknown;
    if (!isObj(parsed)) throw new Error("The file is not a JSON object.");
    if (looksLikeVroom(parsed)) {
      if (!vroomHasPlaces(parsed)) return { problem: { vroom: parsed }, instance: null, notes: ["This VROOM problem gives its own matrices instead of places, so it is sent as it is. It can be edited as JSON."] };
      const converted = vroomToRequest(parsed);
      return { problem: converted.request, instance: null, notes: converted.notes };
    }
    const request = isObj(parsed.request) ? parsed.request : parsed;
    if (!isObj(request.fleet) && !Array.isArray(request.jobs)) throw new Error("The file is neither a VROOM problem nor a vehicle routing request.");
    return { problem: request, instance: null, notes: [] };
  }
  // VRPLIB and Solomon files are read by the engine, which also solves them.
  const reply = await engine().op<{ name: string; request: Obj; clients: number }>("vrp_instance_read", { text });
  return { problem: reply.data.request, instance: { name: reply.data.name || file.name, text }, notes: [] };
}

export function VrpImport() {
  const input = useRef<HTMLInputElement | null>(null);
  const source = useStore((s) => s.form.vrp?.instance) as InstanceSource | undefined;
  const [message, setMessage] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const load = async (file: File | undefined) => {
    if (!file) return;
    try {
      const read = await readProblem(file);
      setForm("vrp", "problem", read.problem);
      setForm("vrp", "instance", read.instance ?? undefined);
      const fleet = isObj(read.problem.fleet) ? read.problem.fleet : {};
      const count = (value: unknown) => (Array.isArray(value) ? value.length : 0);
      setFailed(false);
      setMessage([`${file.name}: ${count(read.problem.jobs)} jobs, ${count(read.problem.shipments)} shipments, ${count(fleet.vehicle_types)} vehicle types, ${count(fleet.depots)} depots.`, ...read.notes].join(" "));
    } catch (error) {
      setFailed(true);
      setMessage(`${file.name} could not be read: ${(error as Error).message}`);
    }
  };
  return (
    <div className="structured-tools">
      <div className="row-actions">
        <button type="button" className="btn btn-quiet btn-small" onClick={() => input.current?.click()} title="VROOM JSON, a request of POST /v1/vrp, VRPLIB (.vrp) or Solomon (.txt)">
          <Icon name="upload" size={14} />
          Open a problem file
        </button>
        <input ref={input} type="file" hidden accept=".json,.vrp,.txt,.sol" onChange={(event) => void load(event.target.files?.[0]).then(() => (event.target.value = ""))} />
      </div>
      {message && (
        <p className={failed ? "hint hint-error" : "hint"} role="status">
          {message}
        </p>
      )}
      {source && (
        <p className="note">
          {source.name} is a benchmark problem: its positions are in the file's own units and it is solved on the distances the file defines, not on the street network. Counts, capacities, amounts, service times and time windows can be changed here; positions cannot.{" "}
          <button type="button" className="btn btn-quiet btn-small" onClick={() => setForm("vrp", "instance", undefined)}>
            Treat positions as longitude and latitude
          </button>
        </p>
      )}
    </div>
  );
}
