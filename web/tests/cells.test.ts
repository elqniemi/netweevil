import { describe, expect, it } from "vitest";
import { distanceMetres, h3EdgeMetres, mergeCells, planStroke, sampleStroke, strokePreview, type LonLat, type PaintSettings } from "../src/geo/cells";
import type { Feature } from "../src/geo/features";
import { cellsDiff } from "../src/map/cellSource";

const settings: PaintSettings = { column: "demand", op: "set", value: 2, resolution: 9, mode: "brush" };

/**
 * A plane of regular hexagons with the edge length of one H3 resolution, to
 * check the samples without the engine. Returns the axial coordinates.
 */
function hexAt([lon, lat]: LonLat, resolution: number): [number, number] {
  const size = h3EdgeMetres(resolution);
  const x = (lon - 6.5) * 111_195 * Math.cos((53.2 * Math.PI) / 180);
  const y = (lat - 53.2) * 111_195;
  const q = ((Math.sqrt(3) / 3) * x - y / 3) / size;
  const r = ((2 / 3) * y) / size;
  let [rq, rr] = [Math.round(q), Math.round(r)];
  const rs = Math.round(-q - r);
  const [dq, dr, ds] = [Math.abs(rq - q), Math.abs(rr - r), Math.abs(rs + q + r)];
  if (dq > dr && dq > ds) rq = -rr - rs;
  else if (dr > ds) rr = -rq - rs;
  return [rq, rr];
}
const steps = (a: [number, number], b: [number, number]) => Math.max(Math.abs(a[0] - b[0]), Math.abs(a[1] - b[1]), Math.abs(a[0] + a[1] - b[0] - b[1]));

describe("brush strokes", () => {
  it("cover the segment between two far apart pointer positions without a gap", () => {
    for (const resolution of [7, 9, 11]) {
      for (let angle = 0; angle < 180; angle += 7) {
        const turn = (angle * Math.PI) / 180;
        const far: LonLat = [6.5013 + 0.09 * Math.cos(turn), 53.2007 + 0.05 * Math.sin(turn)];
        const body = planStroke([[6.5013, 53.2007], far], true, { ...settings, resolution })!;
        const cells = body.points!.map((point) => hexAt(point, resolution));
        for (let i = 1; i < cells.length; i++) expect(steps(cells[i - 1], cells[i])).toBeLessThanOrEqual(1);
        expect(cells[0]).toEqual(hexAt([6.5013, 53.2007], resolution));
        expect(cells.at(-1)).toEqual(hexAt(far, resolution));
      }
    }
  });

  it("are one cell wide: every position lies on the drawn path", () => {
    const body = planStroke([[6.5, 53.2], [6.53, 53.2], [6.53, 53.21]], true, settings)!;
    for (const [lon, lat] of body.points!) expect(Math.abs(lat - 53.2) < 1e-12 || Math.abs(lon - 6.53) < 1e-12).toBe(true);
    expect(body).toMatchObject({ column: "demand", op: "set", value: 2, resolution: 9 });
    expect(body.bbox).toBeUndefined();
  });

  it("keep every vertex and stay within the spacing", () => {
    const stroke: LonLat[] = [[6.5, 53.2], [6.52, 53.2], [6.52, 53.21]];
    const spacing = h3EdgeMetres(9) / 3;
    const samples = sampleStroke(stroke, spacing)!;
    for (const vertex of stroke) expect(samples).toContainEqual(vertex);
    for (let i = 1; i < samples.length; i++) expect(distanceMetres(samples[i - 1], samples[i])).toBeLessThanOrEqual(spacing + 1e-6);
    expect(sampleStroke([], 10)).toEqual([]);
  });

  it("are refused, not thinned out, when they need too many positions", () => {
    expect(sampleStroke([[6.5, 53.2], [6.52, 53.2]], 0.01, 100)).toBeNull();
    expect(() => planStroke([[-80, 40], [120, 40]], true, { ...settings, resolution: 11 })).toThrow(/larger cell size/);
  });

  it("paint one cell for a click and the rectangle for an area", () => {
    expect(planStroke([[6.5, 53.2]], false, settings)).toEqual({ column: "demand", op: "set", value: 2, bbox: [6.5, 53.2, 6.5, 53.2], resolution: 9 });
    expect(planStroke([[6.6, 53.1], [6.55, 53.15], [6.5, 53.2]], true, { ...settings, mode: "area" })!.bbox).toEqual([6.5, 53.1, 6.6, 53.2]);
    expect(planStroke([], true, settings)).toBeNull();
  });

  it("erase without a value", () => {
    const body = planStroke([[6.5, 53.2], [6.51, 53.2]], true, { ...settings, op: "clear" })!;
    expect(body.op).toBe("clear");
    expect("value" in body).toBe(false);
  });

  it("are shown as a path, an area as a rectangle", () => {
    expect(strokePreview([[0, 0], [1, 1]], "brush").features[0].geometry.type).toBe("LineString");
    expect(strokePreview([[0, 0], [1, 1]], "area").features[0].geometry.type).toBe("Polygon");
    expect(strokePreview([[0, 0]], "area").features[0].geometry.type).toBe("Point");
    expect(strokePreview([], "brush").features).toHaveLength(0);
  });
});

describe("a stroke merged into the shown layer", () => {
  const hexagon = (cell: string, extra: Record<string, unknown> = {}): Feature => ({ type: "Feature", geometry: { type: "Polygon", coordinates: [[[0, 0], [1, 0], [1, 1], [0, 0]]] }, properties: { cell, resolution: 9, center_lon: 1, center_lat: 2, ...extra } });
  const shown = { type: "FeatureCollection" as const, features: [hexagon("a", { demand: 1 }), hexagon("b", { demand: 1, old: 3 })] };

  it("takes the new values, adds painted cells and drops erased ones", () => {
    const merged = mergeCells(shown, { columns: ["demand", "supply"], cells: { b: [5, null], c: [5, 2] } }, { type: "FeatureCollection", features: [hexagon("c", { count: 4, weight: 4 })] })!;
    expect(merged.features.map((feature) => feature.properties)).toEqual([
      { cell: "b", resolution: 9, center_lon: 1, center_lat: 2, demand: 5 },
      { cell: "c", resolution: 9, center_lon: 1, center_lat: 2, demand: 5, supply: 2 },
    ]);
    expect(shown.features[0].properties.demand).toBe(1);
  });

  it("asks for the whole layer when a cell has no known hexagon", () => {
    expect(mergeCells(shown, { columns: ["demand"], cells: { a: [1], z: [5] } }, null)).toBeNull();
  });

  it("sends the map only the cells that changed", () => {
    const of = (...features: Feature[]) => ({ type: "FeatureCollection" as const, features });
    const before = of(hexagon("a", { _color: "red" }), hexagon("b", { _color: "red" }), hexagon("c", { _color: "red" }));
    const after = of(hexagon("a", { _color: "red", demand: 2 }), hexagon("c", { _color: "blue" }), hexagon("d", { _color: "red" }));
    const diff = cellsDiff(before, after)!;
    expect(diff.remove).toEqual(["b"]);
    expect(diff.add.map((feature) => feature.properties.cell)).toEqual(["c", "d"]);
    expect(cellsDiff(before, of({ type: "Feature", geometry: { type: "Point", coordinates: [0, 0] }, properties: {} }))).toBeNull();
  });
});
