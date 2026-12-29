import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import * as ipc from "../../test/ipcMock";
import { planMessage } from "../chat/thread";
import { ModelPicker } from "../chat/ModelPicker";
import { useStore } from "../../lib/store";
import { resetAll } from "../../test/utils";
import { ChatSpend } from "./ChatSpend";
import { ComboBuilder } from "./ComboBuilder";
import { PlanCard } from "./PlanCard";
import { PlanModeButton } from "./PlanModeButton";
import { SpendReport } from "./SpendReport";
import { SpendTable } from "./SpendTable";
import { StagePicker } from "./StagePicker";
import type { SessionInfo, UsageReport } from "../../lib/types";

const SESSION = "s1";

/** Put a chat in view, on `sampleCombo` at `stage` unless `combo` is false. */
function open(overrides: Partial<SessionInfo> = {}) {
  const session: SessionInfo = { ...ipc.sampleSession, session_id: SESSION, ...overrides };
  useStore.setState({ session, infos: { [SESSION]: session }, threads: { [SESSION]: [] } });
  return session;
}

beforeEach(() => resetAll());

describe("ModelPicker: combos", () => {
  it("lists saved combos above the models and puts the chat on the one picked", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    open();
    const cloudModels = [
      { id: "claude-opus-4-8", name: "Claude Opus 4.8", selected: true, hosted: true, custom: false },
      { id: "planner", name: "Big Planner", selected: false, hosted: true, custom: false },
    ];
    ipc.listCloudModels.mockResolvedValue(cloudModels);
    const [hit] = await ipc.searchOxenModels();
    ipc.searchOxenModels.mockResolvedValue([{ ...hit, id: "planner" }]);
    useStore.setState({ cloudModels });
    render(<ModelPicker disabled={false} />);
    await userEvent.click(screen.getByText("Claude Opus 4.8"));

    const row = await screen.findByText("frugal");
    expect(screen.getByText("Plan → Implement → Review")).toBeInTheDocument();
    expect(document.querySelector(".combo-option-stage")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Show details" }));
    // A line per stage: its model, by name where it has one, and what it costs.
    const stages = [...document.querySelectorAll(".combo-option-stage")].map((s) => s.textContent);
    expect(stages).toEqual(["PlanBig Planner$3in$15out", "Implementcodernot in catalog", "Reviewfindernot in catalog"]);
    // The unit is said once, above the first prices.
    expect(screen.getAllByText("$ per 1M tokens")).toHaveLength(1);
    const options = screen.getAllByRole("option").map((o) => o.textContent ?? "");
    expect(options[0]).toContain("frugal");
    await userEvent.click(row);

    expect(ipc.setSessionCombo).toHaveBeenCalledWith(SESSION, "frugal");
    const state = useStore.getState();
    expect(state.session?.combo?.name).toBe("frugal");
    expect(state.session?.model).toBe("coder");
    // The button now names the combo, not whichever stage's model is running.
    expect(await screen.findByText("frugal")).toBeInTheDocument();
    expect(screen.getByTitle("frugal combo: implement stage on coder")).toBeInTheDocument();
  });

  it("picking a model leaves the combo, even the model the stage is already on", async () => {
    open({ model: "coder", combo: ipc.comboInfo() });
    // The menu reloads the saved models when it opens.
    ipc.listCloudModels.mockResolvedValue([{ id: "coder", name: "Coder", selected: false, hosted: true, custom: false }]);
    render(<ModelPicker disabled={false} />);
    await userEvent.click(screen.getByText("frugal"));
    await userEvent.click(await screen.findByText("Coder"));

    expect(ipc.setModel).toHaveBeenCalledWith("coder", SESSION);
    expect(useStore.getState().session?.combo ?? null).toBeNull();
  });

  it("leaves combos out while staging a model", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    render(<ModelPicker disabled={false} startupChoice={null} onStartupChoice={() => {}} />);
    await userEvent.click(screen.getByTitle("Choose the starting model"));
    expect(screen.queryByText("Model combos")).not.toBeInTheDocument();
    expect(ipc.listCombos).not.toHaveBeenCalled();
  });
});

describe("ModelPicker: an unreadable combos file", () => {
  it("says why the combos are missing instead of showing none", async () => {
    ipc.listCombos.mockRejectedValue("/repo/.oxen-harness/combos.json isn't a valid combos file");
    open();
    render(<ModelPicker disabled={false} />);
    await userEvent.click(screen.getByTitle("Switch model or combo"));
    expect(await screen.findByRole("alert")).toHaveTextContent("isn't a valid combos file");
  });
});

describe("ComboBuilder", () => {
  it("starts with two steps and keeps disabled model choices", async () => {
    open();
    render(<ComboBuilder onClose={() => {}} />);
    const step = (name: string) => screen.getByRole("checkbox", { name });
    expect(step("Plan")).toBeChecked();
    expect(step("Implement")).toBeChecked();
    expect(step("Review")).not.toBeChecked();
    expect(screen.queryByRole("combobox", { name: "Review model" })).toBeNull();
    await userEvent.click(step("Review"));
    expect(screen.getByRole("combobox", { name: "Verify model" })).toBeInTheDocument();
    await userEvent.click(step("Implement"));
    expect(screen.queryByRole("combobox", { name: "Fix model" })).toBeNull();
    await userEvent.click(step("Plan"));
    expect(step("Review")).toBeDisabled();
  });

  it("says what is missing instead of saving a combo with no name or models", async () => {
    open();
    render(<ComboBuilder onClose={() => {}} />);
    await userEvent.click(screen.getByText("Save and use"));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Give the combo a name.");
    expect(alert).toHaveTextContent("Pick a model for at least one stage.");
    expect(ipc.saveCombo).not.toHaveBeenCalled();
  });

  it("saves the stages you picked, leaves the rest inheriting, and puts the chat on it", async () => {
    open();
    ipc.listCloudModels.mockResolvedValue([
      { id: "planner", name: "Planner", selected: false, hosted: true, custom: false },
      { id: "coder", name: "Coder", selected: true, hosted: true, custom: false },
    ]);
    const onClose = vi.fn();
    render(<ComboBuilder onClose={onClose} />);
    await userEvent.type(screen.getByPlaceholderText("frugal"), "night shift");
    await userEvent.click(screen.getByRole("combobox", { name: "Plan model" }));
    await userEvent.click(await screen.findByRole("option", { name: /Planner/ }));
    await userEvent.click(screen.getByLabelText(/Plan only when needed/));
    await userEvent.click(screen.getByLabelText(/Run without stopping/));
    fireEvent.change(screen.getByPlaceholderText("no cap"), { target: { value: "5" } });
    await userEvent.click(screen.getByText("Save and use"));

    await waitFor(() => expect(onClose).toHaveBeenCalled());
    const [session, combo, scope] = ipc.saveCombo.mock.calls[0];
    expect([session, scope]).toEqual([SESSION, "user"]);
    expect(combo.name).toBe("night shift");
    expect(combo.auto).toBe(true);
    expect(combo.smart_plan).toBe(true);
    expect(combo.max_usd).toBe(5);
    expect(combo.stages.find((s) => s.stage === "plan")?.model).toBe("planner");
    expect(combo.stages.find((s) => s.stage === "implement")?.model ?? null).toBeNull();
    expect(ipc.setSessionCombo).toHaveBeenCalledWith(SESSION, "night shift");
  });

  it("refuses a name another combo already has, and keeps the dialog open on a failed save", async () => {
    open();
    useStore.setState({ combos: [ipc.sampleCombo] });
    ipc.listCloudModels.mockResolvedValue([{ id: "coder", name: "Coder", selected: true, hosted: true, custom: false }]);
    const onClose = vi.fn();
    render(<ComboBuilder onClose={onClose} />);
    await userEvent.type(screen.getByPlaceholderText("frugal"), "Frugal");
    await userEvent.click(screen.getByRole("combobox", { name: "Implement model" }));
    await userEvent.click(await screen.findByRole("option", { name: /Coder/ }));
    await userEvent.click(screen.getByText("Save and use"));
    expect(await screen.findByRole("alert")).toHaveTextContent("already a combo called Frugal");

    await userEvent.clear(screen.getByPlaceholderText("frugal"));
    await userEvent.type(screen.getByPlaceholderText("frugal"), "other");
    ipc.saveCombo.mockRejectedValueOnce("disk full");
    await userEvent.click(screen.getByText("Save and use"));
    expect(await screen.findByText(/Couldn't save the combo: disk full/)).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe("StagePicker", () => {
  it("edits the active combo without losing a disabled review model", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    open({ combo: ipc.comboInfo() });
    const sendDraft = vi.fn();
    render(<form onSubmit={sendDraft}><StagePicker disabled={false} /></form>);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    await userEvent.click(await screen.findByText("Edit combo…"));
    await userEvent.click(screen.getByRole("checkbox", { name: "Review" }));
    await userEvent.click(screen.getByText("Save and use"));
    await waitFor(() => expect(ipc.setSessionCombo).toHaveBeenCalledWith(SESSION, "frugal"));
    expect(sendDraft).not.toHaveBeenCalled();
    const [, saved] = ipc.saveCombo.mock.calls[0];
    expect(saved.steps).toEqual(["plan", "implement"]);
    expect(saved.stages.find((s) => s.stage === "review")?.model).toBe("finder");
  });

  it("stays out of the toolbar for a chat on one model", () => {
    open();
    const { container } = render(<StagePicker disabled={false} />);
    expect(container).toBeEmptyDOMElement();
  });

  it("checks enabled steps independently and keeps model choices when toggling", async () => {
    ipc.listCombos.mockResolvedValue([{ ...ipc.sampleCombo, steps: ["plan", "implement"], auto: true }]);
    open({ combo: ipc.comboInfo() });
    render(<StagePicker disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    const plan = await screen.findByRole("checkbox", { name: "Plan" });
    const implement = screen.getByRole("checkbox", { name: "Implement" });
    expect(plan).toBeChecked();
    expect(implement).toBeChecked();
    expect(screen.getByRole("checkbox", { name: "Review" })).not.toBeChecked();
    await userEvent.click(screen.getByRole("combobox", { name: "Plan model" }));
    await userEvent.click(screen.getByRole("option", { name: /Same as implement/ }));
    await userEvent.click(plan);
    expect(implement).toBeDisabled();
    await userEvent.click(plan);
    fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "5" } });
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    await waitFor(() => expect(ipc.updateSessionCombo.mock.lastCall?.[2].max_usd).toBe(5));
    const saved = ipc.updateSessionCombo.mock.lastCall![2];
    expect(saved.steps).toEqual(["plan", "implement"]);
    expect(saved.max_usd).toBe(5);
    expect(saved.stages.find((s) => s.stage === "plan")?.model).toBeNull();
    expect(saved.stages.find((s) => s.stage === "review")?.model).toBe("finder");
    expect(ipc.setSessionStage).not.toHaveBeenCalled();
  });

  it("renames on Enter and outside click without sending the composer or overwriting another combo", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo, { ...ipc.sampleCombo, name: "Team" }]);
    open({ combo: ipc.comboInfo() });
    const send = vi.fn();
    render(<form onSubmit={send}><StagePicker disabled={false} /></form>);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    const name = await screen.findByRole("textbox", { name: "Combo name" });
    fireEvent.change(name, { target: { value: " team " } });
    expect(screen.getByRole("alert")).toHaveTextContent(/already/);
    expect(ipc.updateSessionCombo).not.toHaveBeenCalled();
    await userEvent.click(name);
    fireEvent.change(name, { target: { value: " Fast " } });
    await userEvent.keyboard("{Enter}");
    await waitFor(() => expect(useStore.getState().session?.combo?.name).toBe("Fast"));
    expect(send).not.toHaveBeenCalled();
    await userEvent.click(name);
    fireEvent.change(name, { target: { value: "Careful" } });
    await userEvent.click(document.body);
    await waitFor(() => expect(useStore.getState().session?.combo?.name).toBe("Careful"));
    expect(ipc.updateSessionCombo.mock.calls.map(([, prev, next]) => [prev.name, next.name]))
      .toEqual([["frugal", "Fast"], ["Fast", "Careful"]]);
  });

  it("cancels a rename without closing the menu and discards invalid names before other edits", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    open({ combo: ipc.comboInfo() });
    render(<StagePicker disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    const name = await screen.findByRole("textbox", { name: "Combo name" });
    await userEvent.click(name);
    fireEvent.change(name, { target: { value: "Changed" } });
    await userEvent.keyboard("{Escape}");
    expect(name).toHaveValue("frugal");
    expect(ipc.updateSessionCombo).not.toHaveBeenCalled();
    await userEvent.click(name);
    fireEvent.change(name, { target: { value: "not,valid" } });
    expect(screen.getByRole("alert")).toHaveTextContent("comma");
    await userEvent.click(screen.getByRole("checkbox", { name: "Review" }));
    expect(name).toHaveValue("frugal");
    expect(ipc.updateSessionCombo.mock.lastCall?.[2]).toMatchObject({ name: "frugal", steps: ["plan", "implement"] });
  });

  it("serializes rapid edits against the last successful name, even after dismissal", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    const session = open({ combo: ipc.comboInfo() });
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    ipc.updateSessionCombo.mockImplementationOnce(async (_, previous, combo) => {
      await gate;
      return [[{ ...combo, scope: previous.scope }], { ...session, combo: { ...ipc.comboInfo(), name: combo.name } }];
    });
    render(<StagePicker disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    const name = await screen.findByRole("textbox", { name: "Combo name" });
    await userEvent.click(name);
    fireEvent.change(name, { target: { value: "Fast" } });
    await userEvent.keyboard("{Enter}");
    await userEvent.click(screen.getByRole("checkbox", { name: "Plan" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "Review" }));
    await userEvent.click(document.body);
    expect(ipc.updateSessionCombo).toHaveBeenCalledTimes(1);
    release();
    await waitFor(() => expect(ipc.updateSessionCombo).toHaveBeenCalledTimes(2));
    const [, previous, next] = ipc.updateSessionCombo.mock.calls[1];
    expect(previous.name).toBe("Fast");
    expect(next.steps).toEqual(["implement"]);
  });

  it("does not edit a saved namesake when the session has an inline combo", async () => {
    useStore.setState({ combos: [ipc.sampleCombo] });
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    open({ combo: { ...ipc.comboInfo(), saved: false } });
    render(<StagePicker disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    expect(screen.getByRole("checkbox", { name: /Implement/ })).toBeDisabled();
    expect(screen.queryByText("Edit combo…")).toBeNull();
    expect(screen.getByRole("button", { name: "Review changes" })).toBeEnabled();
  });

  it("keeps the plan lock and carries quick edits into the full editor", async () => {
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    const locked = open({ combo: ipc.comboInfo("plan"), plan_mode: true });
    ipc.updateSessionCombo.mockImplementation(async (_, previous, combo) => [
      [{ ...combo, scope: previous.scope }], locked,
    ]);
    render(<StagePicker disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    expect(await screen.findByRole("checkbox", { name: "Plan" })).toBeDisabled();
    await userEvent.click(screen.getByRole("checkbox", { name: "Auto-approve plans" }));
    fireEvent.change(screen.getByRole("spinbutton"), { target: { value: "0.25" } });
    await userEvent.click(screen.getByText("Edit combo…"));
    expect(screen.getByRole("checkbox", { name: "Plan" })).toBeDisabled();
    expect(screen.getByRole("spinbutton")).toBeValid();
    await userEvent.click(screen.getByText("Save and use"));
    expect(ipc.updateSessionCombo.mock.lastCall?.[2].max_usd).toBe(0.25);
  });

  it("shows an automatic review even while the chat stays on the implementer", () => {
    open({ combo: { ...ipc.comboInfo(), auto: true } });
    useStore.getState().ingestCodeReviewProgress({
      session: SESSION, step: "find", index: 1, total: 3, agents: [], stage: "review", model: "finder",
    });
    render(<StagePicker disabled />);
    expect(screen.getByRole("status")).toHaveTextContent("Reviewing · finder");
  });

  it("keeps edits visible if saving fails", async () => {
    open({ model: "coder", combo: ipc.comboInfo() });
    ipc.listCombos.mockResolvedValue([ipc.sampleCombo]);
    ipc.updateSessionCombo.mockRejectedValueOnce("finish the current turn to switch models");
    render(<StagePicker disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Combo options" }));
    await userEvent.click(await screen.findByRole("checkbox", { name: "Plan" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("finish the current turn");
    expect(useStore.getState().session?.combo?.stage).toBe("implement");
  });
});

describe("PlanModeButton", () => {
  it("enters read-only planning without sending a prompt", async () => {
    open();
    render(<PlanModeButton disabled={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Plan first" }));
    expect(ipc.setPlanMode).toHaveBeenCalledWith(SESSION, true);
    expect(ipc.runTurn).not.toHaveBeenCalled();
  });

  it("reports a refusal to enter plan mode in the chat", async () => {
    open();
    ipc.setPlanMode.mockRejectedValueOnce("plan mode needs the permission gate");
    render(<PlanModeButton disabled={false} />);
    const button = screen.getByRole("button", { name: "Plan first" });
    expect(button.title).toContain("read-only");
    await userEvent.click(button);
    await waitFor(() => {
      const thread = useStore.getState().threads[SESSION];
      const last = thread[thread.length - 1];
      expect(last).toMatchObject({ kind: "notice" });
      expect(JSON.stringify(last)).toContain("plan mode needs the permission gate");
    });
  });
});

describe("PlanCard", () => {
  const ready = { session: SESSION, path: ".oxen-harness/plans/cache.md", text: "## Approach\n\nAdd the cache." };

  it("stays hidden outside plan mode", () => {
    open();
    const { container } = render(<PlanCard busy={false} />);
    expect(container).toBeEmptyDOMElement();
  });

  it("shows a plan-only result without an approval action", () => {
    const combo = ipc.comboInfo("plan");
    combo.seats = combo.seats.filter((seat) => seat.stage === "plan");
    open({ plan_mode: true, combo });
    useStore.getState().ingestPlanReady(ready);
    render(<PlanCard busy={false} />);
    expect(screen.getByText("Add the cache.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Approve/ })).toBeNull();
    expect(screen.getByRole("button", { name: "Exit plan mode" })).toBeEnabled();
  });

  it("won't run an unseen workspace plan", async () => {
    open({ plan_mode: true });
    await expect(useStore.getState().approvePlan(SESSION)).rejects.toThrow(/Open the plan/);
    expect(ipc.approvePlan).not.toHaveBeenCalled();
  });

  it("approving runs the plan as the next turn and shows what the user did, not the prompt", async () => {
    open({ plan_mode: true, combo: ipc.comboInfo("plan") });
    useStore.getState().ingestPlanReady(ready);
    render(<PlanCard busy={false} />);
    expect(screen.getByText("Add the cache.")).toBeInTheDocument();
    const approve = screen.getByRole("button", { name: "Approve and run" });
    expect(approve.title).toContain("on coder");
    await userEvent.click(approve);

    // The approval names the text the user was looking at, so a plan that
    // changed on disk since is not approved unseen.
    expect(ipc.approvePlan).toHaveBeenCalledWith(SESSION, ready.path, ready.text);
    await waitFor(() =>
      expect(ipc.runTurn).toHaveBeenCalledWith(SESSION, "<approved-plan>run it</approved-plan>", []),
    );
    const thread = useStore.getState().threads[SESSION];
    expect(thread.find((item) => item.kind === "user")).toMatchObject({
      text: `Approved the plan in ${ready.path}.`,
    });
    expect(useStore.getState().plans[SESSION]).toBeUndefined();
  });

  it("keeps planning without approving, and reports a failed approval", async () => {
    open({ plan_mode: true });
    useStore.getState().ingestPlanReady(ready);
    ipc.approvePlan.mockRejectedValueOnce("no plan found");
    render(<PlanCard busy={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Approve and run" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("no plan found");
    expect(ipc.runTurn).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole("button", { name: "Keep planning" }));
    expect(useStore.getState().plans[SESSION]).toEqual(ready);
    expect(screen.queryByText("Add the cache.")).toBeNull();
    expect(screen.queryByRole("button", { name: "Approve and run" })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "View plan" }));
    expect(screen.getByText("Add the cache.")).toBeInTheDocument();
    expect(ipc.setPlanMode).not.toHaveBeenCalled();
  });

  it("shows the plan as it reads now when the file changed under the card", async () => {
    open({ plan_mode: true });
    useStore.getState().ingestPlanReady(ready);
    ipc.approvePlan.mockImplementationOnce(async () => {
      // What the backend does on a mismatch: offer the current text, refuse.
      useStore.getState().ingestPlanReady({ ...ready, text: "## Approach\n\nDelete the cache." });
      throw "the plan at .oxen-harness/plans/cache.md changed after it was shown";
    });
    render(<PlanCard busy={false} />);
    await userEvent.click(screen.getByRole("button", { name: "Approve and run" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("changed after it was shown");
    expect(screen.getByText("Delete the cache.")).toBeInTheDocument();
    expect(ipc.runTurn).not.toHaveBeenCalled();
  });

  it("can't be approved while a turn is running", () => {
    open({ plan_mode: true });
    useStore.getState().ingestPlanReady(ready);
    render(<PlanCard busy />);
    expect(screen.getByRole("button", { name: "Approve and run" })).toBeDisabled();
  });
});

describe("store: stage and plan events", () => {
  it("a stage change moves the chat, and the thread is marked when a turn runs on it", () => {
    open({ model: "coder", combo: ipc.comboInfo() });
    useStore.getState().ingestStageChanged({
      session: SESSION,
      combo: "frugal",
      stage: "plan",
      model: "planner",
      reason: "this looks worth planning first",
    });
    const state = useStore.getState();
    expect(state.session?.model).toBe("planner");
    expect(state.session?.combo?.stage).toBe("plan");
    expect(state.infos[SESSION].model).toBe("planner");
    const marks = () => useStore.getState().threads[SESSION].filter((it) => it.kind === "stage");
    expect(marks()).toEqual([]);
    useStore.getState().ingestTurnStarted(SESSION);
    expect(marks()).toMatchObject([
      { steps: [{ stage: "plan", model: "planner" }], reason: "this looks worth planning first" },
    ]);
  });

  it("a stage change in a background chat leaves the chat in view alone", () => {
    open({ model: "coder", combo: ipc.comboInfo() });
    const other = { ...ipc.sampleSession, session_id: "s2", model: "coder", combo: ipc.comboInfo() };
    useStore.setState((s) => ({ infos: { ...s.infos, s2: other } }));
    useStore.getState().ingestStageChanged({
      session: "s2",
      combo: "frugal",
      stage: "fix",
      model: "coder",
      reason: "review found problems",
    });
    const state = useStore.getState();
    expect(state.infos.s2.combo?.stage).toBe("fix");
    expect(state.session?.combo?.stage).toBe("implement");
  });

  it("plan mode turning off drops the waiting plan", () => {
    open({ plan_mode: true });
    useStore.getState().ingestPlanReady({ session: SESSION, path: "p.md", text: "# p" });
    useStore.getState().ingestPlanMode({ session: SESSION, on: false });
    const state = useStore.getState();
    expect(state.session?.plan_mode).toBe(false);
    expect(state.plans[SESSION]).toBeUndefined();
  });
});

describe("thread: plan-mode messages", () => {
  it("reads plan-mode protocol as what happened, and leaves ordinary text alone", () => {
    expect(planMessage("<plan-mode>\nPlan mode is on. The working tree is read-only")).toEqual({
      kind: "notice",
      text: "Plan mode on: the tree is read-only while a plan is written",
    });
    expect(planMessage("<plan-mode>\nPlan mode is off; the tree is writable again.")?.text).toMatch(
      /^Plan mode off/,
    );
    expect(planMessage('<approved-plan path=".oxen-harness/plans/a.md">\nThe user approved')).toEqual({
      kind: "user",
      text: "Approved the plan in .oxen-harness/plans/a.md.",
    });
    expect(planMessage("please plan the migration")).toBeNull();
  });
});

describe("ChatSpend", () => {
  it("opens where the chat's money went, by stage on a combo", async () => {
    const stage = (key: string, usd: number) => ({
      key,
      models: ["m"],
      calls: 1,
      prompt_tokens: 1000,
      cached_prompt_tokens: 0,
      completion_tokens: 100,
      usd,
      complete: true,
      unpriced_models: [],
    });
    ipc.usageReport.mockImplementation(async (by: string) => ({
      by,
      rows: by === "stage" ? [stage("plan", 0.06), stage("implement", 0.01)] : [stage("planner", 0.07)],
      total: { ...stage("", 0.07), calls: 2 },
    }));
    render(<ChatSpend session={SESSION} label="$0.07" staged />);
    await userEvent.click(screen.getByRole("button", { name: "$0.07" }));

    expect(ipc.usageReport).toHaveBeenCalledWith("stage", SESSION);
    expect(await screen.findByText("implement")).toBeInTheDocument();
  });

  it("says so when the ledger can't be read", async () => {
    ipc.usageReport.mockRejectedValueOnce("database is locked");
    render(<ChatSpend session={SESSION} label="$0.07" staged={false} />);
    await userEvent.click(screen.getByRole("button", { name: "$0.07" }));
    expect(ipc.usageReport).toHaveBeenCalledWith("model", SESSION);
    expect(await screen.findByRole("alert")).toHaveTextContent("database is locked");
  });
});

describe("SpendReport", () => {
  const row = (key: string, tokens: number, usd: number | null) => ({
    key, models: ["coder"], calls: 1, prompt_tokens: tokens, cached_prompt_tokens: tokens / 2,
    completion_tokens: 0, usd, complete: usd !== null, unpriced_models: [],
  });
  const report = (rows: ReturnType<typeof row>[], usd: number): UsageReport => ({
    by: "stage", rows, total: { ...row("", rows.reduce((n, r) => n + r.prompt_tokens, 0), usd), complete: rows.every((r) => r.complete) },
  });

  const bars = (root: HTMLElement, kind: string) =>
    [...root.querySelectorAll<HTMLElement>(`.spend-pair .${kind}:not([hidden])`)].map((b) => Number(b.style.getPropertyValue("--of")));

  it("draws each group's share of the cost and of the tokens on one scale", () => {
    const { container } = render(<SpendReport report={report([row("review", 1000, 3), row("implement", 4000, 1)], 4)} caption="spend" />);
    // Shares: 75% and 25% of the cost, 20% and 80% of the tokens.
    expect(bars(container, "lead")).toEqual([0.75 / 0.8, 0.25 / 0.8]);
    expect(bars(container, "rest")).toEqual([0.2 / 0.8, 1]);
    expect(container.querySelector(".spend-total")).toHaveTextContent("$4.00");
    expect(container.querySelector("details")).not.toHaveAttribute("open");
  });

  it("sorts by cost, then by tokens when asked, the table along with the bars", async () => {
    const { container } = render(<SpendReport report={report([row("review", 1000, 3), row("implement", 4000, 1)], 4)} caption="spend" />);
    const first = () => screen.getAllByRole("listitem")[0];
    expect(first()).toHaveTextContent("Review");
    await userEvent.click(screen.getByRole("button", { name: "Tokens" }));
    expect(first()).toHaveTextContent("Implement");
    // The measure sorted by is the one highlighted, in the totals and the bars.
    expect(container.querySelector(".spend-key.lead")).toHaveTextContent("5.0K tokens");
    expect(bars(container, "lead")).toEqual([1, 0.2 / 0.8]);
    expect(screen.getAllByRole("row", { hidden: true })[1]).toHaveTextContent("implement");
  });

  it("draws no cost bar for a missing price, and opens the details that explain it", () => {
    const { container } = render(<SpendReport report={report([row("review", 1000, null), row("plan", 1000, 1)], 1)} caption="spend" />);
    expect(bars(container, "lead")).toHaveLength(1);
    expect(container.querySelector("details")).toHaveAttribute("open");
  });
});

describe("SpendTable", () => {
  const row = (key: string, models: string[], usd: number | null, complete = true) => ({
    key,
    models,
    calls: 2,
    prompt_tokens: 4000,
    cached_prompt_tokens: 1000,
    completion_tokens: 400,
    usd,
    complete,
    unpriced_models: complete ? [] : ["mystery"],
  });
  const report: UsageReport = {
    by: "stage",
    rows: [row("plan", ["planner"], 0.06), row("review", ["mystery"], null, false), row("", ["coder"], 0.001)],
    total: { ...row("", [], 0.061, false), calls: 6 },
  };

  it("shows each stage's models, tokens and cost, and marks a floor", () => {
    render(<SpendTable report={report} />);
    const rows = screen.getAllByRole("row");
    expect(rows[1]).toHaveTextContent("plan");
    expect(rows[1]).toHaveTextContent("planner");
    expect(rows[1]).toHaveTextContent("25%");
    expect(rows[1]).toHaveTextContent("$0.06");
    // Nothing priced is a dash, never $0.
    expect(within(rows[2]).getByText("—")).toBeInTheDocument();
    // Calls outside any combo are named as such.
    expect(rows[3]).toHaveTextContent("(no combo)");
    expect(rows[4]).toHaveTextContent("total");
    expect(rows[4]).toHaveTextContent("$0.06+");
    expect(screen.getByText(/no rate is on record for mystery/)).toBeInTheDocument();
  });
});
