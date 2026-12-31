// One line pinned atop the chat: where this thread stands, and the one human
// act — mark it finished (or reopen it). Reads the same verdict every other
// surface does; if this session has no entry yet (no user turn), there is
// nothing to pin.

import { useEffect, useState } from "react";
import { Check, Copy, RotateCcw } from "lucide-react";
import { Button } from "../../components/ui";
import { relativeTime } from "../../lib/format";
import { useStore } from "../../lib/store";
import { useThreads } from "../threads/useThreads";
import type { Thread } from "../threads/threads";

export function ThreadStatus() {
  const sessionId = useStore((s) => s.session?.session_id);
  const refreshThreads = useStore((s) => s.refreshThreads);
  const finishThread = useStore((s) => s.finishThread);
  const reopenThread = useStore((s) => s.reopenThread);

  // The chat can be reached without ever visiting Home — refresh on mount
  // and on session switch; after that every turn end refreshes for us.
  useEffect(() => {
    void refreshThreads();
  }, [sessionId, refreshThreads]);

  const running = useStore((s) => sessionId !== undefined && s.runStatus[sessionId] === "running");
  const waiting = useStore((s) => sessionId !== undefined && s.approvals[sessionId] !== undefined);

  const thread = useThreads().get(sessionId ?? "");
  if (!thread) {
    // The snapshot refreshes when a turn ends, so a new chat's first turn
    // isn't in it yet — and that turn can run (or sit on a question) for a
    // long time. Its id and that it's running are all the row needs.
    if (!sessionId || !running) return null;
    return (
      <div className="chat-status" aria-label="This chat's standing">
        <SessionIdChip key={sessionId} id={sessionId} />
        <span className="chat-status-text">{waiting ? "waiting on your approval" : "running"}</span>
      </div>
    );
  }

  return (
    <div className="chat-status" aria-label="This chat's standing">
      <SessionIdChip key={thread.entry.id} id={thread.entry.id} />
      <span className="chat-status-text">{statusLine(thread)}</span>
      {thread.state === "finished" ? (
        <Button size="sm" variant="ghost" onClick={() => void reopenThread(thread.entry.id)}>
          <RotateCcw size={13} /> Reopen
        </Button>
      ) : (
        thread.state !== "running" && (
          <Button size="sm" variant="outline" onClick={() => void finishThread(thread.entry.id)}>
            <Check size={13} /> Mark finished
          </Button>
        )
      )}
    </div>
  );
}

/** Where the thread stands, in a few words. */
export function statusLine(thread: Thread): string {
  const when = relativeTime(thread.entry.last_activity_at);
  switch (thread.state) {
    case "running":
      return thread.stuck ? "waiting on your approval" : "running";
    case "dangling":
      return `reply never arrived · ${when}`;
    case "idle":
      return `last reply ${when}`;
    case "finished":
      return `finished · ${relativeTime(thread.entry.finished_at)}`;
  }
}

/** The session id, tail-clipped, copied to the clipboard on click. */
export function SessionIdChip({ id }: { id: string }) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle");
  const short = id.length > 12 ? `…${id.slice(-8)}` : id;
  const copied = copyState === "copied";
  const failed = copyState === "failed";
  const label = failed
    ? `Could not copy session id ${id}. Click to retry`
    : copied
      ? "Session id copied"
      : `Copy session id ${id}`;

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopyState("idle"), 1200);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function copy() {
    try {
      const clipboard = navigator.clipboard;
      if (!clipboard || typeof clipboard.writeText !== "function") {
        throw new Error("clipboard unavailable");
      }
      await clipboard.writeText(id);
      setCopyState("copied");
    } catch {
      setCopyState("failed");
    }
  }

  return (
    <button
      type="button"
      className={`chat-session-id ${copied ? "copied" : ""}`}
      title={failed ? label : copied ? "Copied" : label}
      aria-label={label}
      onClick={(e) => {
        e.stopPropagation();
        void copy();
      }}
    >
      {copied ? <Check size={11} /> : <Copy size={11} />}
      <span>{copied ? "copied" : failed ? "Copy failed" : short}</span>
    </button>
  );
}
