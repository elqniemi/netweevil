import { describe, expect, it } from "vitest";
import { featurePoints, readAnyPointFile } from "../src/state/points";
import { slotPoints } from "../../frontend/src/workspace/pointFiles";

describe("point files", () => {
  it("take points as they are and an area at the centre of its outline", () => {
    const { points, areas } = featurePoints([
      { geometry: { type: "Point", coordinates: [6.5, 53.2] }, properties: { id: "a", weight: 2 } },
      { geometry: { type: "Polygon", coordinates: [[[0, 0], [2, 0], [2, 2], [0, 2], [0, 0]]] }, properties: { code: "z1" } },
      { geometry: { type: "MultiPolygon", coordinates: [[[[10, 10], [12, 10], [11, 12], [10, 10]]]] }, properties: {} },
      { geometry: { type: "LineString", coordinates: [[0, 0], [1, 1]] }, properties: {} },
    ], undefined);
    expect(areas).toBe(2);
    expect(points.map((point) => [point.id, point.lon, point.lat])).toEqual([["a", 6.5, 53.2], [undefined, 1, 1], [undefined, 11, 32 / 3]]);
    expect(featurePoints([{ geometry: { type: "Point", coordinates: [1, 2] }, properties: { code: 7 } }], "code").points[0].id).toBe("7");
  });

  it("read CSV in the page, with weights for a weighted slot", async () => {
    const file = new File(["id,lon,lat,demand\nA,6.56,53.21,12\nB,6.57,53.22,3\n"], "shops.csv");
    const answer = await readAnyPointFile(file);
    expect(answer.format).toBe("CSV");
    const read = slotPoints(answer.points, { prefix: "destinations", weighted: true, label: "Destinations", nextId: (prefix) => `${prefix}_1` });
    expect(read.points).toEqual([{ id: "A", lon: 6.56, lat: 53.21, weight: 12 }, { id: "B", lon: 6.57, lat: 53.22, weight: 3 }]);
  });

  it("refuse a file that is not a point file", async () => {
    await expect(readAnyPointFile(new File(["x"], "roads.shp"))).rejects.toThrow(/not a point file/);
  });
});
