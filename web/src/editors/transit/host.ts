/**
 * What the feed panel needs from the app around it, whether it is open, and
 * the feeds and live data that the user chose for the transit tools. The web
 * console and the browser app each provide a `TransitFeedsHost`; the panel
 * is the same in both.
 */

import { useSyncExternalStore } from "react";
import { sidePanel } from "../sidePanels";
import { DEFAULT_CHOICE, type CatalogImportResult, type FeedChoice, type FeedOrigin, type FeedSet } from "./model";

/** A feed of the workspace, as `GET /v1/workspace` lists it. */
export interface WorkspaceFeed {
  feed_id: string;
  label?: string;
  loaded: boolean;
  stop_count: number;
  route_count: number;
  trip_count: number;
  service_start_date: string;
  service_days: number;
  origin?: FeedOrigin;
}

export interface ImportProgress {
  text: string;
  percent: number | null;
}

/** Keys that the user entered. Only the browser app keeps them; the console reads them from the server's environment or file. */
export interface KeyStore {
  /** The parts a feed needs, and whether each is saved. */
  parts(catalogId: string): Promise<{ parts: { name: string; saved: boolean }[]; help?: string | null }>;
  save(catalogId: string, values: Record<string, string>): Promise<void>;
  remove(catalogId: string): Promise<void>;
}

/** Who polls live data: the server (console), or this page (browser app). */
export type LiveControl =
  | { kind: "server" }
  | {
      kind: "page";
      running(): boolean;
      intervalS(): number;
      start(intervalS: number): Promise<void>;
      stop(): void;
      /** Last error of the page's own polling, such as a refused request. */
      problem(): string | null;
    };

export interface TransitFeedsHost {
  app: "console" | "browser";
  /** Sends a request to the API and returns its JSON; throws an `Error` with the API's message. */
  call<T>(method: "GET" | "POST" | "PUT" | "DELETE", path: string, body?: unknown): Promise<T>;
  feeds: WorkspaceFeed[];
  /** The loaded street network, for a clip; null when none is loaded. */
  datasetId: string | null;
  /** The part of the world on the map: west, south, east, north. */
  mapExtent(): [number, number, number, number] | null;
  /** Reads the workspace again. */
  refresh(): Promise<unknown>;
  /** Makes the catalogue readable; the browser app loads it on first use. */
  prepareCatalog(): Promise<void>;
  /** Downloads and imports catalogue feeds, and loads them. `files` holds files the user chose, by catalogue id, in place of a download. */
  importFeeds(request: Record<string, unknown>, progress: (step: ImportProgress) => void, files?: Record<string, File>): Promise<CatalogImportResult>;
  keys: KeyStore | null;
  /** The local feed proxy of the browser app. */
  proxy: { get(): string | null; set(address: string | null): void } | null;
  live: LiveControl;
  /** Moves the map to a rectangle. */
  showArea(bbox: [number, number, number, number]): void;
  /** Where keys and downloads are kept, for the line that says so. */
  storedIn: string;
}

// --- Open or closed, and which part ---

export type FeedsTab = "catalog" | "feeds" | "links" | "live" | "credits";

let open = false;
let tab: FeedsTab = "catalog";
const closeOthers = sidePanel("feeds", { isOpen: () => open, close: () => closeTransitFeeds() });
/** A catalogue id to show when the panel opens. */
let focus: string | null = null;
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function openTransitFeeds(next: FeedsTab = tab, catalogId: string | null = null): void {
  closeOthers();
  open = true;
  tab = next;
  focus = catalogId;
  changed();
}

export function closeTransitFeeds(): void {
  open = false;
  changed();
}

export function setFeedsTab(next: FeedsTab): void {
  tab = next;
  changed();
}

export function takeFocus(): string | null {
  const taken = focus;
  focus = null;
  return taken;
}

export function useTransitFeedsOpen(): boolean {
  return useSyncExternalStore(subscribe, () => open, () => open);
}

export function useFeedsTab(): FeedsTab {
  return useSyncExternalStore(subscribe, () => tab, () => tab);
}

// --- The choice of the transit tools ---

let choice: FeedChoice = DEFAULT_CHOICE;
const choiceListeners = new Set<() => void>();

export function getFeedChoice(): FeedChoice {
  return choice;
}

export function setFeedChoice(next: Partial<FeedChoice>): void {
  choice = { ...choice, ...next };
  for (const listener of choiceListeners) listener();
}

export function useFeedChoice(): FeedChoice {
  return useSyncExternalStore(
    (listener) => {
      choiceListeners.add(listener);
      return () => choiceListeners.delete(listener);
    },
    () => choice,
    () => choice,
  );
}

// --- Feed sets, read once and after each change ---

let sets: Record<string, FeedSet> = {};
let setsRead = false;
const setListeners = new Set<() => void>();

export function feedSets(): Record<string, FeedSet> {
  return sets;
}

export function setFeedSets(next: Record<string, FeedSet>): void {
  sets = next;
  setsRead = true;
  for (const listener of setListeners) listener();
}

/** Reads the feed sets once; later calls give what was read. */
export async function loadFeedSets(call: TransitFeedsHost["call"], again = false): Promise<Record<string, FeedSet>> {
  if (setsRead && !again) return sets;
  const reply = await call<{ feed_sets: Record<string, FeedSet> }>("GET", "/v1/transit-feed-sets");
  setFeedSets(reply.feed_sets ?? {});
  return sets;
}

export function useFeedSets(): Record<string, FeedSet> {
  return useSyncExternalStore(
    (listener) => {
      setListeners.add(listener);
      return () => setListeners.delete(listener);
    },
    () => sets,
    () => sets,
  );
}
