import { useEffect, useReducer, useRef, useState } from "react";
import { Button } from "../../components/ui";
import { ChevronDown, Cloud, Cpu, Download, Loader } from "lucide-react";
import { Menu, MenuHead, MenuItem, MenuSep, useMenuState } from "../../components/ui/Menu";
import { installedLocalModels, searchOxenModels } from "../../lib/ipc";
import { catalogById } from "../../lib/rates";
import type { RateParts } from "../../lib/rates";
import { useStore } from "../../lib/store";
import type { ModelRef, StartupModelChoice } from "../../lib/types";

/** A compact model dropdown. In the chat composer it switches the active
 *  session; with `onStartupChoice` it only stages a model for a future chat. */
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
  const [query, setQuery] = useState("");
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const priced = [...catalog.values()].some(Boolean);

  // Friendly label for the active model: its catalog name, else the raw id (a
  // local model, or a custom not yet in the catalog).
  // `||`, not `??`: a mid-turn session the backend couldn't read reports its
  // model as "" — that must still read as a button, not a blank.
  const current = cloudModels.find((m) => m.id === model);
  const label = startupChoice?.label || current?.name || model || "Model";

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
  }, [open, loadCloudModels]);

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

  async function pickCloud(id: string, name: string) {
    setOpen(false);
    if (id === model) return;
    if (onStartupChoice) {
      onStartupChoice({ id, label: name, local: false });
      return;
    }
    await swap(() => changeModel(id));
  }

  async function pickLocal(local: ModelRef) {
    setOpen(false);
    if (local.id === model) return;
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
  // The unit legend sits on whichever priced section comes first.
  const cloudHead = shownCloud.length > 0 || !needle;
  const nothingFound = !!needle && !shownCloud.length && !shownLocal.length;

  // Enter takes the top result.
  function onSearchKey(e: React.KeyboardEvent<HTMLInputElement>) {
    if (e.key !== "Enter") return;
    e.preventDefault();
    if (shownCloud[0]) pickCloud(shownCloud[0].id, shownCloud[0].name);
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
                : "Switch model"
        }
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        {switching ? (
          <Loader size={13} className="picker-spin" />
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
          {/* Only the model list scrolls — the setup actions below stay pinned
              so they're never pushed off-screen by a long catalog. */}
          <input
            ref={searchRef}
            autoFocus
            className="picker-search"
            type="search"
            placeholder="Search models…"
            aria-label="Search models"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={onSearchKey}
          />
          <div className="picker-scroll">
            {cloudHead && (
              <MenuHead aside={priced && "$ per 1M tokens"}>Cloud models</MenuHead>
            )}
            {cloudModels.length === 0 && (
              <MenuItem
                manage
                name="None yet — add one by id…"
                onSelect={() => {
                  setOpen(false);
                  openSettings("cloud-models");
                }}
              />
            )}
            {shownCloud.map((m) => {
              const rate = catalog.get(m.id);
              // An id the endpoint no longer lists (a retired release,
              // say) can't be priced — and probably won't answer either.
              const unlisted = catalog.size > 0 && !catalog.has(m.id);
              return (
                <MenuItem
                  key={m.id}
                  active={m.id === model}
                  name={m.name}
                  title={m.id}
                  hint={
                    rate ? (
                      <ModelRate rate={rate} />
                    ) : unlisted ? (
                      <span className="menu-rate-note">not in catalog</span>
                    ) : undefined
                  }
                  onSelect={() => pickCloud(m.id, m.name)}
                />
              );
            })}

            {shownLocal.length > 0 && (
              <>
                <MenuHead>Local models</MenuHead>
                {shownLocal.map((m) => (
                  <MenuItem
                    key={m.id}
                    active={m.id === model}
                    icon={<Cpu size={13} className="menu-icon" />}
                    name={m.display}
                    hint={<span className="menu-rate-note">free</span>}
                    onSelect={() => pickLocal(m)}
                  />
                ))}
              </>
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
            checkSlot={<Download size={15} className="menu-check" />}
            name="Set up a local model…"
            onSelect={() => {
              setOpen(false);
              openSettings("local-models");
            }}
          />
          <MenuItem
            manage
            checkSlot={<Cloud size={15} className="menu-check" />}
            name="Manage cloud models…"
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
