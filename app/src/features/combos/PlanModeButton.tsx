import { useState } from "react";
import { Check, ChevronDown, Map as MapIcon, X } from "lucide-react";
import { Button } from "../../components/ui";
import { Menu, MenuHead, MenuItem, useMenuState } from "../../components/ui/Menu";
import { useStore } from "../../lib/store";

/** The composer's plan mode switch. Off, one click turns it on: the working
 *  tree goes read-only and the model researches and writes a plan to
 *  approve; a chat on a combo moves to its planning model. On, it opens the
 *  two ways out: approve the newest plan and run it, or leave without
 *  approving. The approve entry is also how a plan is run when its card is
 *  gone (the app was reloaded, or the card was put away). */
export function PlanModeButton({ disabled }: { disabled: boolean }) {
  const session = useStore((s) => s.session?.session_id);
  const on = useStore((s) => !!s.session?.plan_mode);
  const combo = useStore((s) => s.session?.combo);
  const planner = useStore((s) => s.session?.combo?.seats.find((seat) => seat.stage === "plan")?.model);
  const changePlanMode = useStore((s) => s.changePlanMode);
  const ingestNotice = useStore((s) => s.ingestNotice);
  const { open, setOpen, ref } = useMenuState();
  const [busy, setBusy] = useState(false);

  // A refusal lands in the chat: the button would otherwise just not move.
  async function run(what: string, action: () => Promise<void>) {
    if (!session) return;
    setOpen(false);
    setBusy(true);
    try {
      await action();
    } catch (e) {
      ingestNotice({ session, kind: "plan_mode", text: `Couldn't ${what}: ${String(e)}` });
    } finally {
      setBusy(false);
    }
  }

  if (combo && !planner && !on) return null;
  const canImplement = !combo || combo.seats.some((seat) => seat.stage === "implement");
  const title = disabled
    ? "Finish the current turn to change plan mode"
    : on
      ? "Plan mode is on: the tree is read-only"
      : planner
        ? `Plan first: research read-only on ${planner} and write a plan to approve`
        : "Plan first: research read-only and write a plan to approve";

  return (
    <div className="picker" ref={ref}>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className={`picker-btn ${on ? "picker-accent" : ""}`}
        onClick={() => (on ? setOpen((o) => !o) : run("turn plan mode on", () => changePlanMode(true)))}
        disabled={!session || disabled || busy}
        title={title}
        aria-pressed={on}
        aria-haspopup={on ? "listbox" : undefined}
        aria-expanded={on ? open : undefined}
      >
        <MapIcon size={13} />
        <span className="picker-label">{on ? "Planning" : "Plan"}</span>
        {on && <ChevronDown size={13} className="picker-caret" />}
      </Button>

      {on && open && session && (
        <Menu className="picker-menu">
          <PlanActions canImplement={canImplement} run={run} />
        </Menu>
      )}
    </div>
  );
}


/** The approval card may be dismissed or lost on reload. Keep both exits
 *  available wherever the composer shows the read-only state. */
export function PlanActions({ canImplement, run }: {
  canImplement: boolean;
  run: (what: string, action: () => Promise<void>) => void;
}) {
  const session = useStore((s) => s.session?.session_id);
  const approvePlan = useStore((s) => s.approvePlan);
  const changePlanMode = useStore((s) => s.changePlanMode);
  if (!session) return null;
  return (
    <>
      <MenuHead>Planning · read-only</MenuHead>
      {canImplement && (
        <MenuItem
          checkSlot={<Check size={15} className="menu-check" />}
          name="Approve and run"
          title="Run the latest plan and allow edits"
          onSelect={() => run("approve the plan", () => approvePlan(session))}
        />
      )}
      <MenuItem
        manage
        checkSlot={<X size={15} className="menu-check" />}
        name="Leave plan mode"
        title="Unlock without approving the plan"
        onSelect={() => run("leave plan mode", () => changePlanMode(false))}
      />
    </>
  );
}
