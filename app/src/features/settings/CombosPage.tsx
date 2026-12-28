import { useEffect, useState } from "react";
import { Layers, Pencil, Plus, Trash2 } from "lucide-react";
import { Button, IconButton } from "../../components/ui";
import { usageReport } from "../../lib/ipc";
import { comboSummary } from "../../lib/combos";
import { useStore } from "../../lib/store";
import { useModelName } from "../../lib/useModelName";
import type { ComboEntry, UsageReport } from "../../lib/types";
import { ComboBuilder } from "../combos/ComboBuilder";
import { SpendBars } from "../combos/SpendBars";
import { SpendTable } from "../combos/SpendTable";
import "../combos/combos.css";

/** Settings → Models → Model combos: the saved combos (make, edit, delete, or put the
 *  open chat on one) and what they have cost, by combo and by stage, so a
 *  combo's saving is a number you can check. */
export function CombosPage() {
  const session = useStore((s) => s.session?.session_id);
  const modelName = useModelName();
  const current = useStore((s) => s.session?.combo?.name);
  const combos = useStore((s) => s.combos);
  const combosError = useStore((s) => s.combosError);
  const loadCombos = useStore((s) => s.loadCombos);
  const removeCombo = useStore((s) => s.removeCombo);
  const changeCombo = useStore((s) => s.changeCombo);

  // `null` = closed, `"new"` = a blank builder, otherwise the combo to edit.
  const [editing, setEditing] = useState<ComboEntry | "new" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [byCombo, setByCombo] = useState<UsageReport | null>(null);
  const [byStage, setByStage] = useState<UsageReport | null>(null);

  useEffect(() => {
    void loadCombos();
    // The reports are a convenience here: a ledger that can't be read just
    // leaves the tables out, and Settings → Usage still shows spend.
    usageReport("combo")
      .then(setByCombo)
      .catch(() => setByCombo(null));
    usageReport("stage")
      .then(setByStage)
      .catch(() => setByStage(null));
  }, [loadCombos]);

  async function run(what: string, action: () => Promise<void>) {
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(`Couldn't ${what}: ${String(e)}`);
    }
  }

  // Calls outside any combo are the empty key: only show a table once some
  // combo has actually run.
  const ranOne = (report: UsageReport | null) => !!report?.rows.some((row) => row.key !== "");

  return (
    <div className="settings-page">
      <section className="settings-section">
        <div className="settings-label">Model combos</div>
        <p className="hint">
          A model combo puts a different model on each stage of the work: one to <strong>plan</strong>,
          one to <strong>implement</strong>, one to <strong>review</strong>, one to{" "}
          <strong>verify</strong> the review's findings and one to <strong>fix</strong> them. Pay
          for a strong model where its judgement matters and a fast, cheap one everywhere else.
          Pick a combo from the model picker in any chat, or with <code>/combo</code> in the
          terminal.
        </p>
        {error && <span className="save-status err">{error}</span>}
        {combosError && (
          <span className="save-status err" role="alert">
            Model combos couldn't be read: {combosError}
          </span>
        )}

        {!session ? (
          <p className="hint">Open a chat to see the combos for its project.</p>
        ) : (
          <>
            <ul className="combo-list">
              {combos.map((l) => (
                <li className="combo-row" key={`${l.scope}:${l.name}`}>
                  <Layers size={15} aria-hidden="true" />
                  <div className="combo-row-what">
                    <span className="combo-row-name">
                      {l.name}
                      {l.scope === "project" && <small> · saved with this project</small>}
                      {l.auto && <small> · runs without stopping</small>}
                      {l.max_usd != null && <small> · stops at ${l.max_usd.toFixed(2)}</small>}
                    </span>
                    <span className="combo-row-summary">{comboSummary(l, modelName)}</span>
                  </div>
                  {current === l.name ? (
                    <span className="combo-row-current">this chat</span>
                  ) : (
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => run(`use ${l.name}`, () => changeCombo(l.name))}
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
                    onClick={() => run(`delete ${l.name}`, () => removeCombo(l.name, l.scope))}
                  >
                    <Trash2 size={14} />
                  </IconButton>
                </li>
              ))}
            </ul>
            {combos.length === 0 && (
              <p className="hint">
                None yet. A good first one: your strongest model to plan and review, a fast one to
                implement.
              </p>
            )}
            <div>
              <Button variant="primary" onClick={() => setEditing("new")}>
                <Plus size={15} /> New model combo
              </Button>
            </div>
          </>
        )}
      </section>

      {ranOne(byCombo) && byCombo && (
        <section className="settings-section">
          <div className="settings-label">Spend by combo</div>
          <p className="hint">
            Every model call is recorded with the combo and stage that made it, at the price in
            force when it ran. Subagents count toward the chat that started them.
          </p>
          <SpendBars report={byCombo} />
          <SpendTable report={byCombo} caption="Spend by combo" />
        </section>
      )}
      {ranOne(byStage) && byStage && (
        <section className="settings-section">
          <div className="settings-label">Spend by stage</div>
          <SpendBars report={byStage} />
          <SpendTable report={byStage} caption="Spend by stage" />
        </section>
      )}

      {editing && (
        <ComboBuilder
          editing={editing === "new" ? undefined : editing}
          useIt={editing === "new" && !!session}
          onClose={() => setEditing(null)}
        />
      )}
    </div>
  );
}
