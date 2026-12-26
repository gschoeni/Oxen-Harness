import { useEffect, useMemo, useState } from "react";
import { Button, Modal } from "../../components/ui";
import { Select } from "../../components/ui/Select";
import type { SelectOption } from "../../components/ui/Select";
import { installedLocalModels, searchOxenModels } from "../../lib/ipc";
import {
  STAGE_BLURB,
  STAGE_PARENT,
  blankLineup,
  lineupProblems,
  ownModel,
  stageModel,
  stageName,
  withStageModel,
} from "../../lib/lineups";
import { ratesById } from "../../lib/rates";
import { useStore } from "../../lib/store";
import { LINEUP_STAGES } from "../../lib/types";
import type { Lineup, LineupEntry, LineupStage, ModelRef } from "../../lib/types";
import "./lineups.css";

/** The option that leaves a stage with no model of its own. */
const INHERIT = "";

/** Build or edit a lineup: a name, then one model per stage. Every stage but
 *  the ones you set inherits (plan, review and fix from implement, verify
 *  from review, implement from the chat), so the smallest useful lineup is
 *  a name and one pick. Saving puts the chat in view on it unless `useIt`
 *  is off (editing from Settings). */
export function LineupBuilder({
  editing,
  useIt = true,
  onClose,
}: {
  /** The saved lineup being edited; absent when making a new one. */
  editing?: LineupEntry;
  useIt?: boolean;
  onClose: () => void;
}) {
  const chatModel = useStore((s) => s.session?.lineup ? null : s.session?.model) ?? "the chat's model";
  const cloudModels = useStore((s) => s.cloudModels);
  const loadCloudModels = useStore((s) => s.loadCloudModels);
  const lineups = useStore((s) => s.lineups);
  const saveLineup = useStore((s) => s.saveLineup);

  const [lineup, setLineup] = useState<Lineup>(() => editing ?? blankLineup());
  const [scope, setScope] = useState<"user" | "project">(editing?.scope ?? "user");
  const [localModels, setLocalModels] = useState<ModelRef[]>([]);
  const [rates, setRates] = useState<Map<string, string>>(new Map());
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Problems show once the user has tried to save, not while they type.
  const [tried, setTried] = useState(false);

  useEffect(() => {
    void loadCloudModels();
    installedLocalModels()
      .then((v) => setLocalModels(v.models))
      .catch(() => setLocalModels([]));
    // No catalog just means no price tags.
    searchOxenModels("")
      .then((listing) => setRates(ratesById(listing)))
      .catch(() => {});
  }, [loadCloudModels]);

  const models: SelectOption[] = useMemo(
    () => [
      ...cloudModels.map((m) => ({
        value: m.id,
        label: m.name || m.id,
        description: m.name && m.name !== m.id ? m.id : undefined,
        hint: rates.get(m.id),
      })),
      ...localModels.map((m) => ({ value: m.id, label: m.display, description: "runs on this machine", hint: "free" })),
    ],
    [cloudModels, localModels, rates],
  );

  // A model the lineup already names stays selectable even when it has left
  // the saved list, so opening an old lineup never blanks a stage.
  const optionsFor = (stage: LineupStage): SelectOption[] => {
    const parent = STAGE_PARENT[stage];
    const inherited = parent ? stageModel(lineup, parent, chatModel) : chatModel;
    const own = ownModel(lineup, stage);
    const missing = own && !models.some((m) => m.value === own) ? [{ value: own, label: own }] : [];
    return [
      {
        value: INHERIT,
        label: parent ? `Same as ${parent}` : "The chat's model",
        description: inherited,
      },
      ...missing,
      ...models,
    ];
  };

  const taken = lineups.filter((l) => l.name !== editing?.name).map((l) => l.name);
  const problems = lineupProblems(lineup, taken);

  async function save() {
    setTried(true);
    if (problems.length) return;
    setSaving(true);
    setError(null);
    try {
      await saveLineup({ ...lineup, name: lineup.name.trim() }, scope, useIt);
      onClose();
    } catch (e) {
      setError(`Couldn't save the lineup: ${String(e)}`);
    } finally {
      setSaving(false);
    }
  }

  return (
    <Modal title={editing ? `Edit ${editing.name}` : "New lineup"} onClose={onClose} wide>
      <form
        className="lineup-builder"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <p className="lineup-lede">
          A lineup puts a different model on each stage of the work, so the expensive one is only
          paid where it matters. Pick as few or as many as you like.
        </p>
        <label className="field">
          <span className="field-name">Name</span>
          <input
            className="field-input"
            autoFocus
            value={lineup.name}
            placeholder="frugal"
            maxLength={40}
            disabled={!!editing}
            onChange={(e) => setLineup({ ...lineup, name: e.target.value })}
          />
        </label>

        <div className="lineup-stages" role="group" aria-label="Stage models">
          {LINEUP_STAGES.map((stage) => (
            <div className="lineup-stage" key={stage}>
              <div className="lineup-stage-what">
                <span className="lineup-stage-name">{stageName(stage)}</span>
                <span className="lineup-stage-blurb">{STAGE_BLURB[stage]}</span>
              </div>
              <Select
                label={`${stageName(stage)} model`}
                value={ownModel(lineup, stage) ?? INHERIT}
                options={optionsFor(stage)}
                onValueChange={(value) => setLineup(withStageModel(lineup, stage, value || null))}
                searchable
                className="lineup-stage-select"
              />
            </div>
          ))}
        </div>

        <div className="lineup-options">
          <label className="lineup-check">
            <input
              type="checkbox"
              checked={!!lineup.auto}
              onChange={(e) => setLineup({ ...lineup, auto: e.target.checked })}
            />
            <span>
              <b>Run without stopping</b>
              <small>
                Approve the plan, review the changes and fix what the review confirms, all without
                asking.
              </small>
            </span>
          </label>
          {lineup.auto && (
            <label className="field lineup-cap">
              <span className="field-name">Stop at ($)</span>
              <input
                className="field-input"
                type="number"
                min="0"
                step="0.5"
                placeholder="no cap"
                value={lineup.max_usd ?? ""}
                onChange={(e) =>
                  setLineup({ ...lineup, max_usd: e.target.value === "" ? null : Number(e.target.value) })
                }
              />
            </label>
          )}
          <label className="lineup-check">
            <input
              type="checkbox"
              checked={scope === "project"}
              disabled={!!editing}
              onChange={(e) => setScope(e.target.checked ? "project" : "user")}
            />
            <span>
              <b>Save with this project</b>
              <small>Keeps it in the repository, so everyone working here gets it.</small>
            </span>
          </label>
        </div>

        {tried && problems.length > 0 && (
          <ul className="lineup-problems" role="alert">
            {problems.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        )}
        {error && (
          <p className="lineup-problems" role="alert">
            {error}
          </p>
        )}

        <div className="lineup-actions">
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={saving}>
            {saving ? "Saving…" : useIt ? "Save and use" : "Save"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
