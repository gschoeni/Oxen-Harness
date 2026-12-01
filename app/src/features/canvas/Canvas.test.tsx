import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import { Canvas } from "./Canvas";
import { useStore } from "../../lib/store";
import * as ipc from "../../test/ipcMock";
import { resetAll } from "../../test/utils";

/** The project file's text, as the asset protocol would serve it. */
const disk = { text: "<h1>from disk</h1>" };
const fetchMock = vi.fn(async (url: string) => ({
  ok: true,
  statusText: "OK",
  text: async () => `${disk.text}<!-- ${url} -->`,
}));

beforeEach(() => {
  resetAll();
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockClear();
  useStore.setState({ session: { ...ipc.sampleSession, session_id: "s1", workspace: "/w" } });
});
afterEach(() => vi.unstubAllGlobals());

describe("Canvas", () => {
  it("shows a project file's current text and follows its edits", async () => {
    act(() =>
      useStore.getState().ingestCanvas({
        session: "s1",
        id: "site-index-html",
        title: "index.html",
        format: "html",
        language: null,
        content: "<h1>as sent</h1>",
        path: "site/index.html",
      }),
    );
    render(<Canvas />);
    const frame = () => screen.getByTitle("canvas document") as HTMLIFrameElement;
    // The call's content is the placeholder until the file is read.
    expect(frame().getAttribute("srcdoc")).toContain("as sent");
    await waitFor(() => expect(frame().getAttribute("srcdoc")).toContain("from disk"));
    expect(fetchMock.mock.calls[0][0]).toContain("asset://localhost//w/site/index.html");

    // The agent edits the file: the watcher batch names it, and the panel re-reads.
    disk.text = "<h1>edited on disk</h1>";
    act(() => useStore.getState().ingestFsChange({ root: "/w", paths: ["site/index.html"] }));
    await waitFor(() => expect(frame().getAttribute("srcdoc")).toContain("edited on disk"));
    expect(fetchMock.mock.calls[1][0]).toContain("?v=1");

    // A batch for other files is not a reason to re-read.
    act(() => useStore.getState().ingestFsChange({ root: "/w", paths: ["README.md"] }));
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("renders a content doc without touching the disk", () => {
    act(() =>
      useStore.getState().ingestCanvas({
        session: "s1",
        id: "report",
        title: "Report",
        format: "html",
        language: null,
        content: "<h1>inline</h1>",
      }),
    );
    render(<Canvas />);
    expect((screen.getByTitle("canvas document") as HTMLIFrameElement).getAttribute("srcdoc")).toContain("inline");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("copies a markdown doc's raw text, but offers no copy for rendered html", async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    act(() =>
      useStore.getState().ingestCanvas({
        session: "s1",
        id: "prompt",
        title: "Prompt",
        format: "markdown",
        language: null,
        content: "# Title\n\n- **raw** markdown",
      }),
    );
    render(<Canvas />);
    await act(async () => screen.getByRole("button", { name: "Copy text" }).click());
    expect(writeText).toHaveBeenCalledWith("# Title\n\n- **raw** markdown");
    await waitFor(() => expect(screen.getByRole("button", { name: "Copied" })).toBeTruthy());

    act(() =>
      useStore.getState().ingestCanvas({
        session: "s1",
        id: "page",
        title: "Page",
        format: "html",
        language: null,
        content: "<h1>hi</h1>",
      }),
    );
    expect(screen.queryByRole("button", { name: /Copy/ })).toBeNull();
  });

  it("copies a mirrored file's current text, not the text the call carried", async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    disk.text = "# from disk";
    act(() =>
      useStore.getState().ingestCanvas({
        session: "s1",
        id: "notes-md",
        title: "notes.md",
        format: "markdown",
        language: null,
        content: "# as sent",
        path: "notes.md",
      }),
    );
    render(<Canvas />);
    await waitFor(() => expect(screen.getByText(/from disk/)).toBeTruthy());
    await act(async () => screen.getByRole("button", { name: "Copy text" }).click());
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("# from disk"));
  });

  it("says so when the clipboard refuses the copy", async () => {
    const writeText = vi.fn(async () => {
      throw new Error("denied");
    });
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    act(() =>
      useStore.getState().ingestCanvas({
        session: "s1",
        id: "snippet",
        title: "Snippet",
        format: "code",
        language: "rust",
        content: "fn main() {}",
      }),
    );
    render(<Canvas />);
    await act(async () => screen.getByRole("button", { name: "Copy text" }).click());
    expect(screen.getByRole("button", { name: "Couldn't copy" })).toBeTruthy();
  });
});
