import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";

vi.mock("../../lib/ipc", () => import("../../test/ipcMock"));

import { TokenMeter } from "./TokenMeter";
import { useStore } from "../../lib/store";
import * as ipc from "../../test/ipcMock";
import { resetAll, setFeatureFlags } from "../../test/utils";

beforeEach(async () => {
  resetAll();
  await setFeatureFlags({ advanced_settings: true });
});

afterEach(() => setFeatureFlags());

const session = (compression_mode: "off" | "audit" | "on") =>
  useStore.setState({
    session: { ...ipc.sampleSession, session_id: "s1", tokens_used: 1200, compression_mode },
  });

describe("TokenMeter compression indicator", () => {
  it("shows no price until the ledger has priced the chat", () => {
    // A call in flight can't be priced before its reply reports the cache
    // hits; a full-rate guess would read high, then fall once it settled.
    session("off");
    render(<TokenMeter />);
    expect(document.querySelector(".token-meter-cost")).toBeNull();
  });

  it("shows the chat's tree spend, subagents included, once the store has it", async () => {
    session("off");
    useStore.setState({ treeUsage: { s1: { tokens: 250_000, cost: 0.62, unpriced: false } } });
    render(<TokenMeter />);
    expect(await screen.findByText("$0.62")).toBeInTheDocument();
    expect(document.querySelector(".token-meter-used")).toHaveTextContent("250,000 tokens used");
  });

  it("re-reads the tree spend as lanes spend, once per burst", async () => {
    vi.useFakeTimers();
    try {
      ipc.sessionTreeUsage.mockResolvedValue({
        rows: [],
        total_cost_usd: 1.5,
        prompt_tokens: 300_000,
        completion_tokens: 5_000,
        has_unpriced_usage: false,
      });
      session("off");
      useStore.setState({ fleets: { f1: { session: "s1", source: "turn", focused: null, lanes: [] } } });
      const budget = { session: "s1", fleet: "f1", tokens: 1, max_tokens: 10, requests: 1, max_requests: 9, spawns: 1, max_spawns: 9 };
      useStore.getState().ingestFleetBudget(budget);
      useStore.getState().ingestFleetBudget({ ...budget, tokens: 2 });
      useStore.getState().ingestFleetBudget({ ...budget, tokens: 3 });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      expect(ipc.sessionTreeUsage).toHaveBeenCalledTimes(1);
      expect(useStore.getState().treeUsage.s1).toEqual({ tokens: 305_000, cost: 1.5, unpriced: false });
    } finally {
      vi.useRealTimers();
    }
  });

  it("reads context, then tokens used and cost, then speed — like the TUI", async () => {
    useStore.setState({
      session: { ...ipc.sampleSession, session_id: "s1", tokens_used: 1200, context_tokens: 140_000, context_window: 200_000, compression_mode: "off" },
      treeUsage: { s1: { tokens: 1200, cost: 0.01, unpriced: false } },
    });
    const { container } = render(<TokenMeter />);
    await waitFor(() => expect(container.querySelector(".token-meter-cost")).not.toBeNull());
    const order = [...container.querySelector(".token-meter")!.children].map((el) => el.className.split(" ")[0]);
    expect(order).toEqual(["token-meter-ctx", "token-meter-used", "token-meter-cost", "speed-meter"]);
    // 70% full: the figure warms before compaction.
    expect(container.querySelector(".token-meter-ctx")).toHaveAttribute("data-level", "warn");
    expect(container.querySelector(".speed-meter")).toHaveTextContent("—tok/s");
  });

  it("counts compactions on the meter, never as a line in the thread", () => {
    session("off");
    useStore.setState({ threads: { s1: [] } });
    render(<TokenMeter />);
    expect(screen.queryByText(/compacted/)).not.toBeInTheDocument();
    act(() => useStore.getState().ingestCompacted({ session: "s1", detail: "pruned", total: 2 }));
    expect(screen.getByText("compacted 2×")).toBeInTheDocument();
    expect(useStore.getState().threads.s1).toEqual([]);
  });

  it("shows nothing about compression when the session's mode is off", () => {
    session("off");
    render(<TokenMeter />);
    expect(screen.queryByText(/would save|saved ~/)).not.toBeInTheDocument();
  });

  it("hides the savings readout without the advanced-settings flag", async () => {
    // The composer's picker is the quick way to switch modes; without it the
    // readout is a number the user can't act on from the chat.
    await setFeatureFlags();
    session("audit");
    render(<TokenMeter />);
    expect(screen.queryByText(/would save|saved ~/)).not.toBeInTheDocument();
  });

  it("is armed at ~0 in audit mode before any savings exist", () => {
    // The whole point: audit visibly measures from the first call, so "armed
    // but nothing eligible yet" is distinguishable from "not working".
    session("audit");
    render(<TokenMeter />);
    expect(screen.getByText(/would save ~0/)).toBeInTheDocument();
  });

  it("shows the session's accumulated savings once compression reports them", () => {
    session("audit");
    act(() =>
      useStore.getState().ingestCompression({
        session: "s1",
        mode: "audit",
        saved_tokens: 2100,
        total_saved_tokens: 2100,
        results_compressed: 1,
      }),
    );
    render(<TokenMeter />);
    expect(screen.getByText(/would save ~2\.1k/)).toBeInTheDocument();
  });

  it('reads "saved" (not "would save") when compression is on', () => {
    session("on");
    render(<TokenMeter />);
    expect(screen.getByText(/^saved ~0$/)).toBeInTheDocument();
  });
});
