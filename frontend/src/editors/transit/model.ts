/**
 * The feed catalogue, several feeds and live data: types of the API and the
 * pure functions that both apps use. Nothing here talks to a server.
 */

// --- The catalogue (`GET /v1/transit-catalog`) ---

export type CatalogKind = "gtfs" | "gtfs-flex" | "gtfs-rt" | "gbfs" | "siri" | "siri-json" | "netex" | "unknown";

export interface CatalogFeed {
  id: string;
  region: string;
  name: string;
  kind: CatalogKind;
  country?: string;
  provider?: string;
  usable: boolean;
  reason?: string;
  needs_key: boolean;
  realtime_sources: number;
  /** `unknown` when the catalogue does not have it. */
  license: string;
  attribution?: string;
  bbox?: [number, number, number, number];
  mirrored: boolean;
  /** Feeds of the workspace that came from this one. */
  feed_ids: string[];
}

export interface CatalogSearch {
  revision: Record<string, string>;
  total: number;
  offset: number;
  unknown_extent?: number;
  feeds: CatalogFeed[];
  /** One line that credits the catalogues. */
  credits?: string;
}

export interface CatalogFeedDetail extends CatalogFeed {
  url?: string;
  key_help?: string;
  key_variable?: string;
  operators?: string[];
  license_details?: {
    spdx?: string;
    url?: string;
    publisher?: { name?: string; url?: string };
    attribution_text?: string;
    attributions?: unknown[];
  };
  options?: {
    drop_agency_names?: string[];
    keep_agency_names?: string[];
    drop_shapes?: boolean;
    extend_calendar?: boolean;
    not_applied?: string[];
  };
  realtime?: { url?: string; entities?: string[]; usable: boolean; reason?: string; needs_key: boolean; license?: string }[];
  provenance?: { source: string; record?: string; url_override?: boolean };
  download?: { size_bytes?: number; downloaded_at?: string; checked_at?: string; source?: string } | null;
}

export interface CatalogFilters {
  q: string;
  country: string;
  kind: string;
  /** Only feeds with live data. */
  realtime: boolean;
  /** Only feeds that can be imported. */
  usable: boolean;
  /** West, south, east, north; only feeds whose area meets it. */
  bbox: [number, number, number, number] | null;
}

export const EMPTY_FILTERS: CatalogFilters = { q: "", country: "", kind: "", realtime: false, usable: true, bbox: null };

/** The path of a catalogue search. Empty filters are left out. */
export function catalogPath(filters: CatalogFilters, limit = 50, offset = 0): string {
  const query = new URLSearchParams();
  if (filters.q.trim()) query.set("q", filters.q.trim());
  if (filters.country.trim()) query.set("country", filters.country.trim().toUpperCase());
  if (filters.kind) query.set("kind", filters.kind);
  if (filters.realtime) query.set("realtime", "true");
  if (filters.usable) query.set("usable", "true");
  if (filters.bbox) query.set("bbox", filters.bbox.map((value) => value.toFixed(4)).join(","));
  query.set("limit", String(limit));
  if (offset > 0) query.set("offset", String(offset));
  return `/v1/transit-catalog?${query.toString()}`;
}

/** `GET /v1/transit-catalog/feeds/{region}/{name}` of a catalogue id. */
export function catalogFeedPath(id: string): string {
  const at = id.indexOf("/");
  const region = at < 0 ? id : id.slice(0, at);
  const name = at < 0 ? "" : id.slice(at + 1);
  return `/v1/transit-catalog/feeds/${encodeURIComponent(region)}/${encodeURIComponent(name)}`;
}

export function formatSize(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes)) return "size not known";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} kB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

/** The licence as the user should read it before a download. */
export function licenceText(license: string | undefined): string {
  return !license || license === "unknown" ? "unknown (the catalogue does not say; check with the publisher before you use the data)" : license;
}

// --- The import (`POST /v1/transit-catalog/import`) ---

export interface CatalogImportForm {
  name: string;
  serviceStart: string;
  serviceDays: number | null;
  /** Clip to the loaded street network. */
  clip: boolean;
  bufferM: number;
  extendCalendar: boolean;
  mirror: boolean;
  force: boolean;
}

export const DEFAULT_IMPORT: CatalogImportForm = { name: "", serviceStart: "", serviceDays: null, clip: true, bufferM: 1000, extendCalendar: false, mirror: false, force: false };

/** The import request of a form. Options left at their default are not sent. */
export function importRequest(feeds: string[], form: CatalogImportForm, datasetId: string | null): Record<string, unknown> {
  const request: Record<string, unknown> = { feeds };
  if (form.name.trim() && feeds.length === 1) request.name = form.name.trim();
  if (form.serviceStart) request.service_start = form.serviceStart;
  if (form.serviceDays != null && form.serviceDays > 0) request.service_days = Math.round(form.serviceDays);
  if (form.clip && datasetId) request.clip = { dataset: datasetId, buffer_m: form.bufferM };
  if (form.extendCalendar) request.extend_calendar = true;
  if (form.mirror) request.mirror = true;
  if (form.force) request.force = true;
  return request;
}

export interface ImportedCatalogFeed {
  feed_id: string;
  service_start_date: string;
  service_days: number;
  stop_count: number;
  route_count: number;
  trip_count: number;
  loaded: boolean;
  notes: string[];
  rebuild: string[];
  origin?: FeedOrigin;
}

export interface CatalogImportResult {
  feeds: ImportedCatalogFeed[];
  failed: { catalog_id: string; error: string }[];
}

/** Where a feed of the workspace came from (`origin` of a feed). */
export interface FeedOrigin {
  catalog_id: string;
  url: string;
  source?: string;
  downloaded_at: string;
  size_bytes: number;
  license: string;
  attribution?: string;
  other_options?: string[];
}

// --- Several feeds and live data in a request ---

export type RealtimeMode = "off" | "auto" | "required";

/** What the user chose in a transit tool. The default sends what was sent before. */
export interface FeedChoice {
  /** `one`: the feed of the tool; `several`: `feedIds`; `set`: a saved feed set. */
  kind: "one" | "several" | "set";
  feedIds: string[];
  feedSet: string;
  /** Keep the runs that several feeds have (`duplicates: "keep"`). */
  keepDuplicates: boolean;
  realtime: RealtimeMode;
}

export const DEFAULT_CHOICE: FeedChoice = { kind: "one", feedIds: [], feedSet: "", keepDuplicates: false, realtime: "off" };

/** True when the choice adds nothing to a request. */
export function isPlainChoice(choice: FeedChoice | null | undefined): boolean {
  if (!choice) return true;
  return choice.kind === "one" && !choice.keepDuplicates && choice.realtime === "off";
}

/** Why a choice cannot run, or null. */
export function choiceProblem(choice: FeedChoice | null | undefined): string | null {
  if (!choice) return null;
  if (choice.kind === "several" && choice.feedIds.length === 0) return "Choose at least one timetable.";
  if (choice.kind === "set" && !choice.feedSet) return "Choose a feed set.";
  return null;
}

/**
 * The body with the feeds and live data of the choice. A plain choice gives
 * the body unchanged, so requests without the new fields stay the same.
 * `feed_id` is replaced by `feed_ids` or `feed_set` when the choice names
 * several feeds.
 */
export function withFeedChoice<T extends Record<string, unknown>>(body: T, choice: FeedChoice | null | undefined): T {
  if (!choice || isPlainChoice(choice)) return body;
  const next: Record<string, unknown> = { ...body };
  if (choice.kind === "several") {
    delete next.feed_id;
    if (choice.feedIds.length === 1) next.feed_id = choice.feedIds[0];
    else next.feed_ids = [...choice.feedIds];
  } else if (choice.kind === "set") {
    delete next.feed_id;
    next.feed_set = choice.feedSet;
  }
  if (choice.keepDuplicates && choice.kind !== "one") next.duplicates = "keep";
  if (choice.realtime !== "off") next.realtime = choice.realtime;
  return next as T;
}

/** The feed ids that a choice uses, for a check that they are loaded. */
export function choiceFeedIds(choice: FeedChoice | null | undefined, feedId: string | null, sets: Record<string, FeedSet>): string[] {
  if (!choice || choice.kind === "one") return feedId ? [feedId] : [];
  if (choice.kind === "several") return choice.feedIds;
  return sets[choice.feedSet]?.feed_ids ?? [];
}

export interface FeedSet {
  label?: string;
  feed_ids: string[];
}

/** A feed set id: letters, digits, `-` and `_`. */
export function feedSetId(text: string): string {
  return text
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

// --- Links between feeds ---

export type LinkReason = "correction" | "same_id" | "same_station" | "same_name" | "nearby";

export interface LinkStop {
  feed_id: string;
  stop_id: string;
}

export interface StopLink {
  from: LinkStop;
  from_name: string;
  to: LinkStop;
  to_name: string;
  distance_m: number;
  time_s: number;
  reason: LinkReason;
}

export interface LinkCorrection {
  from: LinkStop;
  to: LinkStop;
  time_s?: number;
  distance_m?: number;
  forbidden?: boolean;
  both_ways?: boolean;
}

export interface LinkCorrections {
  schema_version: 1;
  links: LinkCorrection[];
}

export const REASON_TEXT: Record<LinkReason, string> = {
  correction: "a correction",
  same_id: "the same shared stop id",
  same_station: "the same station",
  same_name: "the same name, close together",
  nearby: "only the distance",
};

export const REASON_COLOR: Record<LinkReason, string> = {
  correction: "#7c3aed",
  same_id: "#0f766e",
  same_station: "#2563eb",
  same_name: "#ca8a04",
  nearby: "#dc2626",
};

function sameStop(a: LinkStop, b: LinkStop): boolean {
  return a.feed_id === b.feed_id && a.stop_id === b.stop_id;
}

function samePair(correction: LinkCorrection, from: LinkStop, to: LinkStop): boolean {
  return (sameStop(correction.from, from) && sameStop(correction.to, to)) || (sameStop(correction.from, to) && sameStop(correction.to, from));
}

/** The corrections with one for the pair replaced (or removed with `null`). */
export function setCorrection(corrections: LinkCorrections, from: LinkStop, to: LinkStop, next: Omit<LinkCorrection, "from" | "to"> | null): LinkCorrections {
  const links = corrections.links.filter((link) => !samePair(link, from, to));
  if (next) links.push({ from, to, both_ways: true, ...next });
  return { schema_version: 1, links };
}

export function correctionOf(corrections: LinkCorrections, from: LinkStop, to: LinkStop): LinkCorrection | null {
  return corrections.links.find((link) => samePair(link, from, to)) ?? null;
}

// --- Results ---

export interface LegRealtime {
  status: "no_data" | "live" | "added" | "replaced";
  scheduled_departure_s?: number;
  scheduled_arrival_s?: number;
  departure_delay_s?: number;
  arrival_delay_s?: number;
}

export interface RealtimeReport {
  mode: RealtimeMode;
  used: boolean;
  feeds: { feed_id: string; used: boolean; data_time?: string; age_s?: number; reason?: string }[];
  cancellations?: { feed_id: string; route_id: string; route_short_name: string; trip_id: string; headsign: string; stop_id: string; stop_name: string; scheduled_departure_s: number }[];
  alerts?: { feed_id: string; alert_id: string; header?: string; description?: string; url?: string; cause?: string; effect?: string; leg_indexes?: number[] }[];
}

export interface FeedCredit {
  feed_id?: string;
  catalog_id: string;
  license: string;
  attribution?: string;
}

export interface FeedUse {
  feed_id: string;
  agency_timezone: string;
  service_start_date: string;
  service_end_date: string;
  in_service: boolean;
  merged_run_count?: number;
  merged_into?: string[];
}

/** The credits of a transit answer: `service.credit` or `service.credits`. */
export function answerCredits(service: unknown): FeedCredit[] {
  if (!service || typeof service !== "object") return [];
  const value = service as { credit?: FeedCredit; credits?: FeedCredit[]; feed_id?: string };
  if (Array.isArray(value.credits)) return value.credits;
  if (value.credit) return [{ feed_id: value.feed_id, ...value.credit }];
  return [];
}

/** One line of a credit: who, under which licence. */
export function creditLine(credit: FeedCredit): string {
  // Some feeds repeat the same names many times in their attribution; each is shown once.
  const who = [...new Set((credit.attribution ?? "").split(";").map((part) => part.trim()).filter(Boolean))].join("; ") || credit.catalog_id;
  const license = credit.license === "unknown" ? "licence unknown" : credit.license;
  return `${who} (${license})`;
}

/** A delay as the user reads it: `+3 min`, `-1 min`, `on time`. */
export function delayText(seconds: number | null | undefined): string {
  if (seconds == null) return "";
  const minutes = Math.round(seconds / 60);
  if (minutes === 0) return "on time";
  return minutes > 0 ? `+${minutes} min` : `${minutes} min`;
}

/** What a ride's live state says, in a few words. */
export function legLiveText(realtime: LegRealtime | null | undefined): string {
  if (!realtime) return "";
  switch (realtime.status) {
    case "live": {
      const delay = realtime.departure_delay_s ?? realtime.arrival_delay_s;
      return `live ${delayText(delay)}`.trim();
    }
    case "added":
      return "live: extra run";
    case "replaced":
      return "live: changed route";
    default:
      return "schedule (no live data for this run)";
  }
}

/** Age of live data: `40 s`, `3 min`. */
export function ageText(ageS: number | null | undefined): string {
  if (ageS == null) return "";
  if (ageS < 120) return `${Math.max(0, Math.round(ageS))} s`;
  if (ageS < 7200) return `${Math.round(ageS / 60)} min`;
  return `${Math.round(ageS / 3600)} h`;
}

// --- Live data status (`GET /v1/transit-realtime`) ---

export interface SourceStatus {
  source: string;
  last_attempt?: string | null;
  last_success?: string | null;
  data_time?: string | null;
  age_s?: number | null;
  entity_count: number;
  byte_count: number;
  fetch_ms?: number | null;
  consecutive_failures: number;
  last_error?: string;
  next_attempt?: string | null;
  match_rate?: number;
}

export interface RealtimeStatus {
  polling: boolean;
  interval_s?: number;
  max_age_s: number;
  feeds: { feed_id: string; usable: boolean; reason?: string; data_time?: string | null; age_s?: number | null; changed_run_count: number; sources: SourceStatus[] }[];
}

// --- The catalogues (NOTICE-feed-catalogues.md) ---

export interface CatalogueNotice {
  source: string;
  urls: string[];
  /** Licence of the data. */
  license: string;
  licenseUrl?: string;
  uses: string;
}

/** The sources of the catalogue, as the notice file lists them. */
export const CATALOGUE_NOTICES: CatalogueNotice[] = [
  {
    source: "Feed list of Transitous",
    urls: ["https://github.com/public-transport/transitous"],
    license: "CC0-1.0",
    uses: "The JSON files of feeds/: which feeds exist, their options, licences and live data",
  },
  {
    source: "license.json of Transitous",
    urls: ["https://api.transitous.org/gtfs/license.json"],
    license: "No licence stated",
    uses: "File names, licences and attribution texts",
  },
  {
    source: "Transitland Atlas",
    urls: ["https://github.com/transitland/transitland-atlas", "https://www.transit.land"],
    license: "CC-BY-4.0",
    licenseUrl: "https://creativecommons.org/licenses/by/4.0/",
    uses: "Addresses, licences and operators of the DMFR records that the feed list names",
  },
  {
    source: "Mobility Database",
    urls: ["https://mobilitydatabase.org"],
    license: "CC0-1.0",
    uses: "Addresses, licences and extents of the records that the feed list names",
  },
];

/** The paragraphs of the notice file after its table. */
export const CATALOGUE_NOTICE_TEXT: string[] = [
  "NetWeevil changed the data: it joins the sources into one file, keeps only the records that the feed list names, and removes access keys.",
  "NetWeevil uses the Transitous feed list. NetWeevil contains no program code of these projects. The projects do not endorse NetWeevil and do not support it.",
  "The timetables are not part of NetWeevil. Each publisher sets the licence of its feed. NetWeevil shows the licence before a download and the attribution with the results. You must follow the licence of each feed that you use.",
];
