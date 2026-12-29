import { COMBO_STAGES, COMBO_STEPS } from "./types";
import type { Combo, ComboStage, ComboStep } from "./types";

/** What each stage's model does, for pickers and the builder. */
export const STAGE_BLURB: Record<ComboStage, string> = {
  plan: "researches and writes the plan you approve",
  implement: "writes the code",
  review: "looks for problems in the diff",
  verify: "checks each finding is real",
  fix: "fixes the findings you choose",
};

/** The stages a chat can be moved to by hand. Review and verify are not
 *  places a chat sits: they run, in fresh contexts, when a review is asked
 *  for. */
export const MANUAL_STAGES: readonly ComboStage[] = ["plan", "implement", "fix"];

/** The stage whose model a stage takes when it names none of its own.
 *  Implement has no parent: it runs on the chat's model. Mirrors
 *  `harness_runtime::combos::Stage::inherits`. */
export const STAGE_PARENT: Record<ComboStage, ComboStage | null> = {
  plan: "implement",
  implement: null,
  review: "implement",
  verify: "review",
  fix: "implement",
};

export const stageName = (stage: string) => stage.charAt(0).toUpperCase() + stage.slice(1);

/** A combo with every stage listed and nothing chosen: each stage starts
 *  out on the chat's model. */
export function blankCombo(name = ""): Combo {
  return { name, steps: ["plan", "implement"], stages: COMBO_STAGES.map((stage) => ({ stage })) };
}

export function comboSteps(combo: Combo): ComboStep[] {
  return combo.steps ?? ["plan", "implement"];
}

export function stepLabel(combo: Combo): string {
  return comboSteps(combo).map(stageName).join(" → ");
}

export function toggleStep(combo: Combo, step: ComboStep): Combo {
  const selected = comboSteps(combo);
  const steps = COMBO_STEPS.filter((s) => selected.includes(s) !== (s === step));
  return steps.length ? { ...combo, steps } : combo;
}

export function enabledStages(combo: Combo): ComboStage[] {
  const steps = comboSteps(combo);
  return COMBO_STAGES.filter((stage) => {
    if (stage === "verify") return steps.includes("review");
    if (stage === "fix") return steps.includes("review") && steps.includes("implement");
    return steps.includes(stage);
  });
}

/** Stage names match as the backend matches them: case and padding aside.
 *  A hand-edited `"Plan"` is the plan stage, not a second, unknown one. */
const isStage = (written: string, stage: string) => written.trim().toLowerCase() === stage;

/** The model a stage names for itself, or null when it inherits. */
export function ownModel(combo: Combo, stage: ComboStage): string | null {
  const model = combo.stages.find((s) => isStage(s.stage, stage))?.model?.trim();
  return model ? model : null;
}

/** The model a stage runs on once inheritance is settled. */
export function stageModel(combo: Combo, stage: ComboStage, chatModel: string): string {
  const own = ownModel(combo, stage);
  if (own) return own;
  const parent = STAGE_PARENT[stage];
  return parent ? stageModel(combo, parent, chatModel) : chatModel;
}

/** Put a stage on a model, or back to inheriting with null. Changing the
 *  model drops the stage's tier, since tiers are offered per model. Stages
 *  stay in running order; ones this build doesn't know are kept as they are. */
export function withStageModel(combo: Combo, stage: ComboStage, model: string | null): Combo {
  const next = model?.trim() || null;
  const existing = combo.stages.find((s) => isStage(s.stage, stage));
  const updated = existing
    ? { ...existing, stage, model: next, tier: existing.model === next ? existing.tier : null }
    : { stage, model: next };
  const known = COMBO_STAGES.map((name) =>
    name === stage ? updated : (combo.stages.find((s) => isStage(s.stage, name)) ?? { stage: name }),
  );
  const custom = combo.stages.filter((s) => !COMBO_STAGES.some((name) => isStage(s.stage, name)));
  return { ...combo, stages: [...known, ...custom] };
}

/** The stages that name a model of their own, in running order. */
export function ownStages(combo: Combo): { stage: ComboStage; model: string }[] {
  return enabledStages(combo).flatMap((stage) => {
    const model = ownModel(combo, stage);
    return model ? [{ stage, model }] : [];
  });
}

/** The combo in one line: each stage that names its own model, by whatever
 *  `modelName` calls it (its id unless the caller knows better). */
export function comboSummary(combo: Combo, modelName = (id: string) => id): string {
  const parts = ownStages(combo).map(({ stage, model }) => `${stage} ${modelName(model)}`);
  return parts.length ? parts.join(" · ") : "every stage on the chat's model";
}

/** Why a combo can't be saved, in words to show beside the form; empty
 *  when it can. `taken` are the names already in use by other combos. */
export function comboProblems(combo: Combo, taken: string[] = []): string[] {
  const out: string[] = [];
  const name = combo.name.trim();
  if (!name) out.push("Give the combo a name.");
  else if (name.length > 40) out.push("Keep the name to 40 characters.");
  else if (/[=,]/.test(name)) out.push("A name can't contain = or a comma.");
  else if (taken.some((t) => t.trim().toLowerCase() === name.toLowerCase()))
    out.push(`There is already a combo called ${name}.`);
  if (!comboSteps(combo).length) out.push("Choose at least one step.");
  if (!enabledStages(combo).some((stage) => stageModel(combo, stage, "")))
    out.push("Pick a model for at least one stage.");
  if (combo.max_usd != null && !(combo.max_usd > 0)) out.push("The spending cap must be more than $0.");
  return out;
}

/** A report figure in dollars: `$1.20`, small amounts to four places, a
 *  floor marked with `+`, and a dash when nothing is priced. */
export function usdLabel(usd: number | null | undefined, complete = true): string {
  if (usd == null) return "—";
  const figure = usd > 0 && usd < 0.01 ? `$${usd.toFixed(4)}` : `$${usd.toFixed(2)}`;
  return complete ? figure : `${figure}+`;
}
