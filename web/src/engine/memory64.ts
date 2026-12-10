/**
 * Whether one worker can have more than 4 GB here. That takes the 64-bit
 * engine module, which a site has only when it was built with
 * `scripts/build_web.sh --wasm64`, and a browser that accepts a 64-bit
 * WebAssembly memory.
 */

import { ABI64, createMemory } from "./abi";
import { PAGE_BYTES, WASM64_LIMIT_BYTES, WASM_LIMIT_BYTES } from "./budget";

/**
 * The largest maximum this browser accepts for a 64-bit memory, or 0 when it
 * has none. The memory starts at one page, so nothing is committed.
 */
export function largestMemory64(create: (initialPages: number, maximumPages: number) => unknown = (initial, maximum) => createMemory(initial, maximum, ABI64)): number {
  for (let bytes = WASM64_LIMIT_BYTES; bytes > WASM_LIMIT_BYTES; bytes -= 2 * 1024 ** 3) {
    try {
      create(1, bytes / PAGE_BYTES);
      return bytes;
    } catch {
      // No 64-bit memory, or a lower maximum.
    }
  }
  return 0;
}

/**
 * Whether the site has the module. Servers of single-page sites answer an
 * unknown address with the page itself, so the type is looked at too. A
 * copy the service worker stored counts when there is no connection.
 */
export async function moduleExists(url: string): Promise<boolean> {
  try {
    const response = await fetch(url, { method: "HEAD" });
    return response.ok && !(response.headers.get("content-type") ?? "").includes("text/html");
  } catch {
    return (await globalThis.caches?.match(url).catch(() => undefined)) !== undefined;
  }
}

/** Bytes one worker can have: 4 GB, or the browser's maximum with the 64-bit module. */
export async function workerLimit(module64Url: string): Promise<number> {
  const largest = largestMemory64();
  return largest > 0 && (await moduleExists(module64Url)) ? largest : WASM_LIMIT_BYTES;
}
