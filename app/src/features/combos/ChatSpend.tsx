import { useEffect, useState } from "react";
import { Modal, Spinner } from "../../components/ui";
import { usageReport } from "../../lib/ipc";
import type { UsageReport } from "../../lib/types";
import { SpendReport } from "./SpendReport";
import "./combos.css";

/** The meter's price, as a button that opens where the money went: this
 *  chat's spend (subagents included) by combo stage, or by model in a chat
 *  with no combo. */
export function ChatSpend({
  session,
  label,
  staged,
}: {
  session: string;
  /** The price as the meter shows it. */
  label: string;
  /** Whether the chat is on a combo: spend is then cut by stage. */
  staged: boolean;
}) {
  const [open, setOpen] = useState(false);
  const by = staged ? "stage" : "model";
  const [report, setReport] = useState<UsageReport | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    let stale = false;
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
          setReport(null);
          setOpen(true);
        }}
      >
        {label}
      </button>
      {open && (
        <Modal title="What this chat cost" onClose={() => setOpen(false)} wide>
          {error ? (
            <p className="combo-problems" role="alert">
              {error}
            </p>
          ) : report ? (
            <SpendReport report={report} caption={`This chat's spend by ${by}`}>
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
