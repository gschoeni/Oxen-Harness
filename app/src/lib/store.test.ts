// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("./ipc", () => import("../test/ipcMock"));

import { useStore } from "./store";
import { getUi } from "./uiState";
import * as ipc from "../test/ipcMock";
import { resetAll } from "../test/utils";
import type { ThreadEntry } from "./types";

beforeEach(resetAll);

describe("store: mode", () => {
  it("toggles light/dark, persisting to the DOM and the UI prefs", () => {
    useStore.getState().setMode("light");
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(getUi("mode")).toBe("light");

    useStore.getState().toggleMode();
    expect(useStore.getState().mode).toBe("dark");
    expect(document.documentElement.dataset.theme).toBe("dark");
  });
});

describe("store: editor git state + wrap", () => {
  it("toggleEditorWrap flips and persists the preference", () => {
    expect(useStore.getState().editorWrap).toBe(false);
    useStore.getState().toggleEditorWrap();
    expect(useStore.getState().editorWrap).toBe(true);
    expect(getUi("editorWrap")).toBe(true);
    useStore.getState().toggleEditorWrap();
    expect(useStore.getState().editorWrap).toBe(false);
  });

  it("refreshGitStatus caches per workspace and survives a failed probe", async () => {
    ipc.gitStatus.mockResolvedValueOnce([
      { path: "a.txt", original_path: null, status: "modified", index: " ", worktree: "M" },
    ]);
    await useStore.getState().refreshGitStatus("/ws");
    expect(useStore.getState().gitStates["/ws"]).toHaveLength(1);

    // A failure keeps the last known state rather than erasing the badges.
    ipc.gitStatus.mockRejectedValueOnce(new Error("git exploded"));
    await useStore.getState().refreshGitStatus("/ws");
    expect(useStore.getState().gitStates["/ws"]).toHaveLength(1);

    // A non-repo workspace records null — its UI hides, others keep theirs.
    ipc.gitStatus.mockResolvedValueOnce(null);
    await useStore.getState().refreshGitStatus("/elsewhere");
    expect(useStore.getState().gitStates["/elsewhere"]).toBeNull();
    expect(useStore.getState().gitStates["/ws"]).toHaveLength(1);
  });
});

describe("store: navigation", () => {
  it("starts at Home, the application's navigation root", () => {
    expect(useStore.getState().homeOpen).toBe(true);
  });

  it("opening Home refreshes the thread snapshot", async () => {
    useStore.getState().setHomeOpen(true);
    await vi.waitFor(() => expect(ipc.threadsSnapshot).toHaveBeenCalled());
  });

  it("targets a project home explicitly and clears that target for the project list", () => {
    useStore.getState().openProjectHome("/work/demo");
    expect(useStore.getState().homeOpen).toBe(true);
    expect(useStore.getState().projectHomePath).toBe("/work/demo");

    useStore.getState().setHomeOpen(true);
    expect(useStore.getState().projectHomePath).toBeNull();
  });
});

describe("store: per-thread seen marks", () => {
  it("opening a chat marks it seen, then repaints the verdicts against the new mark", async () => {
    await useStore.getState().resume("older");
    await vi.waitFor(() => expect(ipc.sessionMarkSeen).toHaveBeenCalledWith("older"));
    await vi.waitFor(() => expect(ipc.threadsSnapshot).toHaveBeenCalled());
    // The mark lands BEFORE the snapshot that repaints — never the other way.
    const markAt = ipc.sessionMarkSeen.mock.invocationCallOrder[0];
    const order = ipc.threadsSnapshot.mock.invocationCallOrder;
    const lastSnapshot = order[order.length - 1];
    expect(lastSnapshot).toBeGreaterThan(markAt);
  });
});

describe("store: the finished boolean", () => {
  it("marks a thread finished, then re-reads the snapshot; reopening does the same", async () => {
    await useStore.getState().finishThread("s1");
    expect(ipc.sessionFinish).toHaveBeenCalledWith("s1");
    expect(ipc.threadsSnapshot).toHaveBeenCalledTimes(1);

    await useStore.getState().reopenThread("s1");
    expect(ipc.sessionReopen).toHaveBeenCalledWith("s1");
    expect(ipc.threadsSnapshot).toHaveBeenCalledTimes(2);
  });

  it("an older refresh never overwrites a newer snapshot", async () => {
    // The older read hangs while a newer one starts, completes, and paints;
    // the stale one then resolves LAST — it must be discarded.
    let releaseOld: (v: { entries: never[]; running: string[] }) => void = () => {};
    vi.mocked(ipc.threadsSnapshot).mockImplementationOnce(
      () => new Promise((resolve) => (releaseOld = resolve)) as never,
    );
    const older = useStore.getState().refreshThreads();
    vi.mocked(ipc.threadsSnapshot).mockResolvedValueOnce({ entries: [], running: ["new"] });
    await useStore.getState().refreshThreads();
    expect(useStore.getState().threadsSnapshot?.running).toEqual(["new"]);

    releaseOld({ entries: [], running: ["old"] });
    await older;
    expect(useStore.getState().threadsSnapshot?.running).toEqual(["new"]);
  });
});

describe("store: theme palette", () => {
  it("maps the active theme's primary color onto the accent token", () => {
    useStore.getState().applyTheme(ipc.sampleTheme);
    expect(useStore.getState().theme?.meta.name).toBe("Oregon Trail");
    expect(document.documentElement.style.getPropertyValue("--accent")).toBe(
      ipc.sampleTheme.palette.primary,
    );
    // The link/danger tokens come from the palette too.
    expect(document.documentElement.style.getPropertyValue("--link")).toBe(
      ipc.sampleTheme.palette.link,
    );
  });
});

describe("store: sessions", () => {
  it("startNewSession swaps in a fresh session with an empty thread", async () => {
    await useStore.getState().startNewSession();
    expect(ipc.newSession).toHaveBeenCalledOnce();
    expect(useStore.getState().session?.session_id).toBe("new-session-id");
    expect(useStore.getState().threads["new-session-id"]).toEqual([]);
    expect(ipc.listSessions).toHaveBeenCalled(); // refreshed history
  });

  it("resume seeds the thread from a cold session's transcript", async () => {
    ipc.resumeSession.mockResolvedValueOnce({
      info: { ...ipc.sampleSession, session_id: "abc" },
      messages: [
        { role: "user", content: "hi" },
        { role: "assistant", content: "hello" },
      ],
      running: false,
    });
    await useStore.getState().resume("abc");
    expect(ipc.resumeSession).toHaveBeenCalledWith("abc");
    expect(useStore.getState().session?.session_id).toBe("abc");
    expect(useStore.getState().threads["abc"]).toHaveLength(2);
  });

  it("reopening a chat loads its bill from the ledger before it next speaks", async () => {
    ipc.resumeSession.mockResolvedValueOnce({
      info: { ...ipc.sampleSession, session_id: "old" },
      messages: [{ role: "user", content: "hi" }, { role: "assistant", content: "hello" }],
      running: false,
    });
    ipc.sessionTreeUsage.mockResolvedValueOnce({
      rows: [],
      total_cost_usd: 4.2,
      prompt_tokens: 1000,
      completion_tokens: 50,
      has_unpriced_usage: false,
    });
    await useStore.getState().resume("old");
    expect(ipc.sessionTreeUsage).toHaveBeenCalledWith("old");
    await vi.waitFor(() =>
      expect(useStore.getState().treeUsage.old).toEqual({ tokens: 1050, cost: 4.2, unpriced: false }),
    );
  });

  it("a failed bill read keeps the chat's last price instead of blanking it", async () => {
    vi.useFakeTimers();
    try {
      useStore.setState({ treeUsage: { s1: { tokens: 1050, cost: 4.2, unpriced: false } } });
      ipc.sessionTreeUsage.mockRejectedValueOnce("fetching model prices for chat s1: offline");
      useStore.getState().refreshTreeUsage("s1");
      await vi.advanceTimersByTimeAsync(2000);
      expect(ipc.sessionTreeUsage).toHaveBeenCalledWith("s1");
      expect(useStore.getState().treeUsage.s1).toEqual({ tokens: 1050, cost: 4.2, unpriced: false });
    } finally {
      vi.useRealTimers();
    }
  });

  it("switching to a chat the backend reports mid-turn keeps its live thread and marks it running", async () => {
    // A background chat that streamed a thread, whose turn this client no
    // longer holds a promise for (it finished a delivery turn out of sight,
    // say) — the backend, not the stale "unread" dot, says what it is doing.
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "current" },
      infos: { bg: { ...ipc.sampleSession, session_id: "bg" } },
      threads: { bg: [{ id: "1", kind: "assistant", text: "live", streaming: false }] },
      runStatus: { bg: "unread" },
    });
    // Backend reports a mid-turn chat with running=true / empty transcript.
    ipc.resumeSession.mockResolvedValueOnce({
      info: { model: "", workspace: "", session_id: "bg", tokens_used: 0, context_tokens: 0, context_window: 0, compression_mode: "off", permission_mode: "relaxed" },
      messages: [],
      running: true,
    });
    await useStore.getState().resume("bg");
    expect(useStore.getState().session?.session_id).toBe("bg");
    // The live thread is preserved (not clobbered by the empty transcript).
    expect(useStore.getState().threads["bg"]).toHaveLength(1);
    // The stale dot gives way to the backend's truth: the chat is running.
    expect(useStore.getState().runStatus["bg"]).toBe("running");
  });

  it("a thread snapshot settles a rejoined turn the stream never closed", async () => {
    ipc.resumeSession.mockResolvedValueOnce({
      info: { ...ipc.sampleSession, session_id: "mid" },
      messages: [],
      running: true,
      pending: [],
    });
    await useStore.getState().resume("mid");
    expect(useStore.getState().runStatus["mid"]).toBe("running");
    // The turn ended in the gap; the snapshot no longer lists it as running,
    // and the transcript now holds the whole reply.
    ipc.sessionMessages.mockResolvedValueOnce([
      { role: "user", content: "hi" },
      { role: "assistant", content: "the whole reply" },
    ]);
    await useStore.getState().refreshThreads();
    await new Promise((r) => setTimeout(r, 0));
    const s = useStore.getState();
    expect(s.runStatus["mid"]).toBeUndefined();
    const thread = s.threads["mid"] ?? [];
    expect(thread[thread.length - 1]).toMatchObject({ kind: "assistant", text: "the whole reply", streaming: false });
  });

  it("rejoining a running chat after a reload marks it running and replays its pending question", async () => {
    // A reload wiped the store: no thread, no run status, and the question
    // event the backend emitted before the reload is gone with it.
    ipc.sessionMessages.mockResolvedValueOnce([
      { role: "user", content: "pick a pricing convention" },
      { role: "assistant", content: "", tool_calls: [{ id: "t1", type: "function", function: { name: "ask_user_question", arguments: "{}" } }] },
    ]);
    ipc.resumeSession.mockResolvedValueOnce({
      info: { ...ipc.sampleSession, model: "claude-sonnet-5-5", session_id: "mid" },
      messages: [],
      running: true,
      pending: [
        {
          type: "agent.question",
          session: "mid",
          id: "q7",
          questions: [{ header: "Pricing", question: "Which?", options: [{ label: "A", description: "" }, { label: "B", description: "" }], multiSelect: false }],
        },
      ],
    });
    await useStore.getState().resume("mid");
    const s = useStore.getState();
    // The backend is mid-turn: the composer shows Stop, the thread is protected.
    expect(s.runStatus["mid"]).toBe("running");
    // The model came through the mid-turn placeholder, not a blank.
    expect(s.session?.model).toBe("claude-sonnet-5-5");
    // The transcript is rebuilt with an in-flight bubble for the rest of the reply.
    const thread = s.threads["mid"] ?? [];
    expect(thread[thread.length - 1]).toMatchObject({ kind: "assistant", streaming: true, partial: true });
    // The parked question is back on screen, answerable by its original id.
    expect(s.question).toMatchObject({ session: "mid", id: "q7" });

    // The rejoined turn ends on the stream: bubble finalized, status settled,
    // the (now moot) question card gone.
    useStore.getState().ingestTurnEnded({ session: "mid", text: "Done — configs written." });
    const after = useStore.getState();
    expect(after.runStatus["mid"]).toBeUndefined();
    expect(after.question).toBeNull();
    const doneThread = after.threads["mid"] ?? [];
    expect(doneThread[doneThread.length - 1]).toMatchObject({ kind: "assistant", text: "Done — configs written.", streaming: false });
  });

  it("a rejoined turn that fails gets a retry card; a turn this client drove is left to its promise", async () => {
    ipc.resumeSession.mockResolvedValueOnce({
      info: { ...ipc.sampleSession, session_id: "mid" },
      messages: [],
      running: true,
      pending: [],
    });
    await useStore.getState().resume("mid");
    expect(useStore.getState().runStatus["mid"]).toBe("running");
    useStore.getState().ingestTurnEnded({ session: "mid", error: "the model endpoint failed 4 times in a row" });
    const s = useStore.getState();
    expect(s.runStatus["mid"]).toBeUndefined();
    const failedThread = s.threads["mid"] ?? [];
    expect(failedThread[failedThread.length - 1]).toMatchObject({ kind: "retry", message: "the model endpoint failed 4 times in a row" });

    // A turn started here has a promise to settle it; the stream event is not its business.
    let finishTurn!: (v: string) => void;
    ipc.runTurn.mockImplementationOnce(() => new Promise((r) => (finishTurn = r)));
    useStore.getState().send("hello");
    const id = useStore.getState().session!.session_id;
    expect(useStore.getState().runStatus[id]).toBe("running");
    useStore.getState().ingestTurnEnded({ session: id, text: "early" });
    expect(useStore.getState().runStatus[id]).toBe("running");
    finishTurn("late");
    await new Promise((r) => setTimeout(r, 0));
    expect(useStore.getState().runStatus[id]).toBeUndefined();
  });

  it("loadSession hydrates the backend's current chat through the same open path", async () => {
    ipc.sessionInfo.mockResolvedValueOnce({ ...ipc.sampleSession, session_id: "cur" });
    ipc.resumeSession.mockResolvedValueOnce({
      info: { ...ipc.sampleSession, session_id: "cur" },
      messages: [
        { role: "user", content: "hi" },
        { role: "assistant", content: "hello" },
      ],
      running: false,
    });
    await useStore.getState().loadSession();
    expect(ipc.resumeSession).toHaveBeenCalledWith("cur");
    expect(useStore.getState().session?.session_id).toBe("cur");
    expect(useStore.getState().threads["cur"]).toHaveLength(2);
  });

  it("send marks a finished off-screen chat as unread", async () => {
    let finishTurn!: (v: string) => void;
    ipc.runTurn.mockImplementationOnce(() => new Promise((r) => (finishTurn = r)));
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "bg" },
      infos: { bg: { ...ipc.sampleSession, session_id: "bg" } },
      threads: { bg: [] },
    });

    useStore.getState().send("do a thing");
    expect(ipc.runTurn).toHaveBeenCalledWith("bg", "do a thing", []);
    expect(useStore.getState().runStatus["bg"]).toBe("running");

    // Switch away while it's still running, then let it finish.
    useStore.setState({ session: { ...ipc.sampleSession, session_id: "other" } });
    finishTurn("Done.");
    await vi.waitFor(() => expect(useStore.getState().runStatus["bg"]).toBe("unread"));
  });

  it("delivers a background result to an idle chat as a reply with no user bubble", async () => {
    ipc.deliverPending.mockResolvedValueOnce("Your video is ready.");
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      infos: { s1: { ...ipc.sampleSession, session_id: "s1" } },
      threads: { s1: [] },
    });

    useStore.getState().ingestDeliveryReady("s1");
    expect(ipc.deliverPending).toHaveBeenCalledWith("s1");
    expect(useStore.getState().runStatus["s1"]).toBe("running");
    await vi.waitFor(() => expect(useStore.getState().runStatus["s1"]).toBeUndefined());
    expect(useStore.getState().threads["s1"]).toMatchObject([
      { kind: "assistant", text: "Your video is ready.", streaming: false },
    ]);
  });

  it("holds a delivery that lands mid-turn until the chat is idle", async () => {
    let finishTurn!: (v: string) => void;
    ipc.runTurn.mockImplementationOnce(() => new Promise((r) => (finishTurn = r)));
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      infos: { s1: { ...ipc.sampleSession, session_id: "s1" } },
      threads: { s1: [] },
    });

    useStore.getState().send("make a video");
    useStore.getState().ingestDeliveryReady("s1");
    expect(ipc.deliverPending).not.toHaveBeenCalled();

    finishTurn("Queued.");
    await vi.waitFor(() => expect(ipc.deliverPending).toHaveBeenCalledWith("s1"));
    // Nothing was left to deliver: the empty reply bubble goes away.
    await vi.waitFor(() => expect(useStore.getState().runStatus["s1"]).toBeUndefined());
    expect(useStore.getState().threads["s1"].map((i) => i.kind)).toEqual(["user", "assistant"]);
  });

  it("preserves attachments on prompts queued behind a running turn", async () => {
    let finishFirst!: (v: string) => void;
    ipc.runTurn
      .mockImplementationOnce(() => new Promise((r) => (finishFirst = r)))
      .mockResolvedValueOnce("Queued done.");

    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      infos: { s1: { ...ipc.sampleSession, session_id: "s1" } },
      threads: { s1: [] },
    });

    useStore.getState().send("first");
    useStore.getState().send("second", ["/tmp/diagram.png"]);

    expect(useStore.getState().queues["s1"]).toEqual([
      { text: "second", attachments: ["/tmp/diagram.png"] },
    ]);

    finishFirst("First done.");
    await vi.waitFor(() =>
      expect(ipc.runTurn).toHaveBeenLastCalledWith("s1", "second", ["/tmp/diagram.png"]),
    );
  });

  // A turn held open, with the chat in view and mid-turn delivery available.
  function runningTurn() {
    let finish!: (v: string) => void;
    ipc.runTurn.mockImplementationOnce(() => new Promise((r) => (finish = r)));
    ipc.interject.mockResolvedValue(true);
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      infos: { s1: { ...ipc.sampleSession, session_id: "s1" } },
      threads: { s1: [] },
    });
    useStore.getState().send("first");
    return (text: string) => finish(text);
  }
  const queued = () => useStore.getState().queues["s1"] ?? [];

  it("hands a queued prompt to the running turn and shows it where it lands", async () => {
    const finish = runningTurn();
    useStore.getState().ingestToken("s1", "Working on it");
    useStore.getState().send("also bump the version");

    // Handed over at once, but still queued until the model actually has it.
    await vi.waitFor(() => expect(queued()).toEqual([{ text: "also bump the version", attachments: [], steered: true }]));
    expect(ipc.interject).toHaveBeenCalledWith("s1", "also bump the version");

    useStore.getState().ingestInterjected({ session: "s1", text: "also bump the version" });
    expect(queued()).toEqual([]);
    const thread = useStore.getState().threads["s1"];
    expect(thread.map((i) => i.kind)).toEqual(["user", "assistant", "user", "assistant"]);
    expect(thread[1]).toMatchObject({ text: "Working on it", streaming: false });
    expect(thread[2]).toMatchObject({ text: "also bump the version" });
    expect(thread[3]).toMatchObject({ streaming: true });

    // The turn's end has nothing left to send: delivered once, not twice.
    finish("Bumped.");
    await vi.waitFor(() => expect(useStore.getState().runStatus["s1"]).toBeUndefined());
    expect(ipc.runTurn).toHaveBeenCalledTimes(1);
  });

  it("sends a queued prompt after the turn when the turn never took it", async () => {
    const finish = runningTurn();
    ipc.runTurn.mockResolvedValueOnce("Second done.");
    useStore.getState().send("second");
    await vi.waitFor(() => expect(queued()[0]?.steered).toBe(true));

    // The turn ended without a delivery (it failed over, or was evicted):
    // the prompt is still this client's, so it goes out as the next turn.
    finish("First done.");
    await vi.waitFor(() => expect(ipc.runTurn).toHaveBeenLastCalledWith("s1", "second", []));
  });

  it("holds a prompt with attachments, and everything behind it, for the turn's end", async () => {
    runningTurn();
    useStore.getState().send("look at this", ["/tmp/diagram.png"]);
    useStore.getState().send("then tidy up");
    await Promise.resolve();
    expect(ipc.interject).not.toHaveBeenCalled();
    expect(queued().some((q) => q.steered)).toBe(false);
  });

  it("takes back a handed-over prompt the user removes or edits", async () => {
    runningTurn();
    useStore.getState().send("one");
    useStore.getState().send("two");
    await vi.waitFor(() => expect(queued().map((q) => q.steered)).toEqual([true, true]));

    // The backend still holds both; the user drops "one" and rewrites "two".
    ipc.retractInterjections.mockResolvedValueOnce(["one", "two"]);
    ipc.interject.mockClear();
    useStore.getState().setQueue(["two, but carefully"]);

    await vi.waitFor(() =>
      expect(queued()).toEqual([{ text: "two, but carefully", attachments: [], steered: true }]),
    );
    expect(ipc.retractInterjections).toHaveBeenCalledWith("s1");
    expect(ipc.interject.mock.calls).toEqual([["s1", "two, but carefully"]]);
  });

  it("hands over what is already queued when a turn starts", async () => {
    runningTurn();
    ipc.interject.mockResolvedValueOnce(false); // not registered yet
    useStore.getState().send("queued early");
    await vi.waitFor(() => expect(ipc.interject).toHaveBeenCalledTimes(1));
    expect(queued()[0].steered).toBeUndefined();

    useStore.getState().ingestTurnStarted("s1");
    await vi.waitFor(() => expect(queued()[0].steered).toBe(true));
  });

  it("keeps hidden queue attachments when the visible text list is unchanged", () => {
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      queues: {
        s1: [
          { text: "with file", attachments: ["/tmp/file.pdf"] },
          { text: "plain", attachments: [] },
        ],
      },
    });

    useStore.getState().setQueue(["with file", "plain"]);
    expect(useStore.getState().queues["s1"][0].attachments).toEqual(["/tmp/file.pdf"]);
  });

  it("resume is a no-op when the target is already the active session", async () => {
    useStore.setState({ session: { ...ipc.sampleSession, session_id: "same" } });
    await useStore.getState().resume("same");
    expect(ipc.resumeSession).not.toHaveBeenCalled();
  });
});

describe("store: retry notices", () => {
  it("ingestRetry appends a one-line notice carrying the failure's detail", () => {
    useStore.setState({ threads: { s1: [] } });
    useStore.getState().ingestRetry({
      session: "s1",
      attempt: 1,
      max_attempts: 4,
      delay_ms: 1000,
      error: "Oxen API error (502): The model provider returned an error.",
      model: "deepseek-v4-pro",
      endpoint: "https://hub.oxen.ai/api/ai",
      status: 502,
      detail: '{"error":{"title":"The model provider returned an error."}}',
    });
    const [notice] = useStore.getState().threads["s1"];
    expect(notice).toMatchObject({
      kind: "notice",
      text: "Model call failed (Oxen API error (502): The model provider returned an error.) — retrying in 1s (attempt 2 of 4)",
      error: {
        error: "Oxen API error (502): The model provider returned an error.",
        model: "deepseek-v4-pro",
        endpoint: "https://hub.oxen.ai/api/ai",
        status: 502,
        detail: '{"error":{"title":"The model provider returned an error."}}',
        attempt: 1,
        maxAttempts: 4,
        next: { kind: "retry", delayMs: 1000 },
      },
    });
    expect((notice as unknown as { error: { at: number } }).error.at).toBeGreaterThan(0);
  });

  it("ingestRetry records a model switch and tolerates a server without the detail fields", () => {
    useStore.setState({ threads: { s1: [] } });
    useStore.getState().ingestRetry({
      session: "s1",
      attempt: 4,
      max_attempts: 4,
      delay_ms: 0,
      error: "Oxen API error (503): overloaded",
      switching_to: "claude-sonnet-5",
      // An older server sends empty strings / nothing for the new fields.
      model: "",
      endpoint: "",
    });
    const [notice] = useStore.getState().threads["s1"];
    expect(notice).toMatchObject({
      kind: "notice",
      text: "Model call failed (Oxen API error (503): overloaded) — 4 attempts spent, continuing on claude-sonnet-5",
      error: { next: { kind: "switch", model: "claude-sonnet-5" } },
    });
    const err = (notice as unknown as { error: Record<string, unknown> }).error;
    expect(err.model).toBeUndefined();
    expect(err.endpoint).toBeUndefined();
    expect(err.status).toBeUndefined();
    expect(err.detail).toBeUndefined();
  });

  it("ingestRetry ignores sessions whose thread is not loaded", () => {
    useStore.getState().ingestRetry({
      session: "ghost",
      attempt: 1,
      max_attempts: 4,
      delay_ms: 1000,
      error: "boom",
    });
    expect(useStore.getState().threads["ghost"]).toBeUndefined();
  });
});

describe("store: compression", () => {
  it("ingestCompression tracks the session's running savings and latest mode", () => {
    useStore.getState().ingestCompression({
      session: "s1",
      mode: "audit",
      saved_tokens: 500,
      total_saved_tokens: 500,
      results_compressed: 2,
    });
    expect(useStore.getState().compression["s1"]).toEqual({ mode: "audit", tokensSaved: 500 });

    // A later event supersedes the counters (the payload carries the running total).
    useStore.getState().ingestCompression({
      session: "s1",
      mode: "on",
      saved_tokens: 700,
      total_saved_tokens: 1200,
      results_compressed: 3,
    });
    expect(useStore.getState().compression["s1"]).toEqual({ mode: "on", tokensSaved: 1200 });
  });

  it("ingestCompression keeps sessions independent and never touches the thread", () => {
    useStore.setState({ threads: { s1: [] } });
    useStore.getState().ingestCompression({
      session: "s1",
      mode: "on",
      saved_tokens: 10,
      total_saved_tokens: 10,
      results_compressed: 1,
    });
    useStore.getState().ingestCompression({
      session: "s2",
      mode: "audit",
      saved_tokens: 20,
      total_saved_tokens: 20,
      results_compressed: 1,
    });
    expect(useStore.getState().compression["s1"]).toEqual({ mode: "on", tokensSaved: 10 });
    expect(useStore.getState().compression["s2"]).toEqual({ mode: "audit", tokensSaved: 20 });
    // No per-event thread notice — it fires every model call.
    expect(useStore.getState().threads["s1"]).toEqual([]);
  });
});

describe("store: each chat owns its model", () => {
  const chat = (session_id: string, model: string) => ({ ...ipc.sampleSession, session_id, model });

  it("names the chat in view when switching models", async () => {
    useStore.setState({ session: chat("tab-a", "claude-opus-4-8") });
    await useStore.getState().changeModel("gpt-5");

    expect(ipc.setModel).toHaveBeenCalledWith("gpt-5", "tab-a");
    expect(useStore.getState().session).toMatchObject({ session_id: "tab-a", model: "gpt-5" });
    expect(useStore.getState().infos["tab-a"].model).toBe("gpt-5");
  });

  it("swaps a local model into the chat in view instead of opening a new one", async () => {
    useStore.setState({ session: chat("tab-a", "claude-opus-4-8"), threads: { "tab-a": [] } });
    await useStore.getState().changeLocalModel("qwen3-1.7b");

    expect(ipc.setLocalModel).toHaveBeenCalledWith("tab-a", "qwen3-1.7b");
    expect(ipc.useLocalModel).not.toHaveBeenCalled();
    expect(useStore.getState().session).toMatchObject({ session_id: "tab-a", model: "qwen3-1.7b" });
    expect(useStore.getState().localSwitch).toBeNull();
  });

  it("clears the loading strip when a local swap fails", async () => {
    useStore.setState({ session: chat("tab-a", "claude-opus-4-8") });
    ipc.setLocalModel.mockRejectedValueOnce("qwen3-8b is mid-reply in another chat");

    await expect(useStore.getState().changeLocalModel("qwen3-1.7b")).rejects.toBeTruthy();
    expect(useStore.getState().localSwitch).toBeNull();
    expect(useStore.getState().session?.model).toBe("claude-opus-4-8");
  });

  it("leaves the tab now in view alone when a switch lands after a tab change", async () => {
    useStore.setState({ session: chat("tab-a", "claude-opus-4-8") });
    let land: (info: ReturnType<typeof chat>) => void = () => {};
    ipc.setModel.mockImplementationOnce(() => new Promise((resolve) => (land = resolve)));

    const switching = useStore.getState().changeModel("gpt-5");
    // The user moves to another tab before the backend answers.
    useStore.setState({ session: chat("tab-b", "claude-opus-4-8") });
    land(chat("tab-a", "gpt-5"));
    await switching;

    expect(useStore.getState().session).toMatchObject({
      session_id: "tab-b",
      model: "claude-opus-4-8",
    });
    expect(useStore.getState().infos["tab-a"].model).toBe("gpt-5");
  });
});

describe("store: local model load status", () => {
  it("creates the switch state for a load it didn't initiate (startup restore)", () => {
    // No switchToLocalModel ran — the event alone must surface the loading UI.
    useStore.getState().setLocalStatus({ model: "qwen3-1.7b", phase: "starting" });
    expect(useStore.getState().localSwitch).toMatchObject({
      model: "qwen3-1.7b",
      phase: "starting",
    });

    // Later phases update in place, keeping the original start time.
    const started = useStore.getState().localSwitch!.startedAt;
    useStore.getState().setLocalStatus({ model: "qwen3-1.7b", phase: "loading" });
    expect(useStore.getState().localSwitch).toMatchObject({
      phase: "loading",
      startedAt: started,
    });
  });

  it("clears the switch state when the load ends (ready or error)", () => {
    useStore.getState().setLocalStatus({ model: "qwen3-1.7b", phase: "loading" });
    useStore.getState().setLocalStatus({ model: "qwen3-1.7b", phase: "ready" });
    expect(useStore.getState().localSwitch).toBeNull();

    // A load that dies mid-way (backend emits "error") must not stick either.
    useStore.getState().setLocalStatus({ model: "qwen3-1.7b", phase: "starting" });
    useStore.getState().setLocalStatus({ model: "qwen3-1.7b", phase: "error" });
    expect(useStore.getState().localSwitch).toBeNull();
  });
});

describe("store: code review", () => {
  // startCodeReview needs a current session with a thread to write into.
  const seedSession = () =>
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      infos: { s1: { ...ipc.sampleSession, session_id: "s1" } },
      threads: { s1: [] },
    });

  it("runs a review, lands the exchange in the thread, and clears its state", async () => {
    seedSession();
    useStore.getState().startCodeReview();
    // The card and running status appear synchronously, before the IPC settles.
    expect(useStore.getState().codeReview["s1"]).toBeDefined();
    expect(useStore.getState().runStatus["s1"]).toBe("running");
    expect(ipc.runCodeReview).toHaveBeenCalledWith("s1", undefined);

    // Once the (mocked) review resolves: the user+assistant pair is appended,
    // the card is cleared, and the chat settles back to read (it's in view).
    await vi.waitFor(() => {
      const thread = useStore.getState().threads["s1"];
      expect(thread.some((it) => it.kind === "assistant" && it.text.includes("no findings"))).toBe(
        true,
      );
    });
    expect(useStore.getState().codeReview["s1"]).toBeUndefined();
    expect(useStore.getState().fleets["s1"]).toBeUndefined();
    expect(useStore.getState().runStatus["s1"]).toBeUndefined();
  });

  it("passes a base branch through to the backend", () => {
    seedSession();
    useStore.getState().startCodeReview("main");
    expect(ipc.runCodeReview).toHaveBeenCalledWith("s1", "main");
  });

  it("won't start a second review while the chat is already running", () => {
    seedSession();
    useStore.setState({ runStatus: { s1: "running" } });
    useStore.getState().startCodeReview();
    expect(ipc.runCodeReview).not.toHaveBeenCalled();
  });

  it("a nothing-to-review result leaves a notice, not an exchange", async () => {
    seedSession();
    ipc.runCodeReview.mockResolvedValueOnce({
      status: "nothing",
      user: "",
      assistant: "",
      findings: 0,
      tokens_used: 0,
    });
    useStore.getState().startCodeReview();
    await vi.waitFor(() => {
      const thread = useStore.getState().threads["s1"];
      expect(thread.some((it) => it.kind === "notice" && /no changes/i.test(it.text))).toBe(true);
    });
  });

  it("progress ingestion only updates a live card, and activity is capped", () => {
    seedSession();
    // No card yet: a stray progress event is ignored.
    useStore.getState().ingestCodeReviewProgress({
      session: "s1",
      step: "find",
      index: 0,
      total: 3,
      agents: [],
    });
    expect(useStore.getState().codeReview["s1"]).toBeUndefined();

    // With a card, progress advances it and activity rolls with a cap.
    useStore.setState({ codeReview: { s1: { step: "", index: 0, total: 0, activity: "" } } });
    useStore.getState().ingestCodeReviewProgress({
      session: "s1",
      step: "verify",
      index: 1,
      total: 3,
      agents: [],
    });
    expect(useStore.getState().codeReview["s1"]).toMatchObject({ step: "verify", index: 1 });
    expect(useStore.getState().threads["s1"].some((it) => it.kind === "stage")).toBe(false);

    // On a combo the step names its model, in the thread and on the card.
    useStore.getState().ingestCodeReviewProgress({
      session: "s1", step: "verify", index: 1, total: 3, agents: [], stage: "verify", model: "checker",
    });
    expect(useStore.getState().codeReview["s1"]).toMatchObject({ model: "checker" });
    expect(useStore.getState().threads["s1"].filter((it) => it.kind === "stage")).toMatchObject([
      { steps: [{ stage: "verify", model: "checker" }] },
    ]);

    useStore.getState().ingestCodeReviewActivity("s1", "x".repeat(500), false);
    expect(useStore.getState().codeReview["s1"]!.activity.length).toBeLessThanOrEqual(120);
  });
});

describe("store: token coalescing", () => {
  const seed = (id = "s1") =>
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: id },
      infos: { [id]: { ...ipc.sampleSession, session_id: id } },
      threads: { [id]: [{ id: "a", kind: "assistant", text: "", streaming: true }] },
    });
  const text = (id = "s1") =>
    (useStore.getState().threads[id] ?? [])
      .flatMap((it) => (it.kind === "assistant" ? [it.text] : []))
      .join("|");

  it("buffers a burst and lands it as one thread update on the timer", () => {
    vi.useFakeTimers();
    try {
      seed();
      const before = useStore.getState().threads.s1;
      useStore.getState().ingestToken("s1", "Hel");
      useStore.getState().ingestToken("s1", "lo");
      useStore.getState().ingestToken("s1", ", world");
      // Nothing has touched the store yet — same array identity.
      expect(useStore.getState().threads.s1).toBe(before);
      expect(useStore.getState().liveTokens.s1 ?? 0).toBe(0);

      let renders = 0;
      const unsub = useStore.subscribe(() => renders++);
      vi.advanceTimersByTime(50);
      unsub();
      expect(renders).toBe(1); // three tokens, one copy
      expect(text()).toBe("Hello, world");
      expect(useStore.getState().liveTokens.s1).toBeCloseTo("Hello, world".length / 4);
    } finally {
      vi.useRealTimers();
    }
  });

  it("flushes pending tokens ahead of any other store mutation, keeping order", () => {
    vi.useFakeTimers();
    try {
      seed();
      useStore.getState().ingestToken("s1", "I'll look");
      // A tool start arrives before the timer: the preamble must settle into
      // its bubble BEFORE the chip, exactly as if every token had landed alone.
      useStore.getState().ingestTool({ session: "s1", name: "read_file", phase: "start", detail: "{}" });
      expect(useStore.getState().threads.s1.map((it) => it.kind)).toEqual(["assistant", "tool"]);
      expect(useStore.getState().threads.s1[0]).toMatchObject({ text: "I'll look", streaming: false });
      expect(vi.getTimerCount()).toBe(0); // the flush cancelled its own timer

      // Tokens after the tool end land in the fresh bubble, not the old one.
      useStore.getState().ingestTool({ session: "s1", name: "read_file", phase: "end", detail: "ok" });
      useStore.getState().ingestToken("s1", "Found it");
      useStore.getState().flushTokens();
      expect(text()).toBe("I'll look|Found it");
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps sessions apart and drops tokens for a session with no cached thread", () => {
    vi.useFakeTimers();
    try {
      seed("a");
      useStore.setState({
        threads: {
          a: [{ id: "a", kind: "assistant", text: "", streaming: true }],
          b: [{ id: "b", kind: "assistant", text: "", streaming: true }],
        },
      });
      useStore.getState().ingestToken("a", "A1");
      useStore.getState().ingestToken("b", "B1");
      useStore.getState().ingestToken("evicted", "lost");
      useStore.getState().ingestToken("a", "A2");
      vi.advanceTimersByTime(50);
      expect(text("a")).toBe("A1A2");
      expect(text("b")).toBe("B1");
      // No stub thread is conjured for a session that isn't cached (same rule
      // the per-event path always applied).
      expect(useStore.getState().threads.evicted).toBeUndefined();
      expect(useStore.getState().liveTokens.evicted).toBeUndefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it("a turn's end never races its own tokens", async () => {
    let finishTurn!: (v: string) => void;
    ipc.runTurn.mockImplementationOnce(() => new Promise((r) => (finishTurn = r)));
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1" },
      infos: { s1: { ...ipc.sampleSession, session_id: "s1" } },
      threads: { s1: [] },
    });
    useStore.getState().send("go");
    useStore.getState().ingestToken("s1", "streamed reply");
    finishTurn("streamed reply"); // the backend returns the same text it streamed
    await vi.waitFor(() => expect(useStore.getState().runStatus.s1).toBeUndefined());
    // The buffered text settled into the bubble (not lost, not duplicated).
    expect(text()).toBe("streamed reply");
  });
});

describe("store: thread cache under many running sessions", () => {
  const info = (id: string) => ({ ...ipc.sampleSession, session_id: id });
  const bubble = (id: string): import("../features/chat/thread").Item[] => [
    { id: `${id}-a`, kind: "assistant", text: `${id} says`, streaming: true },
  ];

  it("protects only the most recently active running sessions (plus the current one)", async () => {
    // Nine background chats mid-turn — a fleet — plus the one in view.
    const ids = ["r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9"];
    useStore.setState({
      session: info("cur"),
      infos: Object.fromEntries([...ids, "cur"].map((id) => [id, info(id)])),
      threads: Object.fromEntries([...ids, "cur"].map((id) => [id, bubble(id)])),
      runStatus: Object.fromEntries(ids.map((id) => [id, "running" as const])),
      queues: { r1: [{ text: "later", attachments: [] }] },
    });
    // r1 is the oldest by insertion but just swung a tool — activity ranks it
    // first; r2/r3 (old, idle) are the ones released.
    useStore.getState().ingestTool({ session: "r1", name: "git", phase: "start", detail: "" });
    await useStore.getState().startNewSession();

    const kept = Object.keys(useStore.getState().threads);
    expect(kept).toContain("new-session-id");
    expect(kept).toContain("r1");
    expect(kept).not.toContain("r2");
    expect(kept).not.toContain("r3");
    expect(kept.filter((id) => id.startsWith("r"))).toHaveLength(6);
    // "cur" is no longer current and not running: it's a plain cached thread,
    // and the cap is already spent on protected ones.
    expect(kept).not.toContain("cur");

    // The evicted chats are still running: their live state stays put — only
    // the (rebuildable) thread was released.
    expect(useStore.getState().infos.r2).toBeDefined();
    expect(useStore.getState().queues.r1).toHaveLength(1);
    expect(useStore.getState().runStatus.r2).toBe("running");

    // Tokens for an evicted session are dropped safely — no stub thread.
    useStore.getState().ingestToken("r2", "still going");
    useStore.getState().flushTokens();
    expect(useStore.getState().threads.r2).toBeUndefined();
  });

  it("a running chat whose thread was released rebuilds it from the persisted transcript when viewed", async () => {
    useStore.setState({
      session: info("cur"),
      infos: { cur: info("cur"), bg: info("bg") },
      threads: { cur: [] },
      runStatus: { bg: "running" },
    });
    // Mid-turn: the view can't read the agent, but the DB can be read.
    ipc.resumeSession.mockResolvedValueOnce({ info: info("bg"), messages: [], running: true });
    ipc.sessionMessages.mockResolvedValueOnce([
      { role: "user", content: "long task" },
      { role: "assistant", content: "step one done" },
    ]);
    await useStore.getState().resume("bg");
    expect(ipc.sessionMessages).toHaveBeenCalledWith("bg");
    const kinds = useStore.getState().threads.bg.map((it) => it.kind);
    expect(kinds).toEqual(["user", "assistant", "assistant"]);
    expect(useStore.getState().threads.bg[2]).toMatchObject({ streaming: true, partial: true });

    // The rest of the reply streams into the reopened bubble.
    useStore.getState().ingestToken("bg", " and two");
    useStore.getState().flushTokens();
    expect(useStore.getState().threads.bg[2]).toMatchObject({ text: " and two" });
  });

  it("a running chat that still has its thread is never re-read from the transcript", async () => {
    useStore.setState({
      session: info("cur"),
      infos: { cur: info("cur"), bg: info("bg") },
      threads: { cur: [], bg: bubble("bg") },
      runStatus: { bg: "running" },
    });
    ipc.resumeSession.mockResolvedValueOnce({ info: info("bg"), messages: [], running: true });
    await useStore.getState().resume("bg");
    expect(ipc.sessionMessages).not.toHaveBeenCalled();
    expect(useStore.getState().threads.bg).toHaveLength(1);
  });

  it("a session switch trims staged snippets and preview errors along with threads", async () => {
    useStore.setState({
      session: info("cur"),
      infos: { cur: info("cur"), old: info("old") },
      threads: { old: [], a: [], b: [], c: [], cur: [] },
      snippets: { old: [{ path: "x.ts", start: 1, end: 2, code: "let x" }], cur: [] },
      previewErrors: { old: "boom", cur: undefined },
    });
    await useStore.getState().startNewSession();
    expect(useStore.getState().threads.old).toBeUndefined();
    expect(useStore.getState().snippets.old).toBeUndefined();
    expect(useStore.getState().previewErrors).not.toHaveProperty("old");
  });
});

describe("retainFleets", () => {
  it("keeps a fleet as long as the chat it runs in is cached or running", async () => {
    const { retainFleets, fleetsFor } = await import("./store");
    const lane = { name: "a", id: "l", status: "running" as const, activity: "", tail: "", tokens: 0 };
    const fleets = {
      "fleet-1": { session: "kept", source: "turn" as const, focused: null, lanes: [lane] },
      "fleet-2": { session: "gone", source: "turn" as const, focused: null, lanes: [lane] },
      "fleet-3": { session: "kept", source: "review" as const, focused: null, lanes: [lane] },
    };
    // Keyed by fleet id, so a sweep keyed by session id would drop every one;
    // the fleet's own session is what decides.
    const kept = retainFleets(fleets, new Set(["kept"]));
    expect(Object.keys(kept)).toEqual(["fleet-1", "fleet-3"]);
    expect(fleetsFor(kept, "kept").map(([id]) => id)).toEqual(["fleet-1", "fleet-3"]);
    expect(fleetsFor(kept, "gone")).toEqual([]);
  });
});

describe("capThreadSessions", () => {
  it("ranks running sessions by activity, then by recency of insertion", async () => {
    const { capThreadSessions } = await import("./store");
    const threads = Object.fromEntries(
      ["a", "b", "c", "d", "e", "f", "g", "h"].map((id) => [id, [] as import("../features/chat/thread").Item[]]),
    );
    const runStatus = Object.fromEntries(Object.keys(threads).map((id) => [id, "running" as const]));
    // "a" is oldest but most active; with no other activity the newest six
    // by insertion fill the remaining protected slots.
    const kept = Object.keys(capThreadSessions(threads, runStatus, "cur", new Map([["a", 10]])));
    expect(kept).toEqual(["a", "d", "e", "f", "g", "h"]);
  });
});

describe("store: chat tabs", () => {
  const W = ipc.sampleSession.workspace;
  const info = (id: string) => ({ ...ipc.sampleSession, session_id: id });
  const summary = (id: string) => ({
    id,
    workspace: W,
    model: "m",
    created_at: 1,
    title: id,
    message_count: 2,
    review_status: "" as const,
    source: "",
  });
  /** Make `resume(id)` answer with a cold transcript for that id. */
  const coldResume = () =>
    ipc.resumeSession.mockImplementation(async (id = "") => ({
      info: info(id),
      messages: [],
      running: false,
    }));
  const tabs = () => useStore.getState().chatTabs[W];

  it("a new chat opens as a tab in its project's strip, persisted", async () => {
    await useStore.getState().startNewSession();
    expect(tabs()).toEqual(["new-session-id"]);
    expect(getUi("chatTabs")).toEqual({ [W]: ["new-session-id"] });
  });

  it("opening a chat appends its tab once; reopening keeps the order", async () => {
    coldResume();
    useStore.setState({ session: info("a"), chatTabs: { [W]: ["a"] } });
    await useStore.getState().resume("b");
    await useStore.getState().resume("c");
    await useStore.getState().resume("b");
    expect(tabs()).toEqual(["a", "b", "c"]);
    expect(useStore.getState().session?.session_id).toBe("b");
  });

  it("closing a background tab leaves the visible chat alone", async () => {
    useStore.setState({ session: info("a"), chatTabs: { [W]: ["a", "b"] } });
    await useStore.getState().closeTab("b");
    expect(tabs()).toEqual(["a"]);
    expect(ipc.resumeSession).not.toHaveBeenCalled();
    expect(useStore.getState().session?.session_id).toBe("a");
  });

  it("closing the visible chat lands on its right neighbour, else its left", async () => {
    coldResume();
    useStore.setState({ session: info("b"), chatTabs: { [W]: ["a", "b", "c"] } });
    await useStore.getState().closeTab("b");
    expect(tabs()).toEqual(["a", "c"]);
    expect(useStore.getState().session?.session_id).toBe("c");

    await useStore.getState().closeTab("c");
    expect(tabs()).toEqual(["a"]);
    expect(useStore.getState().session?.session_id).toBe("a");
  });

  it("closing the last tab opens a fresh chat — unless it already is one", async () => {
    // "a" has history, so closing it leaves nothing to show: mint a new chat.
    useStore.setState({ session: info("a"), sessions: [summary("a")], chatTabs: { [W]: ["a"] } });
    await useStore.getState().closeTab("a");
    expect(ipc.newSession).toHaveBeenCalledOnce();
    expect(tabs()).toEqual(["new-session-id"]);

    // The fresh chat is the only tab and untouched: closing it stays put
    // rather than minting orphans.
    await useStore.getState().closeTab("new-session-id");
    expect(ipc.newSession).toHaveBeenCalledOnce();
    expect(tabs()).toEqual(["new-session-id"]);
  });

  it("close others keeps one tab and shows it", async () => {
    coldResume();
    useStore.setState({ session: info("a"), chatTabs: { [W]: ["a", "b", "c"] } });
    await useStore.getState().closeOtherTabs("c");
    expect(tabs()).toEqual(["c"]);
    expect(useStore.getState().session?.session_id).toBe("c");
  });

  it("close to the right drops the tabs after it, showing it if the visible chat went", async () => {
    coldResume();
    useStore.setState({ session: info("a"), chatTabs: { [W]: ["a", "b", "c", "d"] } });
    await useStore.getState().closeTabsRight("c");
    expect(tabs()).toEqual(["a", "b", "c"]);
    expect(useStore.getState().session?.session_id).toBe("a"); // untouched

    await useStore.getState().closeTabsRight("b");
    expect(tabs()).toEqual(["a", "b"]);
    expect(useStore.getState().session?.session_id).toBe("a");

    useStore.setState({ session: info("b") });
    await useStore.getState().closeTabsRight("a");
    expect(tabs()).toEqual(["a"]);
    expect(useStore.getState().session?.session_id).toBe("a");
  });

  it("deleting chats drops their tabs; deleting the visible one lands on a survivor", async () => {
    coldResume();
    useStore.setState({ session: info("b"), chatTabs: { [W]: ["a", "b", "c"] } });
    await useStore.getState().removeSessions(["b", "c"]);
    expect(tabs()).toEqual(["a"]);
    expect(useStore.getState().session?.session_id).toBe("a");
    expect(ipc.newSession).not.toHaveBeenCalled();
  });

  it("pruning sheds tabs the history doesn't know, keeping the visible chat", () => {
    useStore.setState({
      session: info("fresh"),
      sessions: [summary("a")],
      chatTabs: { [W]: ["a", "gone", "fresh"], "/other": ["stale"] },
    });
    useStore.getState().pruneTabs();
    expect(useStore.getState().chatTabs).toEqual({ [W]: ["a", "fresh"] });
    expect(getUi("chatTabs")).toEqual({ [W]: ["a", "fresh"] });
  });
});

describe("store: renaming a chat", () => {
  it("patches the listed title at once, writes it, then re-reads the list and snapshot", async () => {
    useStore.setState({
      sessions: [{ id: "a", workspace: "/w", model: "m", created_at: 1, title: "first words", message_count: 2, review_status: "", source: "" }],
    });
    await useStore.getState().renameSession("a", "  Parser flake ");
    expect(ipc.renameSession).toHaveBeenCalledWith("a", "Parser flake");
    expect(ipc.listSessions).toHaveBeenCalled();
    expect(ipc.threadsSnapshot).toHaveBeenCalled();
  });

  it("a blank name clears the custom title without touching the list", async () => {
    useStore.setState({
      sessions: [{ id: "a", workspace: "/w", model: "m", created_at: 1, title: "first words", message_count: 2, review_status: "", source: "" }],
    });
    ipc.listSessions.mockResolvedValueOnce([] as never);
    await useStore.getState().renameSession("a", "   ");
    expect(ipc.renameSession).toHaveBeenCalledWith("a", "");
  });
});

describe("store: chat tabs, hardened", () => {
  const W = ipc.sampleSession.workspace;
  const info = (id: string) => ({ ...ipc.sampleSession, session_id: id });

  it("moveTab reorders within the strip and persists; a no-op move writes nothing", () => {
    useStore.setState({ chatTabs: { [W]: ["a", "b", "c"] } });
    useStore.getState().moveTab("c", "a");
    expect(useStore.getState().chatTabs[W]).toEqual(["c", "a", "b"]);
    expect(getUi("chatTabs")).toEqual({ [W]: ["c", "a", "b"] });
    const before = useStore.getState().chatTabs;
    useStore.getState().moveTab("c", "a");
    expect(useStore.getState().chatTabs).toBe(before);
  });

  it("removing a project drops its strip", async () => {
    useStore.setState({ chatTabs: { [W]: ["a"], "/gone": ["x", "y"] } });
    await useStore.getState().removeProject("/gone");
    expect(useStore.getState().chatTabs).toEqual({ [W]: ["a"] });
  });

  it("closing the visible chat falls back to a fresh chat when its neighbour won't open", async () => {
    ipc.resumeSession.mockRejectedValueOnce(new Error("no such session"));
    useStore.setState({ session: info("a"), chatTabs: { [W]: ["a", "b"] } });
    await useStore.getState().closeTab("a");
    expect(ipc.newSession).toHaveBeenCalledOnce();
    expect(useStore.getState().session?.session_id).toBe("new-session-id");
    // The dead neighbour is gone from the strip too.
    expect(useStore.getState().chatTabs[W]).toEqual(["new-session-id"]);
  });

  it("refreshHistory says whether the list loaded, keeping the old one when it didn't", async () => {
    useStore.setState({ sessions: [{ id: "keep", workspace: W, model: "m", created_at: 1, title: "t", message_count: 1, review_status: "", source: "" }] });
    ipc.listSessions.mockRejectedValueOnce("backend away");
    expect(await useStore.getState().refreshHistory()).toBe(false);
    expect(useStore.getState().sessions.map((s) => s.id)).toEqual(["keep"]);
    expect(useStore.getState().historyError).toBe("backend away");
    expect(await useStore.getState().refreshHistory()).toBe(true);
    expect(useStore.getState().historyError).toBeNull();
  });
});

describe("store: entering a project opens its loose ends as tabs", () => {
  const now = Math.floor(Date.now() / 1000);
  // The fresh chat a project opens with roots in that project.
  beforeEach(() => {
    ipc.newSession.mockImplementation(async () => ({ ...ipc.sampleSession, session_id: "new-session-id", workspace: "/w" }));
  });
  const entry = (id: string, workspace: string, extra: Partial<ThreadEntry> = {}): ThreadEntry => ({
    id,
    workspace,
    model: "m",
    created_at: now - 86_400,
    last_activity_at: now - 3_600,
    title: id,
    last_reply: "",
    message_count: 2,
    mid_turn: false,
    finished_at: 0,
    review_status: "",
    seen_at: 0,
    ...extra,
  });

  it("opens open threads (needs you first, then newest), skipping finished ones", async () => {
    ipc.threadsSnapshot.mockResolvedValue({
      entries: [
        entry("older", "/w", { last_activity_at: now - 7_200 }),
        entry("newer", "/w"),
        // The reply never arrived: needs the user, so it leads.
        entry("dangling", "/w", { mid_turn: true, last_activity_at: now - 10_000 }),
        entry("done", "/w", { finished_at: now - 60 }),
        entry("elsewhere", "/other"),
      ],
      running: [],
    });
    await useStore.getState().prepareProject("/w");
    expect(useStore.getState().chatTabs["/w"]).toEqual(["dangling", "newer", "older", "new-session-id"]);
    expect(useStore.getState().chatTabs["/other"]).toBeUndefined();
  });

  it("keeps tabs already open where they were, adding only what's missing", async () => {
    ipc.threadsSnapshot.mockResolvedValue({
      entries: [entry("a", "/w"), entry("b", "/w", { last_activity_at: now - 7_200 })],
      running: [],
    });
    useStore.setState({ chatTabs: { "/w": ["b", "mine"] } });
    await useStore.getState().prepareProject("/w");
    expect(useStore.getState().chatTabs["/w"]).toEqual(["b", "mine", "a", "new-session-id"]);
  });

  it("a project with no open chats just gets the fresh chat", async () => {
    ipc.newSession.mockImplementation(async () => ({ ...ipc.sampleSession, session_id: "new-session-id", workspace: "/quiet" }));
    await useStore.getState().prepareProject("/quiet");
    expect(useStore.getState().chatTabs["/quiet"]).toEqual(["new-session-id"]);
  });
});
