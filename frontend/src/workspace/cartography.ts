/** Keep water crossings and green space legible behind the network overlay. */
export function tintLandmarks(map: {
  getLayer(id: string): unknown;
  setPaintProperty(id: string, key: string, value: string): unknown;
}) {
  for (const [layer, colour] of Object.entries({ water: "#a9d8f4", park: "#cae7c1", landcover_wood: "#b7dbb2" })) {
    if (map.getLayer(layer)) map.setPaintProperty(layer, "fill-color", colour);
  }
}
