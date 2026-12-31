# Model combos: named sets of stage models

A combo assigns a model to each stage of work (plan, implement, review,
verify, fix) plus the utility roles. A chat picks a combo where it picks a
model today; a chat with no combo behaves as it does now. Design agreed with
Greg on 2026-12-26. "Workflow" stays the name of the media node graph.

## Decisions

| Question | Decision |
|---|---|
| Name | Model combo, first built as "lineup" (`/combo`, `--combo`, `combos.json`) |
| Hand-off | Plan and implement share the chat, one model swap at plan approval. Review and verify run in fresh context from the diff. Findings are injected back for the fix model. |
| Advancing | Gates at plan approval and at choosing findings to fix. A per-combo `auto` switch removes both. |
| Auto and headless runs | Run the full pipeline once: plan, implement, review, verify, fix |
| Stage shape | Built-in stages in the UI. The file is an ordered stage list so a custom stage can be added later without a format change. |
| Plan entry | Checked Plan runs first. Only `smart_plan` opts into the utility check and skips same-model planning. |
| Review start | Only on `/code-review` in gated chats |
| Verify | Its own slot, inherits the review model |
| v1 scope | Desktop plan mode, local models in a combo, utility roles in the combo, headless `--combo` (replaces `--draft-model`) |

Inheritance when a slot is blank: plan → implement, review → implement,
verify → review, fix → implement, implement → the chat's model, utility →
today's `limits.json` roles.

The plan-entry choice is reasoned from the survey of other harnesses, not
measured. Before it is the default, compare it against always-plan and
never-plan on reserved eval tasks for pass rate, cost and latency.

## File shape

`~/.oxen-harness/combos.json` plus `<project>/.oxen-harness/combos.json`,
merged by name with the project winning (the `rules.rs` pattern). The chat's
chosen combo and current stage live in `session_state`.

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
easy to report. A combo spreads one task over several models at very
different prices, so every phase below tags its calls from its first commit.

### Gaps in the ledger today

- `record_usage_event` (`harness-agent/src/agent/mod.rs`) discards a failed
  ledger write with `let _ =`. Spend can go missing with no signal.
- `usage_events` stores tokens only. Cost is computed at read time from the
  current rate cache, so a rate change silently re-prices history.
- No row says which stage or combo it belongs to. Review spend lands on the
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
   `parent_session`), turn seq, combo, stage, kind, billed model@tier, requested model, and the
   request id shared with `requests.jsonl` and `errors.jsonl`.
4. **Overhead is visible, not folded in.** The plan-entry check, the uncached
   re-read after a stage swap, summaries, retries and fallbacks each get a
   distinct `kind`, so a report can say what the combo machinery itself cost.
5. **A failed ledger write is an error.** It goes to the host's error channel
   and `errors.jsonl`, and the session's spend is shown as incomplete.
6. **One pricing module** shared by the CLI, the desktop and the HTTP server.
   Both existing implementations move onto it.
7. **Totals reconcile.** A test asserts that the per-stage, per-model and
   per-session breakdowns of the same rows sum to the same total.
8. **Dollar caps.** A combo's `max_usd` stops an auto run at the next stage
   or round boundary and reports what was spent where. Token budgets stay.

### Reports and debugging

- `/usage session` shows this chat and its subagents by stage. Append a
  grouping such as `model` to change the breakdown. `/usage sessions`
  compares all sessions.
- `oxen-harness usage` takes `--by stage|model|combo|session|day|kind`,
  `--session`, `--since`, and `--json` or `--csv`.
- `usage explain <session>` lists every call in order: time, stage, kind,
  requested and billed model, the token split, rates, cost, retries, request
  id. This is the first thing to read when a number looks wrong.
- A headless `--combo` run ends with a per-stage table (model, calls, tokens,
  cached share, cost) and includes it in `--json` output, so eval runs can
  compare combos on cost as well as pass rate.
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

- [x] **1. Ledger foundation.** Migration for the new columns, frozen cost,
      shared pricing module, surfaced write failures, request id,
      reconciliation test, `usage --by` and `usage explain`. Useful with no
      combo at all.
- [x] **2. Model spec and safe stage swap.** One type for id, endpoint, tier
      and effort. A swap that leaves the new-chat default and the tier alone.
      Fix the stale fleet-spawner limits and the two `/model` bugs found in
      the survey (image flag, client not replaced when leaving a local model).
- [x] **3. Combo config and per-chat choice.** Loader with project overlay,
      `session_state`, `/combo`, composer picker, stage tagging on every
      call, `stage.changed`.
- [x] **4. Review, verify and fix on their own models.** Per-step model in
      `harness-review`, per-lane model in the fleet with real window, output
      cap and image handling for that model.
- [x] **5. Plan stage.** Plan mode in the host and protocol, desktop plan
      approval card, the pre-turn plan check, swap on approval.
- [x] **6. Auto and headless.** `auto`, `max_usd`, `--combo`, per-stage run
      summary, eval comparison of combos. Remove `--draft-model`.
- [x] **7. Settings → Models → Model combos page** with a per-stage cost view of recent
      runs, and local-model reload warnings.

## What was built differently from this plan

- **No single model-spec type.** A stage resolves to a `Seat` (model,
  effort, tier) in `harness-runtime`, an agent runs it as a `StageModel`,
  and where a model is served comes from `AgentConfig::endpoints`. Three
  small types at the layers that own them did the job one large one would
  have had to span crates to do.
- **`--draft-model` stays.** The eval suite uses it; removing it is its own
  change.
- **`cost_nanos`, not `cost_micros`**, so sums of tiny calls are exact.
- **No hub reconciliation.** Whether the hub returns a billed cost per
  response was not checked, so there is no `usage reconcile`.
- **A headless run's cost table is text on stderr.** The JSON form is
  `usage --session <id> --by stage --json`.
- **Every surface names the model at work.** The CLI meter says `plan on
  MODEL`, and both apps draw a line where the stage or model changes. The
  desktop rebuilds those lines from the ledger when a chat is reopened.
- **Fix is one turn.** The turn after a review that found problems runs on
  the fix model; the chat then returns to implement.

## Still open

- Measure the plan check against always-plan and never-plan on reserved
  eval tasks (pass rate, cost, latency) before treating default-on as
  settled. Nothing here was run against a real model.
- Look at the desktop UI in a running app.
- Per-stage reasoning effort and tier can be set in the file but not in the
  builder dialog.
- A local model as a review stage in the terminal when the chat is on a
  different model.

## Try it offline

No API key and no spend: a mock endpoint that answers by model name.

```sh
scripts/mock-combo-endpoint.py 18431 /tmp/combo-requests.log &
mkdir -p /tmp/combo-demo && cd /tmp/combo-demo && git init -q \
  && echo 'fn a() {}' > a.rs && git add . && git commit -qm init
export OXEN_HARNESS_DIR=/tmp/combo-home OXEN_API_KEY=x   # a throwaway config home

# The whole pipeline, unattended, ending with a cost table by stage:
oxen-harness --base-url http://127.0.0.1:18431 --model coder --workspace . --yolo \
  --combo 'plan=planner,implement=coder,review=finder,smol=tiny,smart' -p 'BIG add the feature'

oxen-harness usage --by stage          # the same spend, from the ledger
oxen-harness usage --by combo --json
oxen-harness usage --by session        # find the session id, then:
oxen-harness usage explain <session>   # every call, with rates and request ids
cat /tmp/combo-requests.log           # which model got which request
```

A prompt without the word BIG is answered directly by `coder`; with it, the
plan check sends it to `planner` first. Add `max=0.01` to the combo to see
the dollar cap stop the run before the plan is implemented.

## Known costs of the design

- A stage swap in the chat re-reads the transcript uncached, once per swap.
- Reasoning never crosses models, so the plan must be in visible text.
- One local model loads at a time. Two different local models in one combo
  pay a reload on each alternation.
- A smaller window on the implement model forces compaction after the swap.
