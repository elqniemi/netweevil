import { test } from "node:test";
import assert from "node:assert/strict";
import { readCoordinate, readPoints, readRoutes } from "../src/workspace/coordinates.ts";

test("manual point entry uses longitude then latitude and rejects impossible locations", () => {
  assert.deepEqual(readCoordinate(" -177.15, 52.3 "), { lon: -177.15, lat: 52.3 });
  assert.deepEqual(readCoordinate("180 -90"), { lon: 180, lat: -90 });
  for (const text of ["", "2", "3,4,5", "1, 150", "-200, 30", "1, Infinity", ",3"]) {
    assert.equal(readCoordinate(text), null);
  }
});

test("point and route pastes preserve heights, weights and order, and report bad rows", () => {
  assert.deepEqual(readPoints('{"points":[{"lon":5,"lat":52,"z":2,"id":"a","weight":3}]}'), [{ lon: 5, lat: 52, z: 2, id: "a", weight: 3 }]);
  assert.deepEqual(readPoints("5, 52\n 6;53"), [{ lon: 5, lat: 52 }, { lon: 6, lat: 53 }]);
  assert.throws(() => readPoints("5,52\n6,91"), /point 2/);
  const pairs = readRoutes("5,52,6,53\n7 51 9 49");
  assert.deepEqual(pairs, readRoutes("[[5,52,6,53],[7,51,9,49]]"));
  assert.deepEqual(readRoutes('{"routes":[{"origin":{"lon":5,"lat":52},"destination":{"lon":6,"lat":53,"z":0}}]}')[0].destination, { lon: 6, lat: 53, z: 0 });
  assert.throws(() => readRoutes("5 52 6 53\n7,51"), /route 2/);
  assert.throws(() => readRoutes("[0,1,2,-91]"), /route 1/);
});
