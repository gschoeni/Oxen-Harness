import { useCallback } from "react";
import { useStore } from "./store";
import type { ModelRef } from "./types";

const NO_MODELS: ModelRef[] = [];

/** What to call a model on screen: its catalog name, or its id when no
 *  catalog lists it (a retired release, say). Local models have names only
 *  where the caller has loaded their list. */
export function useModelName(localModels = NO_MODELS): (id: string) => string {
  const cloudModels = useStore((s) => s.cloudModels);
  return useCallback(
    (id: string) =>
      cloudModels.find((m) => m.id === id)?.name || localModels.find((m) => m.id === id)?.display || id,
    [cloudModels, localModels],
  );
}
