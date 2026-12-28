import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import { listCloudModels, refreshCloudModels, searchOxenModels, setLocalModel, setModel, useLocalModel } from "../../test/ipcMock";
import { ModelPicker } from "./ModelPicker";
import { useStore } from "../../lib/store";
import { resetAll } from "../../test/utils";

beforeEach(() => resetAll());

describe("ModelPicker", () => {
  it("shows the active model name when idle", () => {
    useStore.setState({
      session: {
        model: "claude-opus-4-8",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 200000,
      compression_mode: "off",
      permission_mode: "relaxed",
      },
      cloudModels: [{ id: "claude-opus-4-8", name: "Claude Opus 4.8", selected: true, hosted: true, custom: false }],
    });
    render(<ModelPicker disabled={false} />);
    expect(screen.getByText("Claude Opus 4.8")).toBeInTheDocument();
  });

  it("reads 'Model' when a mid-turn session reports no model (never a blank button)", () => {
    useStore.setState({
      session: {
        model: "",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 0,
        compression_mode: "off",
        permission_mode: "relaxed",
      },
      cloudModels: [],
    });
    render(<ModelPicker disabled={false} />);
    expect(screen.getByText("Model")).toBeInTheDocument();
  });

  it("shows the local-switch phase + elapsed inline in the switcher", () => {
    useStore.setState({
      localSwitch: { model: "qwen3-1.7b", phase: "loading", startedAt: Date.now() },
    });
    render(<ModelPicker disabled={false} />);
    expect(screen.getByText(/loading model · \d+s/i)).toBeInTheDocument();
  });

  it("explains the one-time first-run wait after a few seconds", () => {
    useStore.setState({
      localSwitch: { model: "qwen3-1.7b", phase: "starting", startedAt: Date.now() - 6000 },
    });
    render(<ModelPicker disabled={false} />);
    expect(screen.getByText(/starting runtime · \d+s/i)).toBeInTheDocument();
    expect(screen.getByText(/first run · one-time/i)).toBeInTheDocument();
  });

  it("offers both local setup and cloud-model configuration in the menu", () => {
    useStore.setState({
      session: {
        model: "claude-opus-4-8",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 200000,
        compression_mode: "off",
        permission_mode: "relaxed",
      },
      cloudModels: [{ id: "claude-opus-4-8", name: "Claude Opus 4.8", selected: true, hosted: true, custom: false }],
      localSwitch: null,
    });
    render(<ModelPicker disabled={false} />);
    fireEvent.click(screen.getByText("Claude Opus 4.8"));
    expect(screen.getByText("Set up a local model…")).toBeInTheDocument();
    expect(screen.getByText("Manage cloud models…")).toBeInTheDocument();
  });

  describe("picking a local model", () => {
    function open() {
      useStore.setState({
        session: {
          model: "claude-sonnet-4-6",
          workspace: "/x",
          session_id: "s1",
          tokens_used: 0,
          context_tokens: 0,
          context_window: 200000,
          compression_mode: "off",
          permission_mode: "relaxed",
        },
        threads: { s1: [] },
        cloudModels: [{ id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: true, hosted: true, custom: false }],
        localSwitch: null,
      });
      render(<ModelPicker disabled={false} />);
      fireEvent.click(screen.getByText("Claude Sonnet 4.6"));
    }

    it("swaps it into this chat rather than opening a new one", async () => {
      open();
      fireEvent.click(await screen.findByText("Qwen3 8B · Q4_K_M"));
      await waitFor(() => expect(setLocalModel).toHaveBeenCalledWith("s1", expect.any(String)));
      expect(useLocalModel).not.toHaveBeenCalled();
      await waitFor(() => expect(useStore.getState().session?.session_id).toBe("s1"));
    });

    it("says why in the chat when the swap is refused", async () => {
      setLocalModel.mockRejectedValueOnce("qwen3-1.7b is mid-reply in another chat");
      open();
      fireEvent.click(await screen.findByText("Qwen3 8B · Q4_K_M"));
      await waitFor(() =>
        expect(JSON.stringify(useStore.getState().threads.s1)).toContain("mid-reply in another chat"),
      );
      expect(useStore.getState().session?.model).toBe("claude-sonnet-4-6");
    });
  });

  it("shows per-million rates on cloud rows and 'free' on local rows", async () => {
    useStore.setState({
      session: {
        model: "claude-sonnet-4-6",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 200000,
        compression_mode: "off",
        permission_mode: "relaxed",
      },
      cloudModels: [{ id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: true, hosted: true, custom: false }],
      localSwitch: null,
    });
    render(<ModelPicker disabled={false} />);
    fireEvent.click(screen.getByText("Claude Sonnet 4.6"));
    // The cloud row carries its catalog rate (from search_oxen_models) as an
    // in/out pair of figures, with the unit said once on the section head…
    const rate = await screen.findByLabelText("$3 in, $15 out per million tokens");
    expect([...rate.querySelectorAll("b")].map((b) => b.textContent)).toEqual(["$3", "$15"]);
    expect(screen.getByText("$ per 1M tokens")).toHaveClass("menu-head-aside");
    // …the id is a tooltip only, not a second line of text.
    expect(screen.queryByText("claude-sonnet-4-6")).toBeNull();
    expect(screen.getByTitle("claude-sonnet-4-6")).toHaveClass("menu-item");
    // …and the installed local model is labeled free.
    expect(await screen.findByText("Qwen3 8B · Q4_K_M")).toBeInTheDocument();
    expect(screen.getByText("free")).toBeInTheDocument();
  });

  it("flags a saved model the endpoint's catalog no longer lists", async () => {
    useStore.setState({
      session: {
        model: "muse-spark-1-1",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 200000,
        compression_mode: "off",
        permission_mode: "relaxed",
      },
      cloudModels: [
        { id: "muse-spark-1-1", name: "Muse Spark 1.1", selected: true, hosted: true, custom: false },
        { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: false, hosted: true, custom: false },
      ],
      localSwitch: null,
    });
    render(<ModelPicker disabled={false} />);
    fireEvent.click(screen.getByText("Muse Spark 1.1"));
    // Once the catalog has answered, a listed model shows its rate and an
    // unlisted one says so instead of silently showing nothing.
    await screen.findByLabelText("$3 in, $15 out per million tokens");
    expect(screen.getByText("not in catalog")).toHaveClass("menu-rate-note");
  });

  it("jumps to the cloud-models settings page from the configure button", () => {
    useStore.setState({
      session: {
        model: "claude-opus-4-8",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 200000,
        compression_mode: "off",
        permission_mode: "relaxed",
      },
      cloudModels: [{ id: "claude-opus-4-8", name: "Claude Opus 4.8", selected: true, hosted: true, custom: false }],
      localSwitch: null,
    });
    render(<ModelPicker disabled={false} />);
    fireEvent.click(screen.getByText("Claude Opus 4.8"));
    fireEvent.click(screen.getByText("Manage cloud models…"));
    const s = useStore.getState();
    expect(s.settingsOpen).toBe(true);
    expect(s.settingsPage).toBe("cloud-models");
  });

  it("lists the active model first, then the rest in the catalog's order", () => {
    useStore.setState({
      session: {
        model: "zed",
        workspace: "/x",
        session_id: "s1",
        tokens_used: 0,
        context_tokens: 0,
        context_window: 200000,
        compression_mode: "off",
        permission_mode: "relaxed",
      },
      cloudModels: [
        { id: "mid", name: "mango 10", selected: false, hosted: true, custom: false },
        { id: "zed", name: "Zed", selected: true, hosted: true, custom: false },
        { id: "mid2", name: "Mango 2", selected: false, hosted: true, custom: false },
        { id: "apple", name: "apple", selected: false, hosted: true, custom: false },
      ],
      localSwitch: null,
    });
    render(<ModelPicker disabled={false} />);
    fireEvent.click(screen.getByText("Zed"));
    const names = screen.getAllByRole("option").map((o) => o.textContent);
    expect(names.slice(0, 4).map((n) => n?.replace(/\$.*/, "").trim())).toEqual([
      "Zed",
      "mango 10",
      "Mango 2",
      "apple",
    ]);
  });

  describe("type-to-find", () => {
    const setup = () => {
      useStore.setState({
        session: {
          model: "claude-sonnet-4-6",
          workspace: "/x",
          session_id: "s1",
          tokens_used: 0,
          context_tokens: 0,
          context_window: 200000,
          compression_mode: "off",
          permission_mode: "relaxed",
        },
        cloudModels: [{ id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: true, hosted: true, custom: false }],
        localSwitch: null,
      });
      render(<ModelPicker disabled={false} />);
      fireEvent.click(screen.getByText("Claude Sonnet 4.6"));
      return screen.getByLabelText("Search models");
    };

    it("filters saved models as you type", async () => {
      const input = setup();
      await screen.findByLabelText("$3 in, $15 out per million tokens");
      fireEvent.change(input, { target: { value: "zzz" } });
      expect(screen.queryByTitle("claude-sonnet-4-6")).toBeNull();
      expect(screen.getByText(/No models match/)).toBeInTheDocument();
    });

    it("finds a model by who makes it", async () => {
      const input = setup();
      await screen.findByLabelText("$3 in, $15 out per million tokens");
      fireEvent.change(input, { target: { value: "anthropic" } });
      expect(screen.getByTitle("claude-sonnet-4-6")).toBeInTheDocument();
    });
  });

  describe("keeping the list current", () => {
    const spark = { id: "muse-spark-1-1", name: "Muse Spark 1.1", selected: false, hosted: true, custom: false };
    const sonnet = { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: true, hosted: true, custom: false };
    const open = async () => {
      await useStore.getState().loadSession();
      useStore.setState((s) => ({
        session: s.session && { ...s.session, model: "claude-sonnet-4-6" },
        cloudModels: [sonnet],
      }));
      render(<ModelPicker disabled={false} />);
      fireEvent.click(screen.getByText("Claude Sonnet 4.6"));
    };

    it("shows a model the endpoint just started hosting, ready to pick", async () => {
      // The backend's list gains the model once the catalog fetch lands.
      listCloudModels.mockResolvedValueOnce([sonnet]).mockResolvedValue([spark, sonnet]);
      await open();
      const session = useStore.getState().session?.session_id;
      fireEvent.click(await screen.findByTitle("muse-spark-1-1"));
      await waitFor(() => expect(setModel).toHaveBeenCalledWith("muse-spark-1-1", session));
    });

    it("keeps the last list and says so when the endpoint can't be reached", async () => {
      listCloudModels.mockResolvedValue([sonnet]);
      searchOxenModels.mockRejectedValue("offline");
      await open();
      expect(await screen.findByRole("alert")).toHaveTextContent("Couldn't check for new models: offline");
      expect(screen.getByTitle("claude-sonnet-4-6")).toBeInTheDocument();
    });

    it("shows the cached list at startup before the fetch lands, and keeps it if that fails", async () => {
      listCloudModels.mockResolvedValue([sonnet]);
      let fail = (_: string) => {};
      refreshCloudModels.mockReturnValue(new Promise((_, reject) => (fail = reject)));
      const refreshed = useStore.getState().refreshCloudModels();
      await waitFor(() => expect(useStore.getState().cloudModels).toEqual([sonnet]));
      fail("offline");
      await refreshed;
      expect(useStore.getState().cloudModels).toEqual([sonnet]);
    });
  });
});
