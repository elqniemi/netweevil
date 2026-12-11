import { describe, expect, it } from "vitest";
import { MATRIX_INLINE_CELLS, defaultBudget, estimateGtfsImport, estimateOsmImport, formatBytes, judge, pagesFor, planMatrix } from "../src/engine/budget";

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

describe("estimateGtfsImport", () => {
  // Measured in Chromium with web/bench/feeds.mjs: zip bytes, days, clipped, import peak, growth of the loaded dataset.
  const measured: [number, number, boolean, number, number][] = [
    [19.4e6, 1, false, 38e6, 0],
    [19.4e6, 7, false, 71e6, 28e6],
    [19.4e6, 28, false, 159e6, 115e6],
    [275.6e6, 7, false, 755e6, 691e6],
    [275.6e6, 28, false, 2066e6, 2295e6],
    [19.4e6, 7, true, 110e6, 18e6],
    [19.4e6, 28, true, 145e6, 63e6],
    [275.6e6, 7, true, 110e6, 18e6],
    [275.6e6, 28, true, 176e6, 63e6],
  ];
  it("stays above every measured import, and within twice it for a whole feed", () => {
    for (const [bytes, serviceDays, clipped, peak, loaded] of measured) {
      const estimate = estimateGtfsImport(bytes, { serviceDays, clipped });
      expect(estimate.peakBytes).toBeGreaterThan(peak * 1.15);
      expect(estimate.loadedBytes).toBeGreaterThan(loaded * 1.15);
      if (!clipped) expect(estimate.peakBytes).toBeLessThan(peak * 2);
    }
  });
  it("grows with the service days and shrinks when a large feed is clipped", () => {
    const of = (serviceDays: number, clipped: boolean) => estimateGtfsImport(275.6e6, { serviceDays, clipped }).peakBytes;
    expect(of(28, false)).toBeGreaterThan(2 * of(7, false));
    expect(of(7, true)).toBeLessThan(of(7, false) / 2);
  });
  it("lets a clipped national feed start within the smallest automatic limit", () => {
    expect(judge(estimateGtfsImport(275.6e6, { serviceDays: 7, clipped: true }).peakBytes, defaultBudget(0.5).workerBytes).kind).toBe("fits");
  });
  it("needs much less for trip patterns, whatever the days", () => {
    // Measured in Chromium with web/bench/feeds.mjs: zip bytes, clipped, import peak, timetable file.
    const imports: [number, boolean, number, number][] = [
      [19.4e6, false, 47e6, 12.5e6],
      [275.6e6, false, 421e6, 149e6],
      [19.4e6, true, 110e6, 7e6],
      [275.6e6, true, 143e6, 7e6],
    ];
    for (const [bytes, clipped, peak, file] of imports) {
      const estimate = estimateGtfsImport(bytes, { timetable: "patterns", serviceDays: 7, clipped });
      expect(estimate.peakBytes).toBeGreaterThan(peak * 1.25);
      expect(estimate.loadedBytes).toBeGreaterThan(file * 1.25);
      expect(estimate.storedBytes).toBeGreaterThan(file * 1.15);
    }
    const patterns = estimateGtfsImport(275.6e6, { timetable: "patterns", serviceDays: 7, clipped: false });
    expect(patterns).toEqual(estimateGtfsImport(275.6e6, { timetable: "patterns", serviceDays: 369, clipped: false }));
    const days = estimateGtfsImport(275.6e6, { timetable: "connections", serviceDays: 7, clipped: false });
    expect(patterns.peakBytes).toBeLessThan(days.peakBytes * 0.6);
    expect(patterns.loadedBytes).toBeLessThan(days.loadedBytes / 3);
    expect(estimateGtfsImport(275.6e6, { serviceDays: 7, clipped: false })).toEqual(days);
  });
  it("takes an empty days field as one day", () => {
    expect(estimateGtfsImport(1e6, { serviceDays: Number.NaN, clipped: false })).toEqual(estimateGtfsImport(1e6, { serviceDays: 1, clipped: false }));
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
