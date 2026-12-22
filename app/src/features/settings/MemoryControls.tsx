import { useState } from "react";
import { Plus, Undo2 } from "lucide-react";
import { Button } from "../../components/ui";
import type { MemoryChange, MemoryInbox, MemoryMode } from "../../lib/ipc";
import { credentialHint } from "./MemoryReview";

const explanations = {
  auto: "Learns clear preferences and corrections locally. No extra model calls.",
  manual: "Only learns when you explicitly ask it to remember something.",
  off: "Automatic learning and recall are paused. Saved notes stay on this device.",
  assisted: "Every four eligible turns, the small model (or chat model if unset) can review short chat excerpts and up to eight recent project notes. Uses credits.",
};

interface Props {
  inbox: MemoryInbox;
  locked: boolean;
  change: (action: MemoryChange) => Promise<boolean>;
  reviewSource: (source: string) => void;
}

export function MemoryControls({ inbox, locked, change, reviewSource }: Props) {
  const [draft, setDraft] = useState<string>();
  const [personal, setPersonal] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const undo = inbox.undo;
  const mode = inbox.mode ?? "auto";
  const sensitive = credentialHint(draft ?? "");
  if (draft !== undefined) {
    return <form className="memory-compose" onSubmit={async (e) => {
      e.preventDefault();
      if (locked || !draft.trim() || sensitive) return;
      if (await change({ action: "add", body: draft.trim(), personal })) setDraft(undefined);
    }}>
      <textarea autoFocus aria-label="Memory text" value={draft} maxLength={4096} disabled={locked}
        onChange={(e) => setDraft(e.target.value)} placeholder="What should Oxen remember?" />
      <div className="memory-actions">
        <label><input type="checkbox" checked={personal} disabled={locked} onChange={(e) => setPersonal(e.target.checked)} /> All projects</label>
        <Button type="button" size="sm" disabled={locked} onClick={() => setDraft(undefined)}>Cancel</Button>
        <Button type="submit" size="sm" variant="primary" disabled={locked || !draft.trim() || sensitive}>Save memory</Button>
      </div>
      <span className="hint">{sensitive ? "Remove possible credentials before saving." :
        personal ? "Relevant excerpts can reach models in any project on this device." : "Shared with linked worktrees of this project."}</span>
    </form>;
  }

  return <>
    <div className="memory-actions memory-controls">
      <label>Learning <select value={confirm ? "assisted" : mode} disabled={locked}
        onChange={(e) => {
          const next = e.target.value as MemoryMode;
          setConfirm(next === "assisted");
          if (next !== "assisted") void change({ action: "mode", mode: next });
        }}>
        <option value="auto">Local</option>
        <option value="manual">On request</option>
        <option value="assisted">Model assisted</option>
        <option value="off">Off</option>
      </select></label>
      {!confirm && <>
        <div className="memory-actions memory-shortcuts">
          {["Claude", "Codex"].map((source) => {
            const count = inbox.available.filter((n) => n.source === source).length;
            return count > 0 && <Button key={source} size="sm" disabled={locked}
              onClick={() => reviewSource(source)}>Review {source} ({count})</Button>;
          })}
        </div>
        <Button size="sm" disabled={locked} onClick={() => { setPersonal(false); setDraft(""); }}><Plus size={14}/> Add memory</Button>
        {undo && <Button size="sm" variant="ghost" disabled={locked}
          onClick={() => void change({ action: "undo", revision: undo })}><Undo2 size={14}/> Undo last save</Button>}
      </>}
    </div>
    <p className="settings-blurb">{explanations[confirm ? "assisted" : mode]}</p>
    {confirm ? <div className="memory-actions">
      <Button size="sm" disabled={locked} onClick={() => setConfirm(false)}>Cancel</Button>
      <Button size="sm" variant="primary" disabled={locked} onClick={async () => {
        if (await change({ action: "mode", mode: "assisted" })) setConfirm(false);
      }}>Enable model review</Button>
    </div> : null}
  </>;
}
