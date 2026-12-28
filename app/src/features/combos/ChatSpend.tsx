import { useEffect, useState } from "react";
import { Button, Modal, Spinner } from "../../components/ui";
import { usageReport } from "../../lib/ipc";
import type { UsageReport } from "../../lib/types";
import { SpendBars } from "./SpendBars";
import { SpendTable } from "./SpendTable";
import "./combos.css";

/** The ways a chat's spend can be cut, in the order the tabs show them. */
const CUTS = [
  { by: "stage", label: "By stage" },
  { by: "model", label: "By model" },
  { by: "kind", label: "By kind of call" },
] as const;
type Cut = (typeof CUTS)[number]["by"];

/** The meter's price, as a button that opens where the money went: this
 *  chat's spend (subagents included) by combo stage, by model, or by kind
 *  of call (turns, summaries, the plan check). Every view reads the same
 *  ledger rows, so they sum to the same total. */
export function ChatSpend({
  session,
  label,
  staged,
}: {
  session: string;
  /** The price as the meter shows it. */
  label: string;
  /** Whether the chat is on a combo: stages are then the first view. */
  staged: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [by, setBy] = useState<Cut>(staged ? "stage" : "model");
  const [report, setReport] = useState<UsageReport | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    let stale = false;
    setReport(null);
    setError(null);
    usageReport(by, session)
      .then((r) => !stale && setReport(r))
      .catch((e) => !stale && setError(`Couldn't read this chat's spend: ${String(e)}`));
    return () => {
      stale = true;
    };
  }, [open, by, session]);

  return (
    <>
      <button
        type="button"
        className="token-meter-cost token-meter-cost-btn"
        title="Estimated cost for this chat, subagents included. Click to see where it went."
        onClick={() => {
          setBy(staged ? "stage" : "model");
          setOpen(true);
        }}
      >
        {label}
      </button>
      {open && (
        <Modal title="What this chat cost" onClose={() => setOpen(false)} wide>
          <div className="chat-spend-cuts" role="tablist" aria-label="Group spend by">
            {CUTS.map((cut) => (
              <Button
                key={cut.by}
                size="sm"
                variant={cut.by === by ? "primary" : "ghost"}
                role="tab"
                aria-selected={cut.by === by}
                onClick={() => setBy(cut.by)}
              >
                {cut.label}
              </Button>
            ))}
          </div>
          {error ? (
            <p className="combo-problems" role="alert">
              {error}
            </p>
          ) : report ? (
            <>
              <SpendBars report={report} />
              <SpendTable report={report} caption={`This chat's spend by ${by}`} />
            </>
          ) : (
            <Spinner />
          )}
          <p className="stage-spend-note">
            Each call is priced at the rate in force when it ran. The same figures are in the
            terminal: <code>oxen-harness usage --session {session} --by {by}</code>, and{" "}
            <code>usage explain {session}</code> lists every call.
          </p>
        </Modal>
      )}
    </>
  );
}
