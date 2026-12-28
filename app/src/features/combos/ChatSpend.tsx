import { useEffect, useState } from "react";
import { Modal, Spinner } from "../../components/ui";
import { usageReport } from "../../lib/ipc";
import type { UsageReport } from "../../lib/types";
import { SpendReport } from "./SpendReport";
import "./combos.css";

/** The ways a chat's spend can be cut, in the order the tabs show them. */
const CUTS = [
  { by: "stage", label: "Stage" },
  { by: "model", label: "Model" },
  { by: "kind", label: "Kind" },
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
    // The last cut stays up while the next one loads, so switching doesn't flash.
    let stale = false;
    setError(null);
    usageReport(by, session)
      .then((r) => !stale && setReport(r))
      .catch((e) => !stale && setError(`Couldn't read this chat's spend: ${String(e)}`));
    return () => {
      stale = true;
    };
  }, [open, by, session]);

  const cuts = (
    <div className="chat-spend-cuts" role="tablist" aria-label="Group spend by">
      {CUTS.map((cut) => (
        <button key={cut.by} type="button" role="tab" aria-selected={cut.by === by} onClick={() => setBy(cut.by)}>
          {cut.label}
        </button>
      ))}
    </div>
  );

  return (
    <>
      <button
        type="button"
        className="token-meter-cost token-meter-cost-btn"
        title="Estimated cost for this chat, subagents included. Click to see where it went."
        onClick={() => {
          setBy(staged ? "stage" : "model");
          setReport(null);
          setOpen(true);
        }}
      >
        {label}
      </button>
      {open && (
        <Modal title="What this chat cost" onClose={() => setOpen(false)} wide>
          {error ? (
            <>
              {cuts}
              <p className="combo-problems" role="alert">
                {error}
              </p>
            </>
          ) : report ? (
            <SpendReport report={report} caption={`This chat's spend by ${by}`} cuts={cuts}>
              <p className="stage-spend-note">
                Priced at the rate in force when each call ran. In the terminal:{" "}
                <code>oxen-harness usage explain {session}</code>
              </p>
            </SpendReport>
          ) : (
            <Spinner />
          )}
        </Modal>
      )}
    </>
  );
}
