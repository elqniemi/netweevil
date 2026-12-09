import { useQuery } from "@tanstack/react-query";
import { h3Api } from "../api/client";
import { isScratchLayer } from "../geo/cells";
import { CELLS_TOOL, cellsCall } from "../state/cells";
import { useStore } from "../state/store";

export function cellLayersKey(apiBase: string) {
  return ["h3-layers", apiBase];
}

/** The stored cell layers, without the scratch layers of the painter. */
export function useCellLayers(enabled = true) {
  const apiBase = useStore((s) => s.apiBase);
  return useQuery({
    queryKey: cellLayersKey(apiBase),
    queryFn: async () => {
      const data = await cellsCall((base) => h3Api.layers(base, CELLS_TOOL));
      return (data?.layers ?? []).filter((l) => !isScratchLayer(l.layer_id));
    },
    enabled,
    retry: false,
    staleTime: 10_000,
  });
}
