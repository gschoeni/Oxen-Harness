import { useState } from "react";
import { Map as MapIcon } from "lucide-react";
import { Button } from "../../components/ui";
import { useStore } from "../../lib/store";

/** The composer's plan mode switch. On, the working tree is read-only and
 *  the model researches and writes a plan to approve; a chat on a lineup
 *  moves to its planning model. Off again without approving leaves any plan
 *  unrun. */
export function PlanModeButton({ disabled }: { disabled: boolean }) {
  const session = useStore((s) => s.session?.session_id);
  const on = useStore((s) => !!s.session?.plan_mode);
  const planner = useStore((s) => s.session?.lineup?.seats.find((seat) => seat.stage === "plan")?.model);
  const changePlanMode = useStore((s) => s.changePlanMode);
  const ingestNotice = useStore((s) => s.ingestNotice);
  const [busy, setBusy] = useState(false);

  async function toggle() {
    if (!session) return;
    setBusy(true);
    try {
      await changePlanMode(!on);
    } catch (e) {
      // A refusal lands in the chat: the button would otherwise just not move.
      ingestNotice({ session, kind: "plan_mode", text: `Couldn't change plan mode: ${String(e)}` });
    } finally {
      setBusy(false);
    }
  }

  const title = disabled
    ? "Finish the current turn to change plan mode"
    : on
      ? "Plan mode is on: the tree is read-only. Click to leave without approving a plan."
      : planner
        ? `Plan first: research read-only on ${planner} and write a plan to approve`
        : "Plan first: research read-only and write a plan to approve";

  return (
    <div className="picker">
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className={`picker-btn ${on ? "picker-accent" : ""}`}
        onClick={toggle}
        disabled={!session || disabled || busy}
        title={title}
        aria-pressed={on}
      >
        <MapIcon size={13} />
        <span className="picker-label">{on ? "Planning" : "Plan"}</span>
      </Button>
    </div>
  );
}
