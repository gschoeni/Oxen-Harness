import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Pencil, SlidersHorizontal } from "lucide-react";
import { Button } from "../../components/ui";
import { Select } from "../../components/ui/Select";
import { MenuSep, useMenuState } from "../../components/ui/Menu";
import { comboProblems, comboSteps, stageName, toggleStep } from "../../lib/combos";
import { useStore } from "../../lib/store";
import { useModelName } from "../../lib/useModelName";
import { ComboBuilder } from "./ComboBuilder";
import { useComboModels } from "./useComboModels";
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
          {error ? <div role="alert">{error}</div> : saved && combo.saved && sessionId ? (
            <ComboOptions
              key={sessionId}
              session={sessionId}
              saved={saved}
              planning={planning}
              review={review}
              edit={(draft) => {
                close();
                setEditing(draft);
              }}
            />
          ) : (
            <>
              <strong>{combo.name}</strong>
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

function useComboEdits(session: string, saved: ComboEntry) {
  const [combo, setCombo] = useState<Combo>(saved);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const previous = useRef(saved);
  const pending = useRef<Combo | null>(null);
  const writing = useRef(false);
  const mounted = useRef(true);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  // A model swap can take longer than the next edit. Keep the latest full
  // draft and compare it to the last successful write, even across renames.
  async function flush() {
    if (writing.current || !pending.current) return;
    writing.current = true;
    setSaving(true);
    while (pending.current) {
      const next: Combo = pending.current;
      pending.current = null;
      try {
        await useStore.getState().updateActiveCombo(session, previous.current, next);
        previous.current = { ...next, scope: saved.scope };
      } catch (e) {
        const message = "Couldn’t save combo. " + String(e);
        if (mounted.current) setError(message);
        else useStore.getState().ingestNotice({ session, kind: "combo_unsaved", text: message });
        break;
      }
    }
    writing.current = false;
    setSaving(false);
  }

  function update(next: Combo) {
    setCombo(next);
    setError(null);
    if (comboProblems(next).length) return;
    pending.current = next;
    void flush();
  }

  return { combo, update, saving, error };
}

/** Keep unfinished names out of the autosave queue for the other controls. */
function ComboName({ combo, savedName, update }: {
  combo: Combo;
  savedName: string;
  update: (combo: Combo) => void;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const combos = useStore((s) => s.combos);
  const taken = combos.filter((c) => c.name !== savedName).map((c) => c.name);
  const problem = draft === null ? null : comboProblems({ ...combo, name: draft }, taken)[0];
  const commit = useRef<(() => void) | null>(null);

  // Outside mousedown can unmount the menu before the browser fires blur.
  useLayoutEffect(() => () => commit.current?.(), []);

  return (
    <>
      <label className="combo-quick-name">
        <input
          aria-label="Combo name"
          aria-invalid={!!problem}
          maxLength={40}
          value={draft ?? combo.name}
          onFocus={(e) => e.target.select()}
          onChange={(e) => {
            const value = e.target.value;
            setDraft(value);
            const next = { ...combo, name: value.trim() };
            commit.current = next.name !== combo.name && !comboProblems(next, taken).length
              ? () => update(next)
              : null;
          }}
          onBlur={() => {
            commit.current?.();
            commit.current = null;
            setDraft(null);
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
            if (e.key === "Escape") {
              e.stopPropagation();
              commit.current = null;
              e.currentTarget.blur();
            } else if (e.key === "Enter") {
              e.preventDefault();
              if (!problem) e.currentTarget.blur();
            }
          }}
        />
        <Pencil size={13} aria-hidden="true" />
      </label>
      {problem && <div role="alert">{problem}</div>}
    </>
  );
}

function ComboOptions({ session, saved, planning, review, edit }: {
  session: string;
  saved: ComboEntry;
  planning: boolean;
  review: React.ReactNode;
  edit: (combo: ComboEntry) => void;
}) {
  const { combo, update, saving, error } = useComboEdits(session, saved);
  const problem = comboProblems(combo)[0];
  const modelProps = useComboModels(combo, update);
  const steps = comboSteps(combo);
  const canAdvance = steps.includes("implement") && steps.length > 1;
  const hasPlan = steps.includes("plan");
  const reviewing = steps.includes("review");
  let reviewHint = "Review adds model calls and may increase cost.";
  if (reviewing) {
    reviewHint = canAdvance && combo.auto
      ? "After edits, review, verify and fix confirmed issues."
      : "Use Review changes to check the diff and verify findings.";
  }

  return (
    <fieldset>
      <ComboName combo={combo} savedName={saved.name} update={update} />
      {COMBO_STEPS.map((step) => {
        const checked = steps.includes(step);
        return (
          <div className="combo-quick-row" key={step}>
            <label>
              <input
                type="checkbox"
                checked={checked}
                disabled={checked && (steps.length === 1 || (planning && step === "plan"))}
                onChange={() => update(toggleStep(combo, step))}
              />
              {stageName(step)}
            </label>
            <Select {...modelProps(step)} disabled={!checked} />
          </div>
        );
      })}
      <small>{reviewHint}</small>
      {planning && <small>Exit plan mode to turn off Plan.</small>}
      {hasPlan && combo.smart_plan && canAdvance && <small>Plan only when needed is on.</small>}
      {canAdvance && (
        <>
          <MenuSep />
          <div className="combo-quick-auto">
            <label>
              <input type="checkbox" checked={!!combo.auto}
                onChange={(e) => update({ ...combo, auto: e.target.checked })} />
              {hasPlan ? "Auto-approve plans" : "Auto-review edits"}
            </label>
            {combo.auto && (
              <label>Stop at $
                <input type="number" min="0" step="any" placeholder="No cap"
                  value={combo.max_usd ?? ""}
                  onChange={(e) => update({ ...combo, max_usd: e.target.value === "" ? null : e.target.valueAsNumber })} />
              </label>
            )}
          </div>
        </>
      )}
      <MenuSep />
      {(problem || error) && <div role="alert">{problem || error}</div>}
      <div className="combo-quick-footer">
        <Button type="button" size="sm" variant="ghost" disabled={saving || !!problem}
          onClick={() => edit({ ...combo, scope: saved.scope })}>
          Edit combo…
        </Button>
        {saving ? <small role="status">Saving…</small> : error ? (
          <Button type="button" variant="ghost" size="sm" onClick={() => update(combo)}>Retry</Button>
        ) : review}
      </div>
    </fieldset>
  );
}
