import { MapView } from "@deck.gl/core";
import { describe, expect, it } from "vitest";
import type { Feature, FeatureCollection } from "../src/geo/features";
import { ELEVATION_MAP_VIEW, createThreeDOverlay } from "../src/map/ThreeDOverlay";
import { DEFAULT_MAP_STYLE } from "../src/state/store";

// The first three repeat the console's tests of the same file (frontend/tests/elevation-camera.test.mjs).

const viewport = (view: MapView, zoom: number, pitch: number) => view.makeViewport({ width: 1200, height: 800, viewState: { latitude: 53.2194, longitude: 6.5665, zoom, pitch } })!;

interface DrawnLayer {
  id: string;
  props: { data: unknown[]; extensions: unknown[]; getFillColor(datum: unknown): number[]; getColor(datum: unknown): unknown; onClick(info: unknown): void; onHover(info: unknown): void };
}

function render(collection: FeatureCollection, onHover = (_: unknown) => undefined as void, onPick = (_: number) => undefined as void) {
  const overlay = createThreeDOverlay(onHover, onPick);
  let layers: DrawnLayer[] = [];
  overlay.control.setProps = (props) => void (layers = props.layers as unknown as DrawnLayer[]);
  overlay.update(collection, { ...DEFAULT_MAP_STYLE, view3d: true }, null);
  return { overlay, layer: (id: string) => layers.find((entry) => entry.id === id)!, count: () => layers.length };
}

const feature = (type: string, coordinates: unknown, properties: Record<string, unknown>): Feature => ({ type: "Feature", geometry: { type, coordinates }, properties }) as Feature;

describe("the overlay's camera", () => {
  it("keeps geometry below and high above the ground in view", () => {
    for (const pitch of [0, 45, 60]) {
      for (const zoom of [10, 16, 20, 24]) {
        const z = viewport(ELEVATION_MAP_VIEW, zoom, pitch).project([6.5665, 53.2194, -600])[2];
        expect(Math.abs(z)).toBeLessThanOrEqual(1);
      }
    }
    expect(Math.abs(viewport(ELEVATION_MAP_VIEW, 15, 0).project([6.5665, 53.2194, 1200])[2])).toBeLessThanOrEqual(1);
  });
  it("draws at the same place as the map", () => {
    for (const pitch of [0, 60, 80]) {
      const [a, b] = [new MapView({ id: "mapbox" }), ELEVATION_MAP_VIEW].map((view) => viewport(view, 15, pitch).project([6.567, 53.22, 12]));
      expect(a[0]).toBeCloseTo(b[0], 5);
      expect(a[1]).toBeCloseTo(b[1], 5);
    }
  });
});

describe("the overlay's layers", () => {
  it("use the dash shader for flat unsurveyed lines only", () => {
    const { layer } = render({
      type: "FeatureCollection",
      features: [
        feature("LineString", [[6.5, 53.2, -10], [6.5, 53.2, -5], [6.51, 53.2, -5]], { _dash: 1, elevation_known: true }),
        feature("LineString", [[6.5, 53.2], [6.51, 53.21]], { _kind: "off_network_connection", _dash: 1, elevation_known: false }),
      ],
    });
    expect(layer("network-3d-paths").props.data).toHaveLength(1);
    expect(layer("network-3d-paths").props.extensions).toHaveLength(0);
    expect(layer("network-3d-dashed-paths").props.data).toHaveLength(1);
  });
  it("colour each vertex of a route by its elevation", () => {
    const route = feature("LineString", [[6.5, 53.2, 0], [6.6, 53.2, 10], [6.7, 53.2, 5]], { _color: "#1f5fbf", _opacity: 1 });
    const { layer, overlay } = render({ type: "FeatureCollection", features: [route] });
    overlay.update({ type: "FeatureCollection", features: [route] }, { ...DEFAULT_MAP_STYLE, view3d: true, elevationColor: true, verticalExaggeration: 4 }, null);
    const paths = layer("network-3d-paths");
    expect(paths.props.getColor(paths.props.data[0])).toEqual([[37, 99, 235, 255], [249, 115, 22, 255], [143, 107, 129, 255]]);
  });
  it("keep the fill of an area as light as on the flat map, and select its run", () => {
    const picked: number[] = [];
    const hovered: { props: Record<string, unknown> }[] = [];
    const ring = [[6.5, 53.2, 1], [6.6, 53.2, 1], [6.6, 53.3, 1], [6.5, 53.2, 1]];
    const { layer, overlay, count } = render({ type: "FeatureCollection", features: [feature("Polygon", [ring], { _color: "#1f5fbf", _fill: 0.2, _opacity: 1, _run: 3, threshold_limit: 600 })] }, (info) => void (info && hovered.push(info as never)), (run) => void picked.push(run));
    const areas = layer("network-3d-surfaces");
    expect(areas.props.getFillColor(areas.props.data[0])).toEqual([31, 95, 191, 51]);
    areas.props.onClick({ object: areas.props.data[0] });
    expect(picked).toEqual([3]);
    areas.props.onHover({ x: 1, y: 2, object: areas.props.data[0] });
    expect(hovered[0].props).toMatchObject({ threshold_limit: 600, display_elevation: "Source XYZ, metres", _overlay: true });
    overlay.update({ type: "FeatureCollection", features: [] }, DEFAULT_MAP_STYLE, null);
    expect(count()).toBe(0);
  });
});
