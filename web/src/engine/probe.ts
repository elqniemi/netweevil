/** What the memory probe found, and the automatic limit that follows from it. */

const GIB = 1024 ** 3;

export interface ProbeResult {
  /** Largest WebAssembly memory the browser lets a task declare. */
  maximumBytes: number;
  /** Memory the probe got and wrote to. */
  committedBytes: number;
  /** `target`: all that was asked for. `failed`: the browser refused more. `slow`: the system began to struggle. */
  stoppedBy: "target" | "failed" | "slow";
  targetBytes: number;
  /** Device memory the browser reported when the probe ran. */
  deviceGib: number | null;
  measuredAt: number;
}

/** How much the probe asks for: half of the reported device memory, or 4 GB where the browser does not report it. */
export function probeTarget(deviceGib: number | null): number {
  return deviceGib === null ? 4 * GIB : Math.min(4 * GIB, Math.max(GIB, deviceGib * 0.5 * GIB));
}

/**
 * The automatic memory limit. Half of the reported device memory, and never
 * more than the probe could get. Where the browser reports nothing, half of
 * what the probe got. Browsers report at most 8 GB, so this is at most
 * 4 GB; more is the user's choice.
 */
export function automaticLimit(deviceGib: number | null, probe: ProbeResult | null): number {
  const rule = Math.max(GIB, (deviceGib ?? 4) * 0.5 * GIB);
  if (!probe || probe.committedBytes <= 0) return rule;
  const measured = deviceGib === null ? probe.committedBytes * 0.5 : probe.committedBytes;
  return Math.max(GIB / 2, Math.min(rule, measured));
}

export function probeMemory(targetBytes: number, deviceGib: number | null, slowStepMs = 1500): Promise<ProbeResult> {
  return new Promise((resolve, reject) => {
    const worker = new Worker(new URL("./probe.worker.ts", import.meta.url), { type: "module" });
    const end = () => worker.terminate();
    worker.onmessage = (event: MessageEvent<{ maximumBytes: number; committedBytes: number; stoppedBy: ProbeResult["stoppedBy"] }>) => {
      end();
      resolve({ ...event.data, targetBytes, deviceGib, measuredAt: Date.now() });
    };
    worker.onerror = (event) => {
      end();
      reject(new Error(event.message || "the memory probe stopped"));
    };
    worker.postMessage({ targetBytes, slowStepMs });
  });
}

const KEY = "netweevil.web.memory-probe";
const WEEK_MS = 7 * 24 * 3600 * 1000;

export function savedProbe(deviceGib: number | null): ProbeResult | null {
  try {
    const parsed = JSON.parse(globalThis.localStorage?.getItem(KEY) ?? "null") as ProbeResult | null;
    if (!parsed || parsed.deviceGib !== deviceGib || Date.now() - parsed.measuredAt > WEEK_MS) return null;
    return parsed;
  } catch {
    return null;
  }
}

export function saveProbe(probe: ProbeResult): void {
  try {
    globalThis.localStorage?.setItem(KEY, JSON.stringify(probe));
  } catch {
    // Without storage the probe runs again next time.
  }
}
