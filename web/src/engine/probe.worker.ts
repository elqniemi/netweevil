/**
 * Finds out how much memory this tab can really get. A WebAssembly memory
 * is grown in steps and every page of each step is written to, so the
 * system has to back it. The worker ends afterwards, which gives all of it
 * back.
 */

const PAGE = 65536;
const STEP_PAGES = 2048; // 128 MiB

interface ProbeRequest {
  targetBytes: number;
  /** A step slower than this means the system is short of memory. */
  slowStepMs: number;
}

const scope = self as unknown as { onmessage: ((event: MessageEvent<ProbeRequest>) => void) | null; postMessage(message: unknown): void };

scope.onmessage = (event) => {
  const { targetBytes, slowStepMs } = event.data;
  // The largest maximum the browser accepts for a 32-bit memory.
  let maximumPages = 65536;
  let memory: WebAssembly.Memory | null = null;
  while (maximumPages >= 256) {
    try {
      memory = new WebAssembly.Memory({ initial: 1, maximum: maximumPages });
      break;
    } catch {
      maximumPages = Math.floor(maximumPages / 2);
    }
  }
  if (!memory) {
    scope.postMessage({ maximumBytes: 0, committedBytes: 0, stoppedBy: "failed" });
    return;
  }
  const wanted = Math.min(maximumPages, Math.floor(targetBytes / PAGE));
  let pages = 1;
  let stoppedBy: "target" | "failed" | "slow" = "target";
  while (pages < wanted) {
    const step = Math.min(STEP_PAGES, wanted - pages);
    const started = performance.now();
    try {
      memory.grow(step);
    } catch {
      stoppedBy = "failed";
      break;
    }
    const bytes = new Uint8Array(memory.buffer, pages * PAGE, step * PAGE);
    for (let at = 0; at < bytes.length; at += 4096) bytes[at] = 1;
    pages += step;
    if (performance.now() - started > slowStepMs) {
      stoppedBy = "slow";
      break;
    }
  }
  scope.postMessage({ maximumBytes: maximumPages * PAGE, committedBytes: pages * PAGE, stoppedBy });
};
