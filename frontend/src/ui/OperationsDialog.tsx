import { parse } from "yaml";
import { joinUrl } from "../api/client";
import { currentPlan } from "../state/run";
import { getState } from "../state/store";
import { TOOL_BY_ID, TOOLS } from "../tools/registry";
import { Operations, type DialogProps, type Host } from "../workspace/Operations";
import { operations } from "../workspace/operationModel";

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

// Preserve binary exports and file uploads, which the JSON-only client decodes as text.
const send: Host["send"] = async (method, path, body, contentType = "application/json") => {
  const response = await fetch(joinUrl(getState().apiBase, path), {
    method,
    headers: body === undefined ? undefined : { "Content-Type": contentType },
    body: body instanceof File ? body : JSON.stringify(body),
  });
  if (!response.ok) {
    const text = await response.text();
    let detail;
    try { detail = JSON.parse(text).error; } catch { /* Plain text response */ }
    throw new Error(detail || text || `Request failed (${response.status})`);
  }
  return response.blob();
};

export function OperationsDialog(props: DialogProps) {
  const current = TOOL_BY_ID[getState().tool].path;
  const profile = getState().profileId ?? getState().service?.default_profile_id;
  return <Operations {...props} host={{ current, profile, catalog, analysis, send, parse }} />;
}
