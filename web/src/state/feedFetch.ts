/**
 * Requests to the servers of feed publishers, made by the page for the
 * engine (`crates/feedstore/src/relay.rs`).
 *
 * The rules:
 * - A request goes straight from this browser to the publisher's server,
 *   or to a proxy that the user runs on this computer. No other server sees
 *   it, and no key leaves the browser except to the publisher's own host.
 * - When a header holds a key, or the address does, the request asks for
 *   `redirect: "error"`: `fetch` cannot stop at a redirect and send the key
 *   only to the first host.
 * - No cookies, no referrer. Headers that a browser does not let a page set
 *   (`User-Agent`, `Accept-Encoding`) are left out. Conditional headers are
 *   left out too, so that the request needs no preflight; an answer whose
 *   `Last-Modified` is the one the engine knows counts as "unchanged".
 * - Error texts name the host and never the address or a header value.
 */

export interface WantedHeader {
  name: string;
  value: string;
  same_host_only: boolean;
}

/** A request of the engine (`feed_wanted`, `live_due`). */
export interface WantedRequest {
  url: string;
  head: boolean;
  headers: WantedHeader[];
  /** The address holds a key. */
  keyed: boolean;
  /** The address to show: without a key. */
  public_url: string;
  host: string;
}

/** What the engine gets back (`http_answer`, `live_deliver`). */
export interface PageAnswer {
  status: number;
  headers: [string, string][];
  body: Blob | null;
}

/** Headers that a page cannot set, or that the browser sets itself. */
const FORBIDDEN = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
  "dnt",
  "expect",
  "host",
  "keep-alive",
  "origin",
  "referer",
  "set-cookie",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "user-agent",
  "via",
]);

const CONDITIONAL = new Set(["if-none-match", "if-modified-since", "range", "if-range"]);

/** Response headers that the engine reads. */
const KEPT = ["etag", "last-modified", "retry-after", "content-range", "location"];

export interface FetchPlan {
  init: RequestInit;
  headers: Record<string, string>;
  /** The validators of the copy the engine has. */
  known: { etag?: string; lastModified?: string };
  /** Names of headers that were left out. */
  dropped: string[];
}

/** How the page sends one request. Pure, for tests. */
export function planFetch(request: WantedRequest): FetchPlan {
  const headers: Record<string, string> = {};
  const dropped: string[] = [];
  const known: FetchPlan["known"] = {};
  let keyHeader = false;
  for (const header of request.headers) {
    const name = header.name.toLowerCase();
    if (name === "if-none-match") known.etag = header.value;
    if (name === "if-modified-since") known.lastModified = header.value;
    if (FORBIDDEN.has(name) || name.startsWith("proxy-") || name.startsWith("sec-") || CONDITIONAL.has(name)) {
      dropped.push(header.name);
      continue;
    }
    headers[header.name] = header.value;
    if (header.same_host_only) keyHeader = true;
  }
  const keyed = request.keyed || keyHeader;
  return {
    headers,
    known,
    dropped,
    init: {
      method: request.head ? "HEAD" : "GET",
      headers,
      mode: "cors",
      credentials: "omit",
      referrerPolicy: "no-referrer",
      redirect: keyed ? "error" : "follow",
      // A keyed address stays out of the HTTP cache; other answers are
      // checked with the server, which costs no preflight.
      cache: keyed ? "no-store" : "no-cache",
    },
  };
}

/** A request that the browser could not make. The text has no address and no key. */
export class FetchRefused extends Error {
  constructor(
    message: string,
    readonly host: string,
    /** `network`: no answer at all, as when the server allows no requests from other pages. */
    readonly kind: "network" | "redirect" | "aborted",
  ) {
    super(message);
    this.name = "FetchRefused";
  }
}

export function refusedText(host: string, keyed: boolean): string {
  const redirect = keyed ? ", or it sent a request that carries your key to another address (that is stopped on purpose)" : "";
  return `The browser could not get an answer from ${host}. The server probably does not allow requests from other web pages (no CORS headers)${redirect}. Download the file yourself and choose it, or run the local feed proxy (scripts/feed_proxy.py).`;
}

/** The local proxy that the user runs, or null. Kept in this browser only. */
const PROXY_KEY = "netweevil.feedProxy";

export function proxyAddress(): string | null {
  try {
    return globalThis.localStorage?.getItem(PROXY_KEY) || null;
  } catch {
    return null;
  }
}

export function setProxyAddress(address: string | null): void {
  const clean = address?.trim().replace(/\/+$/, "") ?? "";
  if (clean && !/^http:\/\/(127\.0\.0\.1|localhost|\[::1\]):\d+$/.test(clean)) throw new Error("The proxy must be on this computer: http://127.0.0.1:<port>.");
  if (clean) localStorage.setItem(PROXY_KEY, clean);
  else localStorage.removeItem(PROXY_KEY);
}

export interface FetchOptions {
  signal?: AbortSignal;
  onProgress?: (receivedBytes: number, totalBytes: number | null) => void;
  /** Where a large body goes; a Blob in memory without it. */
  sink?: (stream: ReadableStream<Uint8Array>, onBytes: (bytes: number) => void) => Promise<Blob>;
  /** Use the local proxy, when one is set. */
  proxy?: string | null;
}

function keptHeaders(response: Response, prefix = ""): [string, string][] {
  const out: [string, string][] = [];
  for (const name of KEPT) {
    const value = response.headers.get(prefix + name);
    if (value != null) out.push([name, value]);
  }
  return out;
}

async function readBody(response: Response, total: number | null, options: FetchOptions): Promise<Blob> {
  if (!response.body) return new Blob([]);
  let received = 0;
  const onBytes = (bytes: number) => {
    received += bytes;
    options.onProgress?.(received, total);
  };
  if (options.sink) return options.sink(response.body, onBytes);
  const parts: Uint8Array<ArrayBuffer>[] = [];
  const reader = response.body.getReader();
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value as Uint8Array<ArrayBuffer>);
    onBytes(value.byteLength);
  }
  return new Blob(parts);
}

/**
 * Makes the request and reads the answer. The proxy answers with the real
 * status and headers under `x-netweevil-*`, and does not follow redirects:
 * the engine follows them with its own rules.
 */
export async function pageFetch(request: WantedRequest, options: FetchOptions = {}): Promise<PageAnswer> {
  const plan = planFetch(request);
  const proxy = options.proxy === undefined ? proxyAddress() : options.proxy;
  let response: Response;
  try {
    if (proxy) {
      response = await fetch(`${proxy}/fetch`, {
        method: "GET",
        mode: "cors",
        credentials: "omit",
        cache: "no-store",
        signal: options.signal,
        headers: { "X-Netweevil-Url": request.url, "X-Netweevil-Headers": JSON.stringify(plan.headers), "X-Netweevil-Head": request.head ? "1" : "0" },
      });
    } else {
      response = await fetch(request.url, { ...plan.init, signal: options.signal });
    }
  } catch (error) {
    if (options.signal?.aborted) throw new FetchRefused("cancelled", request.host, "aborted");
    if (proxy) throw new FetchRefused(`The local feed proxy at ${proxy} does not answer. Start it, or remove it under Feeds.`, request.host, "network");
    void error;
    throw new FetchRefused(refusedText(request.host, plan.init.redirect === "error"), request.host, "network");
  }
  const status = proxy ? Number(response.headers.get("x-netweevil-status") ?? response.status) : response.status;
  const headers = keptHeaders(response, proxy ? "x-netweevil-" : "");
  if (proxy && response.status !== 200 && !response.headers.get("x-netweevil-status")) {
    throw new FetchRefused(`The local feed proxy refused the request: ${(await response.text()).slice(0, 200)}`, request.host, "network");
  }
  // The engine's copy is current: the same as a 304, without a preflight.
  const lastModified = headers.find(([name]) => name === "last-modified")?.[1];
  const etag = headers.find(([name]) => name === "etag")?.[1];
  const same = status === 200 && ((plan.known.lastModified && lastModified === plan.known.lastModified) || (plan.known.etag && etag === plan.known.etag));
  if (same || request.head || status < 200 || status >= 300) {
    await response.body?.cancel().catch(() => undefined);
    return { status: same ? 304 : status, headers, body: null };
  }
  const length = Number(response.headers.get(proxy ? "x-netweevil-content-length" : "content-length"));
  // A compressed answer has the compressed length; the count is then only a guide.
  const total = Number.isFinite(length) && length > 0 && !response.headers.get("content-encoding") ? length : null;
  const body = await readBody(response, total, options);
  return { status, headers, body };
}

/** A body of JSON, a line break, and raw bytes, for the engine operations that take bytes. */
export async function framed(head: unknown, body: Blob | null): Promise<ArrayBuffer> {
  const text = new TextEncoder().encode(`${JSON.stringify(head)}\n`);
  const bytes = body ? new Uint8Array(await body.arrayBuffer()) : new Uint8Array();
  const out = new Uint8Array(text.byteLength + bytes.byteLength);
  out.set(text, 0);
  out.set(bytes, text.byteLength);
  return out.buffer;
}

/** Writes a stream to a file of the browser's private storage, outside the engine's own directory. */
export async function opfsSink(name: string): Promise<FetchOptions["sink"] & { remove(): Promise<void> }> {
  const root = await navigator.storage.getDirectory();
  const directory = await root.getDirectoryHandle("netweevil-downloads", { create: true });
  const sink = async (stream: ReadableStream<Uint8Array>, onBytes: (bytes: number) => void): Promise<Blob> => {
    const handle = await directory.getFileHandle(name, { create: true });
    const writable = await (handle as FileSystemFileHandle & { createWritable(): Promise<FileSystemWritableFileStream> }).createWritable();
    const reader = stream.getReader();
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        await writable.write(value as Uint8Array<ArrayBuffer>);
        onBytes(value.byteLength);
      }
      await writable.close();
    } catch (error) {
      await writable.abort().catch(() => undefined);
      throw error;
    }
    return handle.getFile();
  };
  return Object.assign(sink, {
    remove: async () => {
      await directory.removeEntry(name).catch(() => undefined);
    },
  });
}
