import { beforeEach, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import * as ipc from "../../test/ipcMock";
import { resetAll } from "../../test/utils";
import { useStore } from "../../lib/store";
import { MemoriesPage, MemoryNotice } from "./MemoriesPage";

const first = { title: "Compiler", body: "Use <b>fast</b> builds", source: "Claude", revision: "a", update: false, dismissed: false };
const second = { ...first, source: "Codex", title: "Lint", body: "Strict checks", revision: "b", update: true };
const inbox = { available: [first, second], saved: [], warnings: [] };
const target = { workspace: ipc.sampleSession.workspace, session: ipc.sampleSession.session_id };

beforeEach(() => {
  resetAll();
  useStore.setState({ session: ipc.sampleSession, settingsOpen: false });
  ipc.memoryInbox.mockResolvedValue(inbox);
});

it("offers a local review without previewing or importing automatically", async () => {
  render(<MemoryNotice />);
  await userEvent.click(await screen.findByRole("button", { name: "Review memories" }));
  expect(ipc.memoryInbox).toHaveBeenCalledWith(target, false);
  expect(screen.queryByText("Strict checks")).toBeNull();
  expect(ipc.reviewMemories).not.toHaveBeenCalled();
  expect(useStore.getState().settingsPage).toBe("memories");
});

it("skips only the current versions and hides the notice", async () => {
  render(<MemoryNotice />);
  const skip = await screen.findByRole("button", { name: "Skip these" });
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [] });
  await userEvent.click(skip);
  await waitFor(() => expect(screen.queryByText("Review memories")).toBeNull());
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, [], ["a", "b"], []);
});

it("previews literal text, keeps selection through search and imports exactly those revisions", async () => {
  render(<MemoriesPage />);
  expect(await screen.findByText(first.body)).toBeInTheDocument();
  expect(ipc.memoryInbox).toHaveBeenCalledWith(target, true);
  expect(screen.getByRole("button", { name: /Import selected/ })).toBeDisabled();
  await userEvent.click(screen.getByRole("checkbox", { name: "Select Compiler" }));
  await userEvent.type(screen.getByRole("searchbox"), "lint");
  expect(screen.getByText(second.body)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /Import selected/ }));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, ["a"], ["a", "b"], []);
});

it("shows a stale review error and never changes the selected version silently", async () => {
  ipc.reviewMemories.mockRejectedValueOnce("Refresh and review again");
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByRole("checkbox", { name: "Select Lint" }));
  await userEvent.click(screen.getByRole("button", { name: /Import selected/ }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Refresh and review again");
  expect(ipc.reviewMemories).toHaveBeenCalledTimes(1);
});

it("removes a saved copy only after confirmation", async () => {
  ipc.memoryInbox.mockResolvedValue({ ...inbox, saved: [first], available: [] });
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Forget" }));
  expect(ipc.reviewMemories).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: "Confirm removal" }));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, [], [], ["a"]);
});

it("keeps late previews from the previous project out of the new one", async () => {
  let release!: (data: typeof inbox) => void;
  ipc.memoryInbox.mockReturnValueOnce(new Promise((resolve) => { release = resolve; }));
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [second] });
  render(<MemoriesPage />);
  act(() => useStore.setState({ session: { ...ipc.sampleSession, workspace: "/other", session_id: "other" } }));
  expect(await screen.findByText(second.body)).toBeInTheDocument();
  await act(async () => release(inbox));
  expect(screen.queryByText(first.body)).toBeNull();
  expect(ipc.memoryInbox).toHaveBeenLastCalledWith({ workspace: "/other", session: "other" }, true);
});

it("refreshes the notice on focus when a new source appears", async () => {
  ipc.memoryInbox.mockResolvedValueOnce({ ...inbox, available: [] });
  render(<MemoryNotice />);
  expect(screen.queryByText("Review memories")).toBeNull();
  act(() => { window.dispatchEvent(new Event("focus")); });
  expect(await screen.findByText("Review memories")).toBeInTheDocument();
  expect(ipc.memoryInbox).toHaveBeenCalledTimes(2);
});

it("keeps a failed dismissal visible so a successful scan cannot disguise it", async () => {
  ipc.reviewMemories.mockRejectedValueOnce("Could not save these versions");
  render(<MemoryNotice />);
  await userEvent.click(await screen.findByRole("button", { name: "Skip these" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Could not save these versions");
  expect(screen.getByText("Review memories")).toBeEnabled();
});
