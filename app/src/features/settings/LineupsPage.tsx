import { useEffect, useState } from "react";
import { Layers, Pencil, Plus, Trash2 } from "lucide-react";
import { Button, IconButton } from "../../components/ui";
import { usageReport } from "../../lib/ipc";
import { lineupSummary } from "../../lib/lineups";
import { useStore } from "../../lib/store";
import type { LineupEntry, UsageReport } from "../../lib/types";
import { LineupBuilder } from "../lineups/LineupBuilder";
import { SpendTable } from "../lineups/SpendTable";
import "../lineups/lineups.css";

/** Settings → Lineups: the saved lineups (make, edit, delete, or put the
 *  open chat on one) and what they have cost, by lineup and by stage, so a
 *  lineup's saving is a number you can check. */
export function LineupsPage() {
  const session = useStore((s) => s.session?.session_id);
  const current = useStore((s) => s.session?.lineup?.name);
  const lineups = useStore((s) => s.lineups);
  const lineupsError = useStore((s) => s.lineupsError);
  const loadLineups = useStore((s) => s.loadLineups);
  const removeLineup = useStore((s) => s.removeLineup);
  const changeLineup = useStore((s) => s.changeLineup);

  // `null` = closed, `"new"` = a blank builder, otherwise the lineup to edit.
  const [editing, setEditing] = useState<LineupEntry | "new" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [byLineup, setByLineup] = useState<UsageReport | null>(null);
  const [byStage, setByStage] = useState<UsageReport | null>(null);

  useEffect(() => {
    void loadLineups();
    // The reports are a convenience here: a ledger that can't be read just
    // leaves the tables out, and Settings → Usage still shows spend.
    usageReport("lineup")
      .then(setByLineup)
      .catch(() => setByLineup(null));
    usageReport("stage")
      .then(setByStage)
      .catch(() => setByStage(null));
  }, [loadLineups]);

  async function run(what: string, action: () => Promise<void>) {
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(`Couldn't ${what}: ${String(e)}`);
    }
  }

  // Calls outside any lineup are the empty key: only show a table once some
  // lineup has actually run.
  const ranOne = (report: UsageReport | null) => !!report?.rows.some((row) => row.key !== "");

  return (
    <div className="settings-page">
      <section className="settings-section">
        <div className="settings-label">Lineups</div>
        <p className="hint">
          A lineup puts a different model on each stage of the work: one to <strong>plan</strong>,
          one to <strong>implement</strong>, one to <strong>review</strong>, one to{" "}
          <strong>verify</strong> the review's findings and one to <strong>fix</strong> them. Pay
          for a strong model where its judgement matters and a fast, cheap one everywhere else.
          Pick a lineup from the model picker in any chat, or with <code>/lineup</code> in the
          terminal.
        </p>
        {error && <span className="save-status err">{error}</span>}
        {lineupsError && (
          <span className="save-status err" role="alert">
            Lineups couldn't be read: {lineupsError}
          </span>
        )}

        {!session ? (
          <p className="hint">Open a chat to see the lineups for its project.</p>
        ) : (
          <>
            <ul className="lineup-list">
              {lineups.map((l) => (
                <li className="lineup-row" key={`${l.scope}:${l.name}`}>
                  <Layers size={15} aria-hidden="true" />
                  <div className="lineup-row-what">
                    <span className="lineup-row-name">
                      {l.name}
                      {l.scope === "project" && <small> · saved with this project</small>}
                      {l.auto && <small> · runs without stopping</small>}
                      {l.max_usd != null && <small> · stops at ${l.max_usd.toFixed(2)}</small>}
                    </span>
                    <span className="lineup-row-summary">{lineupSummary(l)}</span>
                  </div>
                  {current === l.name ? (
                    <span className="lineup-row-current">this chat</span>
                  ) : (
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => run(`use ${l.name}`, () => changeLineup(l.name))}
                    >
                      Use in this chat
                    </Button>
                  )}
                  <IconButton size="sm" aria-label={`Edit ${l.name}`} onClick={() => setEditing(l)}>
                    <Pencil size={14} />
                  </IconButton>
                  <IconButton
                    size="sm"
                    aria-label={`Delete ${l.name}`}
                    onClick={() => run(`delete ${l.name}`, () => removeLineup(l.name, l.scope))}
                  >
                    <Trash2 size={14} />
                  </IconButton>
                </li>
              ))}
            </ul>
            {lineups.length === 0 && (
              <p className="hint">
                None yet. A good first one: your strongest model to plan and review, a fast one to
                implement.
              </p>
            )}
            <div>
              <Button variant="primary" onClick={() => setEditing("new")}>
                <Plus size={15} /> New lineup
              </Button>
            </div>
          </>
        )}
      </section>

      {ranOne(byLineup) && byLineup && (
        <section className="settings-section">
          <div className="settings-label">Spend by lineup</div>
          <p className="hint">
            Every model call is recorded with the lineup and stage that made it, at the price in
            force when it ran. Subagents count toward the chat that started them.
          </p>
          <SpendTable report={byLineup} caption="Spend by lineup" />
        </section>
      )}
      {ranOne(byStage) && byStage && (
        <section className="settings-section">
          <div className="settings-label">Spend by stage</div>
          <SpendTable report={byStage} caption="Spend by stage" />
        </section>
      )}

      {editing && (
        <LineupBuilder
          editing={editing === "new" ? undefined : editing}
          useIt={editing === "new" && !!session}
          onClose={() => setEditing(null)}
        />
      )}
    </div>
  );
}
