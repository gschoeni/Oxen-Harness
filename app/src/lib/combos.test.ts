import { describe, expect, it } from "vitest";
import {
  blankCombo,
  comboProblems,
  comboSummary,
  stageModel,
  usdLabel,
  withStageModel,
} from "./combos";
import type { Combo } from "./types";

const frugal: Combo = {
  name: "frugal",
  steps: ["plan", "implement", "review"],
  stages: [
    { stage: "plan", model: "fable" },
    { stage: "implement", model: "flash" },
    { stage: "review", model: "astra" },
  ],
};

describe("combos: which model a stage runs on", () => {
  it("a stage with no model takes its parent's", () => {
    expect(stageModel(frugal, "plan", "chat")).toBe("fable");
    // Verify follows review; fix follows implement.
    expect(stageModel(frugal, "verify", "chat")).toBe("astra");
    expect(stageModel(frugal, "fix", "chat")).toBe("flash");
  });

  it("implement with no model runs on the chat's model, and so does everything under it", () => {
    const planner: Combo = { name: "p", stages: [{ stage: "plan", model: "fable" }] };
    expect(stageModel(planner, "implement", "chat")).toBe("chat");
    expect(stageModel(planner, "verify", "chat")).toBe("chat");
    expect(stageModel(blankCombo("x"), "plan", "chat")).toBe("chat");
  });
});

describe("combos: editing", () => {
  it("setting a model keeps stages in running order and unknown stages intact", () => {
    const custom: Combo = { name: "c", stages: [{ stage: "document", model: "scribe" }] };
    const next = withStageModel(withStageModel(custom, "fix", "flash"), "plan", "fable");
    expect(next.stages.map((s) => s.stage)).toEqual([
      "plan",
      "implement",
      "review",
      "verify",
      "fix",
      "document",
    ]);
    expect(next.stages[5]).toEqual({ stage: "document", model: "scribe" });
    expect(stageModel(next, "fix", "chat")).toBe("flash");
  });

  it("reads a hand-capitalized stage as the stage it is, and writes it back normalized", () => {
    const edited: Combo = { name: "h", stages: [{ stage: " Plan ", model: "fable" }] };
    expect(stageModel(edited, "plan", "chat")).toBe("fable");
    const next = withStageModel(edited, "plan", "other");
    // One plan entry, not the old one plus a new one the backend would reject.
    expect(next.stages.filter((s) => s.stage.trim().toLowerCase() === "plan")).toEqual([
      { stage: "plan", model: "other", tier: null },
    ]);
    expect(next.stages).toHaveLength(5);
  });

  it("a new model drops the stage's tier, the same model keeps it, and null inherits again", () => {
    const tiered: Combo = { name: "t", stages: [{ stage: "plan", model: "fable", tier: "ultrafast" }] };
    expect(withStageModel(tiered, "plan", "fable").stages[0].tier).toBe("ultrafast");
    expect(withStageModel(tiered, "plan", "other").stages[0].tier).toBeNull();
    expect(stageModel(withStageModel(tiered, "plan", null), "plan", "chat")).toBe("chat");
  });
});

describe("combos: summary and problems", () => {
  it("summarizes only the stages that name their own model", () => {
    expect(comboSummary(frugal)).toBe("plan fable · implement flash · review astra");
    expect(comboSummary(blankCombo("x"))).toBe("every stage on the chat's model");
  });

  it("names what stops a save", () => {
    expect(comboProblems(frugal)).toEqual([]);
    expect(comboProblems(blankCombo(""))).toEqual([
      "Give the combo a name.",
      "Pick a model for at least one stage.",
    ]);
    expect(comboProblems(frugal, ["Frugal"])).toEqual(["There is already a combo called frugal."]);
    expect(comboProblems({ ...frugal, name: "a=b" })).toEqual(["A name can't contain = or a comma."]);
    expect(comboProblems({ ...frugal, max_usd: 0 })).toEqual(["The spending cap must be more than $0."]);
  });
});

describe("combos: dollar labels", () => {
  it("shows small amounts in full, floors with a plus, and unknown as a dash", () => {
    expect(usdLabel(1.2)).toBe("$1.20");
    expect(usdLabel(0.0014)).toBe("$0.0014");
    expect(usdLabel(0.5, false)).toBe("$0.50+");
    expect(usdLabel(null)).toBe("—");
    expect(usdLabel(0)).toBe("$0.00");
  });
});
