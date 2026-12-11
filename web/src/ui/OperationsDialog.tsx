import { parse } from "yaml";
import { engine } from "../state/engine";
import { currentPlan } from "../state/run";
import { getState } from "../state/store";
import { TOOL_BY_ID, TOOLS } from "../tools/catalog";
import { Operations, type DialogProps, type Host } from "../../../frontend/src/workspace/Operations";
import { operations } from "../../../frontend/src/workspace/operationModel";

let loaded: ReturnType<Host["catalog"]> | undefined;
const catalog = () => loaded ??= fetch(new URL("../../../docs/api/openapi.yaml", import.meta.url))
  .then(async response => {
    if (!response.ok) throw new Error("Could not load the operation list. Reopen it to try again.");
    return operations(parse(await response.text()));
  }).catch(error => {
    loaded = undefined;
    throw error;
  });

const analysis: Host["analysis"] = (path) => {
  const tool = TOOLS.find((item) => item.path === path && item.method === "POST" && (item.build || item.buildEach));
  if (!tool) return;
  return { label: tool.label, path, ...currentPlan(tool.id) };
};

const send: Host["send"] = async (method, path, body, contentType = "application/json") => {
  const response = await engine().call(method, path, body instanceof File ? await body.arrayBuffer() : body, { contentType });
  return new Blob([response.raw], { type: response.contentType ?? "application/octet-stream" });
};

export function OperationsDialog(props: DialogProps) {
  const current = TOOL_BY_ID[getState().tool].path;
  const profile = getState().profileId ?? getState().service?.default_profile_id;
  return <Operations {...props} host={{ current, profile, catalog, analysis, send, parse }} />;
}
