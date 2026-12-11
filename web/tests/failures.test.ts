import { describe, expect, it } from "vitest";
import { EngineError, EngineFailure } from "../src/engine/client";
import { describeFailure, feedRemedies, ranOutOfMemory } from "../src/state/engine";

describe("running out of memory", () => {
  it("is known in both forms: the worker stopped, or a read reported it", () => {
    expect(ranOutOfMemory(new EngineFailure("out-of-memory", "unreachable", 0, 0))).toBe(true);
    expect(ranOutOfMemory(new EngineError("Importing GTFS feed a.zip: reading stop_times.txt from GTFS zip: out of memory", 500, null))).toBe(true);
    expect(ranOutOfMemory(new EngineError("the feed has no trips", 500, null))).toBe(false);
    expect(ranOutOfMemory(new EngineFailure("crash", "unreachable", 0, 0))).toBe(false);
  });
  it("names the limit and what to change", () => {
    const problem = describeFailure(new EngineError("reading stop_times.txt: out of memory", 500, null), "import");
    expect(problem.kind).toBe("out-of-memory");
    expect(problem.title).toContain("of memory it may use");
    expect(problem.remedies.length).toBeGreaterThan(1);
  });
  it("gives advice that fits the timetable import that was asked for", () => {
    const whole = feedRemedies({ serviceDays: 28, clip: null }).join(" ");
    expect(whole).toContain("28 were asked for");
    expect(whole).toContain("cut to its area");
    const cut = feedRemedies({ serviceDays: 1, clip: { dataset: "groningen", bufferM: 2000, trips: "whole" } }).join(" ");
    expect(cut).not.toContain("service days");
    expect(cut).toContain("keep only the part of each trip in the area");
    expect(cut).toContain("the area of groningen");
  });
});
