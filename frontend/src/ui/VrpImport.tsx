/** Fills the vehicle routing form from a problem file: VROOM JSON or a request of this API. */

import { useRef, useState } from "react";
import { isObj } from "../editors/schema";
import { setFormValue } from "../state/store";
import { importVrpProblem } from "../tools/planning";
import { Icon } from "./icons";

const count = (value: unknown) => (Array.isArray(value) ? value.length : 0);

export function VrpImport() {
  const input = useRef<HTMLInputElement | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const load = async (file: File | undefined) => {
    if (!file) return;
    try {
      const read = importVrpProblem(await file.text());
      setFormValue("vrp", "problem", read.problem);
      setFailed(false);
      const fleet = isObj(read.problem.fleet) ? read.problem.fleet : null;
      const summary = fleet ? `${count(read.problem.jobs)} jobs, ${count(read.problem.shipments)} shipments, ${count(fleet.vehicle_types)} vehicle types, ${count(fleet.depots)} depots.` : "";
      setMessage([`${file.name}:`, summary, ...read.notes].filter(Boolean).join(" "));
    } catch (error) {
      setFailed(true);
      setMessage(`${file.name} could not be read: ${(error as Error).message}.`);
    } finally {
      if (input.current) input.current.value = "";
    }
  };
  return (
    <div className="structured-tools">
      <div className="row-actions">
        <button type="button" className="btn btn-ghost btn-small" onClick={() => input.current?.click()} title="VROOM JSON, or a request of POST /v1/vrp">
          <Icon name="upload" />
          Open a problem file
        </button>
        <input ref={input} type="file" hidden accept=".json,application/json" aria-label="Problem file" onChange={(event) => void load(event.target.files?.[0])} />
      </div>
      {message && (
        <p className={failed ? "hint hint-error" : "hint"} role={failed ? "alert" : "status"}>
          {message}
        </p>
      )}
    </div>
  );
}
