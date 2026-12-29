import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { SlidersHorizontal } from "lucide-react";
import { Button } from "../../components/ui";
import { Select } from "../../components/ui/Select";
import { MenuSep, useMenuState } from "../../components/ui/Menu";
import { comboProblems, comboSteps, ownModel, stageName, toggleStep, withStageModel } from "../../lib/combos";
import { useStore } from "../../lib/store";
import { useModelName } from "../../lib/useModelName";
import { ComboBuilder, useComboModels } from "./ComboBuilder";
import { COMBO_STEPS, type Combo, type ComboEntry, type ComboStage } from "../../lib/types";

const PROGRESS: Record<ComboStage, string> = {
  plan: "Planning",
  implement: "Implementing",
  review: "Reviewing",
  verify: "Verifying",
  fix: "Fixing",
};

/** The label reports progress. Only the adjacent options button changes the combo. */
export function StagePicker({ disabled }: { disabled: boolean }) {
  const combo = useStore((s) => s.session?.combo);
  const planning = useStore((s) => !!s.session?.plan_mode);
  const modelName = useModelName();
  // Reviews run outside the chat agent. A manual review has a progress card,
  // while an automatic review leaves a stage mark at the end of the thread.
  const reviewing = useStore((s) => {
    const id = s.session?.session_id;
    if (!disabled || !id) return false;
    const thread = s.threads[id];
    const last = thread?.[thread.length - 1];
    return !!s.codeReview[id] || (last?.kind === "stage" && last.steps.some(
      (step) => step.stage === "review" || step.stage === "verify",
    ));
  });
  const { open, setOpen, ref } = useMenuState();
  const sessionId = useStore((s) => s.session?.session_id);
  const loadCombos = useStore((s) => s.loadCombos);
  const saved = useStore((s) => s.combos.find((c) => c.name === combo?.name));
  const error = useStore((s) => s.combosError);
  const startReview = useStore((s) => s.startCodeReview);
  const [editing, setEditing] = useState<ComboEntry | null>(null);
  useEffect(() => {
    if (open) void loadCombos();
  }, [open, loadCombos, sessionId]);

  if (!combo) return null;
  const close = () => setOpen(false);
  const review = combo.seats.some((s) => s.stage === "review") && (
    <Button type="button" size="sm" variant="ghost" onClick={() => {
      close();
      startReview();
    }}>Review changes</Button>
  );
  const stage = reviewing ? "review" : combo.stage;
  const current = combo.seats.find((s) => s.stage === stage);
  return (
    <div className="picker combo-controls" ref={ref}>
      {disabled && !planning && (
        <span className="combo-status" role="status" title={current?.model}>
          {PROGRESS[stage]}{current && ` · ${modelName(current.model)}`}
        </span>
      )}
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className="picker-btn"
        onClick={() => setOpen((o) => !o)}
        disabled={disabled}
        aria-label="Combo options"
        title={disabled ? "Finish the current turn to change steps" : "Combo options"}
        aria-haspopup="dialog"
        aria-expanded={open}
      >
        <SlidersHorizontal size={14} />
      </Button>

      {open && !disabled && (
        <div
          className="menu picker-menu combo-quick"
          role="dialog"
          aria-label="Combo options"
          // Select renders its options in a portal outside the picker ref.
          onMouseDown={(e) => e.stopPropagation()}
          onKeyDown={(e) => {
            if (e.key === "Enter" && e.target instanceof HTMLInputElement) e.preventDefault();
          }}
        >
          <strong>{combo.name}</strong>
          {error ? <div role="alert">{error}</div> : saved && combo.saved !== false ? (
            <ComboOptions
              key={sessionId}
              saved={saved}
              planning={planning}
              review={review}
              close={close}
              edit={(draft) => {
                close();
                setEditing(draft);
              }}
            />
          ) : (
            <>
              {COMBO_STEPS.map((step) => {
                const seat = combo.seats.find((s) => s.stage === step);
                return (
                  <label key={step}>
                    <input type="checkbox" checked={!!seat} disabled />
                    {stageName(step)} {seat && modelName(seat.model)}
                  </label>
                );
              })}
              <small>Only saved combos can be edited here.</small>
              {review}
            </>
          )}
        </div>
      )}
      {editing && createPortal(
        <ComboBuilder editing={editing} onClose={() => setEditing(null)} />,
        document.body,
      )}
    </div>
  );
}

function ComboOptions({ saved, planning, review, close, edit }: {
  saved: ComboEntry;
  planning: boolean;
  review: React.ReactNode;
  close: () => void;
  edit: (combo: ComboEntry) => void;
}) {
  const [draft, setDraft] = useState<Combo | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const saveCombo = useStore((s) => s.saveCombo);
  const combo = draft ?? saved;
  const optionsFor = useComboModels(combo);
  const steps = comboSteps(combo);
  const canAdvance = steps.includes("implement") && steps.length > 1;
  const hasPlan = steps.includes("plan");
  const reviewing = steps.includes("review");
  const problem = draft && comboProblems(combo)[0];

  async function save() {
    setSaving(true);
    try {
      await saveCombo(combo, saved.scope, true);
      close();
    } catch (e) {
      setError(String(e));
      setSaving(false);
    }
  }

  return (
    <fieldset disabled={saving} onChange={() => setError(null)}>
      {COMBO_STEPS.map((step) => {
        const checked = steps.includes(step);
        return (
          <div className="combo-quick-row" key={step}>
            <label>
              <input
                type="checkbox"
                checked={checked}
                disabled={checked && (steps.length === 1 || (planning && step === "plan"))}
                onChange={() => setDraft(toggleStep(combo, step))}
              />
              {stageName(step)}
            </label>
            <Select
              searchable
              disabled={!checked}
              label={stageName(step) + " model"}
              options={optionsFor(step)}
              value={ownModel(combo, step) ?? ""}
              onValueChange={(value) => setDraft(withStageModel(combo, step, value || null))}
            />
          </div>
        );
      })}
      <small>{reviewing && canAdvance && combo.auto
        ? "After edits, review, verify and fix confirmed issues."
        : reviewing ? "Use Review changes to check the diff and verify findings."
        : "Review adds model calls and may increase cost."}</small>
      {planning && <small>Exit plan mode to turn off Plan.</small>}
      {hasPlan && combo.smart_plan && canAdvance && <small>Plan only when needed is on.</small>}
      {canAdvance && (
        <>
          <MenuSep />
          <div className="combo-quick-auto">
            <label>
              <input type="checkbox" checked={!!combo.auto}
                onChange={(e) => setDraft({ ...combo, auto: e.target.checked })} />
              {hasPlan ? "Auto-approve plans" : "Auto-review edits"}
            </label>
            {combo.auto && (
              <label>Stop at $
                <input type="number" min="0" step="any" placeholder="No cap"
                  value={combo.max_usd ?? ""}
                  onChange={(e) => setDraft({ ...combo, max_usd: e.target.value === "" ? null : e.target.valueAsNumber })} />
              </label>
            )}
          </div>
        </>
      )}
      <MenuSep />
      {(problem || error) && <div role="alert">{problem || error}</div>}
      <div className="combo-quick-footer">
        <Button type="button" size="sm" variant="ghost" onClick={() => edit({ ...combo, scope: saved.scope })}>
          Edit combo…
        </Button>
        {draft ? (
          <Button type="button" size="sm" variant="primary" disabled={!!problem} onClick={save}>
            {saved.scope === "project" ? "Save to project" : "Save"}
          </Button>
        ) : review}
      </div>
    </fieldset>
  );
}
