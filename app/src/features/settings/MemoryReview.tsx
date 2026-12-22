import { useState } from "react";
import { Sparkles } from "lucide-react";
import { Button } from "../../components/ui";
import { adviseMemories, memoryDestination, type MemoryAdvice, type MemoryTarget, type ProjectNote } from "../../lib/ipc";

// Model positions are valid only until the first merge. Bind each suggestion
// to the reviewed copy IDs before the list can change.
type Suggestion = MemoryAdvice & { other?: ProjectNote };

interface Props {
  target: MemoryTarget;
  notes: ProjectNote[];
  busy: boolean;
  back: () => void;
  change: (id: string, text?: string, omit?: string) => void;
  save: () => void;
}

// Early warning only. Native code rechecks the outgoing payload.
export function credentialHint(text: string) {
  return /private key-----|sk-(?:proj|ant)-|ghp_|github_pat_|authorization: bearer |xoxb-|(?:api[_-]?key|password|secret|token)\s*[:=]\s*\S{6}/i.test(text);
}

export function MemoryReview({ target, notes, busy, back, change, save }: Props) {
  const [destination, setDestination] = useState("");
  const [working, setWorking] = useState(false);
  const [error, setError] = useState("");
  const [results, setResults] = useState<Map<string, Suggestion>>();
  const locked = busy || working;
  const sensitive = notes.some((n) => credentialHint(n.title) || credentialHint(n.body));

  async function ask() {
    setWorking(true);
    setError("");
    try {
      if (!destination) {
        setDestination(await memoryDestination(target));
        return;
      }
      const answer = await adviseMemories(target, destination, notes.map(({ title, body }) => ({ title, body })));
      const byId = new Map<string, Suggestion>();
      for (const item of answer) {
        const other = item.related ? notes[item.related - 1] : undefined;
        byId.set(notes[item.note - 1].revision, { ...item, other });
      }
      setResults(byId);
      setDestination("");
    } catch (e) {
      setError(String(e));
      setDestination("");
    } finally {
      setWorking(false);
    }
  }

  function dismiss(...ids: string[]) {
    setResults((prior) => prior && new Map([...prior].filter(([key, a]) =>
      !ids.includes(key) && (!a.other || !ids.includes(a.other.revision)))));
  }

  return <>
    <div className="memory-actions">
      <Button size="sm" disabled={locked} onClick={back}>Back to notes</Button>
      <h3 className="settings-heading">{notes.length} selected</h3>
      {target.session && !destination && !results && (
        <Button size="sm" disabled={locked || sensitive || notes.length > 12} onClick={() => void ask()}>
          <Sparkles size={14} aria-hidden="true" /> Ask model
        </Button>
      )}
    </div>
    {error && <p role="alert">{error}</p>}
    {sensitive ? <p className="memory-warning">Possible credential. Edit the highlighted copies before sharing.</p> :
      destination ? <div className="memory-consent">
        <strong>Send these {notes.length} copies to {destination}?</strong>
        <p>Only the titles and text below will be sent. Hosted reviews can cost credits. Check for secrets first.</p>
        <div className="memory-actions">
          <Button disabled={locked} onClick={() => setDestination("")}>Cancel</Button>
          <Button variant="primary" disabled={locked} onClick={() => void ask()}>{working ? "Reviewing…" : "Send for review"}</Button>
        </div>
      </div> :
      results ? <p role="status" className="settings-blurb">{results.size ? "Review suggestions below. Changes stay in drafts until you import." : "No remaining suggestions."}</p> :
        <p className="settings-blurb">{!target.session ? "Open a chat for optional model review." : notes.length > 12 ?
          "For optional model review, select up to 12 notes at a time." :
          "Optional model review checks for conflicts, duplicates, outdated guidance and sensitive details."}</p>}
    <div className="memory-review" aria-label="Selected copies">
      {notes.map((note, index) => {
        const advice = results?.get(note.revision);
        const merge = advice?.kind === "duplicate" ? advice.other : undefined;
        return <article key={note.revision}>
          <div className="memory-actions">
            <strong>{index + 1}. {note.title}</strong>
            <span className="hint">{note.source}{note.update && " · Replaces saved copy"}</span>
            {!destination && <Button size="sm" variant="ghost" disabled={locked} onClick={() => {
              dismiss(note.revision);
              change(note.revision);
            }}>Remove</Button>}
          </div>
          {(credentialHint(note.title) || credentialHint(note.body)) && <span className="memory-warning">Check for credentials</span>}
          <pre>{note.body}</pre>
          {advice && <section className="memory-advice">
            <strong>{advice.kind}{advice.other && " · " + advice.other.title}</strong>
            <p>{advice.reason}</p>
            {advice.replacement && <>
              <pre>{advice.replacement}</pre>
              {merge && <p>Merging updates this draft and removes “{merge.title}” from the selection.</p>}
              <Button size="sm" disabled={locked} onClick={() => {
                dismiss(note.revision, merge?.revision ?? "");
                change(note.revision, advice.replacement ?? undefined, merge?.revision);
              }}>{merge ? "Merge drafts" : "Use suggestion"}</Button>
            </>}
            <Button size="sm" variant="ghost" disabled={locked} onClick={() => dismiss(note.revision)}>Dismiss</Button>
          </section>}
        </article>;
      })}
    </div>
    {!destination && <div className="memory-actions">
      <span className="hint">Other notes stay available without reminders.</span>
      <Button variant="primary" disabled={locked || !notes.length} onClick={save}>Import selected ({notes.length})</Button>
    </div>}
  </>;
}
