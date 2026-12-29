import { useEffect, useState } from "react";
import { LockKeyhole } from "lucide-react";
import { Button } from "../../components/ui";
import { Markdown } from "../../components/ui/Markdown";
import { pendingPlan } from "../../lib/ipc";
import { useStore } from "../../lib/store";
import { useModelName } from "../../lib/useModelName";
import type { PlanReadyEvent } from "../../lib/types";
import "./combos.css";

/** The lock belongs to the chat. Only show approval next to the actual plan. */
export function PlanCard({ busy }: { busy: boolean }) {
  const session = useStore((s) => s.session?.plan_mode ? s.session.session_id : null);
  return session ? <Planning key={session} session={session} busy={busy} /> : null;
}

function Planning({ session, busy }: { session: string; busy: boolean }) {
  const plan = useStore((s) => s.plans[session]);
  const combo = useStore((s) => s.session?.combo);
  const approvePlan = useStore((s) => s.approvePlan);
  const changePlanMode = useStore((s) => s.changePlanMode);
  const modelName = useModelName();
  const [collapsed, setCollapsed] = useState<PlanReadyEvent>();
  const [pending, setPending] = useState<"approve" | "exit">();
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (plan || busy || pending) return;
    let cancelled = false;
    pendingPlan(session).then((saved) => {
      const state = useStore.getState();
      if (!cancelled && saved && !state.plans[session]) state.ingestPlanReady({ session, ...saved });
    }).catch((e) => {
      if (!cancelled) setError(`Couldn't load this chat's plan: ${String(e)}`);
    });
    return () => { cancelled = true; };
  }, [session, plan, busy, pending]);

  async function finish(action: "approve" | "exit") {
    setError(undefined);
    setPending(action);
    try {
      if (action === "approve") await approvePlan(session);
      else await changePlanMode(false);
    } catch (e) {
      setError(`Couldn't ${action === "approve" ? "approve the plan" : "exit plan mode"}: ${String(e)}`);
    } finally {
      setPending(undefined);
    }
  }

  const coder = combo?.seats.find((seat) => seat.stage === "implement");
  const canRun = !combo || !!coder;
  const auto = !!combo?.auto && !!coder;
  const expanded = plan && plan !== collapsed;
  const disabled = busy || !!pending;
  let hint = "Edits wait for your approval";
  if (!canRun) hint = "Plan only · No code changes";
  else if (auto && (busy || !plan)) hint = `${modelName(coder.model)} will implement automatically`;
  else if (plan && coder) hint = `Approve to run with ${modelName(coder.model)}`;

  return (
    <section className="plan-card" aria-label="Plan mode">
      <div className="plan-card-head">
        <LockKeyhole size={13} aria-hidden="true" />
        <span className="plan-card-title">Plan mode · Read-only</span>
        <span className="plan-card-hint" aria-live="polite">{hint}</span>
        {plan && !expanded && (
          <Button type="button" size="sm" variant="ghost" onClick={() => setCollapsed(undefined)}>
            View plan
          </Button>
        )}
        <Button
          type="button"
          size="sm"
          variant="ghost"
          disabled={disabled}
          title="Leave without running the plan"
          onClick={() => finish("exit")}
        >
          Exit plan mode
        </Button>
      </div>
      {expanded && (
        <>
          <div className="plan-card-body">
            <Markdown text={plan.text} />
          </div>
          <div className="plan-card-actions">
            <span className="plan-card-path" title={plan.path}>{plan.path.split("/").pop()}</span>
            <Button type="button" size="sm" variant="ghost" disabled={!!pending}
              onClick={() => { setCollapsed(plan); setError(undefined); }}>
              Keep planning
            </Button>
            {canRun && !(busy && auto) && (
              <Button type="button" size="sm" variant="primary" disabled={disabled}
                onClick={() => finish("approve")}
                title={coder ? `Unlock and run this plan on ${modelName(coder.model)}` : "Unlock and run this plan"}>
                {pending === "approve" ? "Starting…" : "Approve and run"}
              </Button>
            )}
          </div>
        </>
      )}
      {error && <p className="plan-card-error" role="alert">{error}</p>}
    </section>
  );
}
