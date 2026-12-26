# Lineups: named sets of stage models

A lineup assigns a model to each stage of work (plan, implement, review,
verify, fix) plus the utility roles. A chat picks a lineup where it picks a
model today; a chat with no lineup behaves as it does now. Design agreed with
Greg on 2026-12-26. "Workflow" stays the name of the media node graph.

## Decisions

| Question | Decision |
|---|---|
| Name | Lineup (`/lineup`, `--lineup`, `lineups.json`) |
| Hand-off | Plan and implement share the chat, one model swap at plan approval. Review and verify run in fresh context from the diff. Findings are injected back for the fix model. |
| Advancing | Gates at plan approval and at choosing findings to fix. A per-lineup `auto` switch removes both. |
| Auto and headless runs | Run the full pipeline once: plan, implement, review, verify, fix |
| Stage shape | Built-in stages in the UI. The file is an ordered stage list so a custom stage can be added later without a format change. |
| Plan entry | A pre-turn check on the utility model decides plan or no plan. The plan-mode key forces or skips it. Skipped when plan and implement are the same model. |
| Review start | Only on `/code-review` in gated chats |
| Verify | Its own slot, inherits the review model |
| v1 scope | Desktop plan mode, local models in a lineup, utility roles in the lineup, headless `--lineup` (replaces `--draft-model`) |

Inheritance when a slot is blank: plan → implement, review → implement,
verify → review, fix → implement, implement → the chat's model, utility →
today's `limits.json` roles.

The plan-entry choice is reasoned from the survey of other harnesses, not
measured. Before it is the default, compare it against always-plan and
never-plan on reserved eval tasks for pass rate, cost and latency.

## File shape

`~/.oxen-harness/lineups.json` plus `<project>/.oxen-harness/lineups.json`,
merged by name with the project winning (the `rules.rs` pattern). The chat's
chosen lineup and current stage live in `session_state`.

```json
{
  "name": "frugal",
  "auto": false,
  "max_usd": 5.0,
  "stages": [
    { "stage": "plan",      "model": "<plan model id>", "effort": "high" },
    { "stage": "implement", "model": "<implement model id>" },
    { "stage": "review",    "model": "<review model id>" },
    { "stage": "verify" },
    { "stage": "fix" }
  ],
  "utility": { "smol": "<cheap model id>" }
}
```

## Cost tracking requirements

Greg's requirement: price and cost tracking must be robust, easy to debug and
easy to report. A lineup spreads one task over several models at very
different prices, so every phase below tags its calls from its first commit.

### Gaps in the ledger today

- `record_usage_event` (`harness-agent/src/agent/mod.rs`) discards a failed
  ledger write with `let _ =`. Spend can go missing with no signal.
- `usage_events` stores tokens only. Cost is computed at read time from the
  current rate cache, so a rate change silently re-prices history.
- No row says which stage or lineup it belongs to. Review spend lands on the
  parent session under the ordinary `turn` kind.
- No id joins a ledger row to its line in `requests.jsonl` or `errors.jsonl`.
- Pricing is implemented twice: `harness-cli/src/spend.rs` and the desktop's
  `commands/session.rs`.
- `SessionBudget` counts tokens, which says little when stage prices differ
  by an order of magnitude.
- The model on a row is the one that answered. The one that was asked for
  (before a fallback) is not recorded.

### Rules

1. **One row per model call, cost frozen at write time.** Each row keeps the
   token split it has now and adds `cost_nanos` (whole nano-dollars, so sums
   are exact) and the rates applied. A local model freezes at zero. A model
   with no known rate freezes nothing (`cost_nanos` NULL) and is priced from
   the current catalog when read. Tokens stay, so an explicit re-price is
   still possible.
2. **Unknown is never zero.** An unpriced row makes every total that includes
   it a floor (`$1.23+`), as the meter does today.
3. **Full attribution on the row:** session (the tree is walked through
   `parent_session`), turn seq, lineup, stage, kind, billed model@tier, requested model, and the
   request id shared with `requests.jsonl` and `errors.jsonl`.
4. **Overhead is visible, not folded in.** The plan-entry check, the uncached
   re-read after a stage swap, summaries, retries and fallbacks each get a
   distinct `kind`, so a report can say what the lineup machinery itself cost.
5. **A failed ledger write is an error.** It goes to the host's error channel
   and `errors.jsonl`, and the session's spend is shown as incomplete.
6. **One pricing module** shared by the CLI, the desktop and the HTTP server.
   Both existing implementations move onto it.
7. **Totals reconcile.** A test asserts that the per-stage, per-model and
   per-session breakdowns of the same rows sum to the same total.
8. **Dollar caps.** A lineup's `max_usd` stops an auto run at the next stage
   or round boundary and reports what was spent where. Token budgets stay.

### Reports and debugging

- `oxen-harness usage` and `/usage` take `--by stage|model|lineup|session|day`,
  `--session`, `--since`, and `--json` or `--csv`.
- `usage explain <session>` lists every call in order: time, stage, kind,
  requested and billed model, the token split, rates, cost, retries, request
  id. This is the first thing to read when a number looks wrong.
- A headless `--lineup` run ends with a per-stage table (model, calls, tokens,
  cached share, cost) and includes it in `--json` output, so eval runs can
  compare lineups on cost as well as pass rate.
- The desktop price meter and the CLI trailer break the session total down by
  stage. Both always show the active stage and model.
- The wire protocol carries stage, model and cost on usage events, and a
  `stage.changed` event.

Open question: whether the hub returns a billed cost per response. If it
does, store it beside the harness's own figure and add `usage reconcile` to
list rows where the two disagree.

## Build order

Each phase follows the AGENTS.md loop: tests first, all checks green, a
separate polish commit.

- [ ] **1. Ledger foundation.** Migration for the new columns, frozen cost,
      shared pricing module, surfaced write failures, request id,
      reconciliation test, `usage --by` and `usage explain`. Useful with no
      lineup at all.
- [ ] **2. Model spec and safe stage swap.** One type for id, endpoint, tier
      and effort. A swap that leaves the new-chat default and the tier alone.
      Fix the stale fleet-spawner limits and the two `/model` bugs found in
      the survey (image flag, client not replaced when leaving a local model).
- [ ] **3. Lineup config and per-chat choice.** Loader with project overlay,
      `session_state`, `/lineup`, composer picker, stage tagging on every
      call, `stage.changed`.
- [ ] **4. Review, verify and fix on their own models.** Per-step model in
      `harness-review`, per-lane model in the fleet with real window, output
      cap and image handling for that model.
- [ ] **5. Plan stage.** Plan mode in the host and protocol, desktop plan
      approval card, the pre-turn plan check, swap on approval.
- [ ] **6. Auto and headless.** `auto`, `max_usd`, `--lineup`, per-stage run
      summary, eval comparison of lineups. Remove `--draft-model`.
- [ ] **7. Settings → Lineups page** with a per-stage cost view of recent
      runs, and local-model reload warnings.

## Known costs of the design

- A stage swap in the chat re-reads the transcript uncached, once per swap.
- Reasoning never crosses models, so the plan must be in visible text.
- One local model loads at a time. Two different local models in one lineup
  pay a reload on each alternation.
- A smaller window on the implement model forces compaction after the swap.
