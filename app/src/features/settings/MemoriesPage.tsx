import { BookOpen, RefreshCw, Search, Pencil, Check } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Button } from "../../components/ui";
import { MemoryControls } from "./MemoryControls";
import { manageMemory, type MemoryChange, memoryInbox, reviewMemories, type MemoryInbox, type MemoryTarget, type ProjectNote } from "../../lib/ipc";
import { useActiveProject, useStore } from "../../lib/store";
import { credentialHint, MemoryReview } from "./MemoryReview";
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
  return target && !settings
    ? <ProjectNotice key={target.workspace} target={target} open={() => open("memories")} />
    : null;
}

function ProjectNotice({ target, open }: { target: MemoryTarget; open: () => void }) {
  const [notice, setNotice] = useState<MemoryInbox>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  // Invalidate a late focus scan when a dismissal starts. It must not
  // resurrect skipped notes or erase a failed save.
  const request = useRef(0);
  useEffect(() => {
    async function check() {
      const ticket = ++request.current;
      try {
        const inbox = await memoryInbox(target, false);
        if (request.current === ticket) {
          setNotice(inbox.available.length ? inbox : undefined);
          setError("");
        }
      } catch (e) {
        if (request.current === ticket) setError(String(e));
      }
    }
    const scan = () => void check();
    scan();
    window.addEventListener("focus", scan);
    return () => { request.current++; window.removeEventListener("focus", scan); };
  }, [target]);

  const notes = notice?.available ?? [];
  if (!notes.length && !error) return null;
  const sources = [...new Set(notes.map((note) => note.source))].join(" and ");
  async function skip() {
    request.current++;
    setBusy(true);
    try {
      await reviewMemories(target, [], notes.map((n) => n.revision), []);
      request.current++;
      setNotice(undefined);
      setError("");
    } catch (e) { request.current++; setError(String(e)); }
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
      <Button size="sm" variant="primary" disabled={busy} onClick={open}>Review memories</Button>
      {notes.length > 0 && <Button size="sm" variant="ghost" disabled={busy} onClick={() => void skip()}>Skip these</Button>}
    </aside>
  );
}

export function MemoriesPage() {
  const target = useTarget();
  if (!target) return <p className="hint">Open a project to review memories.</p>;
  return <Library key={JSON.stringify(target)} target={target} />;
}

type View = "New" | "All" | "Saved" | "Used";
type Group = "Source" | "Topic";

function topic(note: ProjectNote) {
  const hint = note.title + " " + (note.body.slice(0, 500).match(/^description: (.+)/m)?.[1] ?? "");
  if (/test|lint|check|debug|coverage|quality/i.test(hint)) return "Testing";
  if (/deploy|release|build|install|setup|config|infra/i.test(hint)) return "Build & deploy";
  if (/prefer|style|feedback|convention|workflow|communication/i.test(hint)) return "Preferences";
  if (/design|frontend|theme|layout|component|interface/i.test(hint)) return "Design";
  if (/schema|data|api|server|storage|database/i.test(hint)) return "Data & services";
  return "Project context";
}

function Library({ target }: { target: MemoryTarget }) {
  const focus = useStore((s) => s.memoryFocus);
  const [inbox, setInbox] = useState<MemoryInbox>();
  const [view, setView] = useState<View>("New");
  const [group, setGroup] = useState<Group>("Source");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string[]>([]);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [preview, setPreview] = useState("");
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  const [review, setReview] = useState(false);
  const [editing, setEditing] = useState<string>();
  const [removing, setRemoving] = useState(false);
  const [sourceReview, setSourceReview] = useState<string>();
  // Going back to refine a source review must leave other sources pending.
  useEffect(() => {
    if (!selected.length) setSourceReview(undefined);
  }, [selected]);

  async function change(action: MemoryChange) {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      const result = await manageMemory(target, action);
      setStatus(result);
      setInbox(await memoryInbox(target, true));
      if (action.action !== "mode") switchList("Saved");
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally { setBusy(false); }
  }

  useEffect(() => {
    let active = true;
    memoryInbox(target, true).then((data) => {
      if (!active) return;
      setInbox(data);
      setView(focus.length ? "Used" : initialView(data));
    }).catch((e) => { if (active) setError(String(e)); });
    return () => { active = false; };
  }, [target, focus]);

  const available = inbox?.available ?? [];
  const saved = inbox?.saved ?? [];
  const pending = available.filter((n) => !n.dismissed);
  const used = saved.filter((n) => focus.includes(n.revision));
  const lists = { New: pending, All: available, Saved: saved, Used: used };
  const isSaved = view === "Saved" || view === "Used";
  const search = query.trim().toLowerCase();
  const groups = new Map<string, ProjectNote[]>();
  const visible: ProjectNote[] = [];
  for (const note of lists[view]) {
    const key = group === "Source" ? note.source : topic(note);
    if (search && ![note.title, note.source, key, drafts[note.revision] ?? note.body].some((s) => s.toLowerCase().includes(search))) continue;
    const groupNotes = groups.get(key) ?? [];
    groupNotes.push(note);
    groups.set(key, groupNotes);
    visible.push(note);
  }
  const current = visible.find((n) => n.revision === preview) ?? visible[0];
  const chosen = available.filter((n) => selected.includes(n.revision)).map((n) => ({ ...n, body: drafts[n.revision] ?? n.body }));
  const hidden = selected.filter((id) => !visible.some((n) => n.revision === id)).length;
  const locked = busy || editing !== undefined;

  function switchList(next: View) {
    setView(next);
    setQuery("");
    setPreview("");
    setRemoving(false);
  }

  function toggle(id: string) {
    setSelected((ids) => ids.includes(id) ? ids.filter((key) => key !== id) : [...ids, id]);
  }

  function toggleGroup(entries: ProjectNote[]) {
    const ids = new Set(entries.map((n) => n.revision));
    setSelected((prev) => entries.every((n) => prev.includes(n.revision))
      ? prev.filter((id) => !ids.has(id))
      : [...new Set([...prev, ...ids])]);
  }

  function revise(id: string, text?: string, omit?: string) {
    if (text !== undefined) setDrafts((prev) => ({ ...prev, [id]: text }));
    const remove = text === undefined ? id : omit;
    const next = selected.filter((key) => key !== remove);
    if (text !== undefined && !next.includes(id)) next.push(id);
    setSelected(next);
    if (!next.length) setReview(false);
  }

  async function rescan() {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      const data = await memoryInbox(target, true);
      const valid = new Set(data.available.map((n) => n.revision));
      const remaining = selected.filter((id) => valid.has(id));
      setSelected(remaining);
      setDrafts((prev) => Object.fromEntries(Object.entries(prev).filter(([id]) => valid.has(id))));
      const lost = selected.length - remaining.length;
      setStatus(lost ? lost + " selected notes changed or disappeared. Review them again." : "Scan complete. Your selections are up to date.");
      setInbox(data);
      setRemoving(false);
      const had = new Set(pending.map((note) => note.revision));
      const newArrival = data.available.some((n) => !n.dismissed && !had.has(n.revision));
      if (!inbox || (view !== "New" && newArrival)) switchList(initialView(data));
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  async function save(action: "import" | "edit" | "forget") {
    setBusy(true);
    setError("");
    setStatus("");
    try {
      const importing = action === "import";
      const changes = importing ? Object.fromEntries(Object.entries(drafts).filter(([id]) => selected.includes(id))) :
        action === "edit" && editing !== undefined ? { [current.revision]: editing } : {};
      await reviewMemories(target, importing ? selected : [], importing ? pending.filter((n) => !sourceReview || n.source === sourceReview).map((n) => n.revision) : [],
        action === "forget" ? [current.revision] : [], changes);
      setStatus(importing ? "Imported " + selected.length + ". Relevant copies are available on your next turn." :
        action === "edit" ? "Saved this copy. The original is unchanged." : "Forgot this copy. The original is unchanged.");
      setReview(false);
      if (importing) setSourceReview(undefined);
      setEditing(undefined);
      setRemoving(false);
      if (importing) {
        setSelected([]);
        setDrafts({});
      }
      setInbox(undefined);
      const data = await memoryInbox(target, true);
      setInbox(data);
      switchList("Saved");
      if (!importing) {
        const valid = new Set(data.available.map((n) => n.revision));
        setSelected((prev) => prev.filter((id) => valid.has(id)));
      }
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  return (
    <div className="settings-page memory-page">
      <section className="settings-section">
        <div className="memory-actions">
          <h3 className="settings-heading">{target.workspace}</h3>
          {!review && <Button size="sm" disabled={locked} onClick={() => void rescan()}>
            <RefreshCw size={14} aria-hidden="true" /> Rescan
          </Button>}
        </div>
        {!review && inbox && <MemoryControls inbox={inbox} locked={locked || !!selected.length || removing}
          change={change} reviewSource={(source) => {
            switchList("All");
            setSourceReview(source);
            setSelected(available.filter((n) => n.source === source).map((n) => n.revision));
            setReview(true);
            setError("");
            setStatus("");
          }} />}
        {!review && !!available.length && <p className="settings-blurb">
          Review includes skipped notes. Codex can span projects. Relevant excerpts may reach your model.
        </p>}
        {status && <p role="status">{status}</p>}
        {error && <p role="alert">{error}</p>}
        {inbox?.warnings.map((warning, i) => <p key={i} role="alert">{warning}</p>)}
      </section>
      {!inbox ? !error && <p className="hint">Looking for memories…</p> :
        review ? <MemoryReview target={target} notes={chosen} busy={busy} back={() => { setReview(false); setError(""); }}
          change={revise} save={() => void save("import")} /> :
        <>
          <div className="memory-actions">
            <div className="memory-tabs">
              {(["New", "All", "Saved", "Used"] as View[]).map((name) =>
                (name !== "Used" || !!focus.length) && <button type="button" key={name} disabled={locked}
                  aria-pressed={view === name} onClick={() => switchList(name)}>{name} ({lists[name].length})</button>)}
            </div>
            <select aria-label="Group by" value={group} disabled={locked} onChange={(e) => setGroup(e.target.value as Group)}>
              <option value="Source">By source</option><option value="Topic">By topic</option>
            </select>
            <label className="memory-filter">
              <Search size={15} aria-hidden="true" />
              <input type="search" aria-label="Search memories" placeholder="Search memories" value={query} disabled={locked}
                onChange={(e) => { setQuery(e.target.value); setRemoving(false); }} />
            </label>
          </div>
          {view === "Used" && used.length < focus.length && <p className="hint">Some copies have changed or were forgotten since this reply.</p>}
          {!current ? <div className="memory-empty">
            <BookOpen size={25} aria-hidden="true" />
            <strong>{search ? "No matching memories" : view === "New" ? "You’re caught up" : view === "All" ? "No notes to import" : "No saved copies here"}</strong>
            {search ? <Button size="sm" onClick={() => setQuery("")}>Clear search</Button> :
              view === "New" && available.length > 0 ? <Button size="sm" onClick={() => switchList("All")}>View skipped notes</Button> :
              <span className="hint">Rescan after adding local Claude project notes or Codex memories.</span>}
          </div> :
            <div className="memory-browser">
              <div className="memory-list" key={view + group}>
                {[...groups].map(([name, entries]) => <section key={name}>
                  <div className="memory-group">
                    <span>{name} · {entries.length}</span>
                    {!isSaved && <button type="button" disabled={locked} onClick={() => toggleGroup(entries)}
                      aria-label={(entries.every((n) => selected.includes(n.revision)) ? "Clear" : "Select") + " visible " + name + " notes"}>
                      {entries.every((n) => selected.includes(n.revision)) ? "Clear" : "Select all"}
                    </button>}
                  </div>
                  {entries.map((n) => (
                    <div key={n.revision} className={"memory-row" + (n === current ? " current" : "")}>
                      {!isSaved && <input type="checkbox" disabled={locked} aria-label={"Select " + n.title}
                        checked={selected.includes(n.revision)} onChange={() => {
                          setPreview(n.revision);
                          toggle(n.revision);
                        }} />}
                      <button aria-pressed={n === current} disabled={locked} onClick={() => { setPreview(n.revision); setRemoving(false); }}>
                        <strong>{n.title}</strong>
                        <span>{group === "Source" ? topic(n) : n.source}{n.update && " · Updated"}{n.dismissed && " · Skipped"}
                          {drafts[n.revision] && " · Edited"}</span>
                      </button>
                    </div>
                  ))}
                </section>)}
              </div>
              <Preview key={current.revision} note={current} draft={drafts[current.revision]} saved={isSaved}
                busy={busy} editing={editing} setEditing={setEditing} onEdit={() => {
                  if (isSaved) void save("edit");
                  else { revise(current.revision, editing); setEditing(undefined); }
                }} />
            </div>}
          <div className="memory-actions memory-footer">
            {isSaved && current && (removing ? <>
              <span>Remove this saved copy?</span>
              <Button size="sm" disabled={locked} onClick={() => setRemoving(false)}>Cancel</Button>
              <Button variant="danger" disabled={locked} onClick={() => void save("forget")}>Confirm removal</Button>
            </> : <Button variant="ghost" disabled={locked} onClick={() => setRemoving(true)}>Forget</Button>)}
            {!removing && (selected.length > 0 || !isSaved) && <>
              <span className="hint">{hidden ? hidden + " selected outside this view" :
                selected.length ? "Check your copies before importing." : "Choose the notes you want to bring over."}</span>
              <Button variant="primary" disabled={!selected.length || locked} onClick={() => { setStatus(""); setReview(true); }}>
                Review selected ({selected.length})
              </Button>
            </>}
          </div>
        </>}
    </div>
  );
}

function initialView(data: MemoryInbox): View {
  if (data.available.some((n) => !n.dismissed)) return "New";
  return data.saved.length ? "Saved" : "All";
}

interface PreviewProps {
  note: ProjectNote;
  draft?: string;
  saved: boolean;
  busy: boolean;
  editing?: string;
  setEditing: (text?: string) => void;
  onEdit: () => void;
}

function Preview({ note, draft, saved, editing, setEditing, busy, onEdit }: PreviewProps) {
  const [changes, setChanges] = useState(false);
  const body = draft ?? note.body;
  const header = body.match(/^---\n([\s\S]*?)\n---\n+/);
  const description = header?.[1].match(/^description:\s*(.+)$/m)?.[1];
  const [raw, setRaw] = useState(false);
  return <article className="memory-preview" aria-label="Preview">
    <div className="memory-actions">
      <h4>{note.title}</h4>
      {editing === undefined && <>
        {note.changes && !draft && <Button size="sm" aria-pressed={changes} onClick={() => setChanges(!changes)}>{changes ? "Full note" : "Changes"}</Button>}
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => { setChanges(false); setEditing(body); }}>
          <Pencil size={13} aria-hidden="true" /> Edit copy
        </Button>
      </>}
    </div>
    {header && !changes && editing === undefined && <div className="memory-metadata">
      <span>{raw ? "Full Markdown" : description || "Markdown metadata hidden"}</span>
      <button type="button" onClick={() => setRaw(!raw)}>{raw ? "Read note" : "Show source"}</button>
    </div>}
    {(credentialHint(note.title) || credentialHint(body)) && <p className="memory-warning">Possible credential. Check this text before sharing.</p>}
    {editing !== undefined ? <>
      <textarea autoFocus value={editing} aria-label="Memory text" disabled={busy} onChange={(e) => setEditing(e.target.value)} />
      <div className="memory-actions">
        <Button size="sm" disabled={busy} onClick={() => setEditing()}>Cancel</Button>
        <Button size="sm" variant="primary" disabled={!editing.trim() || busy} onClick={onEdit}>
          <Check size={14} aria-hidden="true" />{saved ? "Save copy" : "Keep draft"}
        </Button>
      </div>
    </> : changes ? <>
      <span className="hint">− Saved copy &nbsp; + Incoming note</span>
      <pre className="memory-diff">{note.changes?.split("\n").map((line, i) =>
        <span key={i} className={line.startsWith("+") ? "added" : line.startsWith("-") ? "removed" : ""}>{line}{"\n"}</span>)}</pre>
    </> : <pre>{!raw && header ? body.slice(header[0].length) : body}</pre>}
  </article>;
}
