import {
  ArrowUpCircle,
  ArrowLeft,
  BookOpen,
  Boxes,
  Check,
  DollarSign,
  Eye,
  EyeOff,
  FolderOpen,
  Globe,
  GraduationCap,
  Images,
  Link2,
  Moon,
  Palette,
  Radar,
  ScrollText,
  SearchCode,
  ShieldCheck,
  Shrink,
  Sun,
  Wrench,
} from "lucide-react";
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { Button } from "../../components/ui";
import { advancedSettingsEnabled } from "../../lib/features";
import { getConnection, setConnection } from "../../lib/ipc";
import { useActiveProject, useStore } from "../../lib/store";
import type { SettingsPage } from "../../lib/types";
import { LocalSetup } from "../models/LocalSetup";
import { ThemesPanel } from "../themes/ThemesPanel";
import { ToolsPage } from "../tools/ToolsPage";
import { SkillsPage } from "../skills/SkillsPage";
import { RulesPage } from "../rules/RulesPage";
import { CloudModelsPage } from "./CloudModelsPage";
import { CodeReviewPage } from "./CodeReviewPage";
import { PermissionsPage } from "./PermissionsPage";
import { PreviewPage } from "./PreviewPage";
import { MediaPage } from "./MediaPage";
import { MODEL_PAGES, ModelsNav } from "./ModelsNav";
import { ProjectRepositorySection } from "./ProjectRepositorySection";
import { MemoriesPage } from "./MemoriesPage";
import { CompressionPage } from "./CompressionPage";
import { UsagePage } from "./UsagePage";
import { CombosPage } from "./CombosPage";
import { LogsPage } from "../logs/LogsPage";
import { UpdatesPage } from "../update/UpdatesPage";
import { useUpdate } from "../update/update";
import "./settings.css";

/** The settings sidebar entries, in display order. Each maps a page key to its
 *  icon, label, and a one-line description shown under the label in the rail.
 *  `group` starts a new labelled block — the pages are otherwise a flat
 *  list in which Tools, Skills, and Rules read as three unrelated settings
 *  rather than the three ways of teaching the agent something. "Models" is one
 *  entry for the three pages in `MODEL_PAGES`, which link to each other. */
const NAV: {
  page: SettingsPage;
  icon: ReactNode;
  label: string;
  blurb: string;
  group?: string;
}[] = [
  { page: "connection", icon: <Link2 size={18} />, label: "Connection", blurb: "Oxen endpoint & API keys", group: "The model" },
  { page: "cloud-models", icon: <Boxes size={18} />, label: "Models", blurb: "Cloud, local & combos" },
  { page: "tools", icon: <Wrench size={18} />, label: "Tools", blurb: "What it can do", group: "Teaching the agent" },
  { page: "skills", icon: <GraduationCap size={18} />, label: "Skills", blurb: "What it knows how to do" },
  { page: "memories", icon: <BookOpen size={18} />, label: "Memories", blurb: "Learning, saved notes & imports" },
  { page: "rules", icon: <Radar size={18} />, label: "Rules", blurb: "What it must not do" },
  { page: "permissions", icon: <ShieldCheck size={18} />, label: "Permissions", blurb: "When it asks you first", group: "How it works" },
  { page: "preview", icon: <Globe size={18} />, label: "Preview", blurb: "Live app preview & dev servers" },
  { page: "media", icon: <Images size={18} />, label: "Media", blurb: "Image & video generation, budgets" },
  { page: "code-review", icon: <SearchCode size={18} />, label: "Code review", blurb: "The find → verify → report pipeline" },
  { page: "compression", icon: <Shrink size={18} />, label: "Compression", blurb: "Shrink stale context on the wire" },
  { page: "usage", icon: <DollarSign size={18} />, label: "Usage", blurb: "Tokens & dollars spent per model", group: "This machine" },
  { page: "appearance", icon: <Palette size={18} />, label: "Appearance", blurb: "Theme & light/dark" },
  { page: "logs", icon: <ScrollText size={18} />, label: "Training data", blurb: "Curate chats & export for fine-tuning" },
  { page: "updates", icon: <ArrowUpCircle size={18} />, label: "Updates", blurb: "Version & new releases" },
];

const TITLE: Record<SettingsPage, string> = {
  connection: "Connection",
  "cloud-models": "Models",
  combos: "Models",
  "local-models": "Models",
  tools: "Tools",
  permissions: "Permissions",
  skills: "Skills",
  memories: "Memories",
  rules: "Rules",
  preview: "Preview",
  media: "Media",
  "code-review": "Code review",
  compression: "Compression",
  usage: "Usage",
  appearance: "Appearance",
  logs: "Training data",
  updates: "Updates",
};

/** Pages only shown with the `advanced_settings` release flag. The review
 *  pipeline itself still runs from the composer; only editing its step
 *  prompts is held back. */
const ADVANCED: SettingsPage[] = ["code-review"];

/** The full-screen settings surface: a left rail of subpages and a content pane.
 *  Replaces the old stacked settings modal — each concern (connection, models,
 *  tools, appearance, logs) now gets its own dedicated page. */
export function Settings() {
  const requested = useStore((s) => s.settingsPage);
  const nav = advancedSettingsEnabled() ? NAV : NAV.filter((item) => !ADVANCED.includes(item.page));
  // Anything that still asks for a held-back page lands on the first one.
  const railEntry = (p: SettingsPage) => (MODEL_PAGES.includes(p) ? "cloud-models" : p);
  const page = nav.some((item) => item.page === railEntry(requested)) ? requested : "connection";
  const setPage = useStore((s) => s.setSettingsPage);
  const updateStatus = useUpdate((s) => s.status);
  const close = useStore((s) => s.setSettingsOpen);
  const project = useActiveProject();

  // Esc closes the whole surface.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && close(false);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [close]);

  return (
    <div className="settings-overlay">
      <div className="settings-shell" role="dialog" aria-modal="true" aria-label="Settings">
        <aside className="settings-rail" data-tauri-drag-region>
          <button
            className="settings-back"
            onClick={() => close(false)}
            aria-label={project ? `Back to project: ${project.name}` : "Back to Projects"}
          >
            <ArrowLeft size={16} />
            <span>{project ? project.name : "Projects"}</span>
          </button>
          <div className="settings-rail-title">Settings</div>
          {/* The context anything project-scoped (e.g. project skills) applies
              to. Global settings live in ~/.oxen-harness regardless. */}
          <div
            className="settings-rail-project"
            title={project ? project.path : "Open a project to use project-scoped settings"}
          >
            <FolderOpen size={13} />
            <span className="settings-rail-project-name">
              {project ? project.name : "No project open"}
            </span>
          </div>
          <nav className="settings-rail-nav">
            {nav.map((item) => (
              <Fragment key={item.page}>
                {item.group && <div className="settings-rail-group">{item.group}</div>}
                <button
                  className={`settings-rail-item ${railEntry(page) === item.page ? "active" : ""}`}
                  onClick={() => setPage(item.page)}
                  aria-current={railEntry(page) === item.page}
                >
                  <span className="settings-rail-icon">{item.icon}</span>
                  <span className="settings-rail-text">
                    <span className="settings-rail-label">{item.label}</span>
                    <span className="settings-rail-blurb">
                      {item.page === "updates" && updateStatus
                        ? updateStatus.available
                          ? `v${updateStatus.latest} available`
                          : `v${updateStatus.current} · up to date`
                        : item.blurb}
                    </span>
                  </span>
                </button>
              </Fragment>
            ))}
          </nav>
        </aside>

        <section className="settings-main">
          <header className="settings-main-header" data-tauri-drag-region>
            <h2 className="settings-main-title">{TITLE[page]}</h2>
          </header>
          <div className="settings-main-body">
            {MODEL_PAGES.includes(page) && <ModelsNav current={page} />}
            {page === "connection" && <ConnectionSettings />}
            {page === "cloud-models" && <CloudModelsPage />}
            {page === "combos" && <CombosPage />}
            {page === "local-models" && <LocalSetup />}
            {page === "tools" && <ToolsPage />}
            {page === "permissions" && <PermissionsPage />}
            {page === "skills" && <SkillsPage />}
            {page === "memories" && <MemoriesPage />}
            {page === "rules" && <RulesPage />}
            {page === "preview" && <PreviewPage />}
            {page === "media" && <MediaPage />}
            {page === "code-review" && <CodeReviewPage />}
            {page === "compression" && <CompressionPage />}
            {page === "usage" && <UsagePage />}
            {page === "appearance" && <AppearanceSettings />}
            {page === "logs" && <LogsPage />}
            {page === "updates" && <UpdatesPage />}
          </div>
        </section>
      </div>
    </div>
  );
}

/** Editable Oxen API key + host, plus a read-only readout of the current session.
 *  Saving rebuilds the agent (which starts a fresh session on the new endpoint). */
function ConnectionSettings() {
  const session = useStore((s) => s.session);
  const adoptSession = useStore((s) => s.adoptSession);
  const refreshHistory = useStore((s) => s.refreshHistory);
  const resetHubIdentity = useStore((s) => s.resetHubIdentity);

  const [host, setHost] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [braveKey, setBraveKey] = useState("");
  const [defaultHost, setDefaultHost] = useState("hub.oxen.ai");
  const [envKey, setEnvKey] = useState(false);
  const [revealKey, setRevealKey] = useState(false);
  const [revealBrave, setRevealBrave] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [status, setStatus] = useState<{ ok: boolean; msg: string } | null>(null);

  useEffect(() => {
    getConnection()
      .then((c) => {
        setHost(c.host);
        setApiKey(c.api_key);
        setBraveKey(c.brave_api_key);
        setDefaultHost(c.default_host);
        setEnvKey(c.env_key_available);
      })
      .catch(() => {})
      .finally(() => setLoaded(true));
  }, []);

  async function save() {
    setSaving(true);
    setStatus(null);
    try {
      const info = await setConnection(host.trim(), apiKey.trim(), braveKey.trim());
      // Another endpoint hosts other models.
      void useStore.getState().refreshCloudModels();
      adoptSession(info);
      refreshHistory();
      // A different key or host can write to different repositories.
      resetHubIdentity();
      setStatus({ ok: true, msg: "Saved — started a fresh chat on the new settings." });
    } catch (e) {
      setStatus({ ok: false, msg: String(e) });
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="settings-page connection-page">
      <section className="settings-section">
        <div className="settings-section-head">
          <h3 className="settings-heading">Oxen connection</h3>
          <p className="settings-blurb">
            The endpoint and keys every chat uses. Leave a field blank to fall back to your{" "}
            <code>OXEN_*</code> / <code>BRAVE_API_KEY</code> environment or <code>oxen</code> CLI
            login.
          </p>
        </div>
        <div className="fields">
          <label className="field">
            <span className="field-name">Host</span>
            <input
              className="field-input"
              placeholder={defaultHost}
              value={host}
              spellCheck={false}
              autoCapitalize="off"
              autoCorrect="off"
              onChange={(e) => setHost(e.target.value)}
            />
          </label>
          <label className="field">
            <span className="field-name">API key</span>
            <div className="field-with-action">
              <input
                className="field-input"
                type={revealKey ? "text" : "password"}
                placeholder={envKey ? "Using OXEN_API_KEY / oxen login" : "sk-…"}
                value={apiKey}
                spellCheck={false}
                autoCapitalize="off"
                autoCorrect="off"
                onChange={(e) => setApiKey(e.target.value)}
              />
              <button
                type="button"
                className="field-action"
                aria-label={revealKey ? "Hide API key" : "Show API key"}
                title={revealKey ? "Hide" : "Show"}
                onClick={() => setRevealKey((r) => !r)}
              >
                {revealKey ? <EyeOff size={15} /> : <Eye size={15} />}
              </button>
            </div>
          </label>
          <label className="field">
            <span className="field-name">Brave Search API key · optional</span>
            <div className="field-with-action">
              <input
                className="field-input"
                type={revealBrave ? "text" : "password"}
                placeholder="Enables web search — get one at brave.com/search/api"
                value={braveKey}
                spellCheck={false}
                autoCapitalize="off"
                autoCorrect="off"
                onChange={(e) => setBraveKey(e.target.value)}
              />
              <button
                type="button"
                className="field-action"
                aria-label={revealBrave ? "Hide Brave key" : "Show Brave key"}
                title={revealBrave ? "Hide" : "Show"}
                onClick={() => setRevealBrave((r) => !r)}
              >
                {revealBrave ? <EyeOff size={15} /> : <Eye size={15} />}
              </button>
            </div>
          </label>
        </div>
        <div className="settings-actions">
          <Button variant="primary" size="sm" onClick={save} disabled={saving || !loaded}>
            {saving ? "Saving…" : "Save connection"}
          </Button>
          {status ? (
            <span className={`save-status ${status.ok ? "ok" : "err"}`}>
              {status.ok && <Check size={15} />}
              {status.msg}
            </span>
          ) : (
            <span className="hint">Saving starts a new chat.</span>
          )}
        </div>
      </section>

      <ProjectRepositorySection />

      <section className="settings-section">
        <div className="settings-section-head">
          <h3 className="settings-heading">Current session</h3>
          <p className="settings-blurb">
            The agent works inside this workspace: it reads, writes, and searches files and runs
            commands there. Choose which tools it may call on the <strong>Tools</strong> page.
          </p>
        </div>
        <div className="meta">
          <Row label="model" value={session?.model ?? "—"} />
          <Row label="workspace" value={session?.workspace ?? "—"} title={session?.workspace} />
          <Row label="session" value={session ? session.session_id.slice(0, 8) : "—"} />
        </div>
      </section>
    </div>
  );
}

/** Theme browsing/generation plus the light/dark mode toggle. */
function AppearanceSettings() {
  const mode = useStore((s) => s.mode);
  const toggleMode = useStore((s) => s.toggleMode);

  return (
    <div className="settings-page">
      <section className="settings-section">
        <div className="settings-label">Mode</div>
        <button className="mode-toggle" onClick={toggleMode}>
          {mode === "light" ? <Sun size={18} /> : <Moon size={18} />}
          <span>{mode === "light" ? "Light" : "Dark"} mode</span>
          <span className="nav-trail">toggle</span>
        </button>
      </section>

      <section className="settings-section">
        <div className="settings-label">Theme</div>
        <ThemesPanel />
      </section>
    </div>
  );
}

function Row({ label, value, title }: { label: string; value: string; title?: string }) {
  return (
    <div className="meta-row">
      <span className="meta-key">{label}</span>
      <span className="meta-val" title={title}>
        {value}
      </span>
    </div>
  );
}
