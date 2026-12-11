/** The portion of OpenAPI used to build the operation browser. */
type Schema = {
  $ref?: string;
  type?: string | string[];
  allOf?: Schema[];
  oneOf?: Schema[];
  properties?: Record<string, Schema>;
  required?: string[];
  description?: string;
  enum?: string[];
  example?: unknown;
  default?: unknown;
  minimum?: number;
  maximum?: number;
};

interface Parameter {
  $ref?: string;
  in: "path" | "query";
  name: string;
  required?: boolean;
  description?: string;
  schema: Schema;
  example?: unknown;
}

interface Media {
  schema: Schema;
  example?: unknown;
  examples?: Record<string, { summary?: string; value: unknown }>;
}

interface Endpoint {
  summary: string;
  description?: string;
  operationId: string;
  parameters?: Parameter[];
  tags: string[];
  requestBody?: { required?: boolean; content: Record<string, Media> };
}

export interface ApiSpec {
  paths: Record<string, Record<string, Endpoint>>;
  components: { parameters: Record<string, Parameter>; schemas: Record<string, Schema> };
}

export interface Operation {
  method: string;
  path: string;
  id: string;
  title: string;
  description?: string;
  group: string;
  params: Parameter[];
  bodyTypes: string[];
  required?: boolean;
  examples: { label: string; value: unknown }[];
  fields: { name: string; required: boolean; schema: Schema }[];
}

export function operations(spec: ApiSpec): Operation[] {
  const { schemas, parameters } = spec.components;
  const resolve = (s: Schema) => s.$ref ? schemas[s.$ref.split("/").pop()!] : s;
  return Object.entries(spec.paths).flatMap(([path, verbs]) => Object.entries(verbs).flatMap(([verb, endpoint]) => {
    if (!endpoint.operationId || endpoint.tags[0] === "Documentation") return [];
    const media = endpoint.requestBody?.content["application/json"];
    const examples = Object.entries(media?.examples ?? {}).map(([name, item]) => ({ label: item.summary ?? name, value: item.value }));
    const schema = media && resolve(media.schema);
    const example = media?.example ?? schema?.example;
    if (example !== undefined) examples.unshift({ label: "Example", value: example });
    const fields = (schema?.allOf ?? (schema ? [schema] : [])).flatMap((part) => {
      const body = resolve(part);
      return Object.entries(body.properties ?? {}).map(([name, property]) => ({
        name, required: body.required?.includes(name) ?? false, schema: resolve(property),
      }));
    });
    // Conditional HTTP cache headers are not query parameters.
    const params = (endpoint.parameters ?? [])
      .map((p) => p.$ref ? parameters[p.$ref.split("/").pop()!] : p)
      .filter((p) => p.in === "path" || p.in === "query");
    return [{
      method: verb.toUpperCase(), path, id: endpoint.operationId, title: endpoint.summary,
      description: endpoint.description, group: endpoint.tags[0], params,
      bodyTypes: Object.keys(endpoint.requestBody?.content ?? {}), required: endpoint.requestBody?.required, examples, fields,
    }];
  }));
}

export function operationPath(op: Operation, values: Record<string, string>) {
  let path = op.path;
  const query = new URLSearchParams();
  for (const param of op.params) {
    const value = values[param.name]?.trim();
    if (!value) {
      if (param.required || param.in === "path") throw new Error(`Enter ${param.name}.`);
      continue;
    }
    if (param.in === "path") {
      if (value === "." || value === ".." || /[/\\]/.test(value)) throw new Error(`Invalid ${param.name}.`);
      path = path.replace(`{${param.name}}`, encodeURIComponent(value));
    } else {
      query.append(param.name, value);
    }
  }
  return query.size ? `${path}?${query}` : path;
}

export type Change = "close" | "set_edges" | "traffic";

export function streetScenario(id: string, names: string, kind: Change, value: number) {
  const streets = names.split("\n").map((name) => name.trim()).filter(Boolean);
  if (!streets.length) throw new Error("Enter at least one street name.");
  if (kind !== "close" && (!Number.isFinite(value) || value <= 0)) throw new Error("Enter a positive speed.");
  return {
    id,
    schema: "netweevil.scenario/1",
    changes: [{
      id: "roads",
      kind,
      where: { names: streets, required: true },
      ...(kind === "traffic" ? { factor: value / 100 } : kind === "set_edges" ? { set: { max_speed_kph: value } } : {}),
    }],
  };
}

export function comparisonBody(input: unknown, selected: unknown[], path?: string) {
  if (!input || typeof input !== "object" || Array.isArray(input)) throw new Error("Set up the analysis on the map first.");
  if (!selected.length) throw new Error("Choose a scenario to compare.");
  const body: Record<string, unknown> = { ...input, plan: { id: "comparison", scenarios: selected } };
  if (path === "/v1/simulation/run" && !body.simulation) body.simulation = body.scenario;
  delete body.scenario;
  delete body.plan_options;
  delete body.async;
  return body;
}

/** One request per profile, using only the coordinates these static routes accept. */
export function batchExamples(operation: string, rows: { body: unknown }[]) {
  const groups = new Map<string, number[][]>();
  const requests: unknown[] = [];
  let feed: Record<string, unknown> = {};
  for (const { body } of rows) {
    if (!body || typeof body !== "object" || !("request" in body)) continue;
    const { request, ...options } = body;
    if (operation === "transitBatch") {
      requests.push(request);
      feed = options;
      continue;
    }
    const { origin, destination } = request as { origin?: { lon: number; lat: number }; destination?: { lon: number; lat: number } } ?? {};
    if (!origin || !destination) continue;
    const pair = [origin.lon, origin.lat, destination.lon, destination.lat];
    if (!pair.every(Number.isFinite)) continue;
    const profile = "profile_id" in options && typeof options.profile_id === "string" ? options.profile_id : "";
    if (!groups.has(profile)) groups.set(profile, []);
    groups.get(profile)!.push(pair);
  }
  if (requests.length) return [{ label: "Map · Transit journeys", value: { ...feed, requests } }];
  return [...groups].map(([profile, pairs]) => ({
    label: "Map · " + (profile || "Route endpoints"),
    value: { ...(profile ? { profile_id: profile } : {}), request: { pairs } },
  }));
}

export function coordinateRows(text: string, width: 2 | 4) {
  const lines = text.trim().split(/\r?\n/);
  return lines.map((line, i) => {
    const values = line.trim().split(/\s*[,;\t]\s*| +/).map((token) => token ? Number(token) : NaN);
    if (values.length !== width || values.some((number, j) => !Number.isFinite(number) || Math.abs(number) > (j % 2 ? 90 : 180))) {
      throw new Error(`Check row ${i + 1}. Enter ${width} numbers in longitude, latitude order.`);
    }
    return values;
  });
}

export function prepareRequest(id: string, rows: string, field: string, resolution: number, profileId?: string) {
  const profile = profileId ? { profile_id: profileId } : {};
  if (id === "demandDistribute") {
    const features = JSON.parse(rows);
    if (features?.type !== "FeatureCollection" || !Array.isArray(features.features)) throw new Error("Provide a GeoJSON FeatureCollection.");
    if (!Number.isInteger(resolution) || resolution < 0 || resolution > 15) throw new Error("Choose a resolution from 0 to 15.");
    return { features, ...(field.trim() ? { value: field.trim() } : {}), resolution };
  }
  if (id === "matchTrace") {
    const observations = coordinateRows(rows, 2).map(([lon, lat], index) => ({ point: { id: "p" + index, lon, lat } }));
    if (observations.length < 2) throw new Error("Enter at least two observations.");
    return { ...profile, request: { trace_id: "trace", observations } };
  }
  if (id === "dispatch") {
    const vehicles = coordinateRows(rows, 2).map(([lon, lat], index) => ({ id: "vehicle_" + (index + 1), lon, lat }));
    const requests = coordinateRows(field, 2).map(([lon, lat], index) => ({ id: "pickup_" + (index + 1), pickup: { lon, lat } }));
    return { ...profile, request: { vehicles, requests } };
  }
  return { ...profile, request: { pairs: coordinateRows(rows, 4) } };
}
