import { describe, expect, it } from "vitest";
import { automaticLimit, probeTarget, type ProbeResult } from "../src/engine/probe";
import { ranges, splitRequest } from "../src/engine/split";

const GIB = 1024 ** 3;

/** A stand-in for the engine: every origin answers by itself, as in the real analyses. */
function matrix(body: { request: { origins: { points: { id: string }[] }; destinations: { points: { id: string }[] } } }) {
  const cells = body.request.origins.points.flatMap((origin) => body.request.destinations.points.map((destination) => ({ origin_id: origin.id, destination_id: destination.id, status: origin.id === "o3" ? "failed" : "succeeded" })));
  return {
    result: {
      origin_count: body.request.origins.points.length,
      destination_count: body.request.destinations.points.length,
      cell_count: cells.length,
      succeeded_count: cells.filter((cell) => cell.status === "succeeded").length,
      failed_count: cells.filter((cell) => cell.status === "failed").length,
      cells,
      warnings: ["snapped far"],
    },
    hints: { engine: "ch" },
  };
}

const points = (prefix: string, count: number) => Array.from({ length: count }, (_, index) => ({ id: `${prefix}${index}`, lon: index, lat: 0 }));

describe("splitting a request across workers", () => {
  it("cuts a list into even runs that keep the order", () => {
    expect(ranges(10, 3)).toEqual([
      [0, 3],
      [3, 6],
      [6, 10],
    ]);
    expect(ranges(10, 4, 4)).toEqual([
      [0, 5],
      [5, 10],
    ]);
    expect(ranges(3, 8)).toEqual([
      [0, 1],
      [1, 2],
      [2, 3],
    ]);
    expect(ranges(0, 4)).toEqual([]);
  });

  it("gives the same matrix split as unsplit", () => {
    const body = { profile_id: "car", request: { origins: { points: points("o", 37) }, destinations: { points: points("d", 5) } } };
    const whole = matrix(body);
    for (const parts of [2, 3, 4]) {
      const plan = splitRequest("/v1/matrix", body, parts)!;
      expect(plan.parts).toHaveLength(parts);
      const merged = plan.merge(plan.parts.map((part) => matrix(part as typeof body)));
      expect(merged).toEqual(whole);
    }
  });

  it("keeps the other members of the request in every part", () => {
    const body = { profile_id: "car", engine_mode: "auto", request: { pairs: points("p", 40), snap: { max_distance_m: 50 } } };
    const plan = splitRequest("/v1/od?format=json", body, 4)!;
    expect(plan.parts).toHaveLength(4);
    for (const part of plan.parts as (typeof body)[]) {
      expect(part.profile_id).toBe("car");
      expect(part.request.snap).toEqual({ max_distance_m: 50 });
    }
    expect((plan.parts as (typeof body)[]).flatMap((part) => part.request.pairs)).toEqual(body.request.pairs);
    const merged = plan.merge((plan.parts as (typeof body)[]).map((part) => ({ result: { pair_count: part.request.pairs.length, succeeded_count: part.request.pairs.length, failed_count: 0, pairs: part.request.pairs } }))) as { result: { pair_count: number; pairs: unknown[] } };
    expect(merged.result.pair_count).toBe(40);
    expect(merged.result.pairs).toEqual(body.request.pairs);
  });

  it("leaves alone what cannot be split", () => {
    const origins = points("o", 6);
    // Merged areas depend on all origins at once.
    expect(splitRequest("/v1/service-area", { request: { origins, multi_origin_mode: "merge" } }, 4)).toBeNull();
    expect(splitRequest("/v1/service-area", { request: { origins } }, 4)).toBeNull();
    expect(splitRequest("/v1/service-area", { request: { origins, multi_origin_mode: "overlap" } }, 4)!.parts).toHaveLength(4);
    // Too few origins to be worth a second worker, one worker, another format, another analysis.
    expect(splitRequest("/v1/matrix", { request: { origins: { points: points("o", 9) } } }, 4)).toBeNull();
    expect(splitRequest("/v1/matrix", { request: { origins: { points: points("o", 90) } } }, 1)).toBeNull();
    expect(splitRequest("/v1/matrix?format=geojson", { request: { origins: { points: points("o", 90) } } }, 4)).toBeNull();
    expect(splitRequest("/v1/betweenness", { request: { origins: { points: points("o", 90) } } }, 4)).toBeNull();
  });

  it("joins the frames of an area sequence", () => {
    const body = { request: { sequence_id: "s", departure_times: ["07:00", "08:00", "09:00"], request: { origins: [] } } };
    const plan = splitRequest("/v1/service-area-sequence", body, 2)!;
    const merged = plan.merge((plan.parts as (typeof body)[]).map((part) => ({ result: { sequence_id: "s", frame_count: part.request.departure_times.length, frames: part.request.departure_times } }))) as { result: { frame_count: number; frames: string[] } };
    expect(merged.result).toEqual({ sequence_id: "s", frame_count: 3, frames: ["07:00", "08:00", "09:00"] });
  });
});

describe("the automatic memory limit", () => {
  const probe = (committedBytes: number, deviceGib: number | null): ProbeResult => ({ maximumBytes: 4 * GIB, committedBytes, stoppedBy: "target", targetBytes: probeTarget(deviceGib), deviceGib, measuredAt: 0 });

  it("asks for half of the reported memory, and 4 GB where nothing is reported", () => {
    expect(probeTarget(8)).toBe(4 * GIB);
    expect(probeTarget(4)).toBe(2 * GIB);
    expect(probeTarget(null)).toBe(4 * GIB);
  });

  it("is half of the device memory when the probe got it", () => {
    expect(automaticLimit(8, probe(4 * GIB, 8))).toBe(4 * GIB);
    expect(automaticLimit(4, null)).toBe(2 * GIB);
  });

  it("follows the probe down when the tab got less", () => {
    expect(automaticLimit(8, probe(1.5 * GIB, 8))).toBe(1.5 * GIB);
  });

  it("takes half of what the probe got when the browser reports nothing", () => {
    expect(automaticLimit(null, probe(4 * GIB, null))).toBe(2 * GIB);
    expect(automaticLimit(null, probe(1 * GIB, null))).toBe(0.5 * GIB);
  });
});
