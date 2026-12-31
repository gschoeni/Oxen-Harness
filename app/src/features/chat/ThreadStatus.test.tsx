import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import { ThreadStatus } from "./ThreadStatus";
import { useStore } from "../../lib/store";
import * as ipc from "../../lib/ipc";
import { resetAll } from "../../test/utils";
import type { ThreadEntry } from "../../lib/types";

const NOW = Math.floor(Date.now() / 1000);

function entry(overrides: Partial<ThreadEntry> = {}): ThreadEntry {
  return {
    id: "cur",
    workspace: "/work/app",
    model: "m",
    created_at: NOW - 7_200,
    last_activity_at: NOW - 600,
    title: "fix the flaky test",
    last_reply: "",
    message_count: 8,
    mid_turn: false,
    finished_at: 0,
    review_status: "",
    seen_at: 0,
    ...overrides,
  };
}

function seedChat(e: ThreadEntry, running: string[] = []) {
  const snapshot = { entries: [e], running };
  useStore.setState({
    threadsSnapshot: snapshot,
    session: {
      model: "m",
      workspace: "/work/app",
      session_id: e.id,
      tokens_used: 0,
      context_tokens: 0,
      context_window: 200_000,
      compression_mode: "off",
      permission_mode: "relaxed",
    },
  });
  vi.mocked(ipc.threadsSnapshot).mockResolvedValue(snapshot);
}

let clipboardDescriptor: PropertyDescriptor | undefined;

function setClipboard(value: unknown) {
  Object.defineProperty(navigator, "clipboard", { value, configurable: true });
}

function setSessionId(sessionId: string) {
  const session = useStore.getState().session;
  if (!session) throw new Error("seedChat must set a session");
  useStore.setState({ session: { ...session, session_id: sessionId } });
}

beforeEach(() => {
  resetAll();
  clipboardDescriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard");
});

afterEach(() => {
  if (clipboardDescriptor) Object.defineProperty(navigator, "clipboard", clipboardDescriptor);
  else Reflect.deleteProperty(navigator, "clipboard");
  vi.useRealTimers();
});

describe("the chat's status strip", () => {
  it("shows where the thread stands and marks it finished in one click", async () => {
    seedChat(entry());
    render(<ThreadStatus />);
    expect(screen.getByText(/last reply/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Mark finished" }));
    await waitFor(() => expect(ipc.sessionFinish).toHaveBeenCalledWith("cur"));
  });

  it("offers no finish while the agent is running", () => {
    seedChat(entry(), ["cur"]);
    render(<ThreadStatus />);
    expect(screen.getByText("running")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Mark finished" })).toBeNull();
  });

  it("says when the agent is parked on an approval", () => {
    seedChat(entry(), ["cur"]);
    useStore.setState({ approvals: { cur: { id: "a1", session: "cur" } as never } });
    render(<ThreadStatus />);
    expect(screen.getByText("waiting on your approval")).toBeTruthy();
  });

  it("a finished thread can be reopened from its chat", async () => {
    seedChat(entry({ finished_at: NOW - 60 }));
    render(<ThreadStatus />);
    expect(screen.getByText(/^finished ·/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Reopen" }));
    await waitFor(() => expect(ipc.sessionReopen).toHaveBeenCalledWith("cur"));
  });

  it("leads with a session id copy chip", async () => {
    seedChat(entry({ id: "sess-0123456789abcdef" }));
    const writeText = vi.spyOn(navigator.clipboard, "writeText");
    const { container } = render(<ThreadStatus />);
    const chip = screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i });
    expect(container.querySelector(".chat-status")?.firstElementChild).toBe(chip);
    expect(chip.textContent).toContain("…89abcdef");
    await userEvent.click(chip);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("sess-0123456789abcdef"));
    expect(await screen.findByText("copied")).toBeTruthy();
    expect(ipc.sessionFinish).not.toHaveBeenCalled();
  });

  it("reports a denied clipboard write and lets the user retry", async () => {
    seedChat(entry({ id: "sess-0123456789abcdef" }));
    const writeText = vi.fn().mockRejectedValueOnce(new Error("denied")).mockResolvedValueOnce(undefined);
    setClipboard({ writeText });
    render(<ThreadStatus />);
    fireEvent.click(screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i }));
    expect(await screen.findByText("Copy failed")).toBeTruthy();
    const retry = screen.getByRole("button", {
      name: "Could not copy session id sess-0123456789abcdef. Click to retry",
    });
    expect(retry.getAttribute("title")).toBe("Could not copy session id sess-0123456789abcdef. Click to retry");
    expect(writeText).toHaveBeenCalledWith("sess-0123456789abcdef");
    fireEvent.click(retry);
    expect(await screen.findByText("copied")).toBeTruthy();
    expect(writeText).toHaveBeenCalledTimes(2);
  });

  it("reports failure when the clipboard is unavailable", async () => {
    seedChat(entry({ id: "sess-0123456789abcdef" }));
    setClipboard(undefined);
    render(<ThreadStatus />);
    fireEvent.click(screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i }));
    expect(await screen.findByText("Copy failed")).toBeTruthy();
    expect(
      screen.getByRole("button", {
        name: "Could not copy session id sess-0123456789abcdef. Click to retry",
      }),
    ).toBeTruthy();
  });

  it("treats a synchronous clipboard error as failure", async () => {
    seedChat(entry({ id: "sess-0123456789abcdef" }));
    setClipboard({
      writeText: () => {
        throw new Error("denied");
      },
    });
    render(<ThreadStatus />);
    fireEvent.click(screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i }));
    expect(await screen.findByText("Copy failed")).toBeTruthy();
  });

  it("clears copy feedback when the chat changes", async () => {
    seedChat(entry({ id: "sess-first" }));
    setClipboard({ writeText: vi.fn().mockRejectedValue(new Error("denied")) });
    const { rerender } = render(<ThreadStatus />);
    fireEvent.click(screen.getByRole("button", { name: /copy session id sess-first/i }));
    expect(await screen.findByText("Copy failed")).toBeTruthy();

    const second = entry({ id: "sess-second" });
    const secondSnapshot = { entries: [second], running: [] };
    await act(async () => {
      useStore.setState({ threadsSnapshot: secondSnapshot });
      setSessionId("sess-second");
      vi.mocked(ipc.threadsSnapshot).mockResolvedValue(secondSnapshot);
      rerender(<ThreadStatus />);
      await Promise.resolve();
    });
    expect(screen.getByRole("button", { name: /copy session id sess-second/i })).toBeTruthy();
    expect(screen.queryByText("Copy failed")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /copy session id sess-second/i }));
    expect(await screen.findByText("Copy failed")).toBeTruthy();
    const thirdSnapshot = { entries: [], running: ["sess-third"] };
    await act(async () => {
      useStore.setState({ threadsSnapshot: thirdSnapshot, runStatus: { "sess-third": "running" } });
      setSessionId("sess-third");
      vi.mocked(ipc.threadsSnapshot).mockResolvedValue(thirdSnapshot);
      rerender(<ThreadStatus />);
      await Promise.resolve();
    });
    expect(screen.getByRole("button", { name: /copy session id sess-third/i })).toBeTruthy();
    expect(screen.queryByText("Copy failed")).toBeNull();
  });

  it("resets copied feedback after 1.2 seconds", async () => {
    vi.useFakeTimers();
    seedChat(entry({ id: "sess-0123456789abcdef" }));
    setClipboard({ writeText: vi.fn().mockResolvedValue(undefined) });
    render(<ThreadStatus />);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i }));
      await Promise.resolve();
    });
    expect(screen.getByText("copied")).toBeTruthy();
    act(() => {
      vi.advanceTimersByTime(1200);
    });
    expect(screen.queryByText("copied")).toBeNull();
    expect(screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i })).toBeTruthy();
  });

  it("shows a new chat's first turn before the snapshot knows the thread", () => {
    // The snapshot only refreshes when a turn ends, so a brand-new chat's
    // first turn — which can run (or sit on a question) for a long time —
    // isn't in it yet.
    seedChat(entry({ id: "sess-0123456789abcdef" }));
    useStore.setState({
      threadsSnapshot: { entries: [], running: [] },
      runStatus: { "sess-0123456789abcdef": "running" },
    });
    vi.mocked(ipc.threadsSnapshot).mockResolvedValue({ entries: [], running: [] });
    render(<ThreadStatus />);
    expect(screen.getByRole("button", { name: /copy session id sess-0123456789abcdef/i })).toBeTruthy();
    expect(screen.getByText("running")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Mark finished" })).toBeNull();
  });

  it("renders nothing for a session the snapshot doesn't know", () => {
    useStore.setState({ threadsSnapshot: { entries: [], running: [] } });
    const { container } = render(<ThreadStatus />);
    expect(container.querySelector(".chat-status")).toBeNull();
  });
});
