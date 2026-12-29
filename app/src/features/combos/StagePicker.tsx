import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { ChevronDown, Milestone } from "lucide-react";
import { Button } from "../../components/ui";
import { Menu, MenuHead, MenuItem, MenuSep, useMenuState } from "../../components/ui/Menu";
import { MANUAL_STAGES, STAGE_BLURB, stageName } from "../../lib/combos";
import { useStore } from "../../lib/store";
import { ComboBuilder } from "./ComboBuilder";
import type { ComboStage } from "../../lib/types";

/** Beside the model picker, for a chat on a combo: the stage it is in, and
 *  a menu of every stage with the model it runs on. The harness moves between
 *  stages by itself (plan mode, a plan approved, a review's findings); this
 *  is for moving by hand, to the stages a chat can sit in. Plan is plan mode
 *  (the tree locks); review and verify are listed for their models but run
 *  only when a review is asked for. Hidden for a chat on a single model. */
export function StagePicker({ disabled }: { disabled: boolean }) {
  const combo = useStore((s) => s.session?.combo);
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
  const reviews = combo.seats.some((seat) => seat.stage === "review");

  async function pick(stage: ComboStage) {
    if (stage === combo?.stage) {
      setOpen(false);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await changeStage(stage);
      setOpen(false);
    } catch (e) {
      // Stay open on a failure: which model a chat is on must not be a guess.
      setError(`Couldn't switch stage: ${String(e)}`);
    } finally {
      setBusy(false);
    }
  }

  const current = combo.seats.find((s) => s.stage === combo.stage);

  return (
    <div className="picker" ref={ref}>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className="picker-btn picker-accent"
        onClick={() => setOpen((o) => !o)}
        disabled={disabled || busy}
        title={
          disabled
            ? "Finish the current turn to switch stage"
            : `${stageName(combo.stage)} stage, on ${current?.model ?? "this chat's model"}`
        }
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <Milestone size={13} />
        <span className="picker-label">{stageName(combo.stage)}</span>
        <ChevronDown size={13} className="picker-caret" />
      </Button>

      {open && (
        <Menu className="picker-menu">
          <MenuHead aside={combo.auto && "runs without stopping"}>{combo.name} · stages</MenuHead>
          {combo.seats
            .filter((seat) => MANUAL_STAGES.includes(seat.stage))
            .map((seat) => (
              <MenuItem
                key={seat.stage}
                active={seat.stage === combo.stage}
                name={stageName(seat.stage)}
                description={STAGE_BLURB[seat.stage]}
                title={[seat.model, seat.effort && `${seat.effort} effort`, seat.tier].filter(Boolean).join(" · ")}
                hint={<span className="menu-rate-note">{seat.model}</span>}
                onSelect={() => pick(seat.stage)}
              />
            ))}
          {reviews && <MenuHead aside="run with /code-review">Review</MenuHead>}
          {combo.seats
            .filter((seat) => !MANUAL_STAGES.includes(seat.stage))
            .map((seat) => (
              <div className="menu-empty stage-info" key={seat.stage}>
                <span>
                  {stageName(seat.stage)} {STAGE_BLURB[seat.stage]}
                </span>
                <span className="menu-rate-note">{seat.model}</span>
              </div>
            ))}
          {(reviews || saved) && <MenuSep />}
          {reviews && (
            <MenuItem
              manage
              name="Review changes now"
              onSelect={() => {
                setOpen(false);
                startReview();
              }}
            />
          )}
          {saved && (
            <MenuItem
              manage
              name="Edit combo steps…"
              description={saved.scope === "project" ? "Saved with this project" : "Saved for all your projects"}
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
