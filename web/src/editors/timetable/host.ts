/**
 * What the timetable editor needs from the app around it, and whether it
 * is open. The web console and the browser app each provide a
 * `TimetableHost`; the editor itself is the same in both. Another panel
 * (a scenario planner, say) opens it for one edit with `openTimetable`.
 */

import { useSyncExternalStore } from "react";
import { sidePanel } from "../sidePanels";
import type { EditSummary, EditUse } from "./model";

/** An API error with its HTTP status, so that a version conflict (409) can be told apart. */
export class HostError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

export interface TimetableHost {
  /** Sends a request to the API and returns its JSON; throws a `HostError` with the API's message. */
  call<T>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T>;
  /** Sends a request whose answer is a file (a GTFS zip), with the response headers asked for. */
  file(method: "GET" | "POST", path: string, body: unknown, headers: string[]): Promise<{ blob: Blob; headers: Record<string, string | null> }>;
  /** Starts a workspace job and resolves when it has ended; throws when it failed. */
  job(path: string, body: unknown): Promise<{ message?: string; result?: unknown }>;
  /** The transit feeds that are loaded. */
  feeds: string[];
  /** The feed the transit tools use, if one is chosen. */
  feedId: string | null;
  /** The routing profiles that are loaded, for lines that follow the streets. */
  profiles: string[];
  /** A street dataset is loaded (needed to follow the streets and to write the ways). */
  streets: boolean;
  /** The part of the world the map shows, as west, south, east, north. */
  mapBounds(): [number, number, number, number] | null;
  /** Start and end of the route placed in the transit tools, when there is one. */
  routeEnds(): { origin: [number, number]; destination: [number, number] } | null;
  /** Departure date and time of the transit tools, as `YYYY-MM-DDTHH:MM`, or null. */
  departure(): string | null;
  /** Sets the edits that the transit tools apply (an empty list clears them). */
  useInTools(edits: EditUse[]): void;
  /** Builds the edited feeds as a separate feed and loads it. Returns what happened, in a sentence. */
  build(body: Record<string, unknown>): Promise<string>;
  /** Builds the rail tracks of the dataset, for lines that follow the rails. */
  buildTracks(): Promise<string>;
  /** Where edits are kept, for the one line that says so. */
  storedIn: string;
  download(name: string, data: Blob | string): void;
}

/** What the editor is asked to show when it opens. */
export type TimetableRequest =
  | { kind: "list" }
  | { kind: "edit"; editId: string; version?: number; variant?: string }
  /** A scenario of the old GTFS editor, converted to an edit. */
  | { kind: "scenario"; scenarioId: string };

let open = false;
let request: TimetableRequest | null = null;
const closeOthers = sidePanel("timetable", { isOpen: () => open, close: () => closeTimetable() });
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of listeners) listener();
}

/** Opens the editor; without a request it shows what it showed last. */
export function openTimetable(next: TimetableRequest | null = null): void {
  closeOthers();
  open = true;
  request = next;
  changed();
}

export function closeTimetable(): void {
  open = false;
  changed();
}

export function timetableOpen(): boolean {
  return open;
}

/** The request the editor was opened with, once. */
export function takeTimetableRequest(): TimetableRequest | null {
  const taken = request;
  request = null;
  return taken;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useTimetableOpen(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => open,
    () => open,
  );
}

export function useTimetableRequest(): TimetableRequest | null {
  return useSyncExternalStore(
    subscribe,
    () => request,
    () => request,
  );
}

/** A path of the edits API. */
export function editPath(editId: string, rest = ""): string {
  return `/v1/transit-edits/${encodeURIComponent(editId)}${rest}`;
}

/** How the edit pickers of forms read the stored edits; each app sets it once. */
let editsLister: (() => Promise<EditSummary[]>) | null = null;

export function setEditsLister(lister: () => Promise<EditSummary[]>): void {
  editsLister = lister;
}

export function listEdits(): Promise<EditSummary[]> {
  return editsLister ? editsLister() : Promise.resolve([]);
}
