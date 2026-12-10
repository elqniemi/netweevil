/**
 * A VROOM problem as a vehicle routing request of this app, so that it can
 * be edited in the same form. VROOM names places by coordinates on its
 * vehicles; here vehicles belong to depots, so each distinct start or end
 * becomes a depot.
 */

import { isObj, round6, type Obj } from "./schema";

type Pair = [number, number];

function location(value: unknown): Pair | null {
  return Array.isArray(value) && typeof value[0] === "number" && typeof value[1] === "number" ? [round6(value[0]), round6(value[1])] : null;
}

function windows(value: unknown): Obj[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const list = value.filter((entry): entry is number[] => Array.isArray(entry) && typeof entry[0] === "number").map((entry) => (typeof entry[1] === "number" ? { earliest_s: entry[0], latest_s: entry[1] } : { earliest_s: entry[0] }));
  return list.length ? list : undefined;
}

function numbers(value: unknown): number[] | undefined {
  return Array.isArray(value) && value.length && value.every((entry) => typeof entry === "number") ? (value as number[]) : undefined;
}

function words(value: unknown): string[] | undefined {
  return Array.isArray(value) && value.length ? value.map(String) : undefined;
}

function put(target: Obj, key: string, value: unknown): void {
  if (value !== undefined && value !== null) target[key] = value;
}

export function looksLikeVroom(value: unknown): boolean {
  return isObj(value) && Array.isArray(value.vehicles) && (Array.isArray(value.jobs) || Array.isArray(value.shipments)) && !("fleet" in value);
}

/** Whether every place of the problem is given by coordinates; a problem that only indexes its own matrices has no places to edit. */
export function vroomHasPlaces(problem: Obj): boolean {
  const jobs = Array.isArray(problem.jobs) ? problem.jobs : [];
  const vehicles = Array.isArray(problem.vehicles) ? problem.vehicles : [];
  return jobs.every((job) => isObj(job) && location(job.location)) && vehicles.every((vehicle) => isObj(vehicle) && (location(vehicle.start) || location(vehicle.end)));
}

export interface Converted {
  request: Obj;
  /** What the form does not carry over, in sentences. */
  notes: string[];
}

export function vroomToRequest(problem: Obj): Converted {
  const notes: string[] = [];
  const depots: Obj[] = [];
  const depotAt = new Map<string, string>();
  const depot = (pair: Pair): string => {
    const key = pair.join(",");
    let id = depotAt.get(key);
    if (!id) {
      id = `depot${depots.length + 1}`;
      depotAt.set(key, id);
      depots.push({ id, lon: pair[0], lat: pair[1] });
    }
    return id;
  };
  const vehicleTypes: Obj[] = [];
  for (const vehicle of (problem.vehicles as unknown[]).filter(isObj)) {
    const start = location(vehicle.start);
    const end = location(vehicle.end);
    const type: Obj = { type_id: `v${String(vehicle.id ?? vehicleTypes.length + 1)}`, count: 1 };
    if (start) type.depot = depot(start);
    else if (end) type.depot = depot(end);
    if (start && end && (start[0] !== end[0] || start[1] !== end[1])) type.end_depot = depot(end);
    if (start && !end) type.open_end = true;
    put(type, "capacity", numbers(vehicle.capacity));
    put(type, "skills", words(vehicle.skills));
    const shift = windows([vehicle.time_window])?.[0];
    put(type, "shift", shift);
    put(type, "max_stops", typeof vehicle.max_tasks === "number" ? vehicle.max_tasks : undefined);
    put(type, "max_duration_s", typeof vehicle.max_travel_time === "number" ? vehicle.max_travel_time : undefined);
    put(type, "max_distance_m", typeof vehicle.max_distance === "number" ? vehicle.max_distance : undefined);
    if (isObj(vehicle.costs)) {
      put(type, "fixed_cost", typeof vehicle.costs.fixed === "number" && vehicle.costs.fixed ? vehicle.costs.fixed : undefined);
      // VROOM's default of 3600 per hour means "cost is seconds", which is this app's time objective.
      put(type, "cost_per_hour", typeof vehicle.costs.per_hour === "number" && vehicle.costs.per_hour !== 3600 ? vehicle.costs.per_hour : undefined);
    }
    if (typeof vehicle.profile === "string" && vehicle.profile !== "car") notes.push(`Vehicle ${String(vehicle.id)} names the profile "${vehicle.profile}"; choose the travel profile of its type.`);
    const breaks = (Array.isArray(vehicle.breaks) ? vehicle.breaks : []).filter(isObj).flatMap((entry) => {
      const window = windows(entry.time_windows)?.[0];
      return window && typeof window.latest_s === "number" && typeof entry.service === "number" ? [{ earliest_s: window.earliest_s, latest_s: window.latest_s, duration_s: entry.service }] : [];
    });
    if (breaks.length) type.breaks = breaks;
    vehicleTypes.push(type);
  }
  const jobs: Obj[] = [];
  let priorities = false;
  for (const entry of (Array.isArray(problem.jobs) ? problem.jobs : []).filter(isObj)) {
    const at = location(entry.location);
    if (!at) continue;
    const job: Obj = { id: String(entry.id ?? jobs.length + 1), lon: at[0], lat: at[1] };
    put(job, "delivery", numbers(entry.delivery) ?? numbers(entry.amount));
    put(job, "pickup", numbers(entry.pickup));
    put(job, "service_s", typeof entry.service === "number" && entry.service ? entry.service : undefined);
    put(job, "skills", words(entry.skills));
    put(job, "time_windows", windows(entry.time_windows));
    if (typeof entry.priority === "number" && entry.priority > 0) priorities = true;
    jobs.push(job);
  }
  const shipments: Obj[] = [];
  for (const entry of (Array.isArray(problem.shipments) ? problem.shipments : []).filter(isObj)) {
    const side = (value: unknown): Obj | null => {
      if (!isObj(value)) return null;
      const at = location(value.location);
      if (!at) return null;
      const out: Obj = { lon: at[0], lat: at[1] };
      put(out, "service_s", typeof value.service === "number" && value.service ? value.service : undefined);
      put(out, "time_windows", windows(value.time_windows));
      return out;
    };
    const pickup = side(entry.pickup);
    const delivery = side(entry.delivery);
    if (!pickup || !delivery) continue;
    const shipment: Obj = { id: `s${String((isObj(entry.pickup) && entry.pickup.id) ?? shipments.length + 1)}`, pickup, delivery };
    put(shipment, "amount", numbers(entry.amount));
    put(shipment, "skills", words(entry.skills));
    shipments.push(shipment);
  }
  if (priorities) notes.push("Job priorities are not carried over; mark jobs that may be skipped under their settings and give them a value.");
  if (problem.matrices !== undefined || problem.matrix !== undefined) notes.push("The problem's own matrices are not used; travel times come from the street network.");
  const request: Obj = { fleet: { depots, vehicle_types: vehicleTypes } };
  if (jobs.length) request.jobs = jobs;
  if (shipments.length) request.shipments = shipments;
  return { request, notes };
}
