import { useEffect, useReducer, useRef, useState } from "react";
import { Button } from "../../components/ui";
import { ChevronDown, Cloud, Cpu, Layers, Loader, Settings2 } from "lucide-react";
import { Menu, MenuHead, MenuItem, MenuSep, useMenuState } from "../../components/ui/Menu";
import { installedLocalModels, searchOxenModels } from "../../lib/ipc";
import { comboSummary, ownStages, stageName, stepLabel } from "../../lib/combos";
import { catalogById } from "../../lib/rates";
import type { RateParts } from "../../lib/rates";
import { useStore } from "../../lib/store";
import { useModelName } from "../../lib/useModelName";
import type { Combo, ModelRef, StartupModelChoice } from "../../lib/types";

/** A compact model dropdown. In the chat composer it switches the active
 *  session; with `onStartupChoice` it only stages a model for a future chat.
 *
 *  In a chat it also lists model combos (a model for each stage of the work)
 *  above the models, so putting a chat on one is the same gesture as
 *  picking a model. Picking a model leaves the combo. Everything else (making
 *  combos, setting up models) is behind "Manage models…". */
export function ModelPicker({
  disabled,
  startupChoice,
  onStartupChoice,
}: {
  disabled: boolean;
  startupChoice?: StartupModelChoice | null;
  onStartupChoice?: (choice: StartupModelChoice) => void;
}) {
  const sessionModel = useStore((s) => s.session?.model);
  // A chat on a combo shows the combo, not whichever stage's model it is on.
  const combo = useStore((s) => (onStartupChoice ? null : (s.session?.combo ?? null)));
  const combos = useStore((s) => s.combos);
  const combosError = useStore((s) => (onStartupChoice ? null : s.combosError));
  const loadCombos = useStore((s) => s.loadCombos);
  const changeCombo = useStore((s) => s.changeCombo);
  const model = startupChoice?.id ?? sessionModel;
  const cloudModels = useStore((s) => s.cloudModels);
  const loadCloudModels = useStore((s) => s.loadCloudModels);
  const changeModel = useStore((s) => s.changeModel);
  const changeLocalModel = useStore((s) => s.changeLocalModel);
  const openSettings = useStore((s) => s.openSettings);
  const ingestNotice = useStore((s) => s.ingestNotice);
  // Live phase while a local model's server is starting (null when idle).
  const localSwitch = useStore((s) => s.localSwitch);

  const { open, setOpen, ref } = useMenuState();
  const [busy, setBusy] = useState(false);
  const [localModels, setLocalModels] = useState<ModelRef[]>([]);
  // The endpoint's catalog, keyed by model id: its per-million price, or null
  // for a listed model the catalog doesn't price by token. Kept across opens
  // so rows show a (possibly stale) rate instantly while a refresh is in
  // flight; a failed fetch just means no tags. Empty until the first fetch.
  const [catalog, setCatalog] = useState<Map<string, RateParts | null>>(new Map());

  // Tick once a second so the local-switch elapsed counter advances in place.
  const [, tick] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (!localSwitch) return;
    const t = setInterval(tick, 500);
    return () => clearInterval(t);
  }, [localSwitch]);

  // Who makes each catalog model, so a search for "anthropic" finds Claude.
  const [developers, setDevelopers] = useState<Map<string, string>>(new Map());
  const [details, setDetails] = useState(false);
  const [query, setQuery] = useState("");
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const priced = [...catalog.values()].some(Boolean);

  // Friendly label for the active model: its catalog name, else the raw id (a
  // local model, or a custom not yet in the catalog).
  // `||`, not `??`: a mid-turn session the backend couldn't read reports its
  // model as "" — that must still read as a button, not a blank.
  const current = cloudModels.find((m) => m.id === model);
  const label = combo?.name || startupChoice?.label || current?.name || model || "Model";

  // What the button reads while working: a phased message for a local-model
  // start (its server takes a moment — and several seconds on a cold first run),
  // or a plain "Switching…" for an in-place cloud swap.
  const choosingStartupModel = !!onStartupChoice;
  const switching = choosingStartupModel ? busy : busy || !!localSwitch;
  const elapsed = localSwitch ? Math.max(0, Math.round((Date.now() - localSwitch.startedAt) / 1000)) : 0;
  const statusLabel = !choosingStartupModel && localSwitch
    ? `${
        localSwitch.phase === "loading"
          ? "Loading model"
          : localSwitch.phase === "ready"
            ? "Finishing"
            : "Starting runtime"
      } · ${elapsed}s`
    : busy
      ? "Switching…"
      : label;
  // A cold first run compiles GPU kernels (one-time) — explain a long first wait.
  const firstRunHint = localSwitch?.phase === "starting" && elapsed >= 4;

  // Show the last known models at once when the menu opens, then again once
  // the endpoint's catalog has landed: that fetch is what updates the list.
  useEffect(() => {
    if (!open) return;
    setQuery("");
    setRefreshError(null);
    loadCloudModels();
    if (!onStartupChoice) void loadCombos();
    installedLocalModels()
      .then((v) => setLocalModels(v.models))
      .catch(() => setLocalModels([]));
    searchOxenModels("")
      .then((listing) => {
        setCatalog(catalogById(listing));
        setDevelopers(new Map(listing.map((h) => [h.id, h.developer])));
        return loadCloudModels();
      })
      .catch((err) => setRefreshError(String(err)));
  }, [open, loadCloudModels, loadCombos, onStartupChoice]);

  // Run a swap for the chat in view. A refusal (the chat is mid-turn, another
  // chat is using the one local server) lands in that chat as a notice rather
  // than vanishing: the button would otherwise just snap back, unexplained.
  async function swap(run: () => Promise<void>) {
    const session = useStore.getState().session?.session_id;
    setBusy(true);
    try {
      await run();
    } catch (err) {
      if (session) {
        ingestNotice({ session, kind: "model_switch", text: `Couldn't switch models: ${String(err)}` });
      }
    } finally {
      setBusy(false);
    }
  }

  async function pickCombo(name: string) {
    setOpen(false);
    if (name === combo?.name) return;
    await swap(() => changeCombo(name));
  }

  async function pickCloud(id: string, name: string) {
    setOpen(false);
    // On a combo even the current stage's model is a change: it leaves the
    // combo for that one model.
    if (id === model && !combo) return;
    if (onStartupChoice) {
      onStartupChoice({ id, label: name, local: false });
      return;
    }
    await swap(() => changeModel(id));
  }

  async function pickLocal(local: ModelRef) {
    setOpen(false);
    if (local.id === model && !combo) return;
    if (onStartupChoice) {
      onStartupChoice({ id: local.id, label: local.display, local: true });
      return;
    }
    await swap(() => changeLocalModel(local.id));
  }

  const needle = query.trim().toLowerCase();
  const matches = (...fields: string[]) =>
    !needle || fields.some((f) => f.toLowerCase().includes(needle));
  // The active model leads each list. Cloud models keep the catalog's order
  // (newest release first); local ones run alphabetically by name.
  const shownCloud = cloudModels
    .filter((m) => matches(m.id, m.name, developers.get(m.id) ?? ""))
    .sort((a, b) => Number(b.id === model) - Number(a.id === model));
  const shownLocal = localModels
    .filter((m) => matches(m.id, m.display))
    .sort(
      (a, b) =>
        Number(b.id === model) - Number(a.id === model) ||
        a.display.localeCompare(b.display, undefined, { sensitivity: "base", numeric: true }),
    );
  const modelName = useModelName(localModels);
  const shownCombos = onStartupChoice
    ? []
    : combos.filter((l) => matches(l.name, comboSummary(l), comboSummary(l, modelName)));
  // On a combo no single model is "the" model: the combo row is the tick.
  const activeModel = combo ? undefined : model;
  // What a model costs, as every row that names one shows it. An id the
  // endpoint no longer lists (a retired release, say) can't be priced — and
  // probably won't answer either.
  const price = (id: string) => {
    if (localModels.some((m) => m.id === id)) return <span className="menu-rate-note">free</span>;
    const rate = catalog.get(id);
    if (rate) return <ModelRate rate={rate} />;
    if (catalog.size > 0 && !catalog.has(id))
      return <span className="menu-rate-note">not in catalog</span>;
    return undefined;
  };
  // A filtered list may have only combos, with no cloud heading for the unit.
  const unit = priced && "$ per 1M tokens";
  const cloudHead = shownCloud.length > 0 || !needle;
  const nothingFound =
    !!needle && !shownCombos.length && !shownCloud.length && !shownLocal.length;

  // Enter takes the top result.
  function onSearchKey(e: React.KeyboardEvent<HTMLInputElement>) {
    if (e.key !== "Enter") return;
    e.preventDefault();
    if (needle && shownCombos[0]) pickCombo(shownCombos[0].name);
    else if (shownCloud[0]) pickCloud(shownCloud[0].id, shownCloud[0].name);
    else if (shownLocal[0]) pickLocal(shownLocal[0]);
  }

  return (
    <div className="picker" ref={ref}>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className="picker-btn"
        onClick={() => setOpen((o) => !o)}
        disabled={disabled || switching}
        title={
          disabled
            ? "Finish the current turn to switch models"
            : !choosingStartupModel && localSwitch
              ? "Starting the local model…"
              : choosingStartupModel
                ? "Choose the starting model"
                : combo
                  ? `${combo.name} combo: ${combo.stage} stage on ${model}`
                  : "Switch model or combo"
        }
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        {switching ? (
          <Loader size={13} className="picker-spin" />
        ) : combo ? (
          <Layers size={13} />
        ) : (
          <Cloud size={13} />
        )}
        <span className="picker-label">{statusLabel}</span>
        {!switching && <ChevronDown size={13} className="picker-caret" />}
      </Button>

      {!choosingStartupModel && localSwitch && (
        <span className="model-switch-inline">
          <span className="model-switch-bar">
            <span />
          </span>
          {firstRunHint && (
            <span className="model-switch-hint">first run · one-time</span>
          )}
        </span>
      )}

      {open && (
        <Menu className="picker-menu">
          {/* Only the model list scrolls — "Manage models…" below stays pinned
              so it's never pushed off-screen by a long catalog. */}
          <input
            ref={searchRef}
            autoFocus
            className="picker-search"
            type="search"
            placeholder={choosingStartupModel ? "Search models…" : "Search models and combos…"}
            aria-label="Search models"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={onSearchKey}
          />
          <div className="picker-scroll">
            {shownCombos.length > 0 && (
              <>
                <MenuHead
                  aside={
                    <button
                      type="button"
                      className="combo-details"
                      aria-expanded={details}
                      onClick={() => setDetails(!details)}
                    >
                      {details ? "Hide details" : "Show details"}
                    </button>
                  }
                >
                  Model combos
                </MenuHead>
                {details && unit && !cloudHead && <MenuHead aside={unit}>Stage rates</MenuHead>}
                {shownCombos.map((l) => (
                  <MenuItem
                    key={`${l.scope}:${l.name}`}
                    active={l.name === combo?.name}
                    className={details ? "combo-option" : "combo-summary"}
                    name={<>{l.name}{l.auto && <small>Auto</small>}</>}
                    hint={!details ? stepLabel(l) : undefined}
                    description={details && (
                      <ComboStages
                        combo={l}
                        current={l.name === combo?.name ? combo.stage : undefined}
                        modelName={modelName}
                        price={price}
                      />
                    )}
                    title={l.scope === "project" ? "Saved with this project" : undefined}
                    onSelect={() => pickCombo(l.name)}
                  />
                ))}
              </>
            )}
            {cloudHead && (
              <MenuHead aside={unit}>Cloud models</MenuHead>
            )}
            {cloudModels.length === 0 && (
              <div className="menu-empty">None yet. They appear once the catalog loads.</div>
            )}
            {shownCloud.map((m) => (
              <MenuItem
                key={m.id}
                active={m.id === activeModel}
                name={m.name}
                title={m.id}
                hint={price(m.id)}
                onSelect={() => pickCloud(m.id, m.name)}
              />
            ))}

            {shownLocal.length > 0 && (
              <>
                <MenuHead>Local models</MenuHead>
                {shownLocal.map((m) => (
                  <MenuItem
                    key={m.id}
                    active={m.id === activeModel}
                    icon={<Cpu size={13} className="menu-icon" />}
                    name={m.display}
                    hint={price(m.id)}
                    onSelect={() => pickLocal(m)}
                  />
                ))}
              </>
            )}

            {combosError && (
              <div className="menu-empty menu-error" role="alert">
                Model combos couldn't be read: {combosError}
              </div>
            )}
            {nothingFound && <div className="menu-empty">No models match “{query.trim()}”.</div>}
            {refreshError && (
              <div className="menu-empty menu-error" role="alert">
                Couldn't check for new models: {refreshError}
              </div>
            )}
          </div>

          <MenuSep />
          <MenuItem
            manage
            checkSlot={<Settings2 size={15} className="menu-check" />}
            name="Manage models…"
            title="Add, remove and set up cloud models, local models and model combos"
            onSelect={() => {
              setOpen(false);
              openSettings("cloud-models");
            }}
          />
        </Menu>
      )}
    </div>
  );
}

/** A combo's stages as a small table: stage, model, price. The prices share
 *  the model rows' columns, so a combo compares with a single model at a
 *  glance. `current` marks the stage the chat is in. */
function ComboStages({
  combo,
  current,
  modelName,
  price,
}: {
  combo: Combo;
  current?: string;
  modelName: (id: string) => string;
  price: (id: string) => React.ReactNode;
}) {
  const stages = ownStages(combo);
  if (!stages.length) return <>{comboSummary(combo)}</>;
  return (
    <>
      {stages.map(({ stage, model }) => (
        <span className={`combo-option-stage ${stage === current ? "now" : ""}`} key={stage}>
          <span className="combo-option-label">{stageName(stage)}</span>
          <span className="combo-option-model" title={model}>
            {modelName(model)}
          </span>
          {price(model)}
        </span>
      ))}
    </>
  );
}

/** A model's price beside its name: two right-aligned columns (in, out) so
 *  the figures line up down the list and the eye compares them as a table.
 *  The unit is on the section head, not here. */
export function ModelRate({ rate }: { rate: RateParts }) {
  const label = [rate.input && `${rate.input} in`, rate.output && `${rate.output} out`]
    .filter(Boolean)
    .join(", ");
  return (
    <span className="menu-rate" role="img" aria-label={`${label} per million tokens`}>
      <span className="menu-rate-cell">
        {rate.input && (
          <>
            <b>{rate.input}</b>
            <small>in</small>
          </>
        )}
      </span>
      <span className="menu-rate-cell">
        {rate.output && (
          <>
            <b>{rate.output}</b>
            <small>out</small>
          </>
        )}
      </span>
    </span>
  );
}
