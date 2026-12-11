import { describe, expect, it } from "vitest";
import { MATRIX_INLINE_CELLS, defaultBudget, estimateOsmImport, formatBytes, judge, pagesFor, planMatrix } from "../src/engine/budget";

const GIB = 1024 ** 3;

describe("defaultBudget", () => {
  it("takes half of the reported device memory", () => {
    expect(defaultBudget(8).totalBytes).toBe(4 * GIB);
    expect(defaultBudget(4).totalBytes).toBe(2 * GIB);
  });
  it("never goes below 1 GiB and assumes 4 GiB when the browser does not say", () => {
    expect(defaultBudget(0.5).totalBytes).toBe(GIB);
    expect(defaultBudget(null).totalBytes).toBe(2 * GIB);
  });
  it("caps one worker at the 4 GiB a 32-bit memory can address", () => {
    const budget = defaultBudget(8, 6 * GIB);
    expect(budget.totalBytes).toBe(6 * GIB);
    expect(budget.workerBytes).toBe(4 * GIB);
  });
});

describe("judge", () => {
  it("refuses what cannot fit and warns near the ceiling", () => {
    expect(judge(3 * GIB, 2 * GIB).kind).toBe("too-large");
    expect(judge(1.6 * GIB, 2 * GIB).kind).toBe("tight");
    expect(judge(0.5 * GIB, 2 * GIB).kind).toBe("fits");
  });
});

describe("estimateOsmImport", () => {
  it("stays above the measured peaks with a margin", () => {
    // Extract size and import peak in Chromium, in MB.
    const measured = [
      ["bremen", 21.3, 102],
      ["luxembourg", 48.1, 283],
      ["groningen", 56.8, 176],
      ["drenthe", 64.1, 259],
      ["berlin", 100.4, 549],
      ["zuid-holland", 213.4, 627],
    ] as const;
    for (const [region, fileMb, peakMb] of measured) {
      const { peakBytes } = estimateOsmImport(fileMb * 1e6);
      expect(peakBytes, region).toBeGreaterThan(1.25 * peakMb * 1e6);
      expect(peakBytes, region).toBeLessThan(3 * peakMb * 1e6);
    }
  });
});

describe("planMatrix", () => {
  it("keeps small matrices in one reply", () => {
    const plan = planMatrix(100, 100);
    expect(plan.streamed).toBe(false);
    expect(plan.chunks).toBe(1);
  });
  it("splits large matrices into parts of bounded size", () => {
    const plan = planMatrix(5000, 5000);
    expect(plan.cells).toBe(25_000_000);
    expect(plan.cells).toBeGreaterThan(MATRIX_INLINE_CELLS);
    expect(plan.streamed).toBe(true);
    expect(plan.rowsPerChunk).toBeGreaterThanOrEqual(1);
    expect(plan.rowsPerChunk * 5000 * 420).toBeLessThanOrEqual(24 * 1024 ** 2);
    expect(plan.chunks).toBe(Math.ceil(5000 / plan.rowsPerChunk));
  });
  it("always makes progress, however wide a row is", () => {
    expect(planMatrix(10, 1_000_000).rowsPerChunk).toBe(1);
  });
});

describe("pagesFor and formatBytes", () => {
  it("clamps to what a memory can have", () => {
    expect(pagesFor(0)).toBe(256);
    expect(pagesFor(64 * GIB)).toBe(65536);
  });
  it("formats sizes the way the interface shows them", () => {
    expect(formatBytes(1.5 * GIB)).toBe("1.5 GB");
    expect(formatBytes(449 * 1024 ** 2)).toBe("449 MB");
  });
});
