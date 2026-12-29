import { useState } from "react";
import { ChevronDown, ChevronRight, Map as MapIcon } from "lucide-react";
import { Button, IconButton } from "../../components/ui";
import { Markdown } from "../../components/ui/Markdown";
import { useStore } from "../../lib/store";
import "./combos.css";

/** A plan waiting for approval, shown above the composer once a plan-mode
 *  turn has written one. Approving unlocks the tree and runs the plan as the
 *  next turn (on the combo's implementing model, when the chat has one);
 *  "Keep planning" puts the card away and leaves plan mode on. */
export function PlanCard({ busy }: { busy: boolean }) {
  const session = useStore((s) => s.session?.session_id);
  const plan = useStore((s) => (s.session ? s.plans[s.session.session_id] : undefined));
  const combo = useStore((s) => s.session?.combo);
  const implementer = useStore(
    (s) => s.session?.combo?.seats.find((seat) => seat.stage === "implement")?.model,
  );
  const approvePlan = useStore((s) => s.approvePlan);
  const dismissPlan = useStore((s) => s.dismissPlan);
  const [open, setOpen] = useState(true);
  const [approving, setApproving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!session || !plan) return null;

  async function approve() {
    if (!session) return;
    setApproving(true);
    setError(null);
    try {
      await approvePlan(session);
    } catch (e) {
      setError(`Couldn't approve the plan: ${String(e)}`);
    } finally {
      setApproving(false);
    }
  }

  return (
    <section className="plan-card" aria-label="Plan ready for approval">
      <div className="plan-card-head">
        <IconButton
          size="sm"
          onClick={() => setOpen((o) => !o)}
          aria-label={open ? "Hide the plan" : "Show the plan"}
          aria-expanded={open}
        >
          {open ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
        </IconButton>
        <MapIcon size={14} aria-hidden="true" />
        <span className="plan-card-title">Plan ready</span>
        <span className="plan-card-path" title={plan.path}>
          {plan.path}
        </span>
        <Button type="button" size="sm" variant="ghost" onClick={() => dismissPlan(session)}>
          Keep planning
        </Button>
        {(!combo || implementer) && <Button
          type="button"
          size="sm"
          variant="primary"
          onClick={approve}
          disabled={busy || approving}
          title={
            busy
              ? "Finish the current turn to approve the plan"
              : implementer
                ? `Unlock the tree and run this plan on ${implementer}`
                : "Unlock the tree and run this plan"
          }
        >
          {approving ? "Starting…" : "Approve and run"}
        </Button>}
      </div>
      {error && (
        <p className="plan-card-error" role="alert">
          {error}
        </p>
      )}
      {open && (
        <div className="plan-card-body">
          <Markdown text={plan.text} />
        </div>
      )}
    </section>
  );
}
