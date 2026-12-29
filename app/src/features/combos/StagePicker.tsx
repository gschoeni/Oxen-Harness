import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { SlidersHorizontal, ScanSearch, Settings2 } from "lucide-react";
import { Button } from "../../components/ui";
import { Menu, MenuHead, MenuItem, MenuSep, useMenuState } from "../../components/ui/Menu";
import { MANUAL_STAGES, stageName } from "../../lib/combos";
import { useStore } from "../../lib/store";
import { useModelName } from "../../lib/useModelName";
import { ComboBuilder } from "./ComboBuilder";
import type { ComboStage } from "../../lib/types";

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
  const changeStage = useStore((s) => s.changeStage);
  const { open, setOpen, ref } = useMenuState();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadCombos = useStore((s) => s.loadCombos);
  const saved = useStore((s) => s.combos.find((c) => c.name === combo?.name));
  const startReview = useStore((s) => s.startCodeReview);
  const [editing, setEditing] = useState(false);
  useEffect(() => {
    if (open) void loadCombos();
  }, [open, loadCombos]);

  if (!combo) return null;
  const reviewer = combo.seats.find((s) => s.stage === "review");
  const verifier = combo.seats.find((s) => s.stage === "verify");

  async function pick(stage: ComboStage) {
    if (stage === combo?.stage && stage !== "plan") {
      setOpen(false);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await changeStage(stage);
      setOpen(false);
    } catch (e) {
      setError(`Couldn't switch stage: ${String(e)}`);
    } finally {
      setBusy(false);
    }
  }

  const stage = reviewing ? "review" : combo.stage;
  const current = combo.seats.find((s) => s.stage === stage);
  const status = disabled ? PROGRESS[stage] : combo.auto ? "Auto" : stageName(stage);

  return (
    <div className="picker combo-controls" ref={ref}>
      {!planning && (
        <span className="combo-status" role="status" title={current?.model}>
          {status}{disabled && current && ` · ${modelName(current.model)}`}
        </span>
      )}
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className="picker-btn"
        onClick={() => setOpen((o) => !o)}
        disabled={disabled || busy}
        aria-label="Combo options"
        title={disabled ? "Finish the current turn to change steps" : "Combo options"}
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <SlidersHorizontal size={14} />
      </Button>

      {open && !disabled && (
        <Menu className="picker-menu stage-menu">
          <MenuHead aside={combo.auto && "Auto"}>{combo.name}</MenuHead>
          {!planning && combo.seats.filter((seat) => MANUAL_STAGES.includes(seat.stage)).map((seat) => (
            <MenuItem
              key={seat.stage}
              active={seat.stage === combo.stage}
              name={seat.stage === "plan" ? "Plan first" : stageName(seat.stage)}
              title={[seat.model, seat.effort && `${seat.effort} effort`, seat.tier].filter(Boolean).join(" · ")}
              hint={modelName(seat.model)}
              onSelect={() => pick(seat.stage)}
            />
          ))}
          {planning && <div className="menu-empty">Exit plan mode to switch steps.</div>}
          {reviewer && (
            <MenuItem
              manage
              checkSlot={<ScanSearch size={15} className="menu-check" />}
              name="Review changes"
              hint={modelName(reviewer.model)}
              title={verifier ? `Verify with ${modelName(verifier.model)}` : undefined}
              onSelect={() => {
                setOpen(false);
                startReview();
              }}
            />
          )}
          {saved && <MenuSep />}
          {saved && (
            <MenuItem
              manage
              checkSlot={<Settings2 size={15} className="menu-check" />}
              name="Edit combo steps…"
              title={saved.scope === "project" ? "Saved with this project" : "Saved for all your projects"}
              onSelect={() => {
                setOpen(false);
                setEditing(true);
              }}
            />
          )}
          {error && (
            <div className="menu-empty menu-error" role="alert">
              {error}
            </div>
          )}
        </Menu>
      )}
      {editing && saved && createPortal(
        <ComboBuilder editing={saved} onClose={() => setEditing(false)} />,
        document.body,
      )}
    </div>
  );
}
