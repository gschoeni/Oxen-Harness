import { LINEUP_STAGES } from "./types";
import type { Lineup, LineupStage } from "./types";

/** What each stage's model does, for pickers and the builder. */
export const STAGE_BLURB: Record<LineupStage, string> = {
  plan: "researches and writes the plan you approve",
  implement: "writes the code",
  review: "looks for problems in the diff",
  verify: "checks each finding is real",
  fix: "fixes the findings you choose",
};

/** The stages a chat can be moved to by hand. Review and verify are not
 *  places a chat sits: they run, in fresh contexts, when a review is asked
 *  for. */
export const MANUAL_STAGES: readonly LineupStage[] = ["plan", "implement", "fix"];

/** The stage whose model a stage takes when it names none of its own.
 *  Implement has no parent: it runs on the chat's model. Mirrors
 *  `harness_runtime::lineups::Stage::inherits`. */
export const STAGE_PARENT: Record<LineupStage, LineupStage | null> = {
  plan: "implement",
  implement: null,
  review: "implement",
  verify: "review",
  fix: "implement",
};

export const stageName = (stage: string) => stage.charAt(0).toUpperCase() + stage.slice(1);

/** A lineup with every stage listed and nothing chosen: each stage starts
 *  out on the chat's model. */
export function blankLineup(name = ""): Lineup {
  return { name, stages: LINEUP_STAGES.map((stage) => ({ stage })) };
}

/** Stage names match as the backend matches them: case and padding aside.
 *  A hand-edited `"Plan"` is the plan stage, not a second, unknown one. */
const isStage = (written: string, stage: string) => written.trim().toLowerCase() === stage;

/** The model a stage names for itself, or null when it inherits. */
export function ownModel(lineup: Lineup, stage: LineupStage): string | null {
  const model = lineup.stages.find((s) => isStage(s.stage, stage))?.model?.trim();
  return model ? model : null;
}

/** The model a stage runs on once inheritance is settled. */
export function stageModel(lineup: Lineup, stage: LineupStage, chatModel: string): string {
  const own = ownModel(lineup, stage);
  if (own) return own;
  const parent = STAGE_PARENT[stage];
  return parent ? stageModel(lineup, parent, chatModel) : chatModel;
}

/** Put a stage on a model, or back to inheriting with null. Changing the
 *  model drops the stage's tier, since tiers are offered per model. Stages
 *  stay in running order; ones this build doesn't know are kept as they are. */
export function withStageModel(lineup: Lineup, stage: LineupStage, model: string | null): Lineup {
  const next = model?.trim() || null;
  const existing = lineup.stages.find((s) => isStage(s.stage, stage));
  const updated = existing
    ? { ...existing, stage, model: next, tier: existing.model === next ? existing.tier : null }
    : { stage, model: next };
  const known = LINEUP_STAGES.map((name) =>
    name === stage ? updated : (lineup.stages.find((s) => isStage(s.stage, name)) ?? { stage: name }),
  );
  const custom = lineup.stages.filter((s) => !LINEUP_STAGES.some((name) => isStage(s.stage, name)));
  return { ...lineup, stages: [...known, ...custom] };
}

/** The lineup in one line: each stage that names its own model. */
export function lineupSummary(lineup: Lineup): string {
  const parts = LINEUP_STAGES.flatMap((stage) => {
    const model = ownModel(lineup, stage);
    return model ? [`${stage} ${model}`] : [];
  });
  return parts.length ? parts.join(" · ") : "every stage on the chat's model";
}

/** Why a lineup can't be saved, in words to show beside the form; empty
 *  when it can. `taken` are the names already in use by other lineups. */
export function lineupProblems(lineup: Lineup, taken: string[] = []): string[] {
  const out: string[] = [];
  const name = lineup.name.trim();
  if (!name) out.push("Give the lineup a name.");
  else if (name.length > 40) out.push("Keep the name to 40 characters.");
  else if (/[=,]/.test(name)) out.push("A name can't contain = or a comma.");
  else if (taken.some((t) => t.trim().toLowerCase() === name.toLowerCase()))
    out.push(`There is already a lineup called ${name}.`);
  if (!LINEUP_STAGES.some((stage) => ownModel(lineup, stage)))
    out.push("Pick a model for at least one stage.");
  if (lineup.max_usd != null && !(lineup.max_usd > 0)) out.push("The spending cap must be more than $0.");
  return out;
}

/** A report figure in dollars: `$1.20`, small amounts to four places, a
 *  floor marked with `+`, and a dash when nothing is priced. */
export function usdLabel(usd: number | null | undefined, complete = true): string {
  if (usd == null) return "—";
  const figure = usd > 0 && usd < 0.01 ? `$${usd.toFixed(4)}` : `$${usd.toFixed(2)}`;
  return complete ? figure : `${figure}+`;
}
