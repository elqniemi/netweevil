/** Properties shared by the features the page draws itself. */

/** Drawing properties every such feature starts from. */
export const DRAW_BASE = { _width: 1, _opacity: 1, _radius: 5, _dash: 0, _fill: 0, _sort: 0 };

/** The members of a record that are not objects or lists. */
export function scalarOnly(object: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(object)) if (value === null || typeof value !== "object") out[key] = value;
  return out;
}
