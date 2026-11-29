// Rewind a chat: pick the message to go back to just before, see which files
// the turns since then changed, and choose whether those go back too. The
// chat continues on a fork (the original keeps every message), and a file
// restore can be undone with `/rewind undo`.

import { useEffect, useState } from "react";
import { FileMinus, FilePlus, FilePen } from "lucide-react";
import { rewindPlan, rewindPoints } from "../../lib/ipc";
import { useStore } from "../../lib/store";
import type { RewindFileAction, RewindFileChange, RewindPoint } from "../../lib/types";
import { Button, Modal } from "../../components/ui";
import "./history.css";

/** How many changed files are listed before the rest are summarized. */
const LISTED_FILES = 8;

const ACTIONS: Record<RewindFileAction, { label: string; Icon: typeof FilePen }> = {
  revert: { label: "Reverted", Icon: FilePen },
  remove: { label: "Removed", Icon: FileMinus },
  recreate: { label: "Recreated", Icon: FilePlus },
};

export function RewindModal({ chat }: { chat: string }) {
  const setRewindFor = useStore((s) => s.setRewindFor);
  const rewindChat = useStore((s) => s.rewindChat);
  const running = useStore((s) => s.runStatus[chat] === "running");
  // Newest first: the usual rewind is to the last message or two.
  const [points, setPoints] = useState<RewindPoint[] | null>(null);
  const [picked, setPicked] = useState<number | null>(null);
  const [changes, setChanges] = useState<RewindFileChange[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const close = () => !busy && setRewindFor(null);

  useEffect(() => {
    let live = true;
    rewindPoints(chat)
      .then((all) => {
        if (!live) return;
        const newestFirst = [...all].reverse();
        setPoints(newestFirst);
        setPicked(newestFirst[0]?.turn_seq ?? null);
      })
      .catch((e) => live && setError(String(e)));
    return () => {
      live = false;
    };
  }, [chat]);

  useEffect(() => {
    if (picked === null) return;
    let live = true;
    setChanges(null);
    rewindPlan(chat, picked)
      .then((plan) => live && setChanges(plan.changes))
      // The conversation can still be rewound without a file plan.
      .catch(() => live && setChanges([]));
    return () => {
      live = false;
    };
  }, [chat, picked]);

  async function rewind(restoreFiles: boolean) {
    if (picked === null) return;
    setBusy(true);
    setError(null);
    try {
      await rewindChat(chat, picked, restoreFiles);
      setRewindFor(null);
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  }

  const hasFiles = (changes?.length ?? 0) > 0;

  return (
    <Modal title="Rewind chat" onClose={close}>
      <div className="rewind-modal">
        {running && (
          <p className="rewind-note warn">This chat is mid-turn. Stop it before rewinding.</p>
        )}
        {points?.length === 0 && <p className="rewind-note">Nothing to rewind yet.</p>}
        {points && points.length > 0 && (
          <>
            <p className="rewind-note">Go back to just before which message?</p>
            <ul className="rewind-points" role="listbox" aria-label="Messages">
              {points.map((point, i) => (
                <li key={point.turn_seq}>
                  <button
                    type="button"
                    role="option"
                    aria-selected={point.turn_seq === picked}
                    className={point.turn_seq === picked ? "rewind-point picked" : "rewind-point"}
                    onClick={() => setPicked(point.turn_seq)}
                  >
                    <span className="rewind-point-n">{points.length - i}</span>
                    <span className="rewind-point-text">{point.preview}</span>
                  </button>
                </li>
              ))}
            </ul>
            <div className="rewind-files" aria-live="polite">
              {changes === null && <p className="rewind-note">Checking files…</p>}
              {changes !== null && !hasFiles && (
                <p className="rewind-note">No file changes since then.</p>
              )}
              {changes !== null && hasFiles && (
                <>
                  <p className="rewind-note">
                    {changes.length === 1 ? "1 file" : `${changes.length} files`} changed since
                    then. Restoring puts them back:
                  </p>
                  <ul className="rewind-file-list">
                    {changes.slice(0, LISTED_FILES).map((change) => {
                      const { label, Icon } = ACTIONS[change.action];
                      return (
                        <li key={change.path} className={`rewind-file ${change.action}`}>
                          <Icon size={14} aria-hidden />
                          <span className="rewind-file-path">{change.path}</span>
                          <span className="rewind-file-action">{label}</span>
                        </li>
                      );
                    })}
                  </ul>
                  {changes.length > LISTED_FILES && (
                    <p className="rewind-note">…and {changes.length - LISTED_FILES} more.</p>
                  )}
                </>
              )}
            </div>
          </>
        )}
        {error && <p className="rewind-note error">{error}</p>}
        <div className="delete-confirm-actions">
          <Button variant="ghost" onClick={close} disabled={busy}>
            Cancel
          </Button>
          <Button
            variant={hasFiles ? "ghost" : "primary"}
            onClick={() => void rewind(false)}
            disabled={busy || running || picked === null}
          >
            {hasFiles ? "Chat only" : "Rewind"}
          </Button>
          {hasFiles && (
            <Button variant="primary" onClick={() => void rewind(true)} disabled={busy || running}>
              Chat and files
            </Button>
          )}
        </div>
      </div>
    </Modal>
  );
}
