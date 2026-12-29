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

/** The label reports progress. Only the adjacent options button changes the combo. */
export function StagePicker({ disabled }: { disabled: boolean }) {
  const combo = useStore((s) => s.session?.combo);
  const planning = useStore((s) => !!s.session?.plan_mode);
  const modelName = useModelName();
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


  async function run(what: string, action: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await action();
      setOpen(false);
    } catch (e) {
      // Stay open on a failure: which model a chat is on must not be a guess.
      setError(`Couldn't ${what}: ${String(e)}`);
    } finally {
      setBusy(false);
    }
  }

  function pick(stage: ComboStage) {
    if (stage === combo?.stage && stage !== "plan") setOpen(false);
    else void run("switch stage", () => changeStage(stage));
  }

  const current = combo.seats.find((s) => s.stage === combo.stage);
  const status = disabled ? {
    plan: "Planning", implement: "Implementing", review: "Reviewing", verify: "Verifying", fix: "Fixing",
  }[combo.stage] : combo.auto ? "Auto" : stageName(combo.stage);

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

      {open && (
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
