import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import { RewindModal } from "./RewindModal";
import { useStore } from "../../lib/store";
import * as ipc from "../../test/ipcMock";
import { resetAll } from "../../test/utils";

const info = (id: string) => ({ ...ipc.sampleSession, session_id: id, workspace: "/w" });
const notices = (id: string) =>
  (useStore.getState().threads[id] ?? []).flatMap((item) => (item.kind === "notice" ? [item.text] : []));

beforeEach(() => {
  resetAll();
  ipc.rewindPoints.mockResolvedValue([
    { turn_seq: 1, preview: "set up the parser" },
    { turn_seq: 7, preview: "now break everything" },
  ]);
  ipc.rewindPlan.mockImplementation(async (_id, turnSeq) => ({
    changes: turnSeq === 7 ? [{ path: "src/parser.rs", action: "revert" as const }, { path: "junk.txt", action: "remove" as const }] : [],
  }));
  ipc.resumeSession.mockImplementation(async (id = "") => ({ info: info(id), messages: [], running: false }));
  useStore.setState({ session: info("s1"), chatTabs: { "/w": ["s1"] }, rewindFor: "s1", rewindUndo: null });
});

describe("RewindModal", () => {
  it("offers the newest message first and shows what a file restore would touch", async () => {
    render(<RewindModal chat="s1" />);
    const options = await screen.findAllByRole("option");
    expect(options.map((o) => o.textContent)).toEqual(["2now break everything", "1set up the parser"]);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    expect(await screen.findByText("src/parser.rs")).toBeInTheDocument();
    expect(screen.getByText("junk.txt").closest("li")).toHaveTextContent("Removed");
    expect(screen.getByRole("button", { name: "Chat and files" })).toBeEnabled();
  });

  it("a point with no file changes offers a plain rewind only", async () => {
    render(<RewindModal chat="s1" />);
    await userEvent.click(await screen.findByRole("option", { name: /set up the parser/ }));
    expect(await screen.findByText("No file changes since then.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Chat and files" })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Rewind" }));
    await waitFor(() => expect(ipc.rewindSession).toHaveBeenCalledWith("s1", 1, false));
  });

  it("restoring files moves the tab to the fork and arms the undo", async () => {
    ipc.rewindSession.mockResolvedValue({
      view: { info: info("fork"), messages: [], running: false },
      restored: [{ path: "src/parser.rs", action: "revert" }],
      undo_token: "abc1234",
    });
    render(<RewindModal chat="s1" />);
    await userEvent.click(await screen.findByRole("button", { name: "Chat and files" }));

    await waitFor(() => expect(useStore.getState().rewindFor).toBeNull());
    expect(ipc.rewindSession).toHaveBeenCalledWith("s1", 7, true);
    const state = useStore.getState();
    expect(state.session?.session_id).toBe("fork");
    expect(state.chatTabs["/w"]).toEqual(["fork"]);
    expect(state.rewindUndo).toEqual({ session: "fork", token: "abc1234", files: 1 });
    expect(notices("fork").join(" ")).toContain("restored 1 file");

    ipc.undoRewind.mockResolvedValue([{ path: "src/parser.rs", action: "revert" }]);
    await useStore.getState().undoRewind();
    expect(ipc.undoRewind).toHaveBeenCalledWith("fork", "abc1234");
    expect(useStore.getState().rewindUndo).toBeNull();
  });

  it("a refused rewind stays open and says why", async () => {
    ipc.rewindSession.mockRejectedValue("this chat is mid-turn — stop it before rewinding");
    render(<RewindModal chat="s1" />);
    await userEvent.click(await screen.findByRole("button", { name: "Chat and files" }));
    expect(await screen.findByText(/mid-turn — stop it/)).toBeInTheDocument();
    expect(useStore.getState().rewindFor).toBe("s1");
  });
});
