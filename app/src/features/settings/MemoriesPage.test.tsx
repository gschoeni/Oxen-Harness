import { beforeEach, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import * as ipc from "../../test/ipcMock";
import { resetAll } from "../../test/utils";
import { useStore } from "../../lib/store";
import { ThreadItem } from "../chat/ThreadItem";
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
  expect(screen.getByRole("button", { name: /Review selected/ })).toBeDisabled();
  await userEvent.click(screen.getByRole("checkbox", { name: "Select Compiler" }));
  await userEvent.type(screen.getByRole("searchbox"), "lint");
  expect(screen.getByText(second.body)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /Review selected/ }));
  expect(ipc.reviewMemories).not.toHaveBeenCalled();
  expect(screen.getByText(first.body)).toBeInTheDocument();
  expect(screen.queryByText(second.body)).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: /Import selected/ }));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, ["a"], ["a", "b"], [], {});
});

it("shows a stale review error and never changes the selected version silently", async () => {
  ipc.reviewMemories.mockRejectedValueOnce("Refresh and review again");
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByRole("checkbox", { name: "Select Lint" }));
  await userEvent.click(screen.getByRole("button", { name: /Review selected/ }));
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
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, [], [], ["a"], {});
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

it("opens only pending versions, shows changes and preserves selections across a rescan", async () => {
  const changed = { ...second, changes: "-Old runner\n+New runner" };
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [changed, { ...first, dismissed: true }] });
  render(<MemoriesPage />);
  expect(await screen.findByText("New (1)")).toBeInTheDocument();
  expect(screen.queryByText("Compiler")).toBeNull();
  await userEvent.click(screen.getByText("Changes"));
  expect(screen.getByText("+New runner")).toBeInTheDocument();
  await userEvent.click(screen.getByLabelText("Select Lint"));
  await userEvent.click(screen.getByRole("button", {name: /Rescan/}));
  expect(await screen.findByLabelText("Select Lint")).toBeChecked();
  expect(ipc.memoryInbox).toHaveBeenCalledTimes(2);
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [{ ...second, revision:"next" }] });
  await userEvent.click(screen.getByRole("button", {name:/Rescan/}));
  await waitFor(() => expect(screen.getByLabelText("Select Lint")).not.toBeChecked());
  expect(screen.getByRole("status")).toHaveTextContent("changed");
});

it("edits a copy and sends the exact draft only after explicit model consent", async () => {
  ipc.memoryDestination.mockResolvedValue("primary · test.local");
  ipc.adviseMemories.mockResolvedValue([{note:1, kind:"outdated",reason:"Old command",replacement:"Run nextest"}]);
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByText("Edit copy"));
  const edit=screen.getByLabelText("Memory text");
  await userEvent.clear(edit);
  await userEvent.type(edit,"Edited locally");
  await userEvent.click(screen.getByText("Keep draft"));
  await userEvent.click(screen.getByRole("button",{name:/Review selected/}));
  await userEvent.click(screen.getByText("Ask model"));
  expect(await screen.findByText(/primary · test.local/)).toBeInTheDocument();
  expect(ipc.adviseMemories).not.toHaveBeenCalled();
  await userEvent.click(screen.getByText("Send for review"));
  expect(await screen.findByText("Old command")).toBeInTheDocument();
  expect(ipc.adviseMemories).toHaveBeenCalledWith(target,"primary · test.local",[{title:"Compiler",body:"Edited locally"}]);
  await userEvent.click(screen.getByText("Use suggestion"));
  expect(ipc.reviewMemories).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button",{name:/Import selected/}));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target,["a"],["a","b"],[],{a:"Run nextest"});
});

it("opens just the recalled copies from the chat and lets the user correct one",async()=>{
  ipc.memoryInbox.mockResolvedValue({...inbox,saved:[first,second],available:[]});
  useStore.setState({threads:{[target.session]:[]}});
  useStore.getState().ingestMemoriesUsed({session:target.session,revisions:["b"]});
  const item=useStore.getState().threads[target.session][0];
  render(<ThreadItem item={item} />);
  await userEvent.click(screen.getByText("Used 1 project memory"));
  expect(useStore.getState().settingsPage).toBe("memories");
  render(<MemoriesPage/>);
  expect(await screen.findByText("Strict checks")).toBeInTheDocument();
  expect(screen.queryByText(first.body)).toBeNull();
  await userEvent.click(screen.getByText("Edit copy"));
  await userEvent.type(screen.getByLabelText("Memory text")," only");
  await userEvent.click(screen.getByText("Save copy"));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target,[],[],[],{b:"Strict checks only"});
});

it("only merges the proposed pair when requested, without importing other drafts", async () => {
  ipc.memoryDestination.mockResolvedValue("reviewer");
  ipc.adviseMemories.mockResolvedValue([
    { note: 1, related: 2, kind: "duplicate", reason: "Shared command", replacement: "Combined guidance" },
  ]);
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByLabelText("Select Compiler"));
  await userEvent.click(screen.getByLabelText("Select Lint"));
  await userEvent.click(screen.getByText("Review selected (2)"));
  await userEvent.click(screen.getByText("Ask model"));
  await userEvent.click(await screen.findByText("Send for review"));
  expect(await screen.findByText("Shared command")).toBeInTheDocument();
  expect(screen.getByText("Import selected (2)")).toBeEnabled();
  await userEvent.click(screen.getByText("Merge drafts"));
  expect(ipc.reviewMemories).not.toHaveBeenCalled();
  expect(screen.queryByText(second.body)).toBeNull();
  await userEvent.click(screen.getByText("Import selected (1)"));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, ["a"], ["a", "b"], [], { a: "Combined guidance" });
});

it("warns before sharing a probable credential and keeps review local", async () => {
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [{ ...first, body: "API_KEY=fixture_only" }] });
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByLabelText("Select Compiler"));
  await userEvent.click(screen.getByText("Review selected (1)"));
  expect(screen.getByText("Ask model").closest("button")).toBeDisabled();
  expect(ipc.adviseMemories).not.toHaveBeenCalled();
});

it("selects a filtered group without adding its hidden sibling or clearing another group", async () => {
  const other = { ...first, revision: "c", title: "Release", body: "Prepare the build" };
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [...inbox.available, other] });
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByLabelText("Select Lint"));
  await userEvent.type(screen.getByRole("searchbox"), "Compiler");
  await userEvent.click(screen.getByRole("button", { name: "Select visible Claude notes" }));
  expect(screen.getByText("1 selected outside this view")).toBeInTheDocument();
  await userEvent.click(screen.getByText("Review selected (2)"));
  expect(screen.getByText(first.body)).toBeInTheDocument();
  expect(screen.getByText(second.body)).toBeInTheDocument();
  expect(screen.queryByText("Prepare the build")).toBeNull();
});

it("reviews one source including skipped notes without dismissing the other", async () => {
  ipc.memoryInbox.mockResolvedValue({ ...inbox, available: [{ ...first, dismissed: true }, second] });
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Review Claude (1)" }));
  expect(ipc.reviewMemories).not.toHaveBeenCalled();
  expect(screen.getByText(first.body)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /Import selected/ }));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, ["a"], [], [], {});
});

it("saves explicitly scoped native notes, changes learning and undoes by revision", async () => {
  ipc.memoryInbox.mockResolvedValue({ ...inbox, mode: "auto", undo: "current" });
  render(<MemoriesPage />);
  await userEvent.selectOptions(await screen.findByLabelText("Learning"), "manual");
  expect(ipc.manageMemory).toHaveBeenCalledWith(target, { action: "mode", mode: "manual" });
  await userEvent.click(await screen.findByRole("button", { name: "Add memory" }));
  const text = screen.getByLabelText("Memory text");
  await userEvent.click(text);
  await userEvent.paste("Use pnpm");
  expect(screen.getByLabelText("All projects")).not.toBeChecked();
  await userEvent.click(screen.getByRole("button", { name: "Save memory" }));
  expect(ipc.manageMemory).toHaveBeenCalledWith(target, { action: "add", body: "Use pnpm", personal: false });
  await userEvent.click(await screen.findByRole("button", { name: "Undo last save" }));
  expect(ipc.manageMemory).toHaveBeenCalledWith(target, { action: "undo", revision: "current" });
});

it("keeps the source restriction after going back to refine an import", async () => {
  render(<MemoriesPage />);
  await userEvent.click(await screen.findByRole("button", { name: "Review Claude (1)" }));
  await userEvent.click(screen.getByText("Back to notes"));
  await userEvent.click(screen.getByText("Review selected (1)"));
  await userEvent.click(screen.getByRole("button", { name: /Import selected/ }));
  expect(ipc.reviewMemories).toHaveBeenCalledWith(target, ["a"], ["a"], [], {});
});

it("requires confirmation before sending chat excerpts for assisted learning", async () => {
  render(<MemoriesPage />);
  await userEvent.selectOptions(await screen.findByLabelText("Learning"), "assisted");
  expect(ipc.manageMemory).not.toHaveBeenCalled();
  expect(screen.getByText(/eight recent project notes/i)).toBeInTheDocument();
  await userEvent.click(screen.getByText("Enable model review"));
  expect(ipc.manageMemory).toHaveBeenCalledWith(target, { action: "mode", mode: "assisted" });
});
