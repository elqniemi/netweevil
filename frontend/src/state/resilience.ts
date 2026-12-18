// The current closures of the API for the bottlenecks tool: read them, close
// or reopen a structure, and run the sweep again.

import { ApiError, apiRequest } from "../api/client";
import { closureChange } from "../tools/resilience";
import { runTool } from "./run";
import { getState, pushTiming } from "./store";

export const CLOSURES_PATH = "/v1/resilience/closures";

/** One call to the closure endpoints, with its timing in the request list. */
export async function closuresCall<T>(options: { method?: "GET" | "POST" | "DELETE"; body?: unknown } = {}): Promise<T> {
  try {
    const response = await apiRequest<T>(getState().apiBase, CLOSURES_PATH, { tool: "bottlenecks", ...options });
    pushTiming(response.timing);
    return response.data;
  } catch (error) {
    if (error instanceof ApiError) pushTiming(error.timing);
    throw error;
  }
}

let listeners: (() => void)[] = [];

/** Calls `listener` after each change of the current closures. Returns the function that stops it. */
export function onClosuresChanged(listener: () => void): () => void {
  listeners.push(listener);
  return () => {
    listeners = listeners.filter((known) => known !== listener);
  };
}

/** Closes or reopens one structure in the API, then runs the sweep again. */
export async function setStructureClosed(structureId: string, close: boolean): Promise<void> {
  await closuresCall({ method: "POST", body: closureChange(structureId, close) });
  for (const listener of listeners) listener();
  await runTool("bottlenecks");
}

/** Reopens every road in the API, then runs the sweep again. */
export async function reopenAll(): Promise<void> {
  await closuresCall({ method: "DELETE" });
  for (const listener of listeners) listener();
  await runTool("bottlenecks");
}
