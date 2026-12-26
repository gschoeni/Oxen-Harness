import { useState } from "react";
import { ChevronDown, Milestone } from "lucide-react";
import { Button } from "../../components/ui";
import { Menu, MenuHead, MenuItem, useMenuState } from "../../components/ui/Menu";
import { MANUAL_STAGES, STAGE_BLURB, stageName } from "../../lib/lineups";
import { useStore } from "../../lib/store";
import type { LineupStage } from "../../lib/types";

/** Beside the model picker, for a chat on a lineup: the stage it is in, and
 *  a menu of every stage with the model it runs on. The harness moves between
 *  stages by itself (plan mode, a plan approved, a review's findings); this
 *  is for moving by hand, to the stages a chat can sit in. Plan is plan mode
 *  (the tree locks); review and verify are listed for their models but run
 *  only when a review is asked for. Hidden for a chat on a single model. */
export function StagePicker({ disabled }: { disabled: boolean }) {
  const lineup = useStore((s) => s.session?.lineup);
  const changeStage = useStore((s) => s.changeStage);
  const { open, setOpen, ref } = useMenuState();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!lineup) return null;

  async function pick(stage: LineupStage) {
    if (stage === lineup?.stage) {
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

  const current = lineup.seats.find((s) => s.stage === lineup.stage);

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
            : `${stageName(lineup.stage)} stage, on ${current?.model ?? "this chat's model"}`
        }
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <Milestone size={13} />
        <span className="picker-label">{stageName(lineup.stage)}</span>
        <ChevronDown size={13} className="picker-caret" />
      </Button>

      {open && (
        <Menu className="picker-menu">
          <MenuHead aside={lineup.auto && "runs without stopping"}>{lineup.name} · stages</MenuHead>
          {lineup.seats
            .filter((seat) => MANUAL_STAGES.includes(seat.stage))
            .map((seat) => (
              <MenuItem
                key={seat.stage}
                active={seat.stage === lineup.stage}
                name={stageName(seat.stage)}
                description={STAGE_BLURB[seat.stage]}
                title={[seat.model, seat.effort && `${seat.effort} effort`, seat.tier].filter(Boolean).join(" · ")}
                hint={<span className="menu-rate-note">{seat.model}</span>}
                onSelect={() => pick(seat.stage)}
              />
            ))}
          <MenuHead aside="run with /code-review">Review</MenuHead>
          {lineup.seats
            .filter((seat) => !MANUAL_STAGES.includes(seat.stage))
            .map((seat) => (
              <div className="menu-empty stage-info" key={seat.stage}>
                <span>
                  {stageName(seat.stage)} {STAGE_BLURB[seat.stage]}
                </span>
                <span className="menu-rate-note">{seat.model}</span>
              </div>
            ))}
          {error && (
            <div className="menu-empty menu-error" role="alert">
              {error}
            </div>
          )}
        </Menu>
      )}
    </div>
  );
}
