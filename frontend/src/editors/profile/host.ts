/**
 * What the profile creator needs from the app around it, and whether it is
 * open. The web console and the browser app each provide a `ProfileHost`;
 * the creator itself is the same in both.
 */

import { useSyncExternalStore } from "react";
import { sidePanel } from "../sidePanels";

/** A profile file as `GET /v1/workspace` lists it. */
export interface ProfileFile {
  path: string;
  file_name: string;
  source: string;
  profile_id: string | null;
  label: string | null;
  mode: string | null;
  error: string | null;
  active: boolean;
  is_default: boolean;
}

export interface ProfileTemplate {
  template_id: string;
  label: string;
  mode: string;
  description: string;
  yaml: string;
}

export interface ProfileHost {
  /** Sends a request to the API and returns its JSON; throws an `Error` with the API's message. */
  call<T>(method: "GET" | "POST" | "DELETE", path: string, body?: unknown): Promise<T>;
  files: ProfileFile[];
  /** The loaded dataset, or null when there is none to run a route on. */
  dataset: string | null;
  /** Reads the list of files again. */
  refresh(): Promise<unknown>;
  /** Loads the file with the dataset and selects the profile in the analyses. */
  use(path: string, profileId: string): Promise<void>;
  /** Takes the file out of the loaded selection, so it can be deleted. */
  unload(path: string): Promise<void>;
  /** Start and end of the route placed in the analyses, when there is one. */
  routeEnds(): { origin: [number, number]; destination: [number, number] } | null;
  /** Where profiles are kept, for the one line that says so. */
  storedIn: string;
  download(name: string, text: string): void;
}

/** What the creator is asked to show when it opens. */
export type ProfileRequest = { kind: "list" } | { kind: "file"; path: string } | { kind: "copy"; path: string };

let open = false;
let request: ProfileRequest | null = null;
const closeOthers = sidePanel("profiles", { isOpen: () => open, close: () => closeProfiles() });
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of listeners) listener();
}

/** Opens the creator; without a request it shows what it showed last. */
export function openProfiles(next: ProfileRequest | null = null): void {
  closeOthers();
  open = true;
  request = next;
  changed();
}

export function closeProfiles(): void {
  open = false;
  changed();
}

export function profilesOpen(): boolean {
  return open;
}

/** The request the creator was opened with, once. */
export function takeRequest(): ProfileRequest | null {
  const taken = request;
  request = null;
  return taken;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useProfilesOpen(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => open,
    () => open,
  );
}

/** The last request, for an open creator that is asked for another profile. */
export function useProfileRequest(): ProfileRequest | null {
  return useSyncExternalStore(
    subscribe,
    () => request,
    () => request,
  );
}

// --- The loaded selection --------------------------------------------------------------------

export interface LoadedProfiles {
  default_profile: string;
  profiles: string[];
}

/** The loaded selection with `path` in it. A file with the same profile id makes way, since an id is loaded once. */
export function selectionWith(loaded: LoadedProfiles, files: ProfileFile[], path: string, profileId: string): LoadedProfiles {
  const isTwin = (entry: string) => entry !== path && files.some((file) => file.path === entry && file.profile_id === profileId);
  const standard = isTwin(loaded.default_profile) ? path : loaded.default_profile;
  const others = loaded.profiles.filter((entry) => !isTwin(entry) && entry !== standard);
  return { default_profile: standard, profiles: path === standard || others.includes(path) ? others : [...others, path] };
}

/** The loaded selection without `path`; null when no other profile would be left. */
export function selectionWithout(loaded: LoadedProfiles, path: string): LoadedProfiles | null {
  const others = loaded.profiles.filter((entry) => entry !== path);
  if (loaded.default_profile !== path) return { default_profile: loaded.default_profile, profiles: others };
  return others.length ? { default_profile: others[0], profiles: others.slice(1) } : null;
}

export const LAST_PROFILE = "This is the only loaded profile. Load another one first.";
