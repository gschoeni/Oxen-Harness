import { BookOpen, RefreshCw, Search } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { Button } from "../../components/ui";
import { memoryInbox, reviewMemories, type MemoryInbox, type MemoryTarget } from "../../lib/ipc";
import { useActiveProject, useStore } from "../../lib/store";
import "./memories.css";

function useTarget() {
  const workspace = useActiveProject()?.path;
  const session = useStore((s) => s.session?.session_id ?? null);
  return useMemo(() => workspace ? { workspace, session } : null, [workspace, session]);
}

/** Passive scans return source counts and revision IDs only. Refresh after
 * returning from another app or from Settings, never on a token stream. */
export function MemoryNotice() {
  const target = useTarget();
  const settings = useStore((s) => s.settingsOpen);
  const open = useStore((s) => s.openSettings);
  const [notice, setNotice] = useState<{ target: MemoryTarget; inbox: MemoryInbox }>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!target || settings) return;
    let version = 0;
    async function check(scope: MemoryTarget) {
      const ticket = ++version;
      try {
        const inbox = await memoryInbox(scope, false);
        if (version === ticket) {
          setNotice(inbox.available.length ? { target: scope, inbox } : undefined);
          setError("");
        }
      } catch (e) {
        if (version === ticket) setError(String(e));
      }
    }
    const scan = () => void check(target);
    scan();
    window.addEventListener("focus", scan);
    return () => { version++; window.removeEventListener("focus", scan); };
  }, [target, settings]);

  if (!target || settings) return null;
  const notes = notice?.target === target ? notice.inbox.available : [];
  if (!notes.length && !error) return null;
  const sources = [...new Set(notes.map((note) => note.source))].join(" and ");
  async function skip(scope: MemoryTarget) {
    setBusy(true);
    try {
      await reviewMemories(scope, [], notes.map((n) => n.revision), []);
      setNotice(undefined);
      setError("");
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }
  return (
    <aside className="memory-notice" aria-label="Project memories">
      <BookOpen size={18} aria-hidden="true" />
      <div>
        {error ? <span role="alert">{error}</span> : <>
          <strong>{notes.length} new or updated {sources} {notes.length === 1 ? "memory" : "memories"}</strong>
          <p>Choose what Oxen should remember for this project.</p>
        </>}
      </div>
      <Button size="sm" variant="primary" disabled={busy} onClick={() => open("memories")}>Review memories</Button>
      {notes.length > 0 && <Button size="sm" variant="ghost" disabled={busy} onClick={() => void skip(target)}>Skip these</Button>}
    </aside>
  );
}

export function MemoriesPage() {
  const target = useTarget();
  if (!target) return <p className="hint">Open a project to review memories.</p>;
  return <Library key={target.workspace} target={target} />;
}

function Library({ target }: { target: MemoryTarget }) {
  const [inbox, setInbox] = useState<MemoryInbox>();
  const [refresh, setRefresh] = useState(0);
  const [saved, setSaved] = useState(false);
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string[]>([]);
  const [preview, setPreview] = useState("");
  const [removing, setRemoving] = useState("");
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    setInbox(undefined);
    setSelected([]);
    setRemoving("");
    setPreview("");
    setError("");
    memoryInbox(target, true).then((data) => {
      if (!active) return;
      setInbox(data);
      setSaved(!data.available.length && data.saved.length > 0);
    }).catch((e) => { if (active) setError(String(e)); });
    return () => { active = false; };
  }, [target, refresh]);

  const available = inbox?.available ?? [];
  const notes = saved ? inbox?.saved ?? [] : available;
  const filtered = notes.filter((n) =>
    [n.title, n.source, n.body].some((s) => s.toLowerCase().includes(query.trim().toLowerCase())),
  );
  const current = filtered.find((n) => n.revision === preview) ?? filtered[0];
  function switchList(viewSaved: boolean) {
    setSaved(viewSaved);
    setPreview("");
    setQuery("");
    setRemoving("");
  }
  async function save(forget?: string) {
    setBusy(true);
    setError("");
    try {
      const pending = available.filter((n) => !n.dismissed).map((n) => n.revision);
      await reviewMemories(target, forget ? [] : selected, forget ? [] : pending, forget ? [forget] : []);
      setStatus(forget ? "Forgot the saved copy. The original is unchanged." :
        `Imported ${selected.length}. Relevant notes are available on your next turn.`);
      setQuery("");
      setRefresh((n) => n + 1);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }
  return (
    <div className="settings-page memory-page">
      <section className="settings-section">
        <div className="memory-actions">
          <h3 className="settings-heading">Project memories</h3>
          <Button size="sm" disabled={busy} onClick={() => { setStatus(""); setRefresh((n) => n + 1); }}>
            <RefreshCw size={14} aria-hidden="true" /> Rescan
          </Button>
        </div>
        <p className="settings-blurb">{target.workspace}</p>
        <p className="settings-blurb">
          Review local Claude notes for this project and Codex notes that may span projects.
          Only selected copies are saved here. Relevant excerpts can go to your model. Check for secrets before importing.
        </p>
        {status && <p role="status">{status}</p>}
        {error && <p role="alert">{error}</p>}
        {inbox?.warnings.map((warning, i) => <p key={i} role="alert">{warning}</p>)}
      </section>
      {!inbox ? !error && <p className="hint">Looking for memories…</p> : <>
        <div className="memory-actions">
          <Button size="sm" aria-pressed={!saved} onClick={() => switchList(false)}>Available ({available.length})</Button>
          <Button size="sm" aria-pressed={saved} onClick={() => switchList(true)}>Saved ({inbox.saved.length})</Button>
          <label className="memory-filter">
            <Search size={15} aria-hidden="true" />
            <input type="search" aria-label="Search memories" placeholder="Search memories" value={query}
              onChange={(e) => { setQuery(e.target.value); setRemoving(""); }} />
          </label>
        </div>
        {notes.length === 0 ? (
          <p className="settings-blurb">{saved ? "No notes saved in this project." :
            "No memories to review. Oxen looks for Claude project memory files and the Codex memory summary and task groups on this computer."}</p>
        ) : !current ? <p className="hint">No matching memories.</p> :
          <div className="memory-browser">
            <div className="memory-list">
              {filtered.map((n) => (
                <div key={n.revision} className={n === current ? "current" : ""}>
                  {!saved && <input type="checkbox" disabled={busy} aria-label={`Select ${n.title}`}
                    checked={selected.includes(n.revision)} onChange={() => {
                      setPreview(n.revision);
                      setSelected((ids) => ids.includes(n.revision)
                        ? ids.filter((id) => id !== n.revision) : [...ids, n.revision]);
                    }} />}
                  <button aria-pressed={n === current} onClick={() => { setPreview(n.revision); setRemoving(""); }}>
                    <span>{n.source}{n.update && " · Updated"}{n.dismissed && " · Skipped"}</span>
                    <strong>{n.title}</strong>
                  </button>
                </div>
              ))}
            </div>
            <article className="memory-preview" key={current.revision} aria-label="Preview">
              <h4>{current.title}</h4>
              <pre>{current.body}</pre>
            </article>
          </div>
        }
        <div className="memory-actions">
          {saved ? current && (removing === current.revision ? <>
            <span>Remove this copy from the project?</span>
            <Button size="sm" disabled={busy} onClick={() => setRemoving("")}>Cancel</Button>
            <Button variant="danger" disabled={busy} onClick={() => void save(current.revision)}>Confirm removal</Button>
          </> : <Button disabled={busy} onClick={() => setRemoving(current.revision)}>Forget</Button>) :
            <>
              <span className="hint">Unselected notes stay available for later.</span>
              <Button variant="primary" disabled={!selected.length || busy} onClick={() => void save()}>
                Import selected ({selected.length})
              </Button>
            </>}
        </div>
      </>}
    </div>
  );
}
