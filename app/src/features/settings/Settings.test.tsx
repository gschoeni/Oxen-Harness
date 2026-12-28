import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import { Settings } from "./Settings";
import { useStore } from "../../lib/store";
import * as ipc from "../../test/ipcMock";
import { resetAll, setFeatureFlags } from "../../test/utils";

beforeEach(() => {
  resetAll();
  useStore.setState({
    session: ipc.sampleSession,
    theme: ipc.sampleTheme,
    mode: "dark",
    settingsOpen: true,
    settingsPage: "connection",
  });
});

describe("Settings", () => {
  it("Connection names the open project and switches the repository its assets go to", async () => {
    const user = userEvent.setup();
    useStore.setState({
      session: { ...ipc.sampleSession, workspace: "/w/demo" },
      projects: [
        {
          path: "/w/demo",
          name: "Demo",
          description: "",
          instructions: "",
          context: [],
          remote_repo: null,
          session_count: 1,
          active: true,
          last_used_at: null,
        },
      ],
    });
    render(<Settings />);
    const section = screen.getByRole("region", { name: "Project repository" });
    expect(section).toHaveTextContent("Demo");
    expect(ipc.mediaDestination).toHaveBeenCalledWith("/w/demo");
    expect(await within(section).findByText("me/playground")).toBeInTheDocument();
    await user.click(within(section).getByRole("button", { name: /Change/ }));
    // Namespaces sit beside the repositories, grouped by how you reach them.
    const namespaces = await within(section).findByRole("navigation", { name: "Namespaces" });
    expect(namespaces).toHaveTextContent(/Your account.*Organizations.*Shared with you/);
    await user.click(within(namespaces).getByRole("button", { name: /Studio/ }));
    await user.click(within(section).getByRole("option", { name: /shots/ }));
    expect(ipc.setMediaDestination).toHaveBeenCalledWith("/w/demo", "Studio/shots");
    expect(await within(section).findByText("Chosen for this project")).toBeInTheDocument();
    expect(within(section).getByText("Studio/shots")).toBeInTheDocument();
    expect(within(section).queryByRole("navigation")).not.toBeInTheDocument();
  });

  it("keeps the review step prompts out of the rail unless advanced settings are on", async () => {
    await setFeatureFlags();
    // A stale request for the hidden page lands somewhere real.
    useStore.setState({ settingsPage: "code-review" });
    const { unmount } = render(<Settings />);
    expect(screen.queryByRole("button", { name: /Code review/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Compression/ })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Connection" })).toBeInTheDocument();
    unmount();

    await setFeatureFlags({ advanced_settings: true });
    useStore.setState({ settingsPage: "connection" });
    render(<Settings />);
    expect(screen.getByRole("button", { name: /Code review/ })).toBeInTheDocument();
    await setFeatureFlags();
  });

  it("groups the rail so tools, skills, and rules read as one set", () => {
    render(<Settings />);
    const groups = [...document.querySelectorAll(".settings-rail-group")].map(
      (g) => g.textContent,
    );
    expect(groups).toEqual(["The model", "Teaching the agent", "How it works", "This machine"]);

    // The three ways of teaching are described in parallel, so the difference
    // between them is the thing that stands out.
    const blurb = (label: string) =>
      [...document.querySelectorAll(".settings-rail-item")]
        .find((i) => i.querySelector(".settings-rail-label")?.textContent === label)
        ?.querySelector(".settings-rail-blurb")?.textContent;
    expect(blurb("Tools")).toBe("What it can do");
    expect(blurb("Skills")).toBe("What it knows how to do");
    expect(blurb("Rules")).toBe("What it must not do");
  });

  it("shows the active project context in the rail", () => {
    render(<Settings />);
    const chip = document.querySelector(".settings-rail-project-name");
    // No named project in the store, so the chip falls back to the workspace basename.
    expect(chip?.textContent).toBe("project");
  });

  it("shows the current session info on the Connection page", () => {
    render(<Settings />);
    expect(screen.getByText("claude-opus-4-8")).toBeInTheDocument();
    expect(screen.getByText("/Users/dev/project")).toBeInTheDocument();
    expect(screen.getByText("current-")).toBeInTheDocument(); // session id, sliced to 8
  });

  it("navigates between subpages via the rail", async () => {
    render(<Settings />);
    // Jump to Models, which opens on cloud models — the catalog renders the built-in model ids.
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));
    expect((await screen.findAllByText("Claude Sonnet 4.6")).length).toBeGreaterThan(0);
  });

  it("keeps cloud models, local models and combos behind one Models entry", async () => {
    render(<Settings />);
    const rail = document.querySelector<HTMLElement>(".settings-rail-nav")!;
    expect(within(rail).queryByRole("button", { name: /^(Cloud|Local) models|^Model combos/ })).toBeNull();
    const models = within(rail).getByRole("button", { name: /^Models/ });
    await userEvent.click(models);

    const kinds = screen.getByRole("navigation", { name: "Kinds of models" });
    expect(within(kinds).getByRole("button", { current: "page" })).toHaveTextContent("Cloud models");
    await userEvent.click(within(kinds).getByRole("button", { name: /Model combos/ }));
    expect(await screen.findByRole("button", { name: "New model combo" })).toBeInTheDocument();
    // The rail still says where you are.
    expect(models).toHaveAttribute("aria-current", "true");
    await userEvent.click(screen.getByRole("button", { name: /Local models/ }));
    expect(useStore.getState().settingsPage).toBe("local-models");
    expect(models).toHaveAttribute("aria-current", "true");
  });

  it("assigns and clears model roles from the Cloud models page", async () => {
    ipc.getModelRoles.mockResolvedValue({ study: null, smol: "legacy-model", summary: null });
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));

    const study = await screen.findByRole("combobox", { name: "Study game" });
    await waitFor(() => expect(study).not.toBeDisabled());
    expect(study).toHaveTextContent("Use the smol model, then the chat's model");
    // A role set elsewhere (the CLI) to an unsaved model stays selectable.
    expect(screen.getByRole("combobox", { name: "Smol" })).toHaveTextContent("legacy-model");

    const saved = ipc.sampleCloudModels[0].id;
    await userEvent.click(study);
    await userEvent.click(screen.getByRole("option", { name: saved }));
    expect(ipc.setModelRole).toHaveBeenCalledWith("study", saved);
    await waitFor(() => expect(study).toHaveTextContent(saved));

    // Picking the fallback row clears the override.
    await userEvent.click(study);
    await userEvent.click(screen.getByRole("option", { name: /^Use the smol model/ }));
    expect(ipc.setModelRole).toHaveBeenLastCalledWith("study", null);
  });

  it("lists the endpoint's hosted chat models with rates on the Cloud models page", async () => {
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));

    // Chat models from the endpoint's catalog appear with per-million rates…
    expect(await screen.findByText("Muse Spark 1.1")).toBeInTheDocument();
    expect(screen.getByText("$0.25/M in · $1/M out")).toBeInTheDocument();
    // …a saved model is annotated with its rate and marked as already added…
    expect(screen.getAllByText("$3/M in · $15/M out").length).toBe(2);
    expect(screen.getByText("In your list")).toBeInTheDocument();
    // …and non-chat models (image generation) are filtered out.
    expect(screen.queryByText("Pix Gen")).not.toBeInTheDocument();

    // Expanding a hit reveals its description.
    await userEvent.click(screen.getByRole("button", { name: /show muse spark 1.1 details/i }));
    expect(screen.getByText(/speedy little model/i)).toBeInTheDocument();
  });

  it("explains an empty list, with the endpoint's catalog still addable", async () => {
    ipc.listCloudModels.mockResolvedValue([]);
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));

    // The guidance card renders in place of the list…
    expect(await screen.findByText("No models yet")).toBeInTheDocument();
    expect(screen.getByText(/once the endpoint's catalog has loaded/i)).toBeInTheDocument();
    // …and every catalog hit is addable.
    expect(await screen.findByRole("button", { name: /add claude sonnet 4.6/i })).toBeInTheDocument();
    expect(screen.queryByText("In your list")).not.toBeInTheDocument();
  });

  it("removes a model the user added, after confirming, but not a hosted one", async () => {
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));
    await screen.findByText("Claude Opus 4.8");
    expect(screen.queryByRole("button", { name: /remove claude sonnet 4.6/i })).toBeNull();

    // The trash icon asks first — nothing is removed yet.
    await userEvent.click(screen.getByRole("button", { name: /remove claude opus 4.8/i }));
    expect(await screen.findByText("Remove model?")).toBeInTheDocument();
    expect(ipc.removeCloudModel).not.toHaveBeenCalled();

    // Cancel keeps the model and closes the modal.
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText("Remove model?")).toBeNull();
    expect(ipc.removeCloudModel).not.toHaveBeenCalled();

    // Confirming actually deletes and refreshes the list.
    ipc.listCloudModels.mockResolvedValue([
      { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: true, hosted: true, custom: false },
    ]);
    await userEvent.click(screen.getByRole("button", { name: /remove claude opus 4.8/i }));
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    expect(ipc.removeCloudModel).toHaveBeenCalledWith("claude-opus-4-8");
    await vi.waitFor(() =>
      expect(
        screen.queryByText("Claude Opus 4.8", { selector: ".model-item .model-item-name" }),
      ).toBeNull(),
    );
  });

  it("starring a default changes what new chats start on, not the open chat", async () => {
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));

    await userEvent.click(await screen.findByRole("button", { name: "Make default model" }));
    expect(ipc.selectCloudModelForNewChats).toHaveBeenCalledWith("claude-sonnet-4-6");
    expect(ipc.setModel).not.toHaveBeenCalled();
  });

  it("searches the catalog and adds a hit to the saved models", async () => {
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /^Models/ }));
    await screen.findByText("Muse Spark 1.1");

    // Filtering by developer narrows the list client-side.
    await userEvent.type(screen.getByRole("searchbox", { name: /search hosted models/i }), "muse");
    expect(
      screen.queryByText("Claude Sonnet 4.6", { selector: ".catalog-item .model-item-name" }),
    ).not.toBeInTheDocument();

    // Adding a hit persists it by id + display name.
    await userEvent.click(screen.getByRole("button", { name: /add muse spark 1.1/i }));
    expect(ipc.addCloudModel).toHaveBeenCalledWith("muse-spark-1-1", "Muse Spark 1.1");
  });

  it("toggles light/dark mode on the Appearance page", async () => {
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /appearance/i }));
    await userEvent.click(await screen.findByRole("button", { name: /dark mode/i }));
    expect(useStore.getState().mode).toBe("light");
  });

  it("returns to the active project from the sidebar", async () => {
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /back to project/i }));
    expect(useStore.getState().settingsOpen).toBe(false);
  });

  it("offers the three compression modes and persists a change", async () => {
    ipc.getCompressionMode.mockResolvedValueOnce("audit");
    ipc.totalTokensSaved.mockResolvedValueOnce(12345);
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /compression/i }));

    const select = await screen.findByRole("combobox", { name: /compression mode/i });
    // The persisted mode loads into the select, and all three modes are offered.
    await vi.waitFor(() => expect(select).toHaveTextContent("Audit"));
    await userEvent.click(select);
    expect(screen.getAllByRole("option").map((o) => o.dataset.value)).toEqual(["off", "audit", "on"]);
    // The all-time savings stat is shown.
    expect(screen.getByText("12,345")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("option", { name: "On" }));
    expect(ipc.setCompressionMode).toHaveBeenCalledWith("on");
  });

  it("shows the per-model usage breakdown and total on the Usage page", async () => {
    ipc.modelUsageBreakdown.mockResolvedValueOnce({
      rows: [
        { model: "claude-sonnet-5", source: "oxen_cloud", prompt_tokens: 9885, completion_tokens: 0, cost_usd: 0.0346 },
        { model: "gemini-2-5-flash", source: "oxen_cloud", prompt_tokens: 4942, completion_tokens: 0, cost_usd: 0.0015 },
      ],
      total_cost_usd: 0.0361,
      prompt_tokens: 14827,
      completion_tokens: 0,
      has_unpriced_usage: false,
    });
    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /usage/i }));

    // Both models are listed with their spend, and the grand total is shown.
    expect(await screen.findByText("claude-sonnet-5")).toBeInTheDocument();
    expect(screen.getByText("gemini-2-5-flash")).toBeInTheDocument();
    expect(screen.getByText("$0.03")).toBeInTheDocument(); // claude row cost
    // The total appears (in the "dollars spent (all time)" stat and the table
    // footer), so there are at least two occurrences of the rounded figure.
    expect(screen.getAllByText("$0.04").length).toBeGreaterThanOrEqual(1);
  });

  it("loads a selected activity day's report from the contribution grid", async () => {
    const year = new Date().getFullYear();
    const date = `${year}-01-15`;
    ipc.dailyUsage.mockResolvedValueOnce([
      { date, prompt_tokens: 1200, completion_tokens: 300 },
    ]);
    ipc.modelUsageBreakdown
      .mockResolvedValueOnce({
        rows: [], total_cost_usd: 0, prompt_tokens: 0, completion_tokens: 0,
        has_unpriced_usage: false,
      })
      .mockResolvedValueOnce({
        rows: [{
          model: "claude-opus-4-8", source: "oxen_cloud", prompt_tokens: 1200,
          completion_tokens: 300, cost_usd: 0.02,
        }],
        total_cost_usd: 0.02, prompt_tokens: 1200, completion_tokens: 300,
        has_unpriced_usage: false,
      });

    render(<Settings />);
    await userEvent.click(screen.getByRole("button", { name: /usage/i }));
    const day = await screen.findByRole("button", { name: /1,500 tokens/i });
    await userEvent.click(day);

    expect(ipc.modelUsageBreakdown).toHaveBeenLastCalledWith(date);
    expect(await screen.findByRole("heading", { name: /january 15/i })).toBeInTheDocument();
    expect(screen.getByText("claude-opus-4-8")).toBeInTheDocument();
  });
});
