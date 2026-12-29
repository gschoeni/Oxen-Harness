import { useState } from "react";
import { Button, Modal } from "../../components/ui";
import { Select } from "../../components/ui/Select";
import {
  STAGE_BLURB,
  blankCombo,
  comboProblems,
  comboSteps,
  enabledStages,
  stepLabel,
  toggleStep,
  stageName,
} from "../../lib/combos";
import { useStore } from "../../lib/store";
import { COMBO_STEPS } from "../../lib/types";
import type { Combo, ComboEntry } from "../../lib/types";
import { useComboModels } from "./useComboModels";
import "./combos.css";

/** Build or edit a combo: a name, then one model per stage. Every stage but
 *  the ones you set inherits (plan, review and fix from implement, verify
 *  from review, implement from the chat), so the smallest useful combo is
 *  a name and one pick. Saving puts the chat in view on it unless `useIt`
 *  is off (editing from Settings). */
export function ComboBuilder({
  editing,
  useIt = true,
  onClose,
}: {
  /** The saved combo being edited; absent when making a new one. */
  editing?: ComboEntry;
  useIt?: boolean;
  onClose: () => void;
}) {
  const combos = useStore((s) => s.combos);
  const saveCombo = useStore((s) => s.saveCombo);

  const [combo, setCombo] = useState<Combo>(() => editing ?? blankCombo());
  const [scope, setScope] = useState<"user" | "project">(editing?.scope ?? "user");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Problems show once the user has tried to save, not while they type.
  const [tried, setTried] = useState(false);

  const modelProps = useComboModels(combo, setCombo);
  const locked = useStore((s) => useIt && !!editing && !!s.session?.plan_mode && s.session.combo?.name === editing.name);
  const stages = enabledStages(combo);
  const steps = comboSteps(combo);
  const implementsCode = steps.includes("implement");
  const canAdvance = implementsCode && steps.length > 1;
  const hints = {
    plan: implementsCode ? (combo.smart_plan ? "When needed" : "Plan first") : "Read-only",
    implement: "Write code",
    review: "Extra model calls",
  };
  let reviewHint = "Review is off. No automatic review, verification or fixes.";
  if (steps.includes("review")) {
    reviewHint = combo.auto && implementsCode
      ? "After edits, review the diff, verify findings and fix confirmed issues."
      : "Use /code-review to inspect the diff and verify findings.";
  }

  const taken = combos.filter((l) => l.name !== editing?.name).map((l) => l.name);
  const problems = comboProblems(combo, taken);

  async function save() {
    setTried(true);
    if (problems.length) return;
    setSaving(true);
    setError(null);
    try {
      await saveCombo({ ...combo, name: combo.name.trim() }, scope, useIt);
      onClose();
    } catch (e) {
      setError(`Couldn't save the combo: ${String(e)}`);
    } finally {
      setSaving(false);
    }
  }

  return (
    <Modal title={editing ? `Edit ${editing.name}` : "New model combo"} onClose={onClose} wide>
      <form
        className="combo-builder"
        onSubmit={(e) => {
          e.preventDefault();
          // React events still reach the composer form through the stage menu portal.
          e.stopPropagation();
          void save();
        }}
      >
        <label className="field">
          <span className="field-name">Name</span>
          <input
            className="field-input"
            autoFocus
            value={combo.name}
            placeholder="frugal"
            maxLength={40}
            disabled={!!editing}
            onChange={(e) => setCombo({ ...combo, name: e.target.value })}
          />
        </label>

        <div role="group" aria-label="Combo steps">
          <div className="combo-route" aria-live="polite">
            <strong>{steps.length} {steps.length === 1 ? "step" : "steps"}</strong>
            {stepLabel(combo)}
          </div>
          <div className="combo-steps">
            {COMBO_STEPS.map((step) => (
              <label key={step}>
                <input
                  type="checkbox"
                  aria-label={stageName(step)}
                  checked={steps.includes(step)}
                  disabled={steps.includes(step) && (steps.length === 1 || (locked && step === "plan"))}
                  onChange={() => setCombo(toggleStep(combo, step))}
                />
                <b>{stageName(step)}</b>
                <small>{hints[step]}</small>
              </label>
            ))}
          </div>
          <p className="combo-lede">
            {!implementsCode && "No code changes. "}
            {reviewHint}
            {locked && " Exit plan mode to turn off Plan."}
          </p>
        </div>

        <div className="combo-stages" role="group" aria-label="Stage models">
          {stages.map((stage) => (
            <div className="combo-stage" key={stage}>
              <div className="combo-stage-what">
                <span className="combo-stage-name">{stageName(stage)}</span>
                <span className="combo-stage-blurb">{STAGE_BLURB[stage]}</span>
              </div>
              <Select {...modelProps(stage)} className="combo-stage-select" />
            </div>
          ))}
        </div>

        <div className="combo-options">
          {implementsCode && steps.includes("plan") && (
            <label className="combo-check">
              <input
                type="checkbox"
                checked={!!combo.smart_plan}
                onChange={(e) => setCombo({ ...combo, smart_plan: e.target.checked })}
              />
              <span>
                <b>Plan only when needed</b>
                <small>Ask a utility model whether to plan. Skip planning when both models match.</small>
              </span>
            </label>
          )}
          {canAdvance && (
            <label className="combo-check">
              <input
                type="checkbox"
                checked={!!combo.auto}
                onChange={(e) => setCombo({ ...combo, auto: e.target.checked })}
              />
              <span>
                <b>Run without stopping</b>
                <small>Advance through enabled steps without asking for approval.</small>
              </span>
            </label>
          )}
          {canAdvance && combo.auto && (
            <label className="field combo-cap">
              <span className="field-name">Stop at ($)</span>
              <input
                className="field-input"
                type="number"
                min="0"
                step="any"
                placeholder="no cap"
                value={combo.max_usd ?? ""}
                onChange={(e) =>
                  setCombo({ ...combo, max_usd: e.target.value === "" ? null : Number(e.target.value) })
                }
              />
            </label>
          )}
          <label className="combo-check">
            <input
              type="checkbox"
              checked={scope === "project"}
              disabled={!!editing}
              onChange={(e) => setScope(e.target.checked ? "project" : "user")}
            />
            <span>
              <b>Save with this project</b>
              <small>Keeps it in the repository, so everyone working here gets it.</small>
            </span>
          </label>
        </div>

        {tried && problems.length > 0 && (
          <ul className="combo-problems" role="alert">
            {problems.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        )}
        {error && (
          <p className="combo-problems" role="alert">
            {error}
          </p>
        )}

        <div className="combo-actions">
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={saving}>
            {saving ? "Saving…" : useIt ? "Save and use" : "Save"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
