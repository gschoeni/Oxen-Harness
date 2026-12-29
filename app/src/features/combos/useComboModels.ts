import { useEffect, useMemo, useState } from "react";
import type { SelectOption } from "../../components/ui/Select";
import { STAGE_PARENT, enabledStages, ownModel, stageModel, stageName, withStageModel } from "../../lib/combos";
import { installedLocalModels, searchOxenModels } from "../../lib/ipc";
import { ratesById } from "../../lib/rates";
import { useStore } from "../../lib/store";
import type { Combo, ComboStage, ModelRef } from "../../lib/types";

const INHERIT = "";

export function useComboModels(combo: Combo, change: (next: Combo) => void) {
  const chatModel = useStore((s) => s.session?.combo ? null : s.session?.model) ?? "the chat's model";
  const cloudModels = useStore((s) => s.cloudModels);
  const loadCloudModels = useStore((s) => s.loadCloudModels);
  const [localModels, setLocalModels] = useState<ModelRef[]>([]);
  const [rates, setRates] = useState<Map<string, string>>(new Map());
  useEffect(() => {
    void loadCloudModels();
    installedLocalModels()
      .then((v) => setLocalModels(v.models))
      .catch(() => setLocalModels([]));
    // No catalog just means no price tags.
    searchOxenModels("")
      .then((listing) => setRates(ratesById(listing)))
      .catch(() => {});
  }, [loadCloudModels]);

  const models: SelectOption[] = useMemo(
    () => [
      ...cloudModels.map((m) => ({
        value: m.id,
        label: m.name || m.id,
        description: m.name && m.name !== m.id ? m.id : undefined,
        hint: rates.get(m.id),
      })),
      ...localModels.map((m) => ({ value: m.id, label: m.display, description: "runs on this machine", hint: "free" })),
    ],
    [cloudModels, localModels, rates],
  );

  const stages = enabledStages(combo);
  // A model the combo already names stays selectable even when it has left
  // the saved list, so opening an old combo never blanks a stage.
  const optionsFor = (stage: ComboStage): SelectOption[] => {
    const parent = STAGE_PARENT[stage];
    const inherited = parent ? stageModel(combo, parent, chatModel) : chatModel;
    const own = ownModel(combo, stage);
    const missing = own && !models.some((m) => m.value === own) ? [{ value: own, label: own }] : [];
    return [
      {
        value: INHERIT,
        label: parent && stages.includes(parent) ? `Same as ${parent}` : inherited,
        description: parent && stages.includes(parent) ? inherited : undefined,
      },
      ...missing,
      ...models,
    ];
  };

  return (stage: ComboStage) => ({
    label: stageName(stage) + " model",
    value: ownModel(combo, stage) ?? INHERIT,
    options: optionsFor(stage),
    searchable: true,
    onValueChange: (value: string) => change(withStageModel(combo, stage, value || null)),
  });
}
