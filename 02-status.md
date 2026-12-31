# Project Status & Roadmap

**Purpose:** Where we are, what's next, what's done. Pull this in for any working session.
**Updated:** 2026-12-31

---

## Local app integrations — 2026-12-31

[ACP and native RPC](RPC.md) support concurrent text sessions, model
selection, tool permissions, cancellation and durable history over stdio.
`acp --paseo-config` prints a ready-to-merge provider. Verified with
Paseo 0.23.2's generic ACP client and a Python standard-library client
against a mock model. Live account and graphical launcher checks remain open.

## Interrupted evaluation review — 2026-12-31

The [single pass review](benchmarks/harbor/failure-review.md#interrupted-single-pass--fast27)
reconciles 28 passes, 13 zeros, one ungraded and 143 unstarted tasks.
The runner accounts for concurrent storage needs, fills idle slots from
nearby tasks that fit, collects grades under disk pressure and shares
brief cooldowns within the queue deadline. Tool
repair preserves literal whitespace inside encoded JSON. Live throughput,
cost and quality on independent tasks remain unmeasured.

## File read compatibility — 2026-12-31

`read_file` ignores blank `symbol` and empty `ranges` placeholders alongside
a valid selection. Empty selectors alone and conflicting selections still
fail. Omit all selectors for the default read.

## Terminal combo setup — 2026-12-31

New combos show `TBD` while choosing steps. Editing with `/combo steps`
shows the effective models. The checklist and model picker use spare rows
for spacing. After model selection the builder suggests a name and shows
the final lineup, including inherited models. Left and Right move the
cursor within the suggested name so users can edit either model in place.
Enter saves, and a duplicate name prompts them to try again.

## Terminal usage reports — 2026-12-31

`/usage session` shows the current chat and its subagents by stage.
`/usage sessions` compares all sessions. The original `/usage here` alias
still works.

## Terminal plan display — 2026-12-31

The TUI keeps plan mode instructions out of the conversation and shows the
plan filename on approval. Use `/plan show` to read the file or open a folded
checklist to see its steps. The model still receives the full approved plan.

## Terminal model picker — 2026-12-31

`/` highlights the first command. `/model` opens on the first choice with
separate sections for combos and models. Type or paste to filter, use arrows,
page keys or the wheel to move, then Enter to select. The combo builder uses
the same picker for stage models. Inline lists adapt to short terminals.

## Terminal combo selection — 2026-12-31

`/model` and `/combo` list saved combos with their enabled steps and models.
Type a name in the live composer to filter the list. The status line shows
the active combo alongside its stage and model when space permits.

## Desktop planning controls — 2026-12-29

The composer shows the read-only state and exit next to the draft. Approval
requires a visible plan. On reload the app can restore the plan from this
chat's last turn. Combo options and `/combo steps` show enabled
steps as checkboxes. Desktop options include model choices, approval and
spending limits. The menu saves changes automatically and supports inline
renaming. Progress appears only during a run.

## Model combo steps — 2026-12-28

Choose Plan, Implement and Review in the desktop builder, the chat’s Combo
options menu or `/combo steps`. Plan and Implement start enabled. Review is optional
and adds verification, with fixes available when Implement is enabled.

## First full evaluation review — 2026-12-27

The [trial review](benchmarks/harbor/failure-review.md) covers all 48 first-attempt
misses, 78 subsequent failed grades and 24 ungraded jobs. The pinned batch
stopped at its budget guard with 437 grades. Offline checks verified atomic
edit handling, build diagnostics through pipes, guest Git defaults and
pausing new work during infrastructure failures. Model quality, latency and
cost changes on independent workloads remain unmeasured.

## Model combos and the usage ledger — 2026-12-26

A chat can run on a **model combo**: a named model for each stage (plan,
implement, review, verify, fix). Merged to `main` on 2026-12-28:
the ledger, the engine and host, the CLI, the desktop and HTTP surfaces.

- **Ledger.** Usage rows carry combo, stage, requested model, turn, a
  request id shared with `requests.jsonl`, and a frozen cost. `oxen-harness
  usage --by stage|model|combo|session|day|kind` (table, JSON, CSV) and
  `usage explain <session>`. Lost rows are reported. One pricing module.
- **Engine.** Stage inheritance and the per-turn stage rule in
  `harness-runtime::combos`; per-model endpoints and limits, stage side
  agents, shared plan mode and the plan check in `harness-agent`; per-stage
  review models in `harness-review`; combo, stage, plan mode, auto runs and
  the dollar cap in `harness-host`.
- **Surfaces.** `/combo` and `--combo` in the CLI; combos in the desktop
  model picker with a builder, a stage picker, plan mode with an approval
  card, a spend breakdown behind the chat's price, Settings → Models; HTTP
  routes and three new events.

Verified: 2,071 Rust tests, 994 frontend tests, both Clippy runs, formatting,
TypeScript and the production build. Offline against a mock endpoint: a
headless run through all five stages with a per-stage cost table, and the
TUI through `/combo new`, `/combo show`, a turn, `/usage here` and
`/usage explain`.

Not verified: the desktop UI in a running app; any run against a real
model; whether the plan check improves cost or quality over always or never
planning (see `plans/combos.md`). See the decision "Combos" in
`03-decisions.md`.

## Harness Leaderboard preparation — 2026-12-25

The [optimization rules](AGENTS.md#learning-from-benchmarks-and-traces)
apply to both benchmark failures and real sessions. `trace analyze --review`
asks for a testable cause, a negative control and independent validation.
The [worked example](benchmarks/README.md#validate-a-harness-change) covers
misleading pipeline exit codes.

The follow-up to the 156-grade review adds bounded reread guidance,
comma-separated line pairs and one verification reminder for unattended
edits. New CLI builds checkpoint complete ATIF steps during long runs.
The host meter coordinates provider delays and reports usage separately
from unresolved reservations. The active evaluation uses its original
binary. These cases are development evidence. Transfer to new tasks
remains unmeasured.

The [Oxen Bench runbook](benchmarks/README.md) covers the local CLI,
pinned inputs, metered runner and static results build. A three-attempt
evaluation covers 77 Terminal-Bench and 108 DeepSWE tasks
(555 planned trials). The [dashboard](benchmarks/explorer/README.md)
follows the latest batch as grades arrive. The local **Live** page streams
assistant messages and tool activity for a selected running task.
Matched rankings compare the
same tasks against 25 public peers. The pilot and public board remain
available separately. Ten exclusions remain visible in Results. These
local rankings are provisional.

At the [74-grade checkpoint](benchmarks/harbor/README.md#december-23-suite-checkpoint),
14 failed traces led to longer model overload retries, deadline reminders
and closer checks of test pipelines and caller-visible behavior. These
changes apply to future builds. The running comparison keeps the original
binary and verifiers. Docker worker count and model concurrency can now be
tuned independently.

The [local Harbor runner](benchmarks/harbor/README.md) uses the unattended
coding profile, explicit endpoint limits and an opt-in ATIF trace. A local
manifest fixture passed schema and launch checks. Public CLI 0.0.16 lacks
the new flags. Submission is on hold pending benchmark review and a verified
release. Repository trials also exposed writes sent with `content`, now
normalized to `contents` before approval and display.
DeepSeek V4.1 Flash tool rounds now carry transient continuation data within
the same turn. In the [six-task pilot](plans/harbor-pilot-2026-12-23.md),
both builds scored 75% with equal suite weights. Reference cost fell from
$0.1316 to $0.0439 per trial. HTTPX cleanup still failed, and the candidate
had just one attempt per repository task. No submission was made.

The [six failure investigations](plans/harbor-pilot-2026-12-23.md#follow-up-on-the-six-graded-failures)
led to a Python iterator lifetime advisory, focused verification guidance,
and a longer rate-limit retry window for unattended coding. Fresh runs
passed cancellation and TOML. HTTPX passed twice in four development runs,
including the one on the latest build. These diagnostics are excluded from
the matched comparison.

[The fresh run](plans/harbor-pilot-2026-12-23.md#fresh-run-after-the-fixes)
passed 17/18 trials, including 2/3 on HTTPX. The historical peer CSV put Oxen 7th.
With the complete 450 public trials Oxen moved from 19th to 8th of 26
on the matched tasks. The suite mean rose to 91.7% and reference cost
rose to $0.0526 per trial. No submission was made.

[Oxen Bench](benchmarks/explorer/README.md) compares either run with
25 public harnesses on the same tasks. It includes the task catalog, 66
local trace summaries, public trace links, cost and token distributions,
and a separate full-suite leaderboard snapshot. The trace viewer opens
matching local ATIF recordings as conversations with tool inputs, results
and searchable step or trial JSON.

The [Harbor batch runner](benchmarks/harbor/README.md) and job reporter
produce shareable, redacted results. Bench picks up new reports in the
checkout and completed CLI editing and workflow evaluations on this
machine. Only complete comparable batches change the matched leaderboard.

## Empty Gemini replies — 2026-12-22

An empty answer or a recoverable Gemini generation failure now gets one
corrected request. A repeated failure surfaces the reason. Request logs
separate reasoning from other output when the server reports the split.
See [the retry decision](03-decisions.md#empty-generations-and-retry-cost--2026-12-22).

## Project memory and cache diagnosis — 2026-12-22

Native project and personal notes persist across sessions. Local learning
is the default. Manual, off and optional model-assisted modes are available
in both interfaces. Project notes follow linked Git worktrees. Use the
[quick start](README.md#remember-something-across-chats) for saves, undo,
single-source review and portable Markdown. The
[offline benchmark](plans/harness-eval-2026-12-22.md#cross-session-memory)
covers recall, corrections and isolation across fresh CLI processes.

Desktop Settings and the CLI share a selective Claude and Codex memory
inbox. The terminal startup menu counts the full library and offers a
one-time sync of all additions and updates, including skipped versions.
Both interfaces support search, editing, diffs, selection review and an
optional model critique of specific drafts. A desktop chat indicator opens
recalled copies. The terminal confirms imports and shows recalled copies
on demand in `/memories`. The agent retrieves bounded excerpts from approved
project snapshots. Context pruning favors
file reads explicitly named in the latest prompt. See [the review
flow](README.md#bring-project-memories-from-claude-or-codex).

`trace analyze` separates large warm misses and recoveries from idle time
and prefix changes. The [large prompt control](plans/harness-eval-2026-12-22.md#large-prompt-cache-control)
saw initial misses on a stable prefix. The cause of intermittent losses
in active sessions remains open.

## Verified coding and trace analysis — 2026-12-22

The shared agent batches approved same-file windows, shortens overlapping
read results, restores cache age on resume and supports syntax-aware
navigation. Ambiguous edits give bounded line hints. Headless runs fail on
incomplete turns. `--coding --verify` checks the result and permits one
repair. Optional `--draft-model` routing needs an explicit check.

`eval --suite workflows` adds four larger projects. `trace analyze` scans
local request logs and native tool activity, compares complete eval runs
and optionally reviews fixed aggregate metrics with `--review`. Model
recommendations need independent reproduction.

[Hosted evaluation and replay](plans/harness-eval-2026-12-22.md) covers
120 matched attempts per build. Both sides left 117 correct workspaces.
Normal completions with correct files rose from 111 to 116. Estimated
spend fell 9.0%. Draft escalation failed to recover the persistent
`clamp-retries` mismatch and remains opt-in.

## Usage accounting — 2026-12-22

The agent normalizes cache usage before recording calls. Request logs keep
the raw prompt count alongside the full count. Editing trials include
summary calls in their token counts and price each billed model or service
tier separately. Unknown costs stay unpriced.

The evaluation summary separates verified file outcomes from normal
completion, with totals for usage and stop reasons. A repeated tool loop
marks a subagent's work partial and skips any structured-output retry.

## Tool result efficiency — 2026-12-22

The shared agent sends one full copy of identical recent large reads and
budgets command logs alongside file pages. A scripted six-request run of
`sparse-table` read lines 1–699 and 992 three times, edited the three keys,
then checked the same lines again. Against `45cac6c`, total request bodies
fell from 210,295 to 122,986 bytes with the same verified files. Estimated
prompt tokens fell from 47,277 to 27,980, including the one-shot reminder
in the new estimate. This scripted run measures harness overhead only.

## Coding efficiency — 2026-12-21

`--coding -p` gives fresh headless turns a stable set of up to nine tools.
Prompt tests cover disabled questions and planning, the coding prefix size,
and retained tool preferences. The agent normalizes unambiguous file and
command aliases before approval, and edit results show a bounded preview
with old and new line numbers.

`oxen-harness eval` lists 30 editing tasks offline. An explicit `--run`
grades independent attempts against the full set of expected files and
reports per-attempt usage plus first-try and consistent success in JSONL.
The end-to-end test uses a scripted model that claims success both with
and without a real edit. Only the edited workspace passes.

An offline CLI probe with an empty workspace and the same prompt measured
10,742 estimated initial tokens for `-p` and 2,269 for `--coding -p`.
This measures initial request size. The scripted verifier smoke test
accepted all 30 known answers and rejected one deliberately missing edit.
These are harness checks, with no model quality score attached.

## Focused reads and parallel tool results — 2026-12-21

The shared agent can read up to 32 sections of a file in one call and
restore partial reads after a restart. The regression fixture compares
three five-line sections with a contiguous 1,000-line read and requires
the selected output to be less than one tenth the size. This measures
tool output bytes. Model billing depends on the rest of the request and
the provider cache.

Mock 8,192-token turns that previously overflowed now see all the results
of four and twelve parallel Unicode file reads. File pages, JSON Pointer and character paging use
the existing tools. Oversized command previews retain final diagnostics
for the model and the UI. See `03-decisions.md` for the Goose comparison.

The context meter, budget checks and summary requests reuse the agent's
tool definitions. Cache diagnostics hash message fields directly. Run
`cargo run -p harness-agent --example context_cost` for an offline comparison
of range selection and fingerprinting with the original JSON pass.

## Cache-aware compaction — 2026-12-11

Compaction is planned around the provider's prompt cache, after a $134
session that spent 71% of its bill on cache misses. A prune runs only when
it frees a real margin (30% of the budget); otherwise the oldest turns are
summarized, and a compaction that could only free a sliver is skipped. The summary pre-warms at 85% of the resident cap. A turn that ends
with background work running prepares a summary, which is spliced in only
if the wake-up arrives after the cache has expired (five minutes), and a
scheduled check-in's reply shows how to wait for a change in one command.
Open: explicit Gemini caching on the hub, and compacting for a human who
walks away with nothing running. See `03-decisions.md`.

## One project repository setting — 2026-12-04

The two project repository settings — the project page's "Repository" card
and Settings → Connection's "Project repository" — are one setting:
`project.json` `remote_repo`. Old `media_repo` values are read as a fallback
and never written; resolution is project repository → global default → the
hub's own, and every editor (project page, Settings, Gallery, `/repository`,
`project set-repo`) saves through the hub-checked path. See
`03-decisions.md`.

## Hub billing parity — 2026-11-30

The spend meters match the hub's bill. Prompt-cache writes are priced at the
hub's 1.25× input rate, and usage is ledgered under the service tier the hub
says it served (a tier the model doesn't offer bills as standard). Summaries
and side tasks ask for `low` reasoning effort, set per role under
`reasoning_effort` in `limits.json`. A model that refuses the effort is asked
again without it, once. The CLI meter prices compression savings at the
session's own prompt rate. One-hour cache writes are not priced (the harness
never asks for them), and desktop theme generation is not ledgered. See
`03-decisions.md`.

## Media destination switching — 2026-10-25

Each project picks the Oxen repository its assets (today: generations) go
to, from Settings → Connection's project-scoped "Project repository"
section, the Gallery header ("Saving to ▾"), or `/repository` (`/repo`) in
the CLI and desktop. The
picker lists the key's own namespace, organizations it can create repos in,
and repositories shared with it; a choice is checked against the hub (write
access, or a namespace where the hub will create it) before saving, and it
applies to the next generation in open chats too. See `03-decisions.md`.

## Research lane profiles — 2026-09-29

`spawn_agents` accepts per-agent `profile: "research"`; `map_agents` applies
its optional profile to every non-leaf item lane (the reduce lane stays full).
Research keeps only enabled file read/search, web search/fetch and
parked-content retrieval capabilities.
Full access remains the default. The profile is durable session state and is
enforced at agent construction and restore, including follow-ups and forks.
Inherited project conventions remain intact; built-in delegation guidance is
stripped and an idempotent profile appendix explains the restricted capabilities.
Parent guidance advertises research for read/search/fetch work. Session switches
derive tools from the preserved host registry, so returning to a parent restores
its enabled tools even after compression changes. Mock-provider tests exercise
reads and reject edits, shell, Git, delegation and media calls without changing files.
The standard-registry fixed-overhead estimate falls from 7,508 to 2,744 tokens
(~63%); actual provider token counts and project prompts will vary.

## Phase Overview

| Phase | Goal | Status |
|-------|------|--------|
| **0** | Scaffold: workspace, crates, first green tests, KB, license | ✅ Complete |
| **2** | `harness-tools`: fs read/write/edit/search, sandboxed shell, git, web search, ask_user_question | ✅ Complete |
| **3** | `harness-store`: SQLite history (verbatim) + JSONL export | ✅ Complete |
| **1** | `harness-llm`: Oxen client — tool-calling types, auth, SSE streaming | ✅ Complete |
| **4** | `harness-agent`: the agent (Ralph) loop | ✅ Complete |
| **5** | `harness-cli`: interactive streaming REPL | ✅ Complete |
| **6** | `app/`: Tauri v2 cross-platform desktop app | ✅ Scaffolded (compiles) |
| **7** | `harness-local`: extensible local GGUF models via llama.cpp | ✅ Complete |
| **8** | `harness-theme`: configurable + shareable themes (palette + voice) | ✅ Complete |
| **9** | `harness-loop`: goal-driven, self-verifying loops (discover→verify→iterate) | ✅ Complete |
| **10** | `harness-compress`: reversible context compression (off/audit/on) | ✅ Complete |
| **11** | `harness-review`: configurable code review — `/code-review` (find→verify→report, editable step prompts), desktop Settings page + Review button | ✅ Complete |
| **12** | Fleet: parallel subagents — `fleet::run_fleet` + `spawn_agents` tool (all modes), review find fan-out (3 lenses), live lanes w/ watch-a-lane in TUI (1-9/alt+1-9) and desktop panel | ✅ Complete |
| **13** | Cleanup pass: shared helpers → `harness-core` (text/fmt/json), CLI handlers → `commands/`, desktop bridge split (state/bridges/events/commands), a `/code-review` self-review with 17 fixes | ✅ Complete |
| **14** | Usage accounting: provider/fallback tokens per model call, daily activity ledger, estimated Oxen spend, desktop activity grid + CLI `/usage` | ✅ Complete |
| **15** | Long-running memory hardening: bounded streaming I/O, durable context checkpoints/CCR payloads, attachment budgets, bounded fleet/UI caches | ✅ Complete |
| **16** | Durable projects: guided creation, repo-local goals/instructions/context, project getting-started/settings page | ✅ Complete |

> Build order note: independent crates (tools, store) were built before the LLM
> client to keep each phase fast to verify. The agent loop lives in its own
> `harness-agent` crate (not `harness-core`) to avoid a dependency cycle.
> **652 Rust tests + 230 frontend tests passing**; CI runs fmt + clippy + tests + docs on the workspace, and tsc + vitest + bridge-clippy on the desktop app, on every push.

## Work panel opens on demand — 2026-09-29

New and restored conversations start without the work panel or its empty rail.
Explicit file/view actions open the panel for their owning conversation, and
the agent's `open_view` tool now expands it when collapsed. Persisted history
is retained without restoring panel visibility. View discovery runs at app
scope so the agent can discover modules before opening one. See
`plans/work-panel-visibility.md` for verification and review. All checks passed:
1,399 Rust tests, 691 frontend tests, TypeScript, workspace/native Clippy,
formatting and production build. The review also covered narrow-window opens
and conversation-scoped registration failures.

## Work panel release scope — 2026-09-28

Work-panel customization now defaults off. The view picker, welcome shortcuts,
View Studio, installed packages and authoring operations share the host's
`OXEN_WORKBENCH_CUSTOMIZATION` startup flag. Built-in file viewers and saved
workflow graphs remain available; old customization contexts fall back without
deleting users' files or packages. The flag can be enabled for hardening work
without rebuilding. Review also hardened fallback file navigation and preserved
forward history on startup. Verified with 1,399 Rust tests, 678 frontend tests,
formatting, both Clippy checks, TypeScript and the production build. See
`app/README.md` and `plans/workbench-release-flag.md`.

## Shared view selector — 2026-09-19

The work-view picker now uses a shared `Select` over the existing menu primitives:
module icons, descriptions, selected-state checks, keyboard/typeahead, and a
viewport-aware portal. It preserves compatible open files and uses the same
native-overlay behavior as the other app menus. `app/README.md` documents it as
the default for new single-choice selectors. Dedicated review fixed dynamic
option removal and upward menu positioning. Verification: 633 frontend tests,
TypeScript, production build, browser checks, formatting and native Clippy passed.
Nextest passed 1,368 tests (5 skipped, one existing test reported leaky). Workspace
Clippy remains blocked by an unrelated `too_many_arguments` warning in
`harness-agent/src/agent/tools.rs::run_repaired` during the `CallContext` refactor.
See `plans/shared-select.md` for the review and verification record.

## Live View Studio — 2026-09-18

Built a no-recompile package authoring loop: project scaffolds, live immutable
previews, agent tool, bounded runtime diagnostics, registered browser tests,
retained drafts, exact-revision installation, and a portable SDK. The dedicated
review/refactor is complete: same-code restarts remount correctly, source-specific
reports survive restarts, previous-preview rollback leaves source untouched,
native assets remain immutable in memory, and document switching protects drafts.

Final verification: fmt and workspace/native Clippy passed; 1,357 Rust tests
passed under nextest (5 skipped), 626 frontend tests passed, TypeScript, four SDK
tests, native command isolation, desktop assets and standalone workflow build
passed. Chrome smoke covered draft retention, concurrent-agent save conflicts,
registered tests/failure reports, light/dark themes and a 340-pixel panel without
horizontal overflow. Native interactive platform coverage and paid generation
remain untested. See `plans/view-studio.md` and [the builder guide](app/WORKBENCH.md).

## Workbench views and Oxen workflows — 2026-09-18

Implemented bundled module discovery, a public view SDK, conversation-owned
view navigation, revision-aware document drafts, and reviewed installable local
view packages. The first custom module is a drag/drop Oxen node graph covering
prompt rewriting, images, video, image/video upscaling, and collected outputs.
Agent tools can discover, open, inspect and explicitly run saved graphs. Run
snapshots/results are durable; edits never execute automatically. Canvas
artifacts now persist as project files. See [the guide](app/WORKBENCH.md).

Dedicated review/polish is complete. Final verification: 1,350 Rust tests passed
under nextest (5 skipped), 622 frontend tests passed, TypeScript, workspace/native
Clippy and formatting passed. The native command-isolation regression passed.
Browser verification exercised palette drag/drop, node movement, settings and
saving with no page errors and no independent right-panel tabs. Desktop assets
and the independent workflow package both build. Live paid generation and native
installed-view rendering on Windows/Linux have not been exercised.

## Phase 16 — Durable projects

**Status:** ✅ Complete

- [x] Replace the folder-only action with a guided **Start a project** flow for
      creating a new directory or adopting an existing one.
- [x] Keep creation focused on name, goal, and folder; persist an optional
      default parent directory for future new projects.
- [x] Persist project name, goal, instructions, and a context manifest in the
      repository at `.oxen-harness/project.json`; folder-only projects migrate
      implicitly with their directory basename and empty metadata.
- [x] Copy text/PDF/image references content-addressed into
      `.oxen-harness/context/`, with add/remove/deduplication behavior.
- [x] Add a model-selectable project getting-started/settings page with editable
      inline name/goal plus Instructions and Context cards. New projects land
      there; established projects resume their newest chat and expose the page
      from a files button in the chat titlebar.
- [x] Feed goals/instructions/context manifests into both desktop and CLI agent
      prompts; attach durable PDF/image context to the first prompt of new chats.

## Phase 15 — Long-running memory hardening

**Status:** ✅ Complete

- [x] Drain shell, git, verification, HTTP, and file streams incrementally with explicit bounds.
- [x] Checkpoint compacted active context in SQLite so cold resume avoids rebuilding the full transcript.
- [x] Bound resident context, attachment hydration, compression caches, fleet channels, and side-agent persistence.
- [x] Keep CCR originals on disk for workspace-backed agents instead of in heap.
- [x] Bound desktop session/tool caches, batch token events, and skip offscreen thread rendering.
- [x] Preserve full history on disk while truncating only transient display projections.

---

## Phase 0 — Scaffold

**Status:** ✅ Complete

- [x] Workspace `Cargo.toml` with shared workspace deps
- [x] Five crate skeletons (`core`, `llm`, `tools`, `store`, `cli`)
- [x] First green tests in each crate (role wire format, URL builder, tool trait, JSONL export)
- [x] Apache-2.0 `LICENSE`, `.gitignore`, `rust-toolchain.toml`
- [x] `README.md` + `AGENTS.md` (Ralph loop as the dev process)
- [x] Knowledge base filled in (`00`/`02`/`03`/`04`/`DOCUMENT-MAP`)
- [x] Verification loop green (`fmt`, `clippy`, tests)
- [x] `git init` + initial commit

---

## Phase 2 — harness-tools

**Status:** ✅ Complete (35 tests passing)

- [x] `Workspace` sandbox: path resolution rejecting escapes outside the root
- [x] `Tool` trait, `ToolRegistry` (dispatch by name), OpenAI tool definitions
- [x] `TypedTool` (2026-07-01): args are a typed struct, the schema derives from
      it via `schemars` (doc comments = model-facing descriptions) — replaced
      the hand-written schemas + `args` extraction helpers across all tools
- [x] fs tools: `read_file`, `write_file`, `edit_file` (unique-match), `search_files`
- [x] `run_shell`: command execution pinned to workspace root
- [x] `git`: status / diff / log / commit
- [x] `web_search`: Brave Search API (registered only when `BRAVE_API_KEY` is set)
- [x] `ask_user_question`: interview the user with 1–4 multiple-choice questions
      (Claude Code `AskUserQuestion` shape: `header`/`question`/`options`/`multiSelect`).
      Rendering is host-specific via a `QuestionAsker` trait — the CLI draws an
      interactive `crossterm` picker; the desktop app shows a question card.

**Tooling parity pass** (2026-06-21) — researched Claude Code's essential tool set
and closed the obvious gaps (no MCP, no orchestration/network tools):

- [x] `read_file` now returns `cat -n` line numbers + `offset`/`limit` + truncation caps
- [x] `find_files` (Glob): find files by glob pattern, gitignore-aware, newest-first
- [x] `search_files` (Grep): regex search with `content`/`files_with_matches`/`count`
      output modes, `glob`/`path` filters, and `case_insensitive`
- [x] `run_shell`: `timeout_ms` (default 120s) + 30k-char output cap to prevent hangs/blowups
- [x] System prompt updated to steer toward dedicated tools + read-before-edit

---

## Phase 3 — harness-store

**Status:** ✅ Complete (7 tests passing)

- [x] SQLite schema: `sessions` + `messages` (verbatim `raw_json`, per-session `seq`)
- [x] `create_session` / `append_message` (any serializable message) / `messages`
- [x] Tool-call messages stored and read back verbatim
- [x] `export_jsonl` (one verbatim message per line) for fine-tuning
- [x] Persists across reopen

---

## Phase 1 — harness-llm

**Status:** ✅ Complete (14 tests)

- [x] OpenAI-compatible request/response types (incl. `tools`, `tool_calls`, `tool_choice`)
- [x] Auth resolution: `OXEN_API_KEY` → parse `auth_config.toml` by host (no `liboxen`)
- [x] Non-streaming chat completion call (mocked with `mockito`)
- [x] SSE streaming of assistant tokens (`SseDecoder` + `StreamAssembler`)
- [x] Tool-call parsing + streamed tool-call fragment merging

---

## Phase 4 — harness-agent

**Status:** ✅ Complete (1 integration test exercising the full loop)

- [x] `Agent` wires `OxenClient` + `ToolRegistry` + `HistoryStore`
- [x] Ralph loop: stream model → run tool calls → append `tool` messages → repeat → stop
- [x] `AgentEvent` surfaces tokens + tool start/end for live UIs
- [x] Every message persisted verbatim as produced
- [x] Scripted-mock integration test: tool call then final answer

---

## Phase 5 — harness-cli

**Status:** ✅ Complete (39 tests; binary verified)

- [x] `oxen-harness` binary with clap args (`--model`, `--workspace`, `--base-url`,
      `--host`, `--resume`, `--local`) + `models` subcommand group
- [x] Interactive REPL (rustyline) with live token streaming to stdout
- [x] **Oregon-Trail themed UI** (`theme.rs`): 24-bit color, "OXEN TRAIL" ASCII
      wordmark + covered-wagon banner, "size up the situation" trail journal
- [x] In-place animated spinner with rotating trail verbs ("Fording the river…",
      "Yoking the oxen…") + elapsed time, Claude-Code style (no flicker)
- [x] **Streaming Markdown renderer** (`markdown.rs`): headings, bold/italic, inline
      `code`, lists, blockquotes, rules, links, and fenced code blocks rendered live
      (line granularity); GFM tables buffered + drawn as aligned box-drawn grids
      (with `:--`/`--:`/`:-:` alignment); tombstone "you have died of…" screen on quit
- [x] Themed tool lines (`◆ verb  name(args)` / `└─ result`) and death-message errors
- [x] Color auto-disabled for non-TTY / `NO_COLOR` / `TERM=dumb` (piped output stays clean)
- [x] Slash commands themed as the game menu: `/help`, `/model [name]`, `/export [path]`, `/exit`
- [x] Sessions persisted to `~/.oxen-harness/history.sqlite`
- [x] **Resume by id** (`--resume <SESSION_ID>`): the death screen engraves the
      session id + resume command; resuming restores the saved transcript,
      workspace, and model (overridable with `--workspace` / `--model`)
- [x] **Local models**: `models list/pull/remove/path` subcommands (themed table +
      Oregon-Trail download progress bar) and `--local <id>` to run a downloaded
      model through `llama-server` for the session
- [x] **Interactive clarifying questions**: a Claude-Code-style picker, now in a
      reusable `picker.rs` module (single/multi-select, number jumps, "type my own
      answer" row, `esc`/`Ctrl-C` cancel; raw mode via RAII guard; `spawn_blocking`;
      non-TTY fallback). `ask.rs` delegates to it; `/theme` selection reuses it.
- [x] **Themes** (`theme.rs` reads `harness_theme::Theme`; `commands/theme.rs`): `/theme`
      opens the picker, `/theme use|import|export`, and `/theme new [vibe]` runs a
      short interview + model generation to vibe-code a theme. Top-level
      `oxen-harness theme list|use|export|import|path|remove` for sharing/scripting.
      Theme switches hot-swap the live UI.
- [x] Graceful, helpful exit when no API key is configured
- [x] **Live sticky-bottom composer** (`live.rs`): on an interactive TTY, a
      composer pinned to the bottom row lets the user type while a turn streams.
      Turn output scrolls inside a DECSTBM region above it; submitted lines stack
      onto the `MessageQueue` (prompt shows `[n queued]`) and auto-drain in order
      when the turn ends. Raw-mode Ctrl-C interrupts, Ctrl-D exits. Gated behind
      `is_terminal() && animates()`; pipes/`NO_COLOR`/`TERM=dumb` keep the classic
      blocking prompt. Composer line-editing is a pure, unit-tested `Composer`.

---

## Phase 6 — Tauri v2 desktop app (`app/`)

**Status:** ✅ Scaffolded; Rust bridge compiles + clippy-clean

- [x] Separate Cargo project (excluded from the core workspace) so core stays fast
- [x] `src-tauri` bridge: `run_turn` + `session_info` commands over `harness-agent`
- [x] Live streaming to the UI via `agent://token` / `agent://tool` events
- [x] Dependency-free chat frontend (Cursor-agents-style) using `withGlobalTauri`
- [x] **Local models in the UI**: `list_models` / `pull_model` / `remove_model` /
      `use_local_model` commands; a "🐂 Local models" modal lists the catalog with
      disk usage, downloads with a live progress bar (`models://progress`), and
      switches the session to a local model
- [x] **Clarifying questions in the UI**: `ask_user_question` emits an
      `agent://question` event; the frontend shows a question card (radio /
      checkbox options + a free-text row) and `answer_question` unblocks the
      agent via a per-question channel
- [x] **Themes in the UI**: `list_themes` / `active_theme` / `use_theme` /
      `import_theme` / `export_theme` / `remove_theme` / `new_theme` commands; a
      "🎨 Theme" panel selects themes (applying the palette to CSS variables and
      using the voice phrases), vibe-codes a new theme via the model, and
      imports/exports shareable theme files
- [x] **Desktop slash commands**: typing `/` opens a keyboard-navigable command
      list; the CLI command families dispatch to native desktop actions without
      reaching the model (desktop intentionally omits `/exit`). `/loop` has full
      list/show/new/run/goal/import/export/remove/path parity and runs through
      the shared cancellable `harness-loop` runner.
- [x] Tauri v2 capability granting `core:default`; valid app icon
- [ ] Run-time GUI verification (needs a desktop session + API key; `cargo tauri dev`)
- [ ] App icons for bundling + enable `bundle.active` for installers

---

## Phase 7 — harness-local (local models via llama.cpp)

**Status:** ✅ Complete (53 tests passing)

- [x] Config-driven `catalog`: curated Qwen3 GGUFs (`Q4_K_M`) from 0.6B →
      32B + 30B-A3B MoE, plus Bonsai 27B binary (`Q1_0`) and mainline-compatible
      ternary (`Q2_g64`) builds, with exact HF repo/file/size/context metadata
- [x] New model families default to one exact artifact; the standard Q8→Q3
      filename ladder is opt-in (`derive_quants`) so the catalog never invents
      unsupported downloads. User additions/overrides live in
      `~/.oxen-harness/local-models.json`.
- [x] `ModelStore`: `~/.oxen-harness/models/` dir — installed status, per-model +
      total disk usage, streaming download (atomic `.part` → rename) with progress,
      and remove
- [x] `LocalServer`: locate `llama-server` (`LLAMA_SERVER` override, managed
      runtime, or `PATH`), pick a free port, spawn against a GGUF (`--jinja` for
      tool calling), poll `/health` until loaded, and kill on drop (no leaked
      background server). The managed Apple Silicon runtime is pinned to
      llama.cpp `b13580` for Muse Glimmer 1.5 support (Muse Glimmer 30B needs
      `b10353`, Qwen4 `b12969`, Inkling 2 Mini `b12600`; Bonsai Q1/Q2 already
      worked on `b10002`).
- [x] Talks to the agent as just another OpenAI-compatible endpoint
      (`http://127.0.0.1:<port>/v1`, throwaway key) — no client changes needed
- [x] Downloads managed in-process (not delegated to `llama-server --hf`) so both
      the CLI and UI can show real progress + disk usage
- [x] Oct 2026 catalog refresh: gpt-oss 20B, Gemma 4 26B A4B, Qwen3.8 27B,
      Qwen3.6 35B A3B, GLM-4.7 Flash, each Q4 (~17 GB) plus a 24 GB-tier
      Q3/IQ3 build (~12–13 GB). The 12–13 GB builds were run end to end on a
      36 GB M4 Max with a dev stack open (3 `-p` bug-fix turns + llama-bench
      each): Gemma 4 Q3 3/3 at ~45 tok/s, Qwen3.6 IQ3 3/3 at ~34, GLM IQ3
      3/3 at ~29, Qwen3.8 IQ3 5/5 but ~8 tok/s, gpt-oss 2/3 at ~37. The
      ~16 GB Q4 builds (GLM-4.7 Flash Q4 tried) swapped ~7 GB of apps out on
      that machine, so treat Q4 as "32 GB with little else running".
- [x] LFM2.5 24B A2B (Liquid AI, released 2026-10-13): official QAD-Q4_0 GGUF
      (13.6 GB, `lfm2moe`, pythonic `<|tool_call_start|>` tool calls) loads on
      the pinned `b10353` runtime with no harness changes. Same eval: 4/4 at
      22–33 s, 139 tok/s decode, 1449 tok/s prompt, free memory never below
      22% — the new best local pick.
- [x] Recursive Flint 40B-A2.5B (released 2026-10-21): llama.cpp support
      landed the same day in `b11803` (PR #30928), so the runtime pin moved
      from `b10353`. Two catalog entries: `flint-40b-a2.5b` (official INT4 as
      Q4_1, 26 GB, 48 GB Macs, untested here) and `flint-40b-a2.5b-q2`
      (Unsloth UD-Q2_K_XL, 13.6 GB). Reasoning and GLM-style `<arg_key>`
      tool calls parse into `reasoning_content`/`tool_calls` with no harness
      changes. The GGUF carries the recommended sampling (temp 1.0, top-k 20,
      top-p 0.95). Eval on the 36 GB M4 Max: 7/7 bug-fix runs, 92 tok/s
      decode, but 28–341 s per run (median ~140 s): at 2-bit it sometimes
      repeats one `edit_file` key pair until it hits the 4096-token reply cap,
      and the harness recovers. The bump also needed `--cache-ram 0` (see
      decisions) to keep Gemma 4 Q3 under the memory watchdog.
- [x] Inkling 2 Mini (Thinking Machines, released 2026-11-20): a 26B looped
      MoE (`inkling2_loop`). llama.cpp support merged the same day (PR #32694)
      and first shipped in `b12600`, so the runtime pin moved from `b11803`.
      One catalog entry, `inkling-2-mini` (ggml-org IQ4_NL, 17.6 GB). Unsloth's
      smaller builds use a different GGUF layout that stock llama.cpp cannot
      load yet. Reasoning and tool calls parse into
      `reasoning_content`/`tool_calls` with no harness changes; ~32 tok/s
      decode on the 36 GB M4 Max. The planner now uses a per-model KV cost
      (see decisions), which takes its window there from 8K to 32K. Eval is
      incomplete: with ~18 GB free it found, reproduced, and fixed the bug,
      then the memory watchdog stopped it before the turn ended. It needs
      ~19 GB free, so on a 36 GB Mac close the browser first.
- [x] Qwen4 35B A3B (Alibaba, open weights 2026-12-04): `qwen4exp`, a hybrid
      linear/sparse-attention MoE (~3B active) with a 20B-parameter n-gram
      "engram" table. llama.cpp support is PR #33626 (first in `b12969`); the
      runtime pin moved to `b12977`, the v1.1.1 release. Unsloth ships every
      quant as a split GGUF (weights + an 11.5 GB table), so the store gained
      split models: `shards` in the catalog, `{id}.shard{n}.gguf_file` on disk,
      `--shard` at launch, and `streamed_bytes` so memory fit ignores the
      table that llama.cpp reads lazily from disk (see decisions). Two
      entries: `qwen4-35b-a3b` (UD-Q4_K_M, 23.7 GB weights) and
      `qwen4-35b-a3b-iq2` (UD-IQ2_XXS, 11.9 GB). KV cost measured at 25,600
      bytes/token (10 attention layers + indexer keys). Eval on the 36 GB
      M4 Max with Chrome, Slack and Notion open: IQ2 fixed 2/2 bug-fix `-p`
      turns (24 s, 21 s), free memory bottomed at 15%, no watchdog stops.
      Q4 planned correctly (23.4 GiB) but the watchdog stopped it at +2.5 GB
      swap with ~14 GB free; it needs the browser closed on a 36 GB Mac.
- [x] Muse Glimmer 1.5 30B (Meta, released 2026-12-18): a 29.6B dense
      multimodal model — 52 layers, 1M context, text/image/video in, text out,
      Apache 2.0. Only 13 of 52 layers attend globally with 2 KV heads, so the
      KV cache is ~13 KiB/token and a 1M window is ~4 GB at 4 bits. One
      curated entry, `muse-glimmer-1.5-30b`: the INT4 `Q4_K` GGUF (14.6 GiB)
      plus its DFlash-2 drafter (1.75 GiB), 16.4 GiB together, `kv_bytes_per_token`
      recorded at 20 KiB so the planner serves a usable window rather than the
      8K the flat 128 KiB cover would allow. Supporting it added the bare `Q4_K`
      quant token, a `drafter` field on the catalog spec and `ModelRef` (fetched
      as `{id}.drafter.gguf_file`, passed as `--spec-draft-model -ngld 999`),
      and a runtime bump to `b13580` (vision/video projector PR #35153,
      token-aware chat parser PR #35283). Not yet run end to end here: the
      16.4 GB download would leave this machine's 31 GB-free disk tight.

---

## Phase 8 — harness-theme (configurable + shareable themes)

**Status:** ✅ Complete (15 tests passing)

- [x] `Theme` model: `Meta` + `Palette` (7 terminal colors + app bg/surface/border,
      each a `#rrggbb` `Color`) + `Voice` (prompt, spinner glyphs, thinking phrases,
      per-tool verbs, deaths, banner art/wordmark/labels, help items, exit art)
- [x] TOML (and JSON) load/save with **partial overrides** via deep-merge over the
      default, so a theme file (hand-written or model-generated) can set just a few
      fields; `to_toml` for export; `from_model_output` tolerates fences/prose
- [x] Built-ins: **Oregon Trail** (default), **Midnight**, **Synthwave**,
      **New York Times**, **Cupertino** — each with its own `[style]` (fonts,
      framing, hero layout) so they look genuinely different, not just recolored
- [x] `Store` under `~/.oxen-harness/`: `config.toml` active slug + `themes/<slug>.toml`;
      list (built-ins + installed, installed shadows built-in), resolve, set_active,
      save, import, export, remove; filesystem-safe slugs
- [x] Consumed by the CLI (`theme.rs` renders from the active `Theme`; `Ui` carries
      `Arc<Theme>`) and the desktop app (palette → CSS variables, voice phrases)
- [x] Vibe-coding: a short interview feeds the model `Theme::generation_system_prompt()`
      (schema + default as reference); output parsed, saved, and activated

---

## Phase 9 — harness-loop (goal-driven, self-verifying loops)

**Status:** ✅ Complete (16 tests passing; CLI wired)

- [x] `LoopSpec` + `Verify` (TOML): a **command** gate (shell exit 0 = pass) or a
      strict **rubric** gate (separate-checker scores 1–10 vs. criteria, threshold);
      `success_criteria`, `max_iterations` (default 8), optional `token_budget`
- [x] **Conditional gates** (2026-07-06): verify is a list of *named* gates, each
      with `run_when` (`always`, or `on_change` + glob patterns); a git content
      snapshot skips e.g. the test gate when no matching code changed, while
      failed/blocked gates always re-run
- [x] `LoopRunner`: drives DISCOVER→QUESTION→PLAN→EXECUTE→VERIFY→ITERATE — each
      pass composes goal + criteria + a journal digest of prior attempts, runs one
      agent turn (tools + `ask_user_question`), then runs the gate; stops on success,
      iteration cap, token budget, or agent error. The gate (not the model) decides.
- [x] `LoopJournal`: per-iteration record (summary + verify outcome), persisted to
      `~/.oxen-harness/loops/runs/<slug>.json` after each pass for resumability
- [x] `LoopStore`: shareable loops as `~/.oxen-harness/loops/<slug>.toml` (installed
      shadows built-in); built-ins `default` (fmt+clippy+test), `green-tests`, `clean-clippy`
- [x] CLI: `oxen-harness loop run|list|new|show|import|export|remove|path` and in-REPL
      `/loop run|goal|list|new|show|…`, reusing the shared `render::TurnRenderer`
      (extracted from `main.rs`) with Ctrl-C interrupt support
- [ ] Loop support in the Tauri desktop app (follow-up pass)

---

## Recent — extensibility push (2026-07-01)

Tools, skills, and the surfaces to manage them, in one sweep:

- **TypedTool refactor** (`harness-tools`): schemas derive from typed args
  structs — advertised interface and parsed arguments can't drift; registry
  completeness + schema-budget tests; "Adding a built-in tool" recipe in AGENTS.md.
- **Custom HTTP tools**: name + description + JSON-schema params + endpoint;
  arguments POST as JSON, response body = tool result. Settings → Tools editor
  with a simple parameter builder (JSON mode for complex schemas).
- **Skills** (Claude Code shape): `SKILL.md` dirs, global
  (`~/.oxen-harness/skills/`) + per-project (`.oxen-harness/skills/`, committed
  — see the repo's own `add-a-tool` skill). Progressive disclosure via a single
  `skill` tool; Settings → Skills page to create/edit/toggle; README
  "Extending the agent".
- **Host parity**: the CLI now applies tool prefs + skills like the desktop;
  both hosts gate the system prompt on the tools that actually survived
  preferences (canvas was hardcoded before).
- **Desktop navigation**: projects became a full-window picker page; the
  sidebar scopes to one project's chats.

---

## Recent — resilience push (2026-07-05 → 07)

Context growth, flaky endpoints, and recovering dead turns:

- **Context compression** (`harness-compress`, 2026-07-05): reversible
  compression of stale tool output before it goes on the wire — off / audit
  (measure, change nothing) / on. Compressed content leaves a `<<ccr:hash>>`
  marker the model can resolve with the `retrieve_original` tool; the
  transcript and store always keep the originals. Savings surface in the CLI
  meter, the desktop TokenMeter, and Settings.
- **Context compaction** (2026-07-05): instead of hard-stopping on
  `ContextWindowExceeded`, the agent prunes stale tool output, then summarizes
  the oldest turns (on user-turn boundaries) — the session continues with a
  `Compacted` event; the store keeps the full record.
- **Model-call retry** (2026-07-06): transient provider/network failures
  (5xx, rate limits, dead streams) retry with exponential backoff
  (`RetryPolicy`, default 4 attempts from 1s), emitting `Retrying` events so
  the UI shows a hiccup, not a hang; exhausted retries report attempts +
  model + endpoint (`RetriesExhausted`). Non-transient errors fail fast.
- **Recovery UX** (2026-07-06): `/retry` re-drives a transcript that stopped
  mid-turn without duplicating the user message (`Agent::continue_turn`);
  `--continue` reopens the newest session; both terminals print the same
  failure report with the way out.
- **Loop conditional gates** (2026-07-06): see Phase 9.
- **`/model` picker** (2026-07-07): `/model` with no argument opens the
  interactive picker (cloud catalog + installed local models, current marked);
  the live composer completes `/model <partial>` against ids *and* display
  names, and Enter accepts the highlighted completion. Unknown ids are saved
  as custom catalog entries.
- **Module shape pass** (2026-07-07): the three files that had grown past
  ~1200 lines were split by concern with no API changes — `harness-agent`
  (error/event/config + `agent/{turn,compression}`), the CLI's `live/`
  (turn/events/paint/completion), and `main.rs` (endpoint/turn/repl_loop +
  `model_cmd`/`compression_cmd`).

## Recent — model usage reporting (2026-07-11)

- Every completed model call records timestamped prompt/completion tokens under
  its model and endpoint source. Provider counts win; unsupported endpoints use
  the existing calibrated estimate. Review agents, fleet lanes, one-shot model
  helpers, tool-loop calls, and partial replies all share the same ledger.
- Settings → Usage has a theme-aware yearly activity grid with daily hover
  totals, year navigation, and click-to-filter stats/model bars for one day.
- The desktop hero and CLI banner show all-time tokens and estimated spend;
  `/usage` prints the CLI's per-model input/output/cost table.
- Dollar figures use rates advertised by the configured Oxen-compatible
  endpoint's model catalog and are labeled estimates. Models without published
  rates remain explicitly unpriced rather than `$0.00`.

## Recent — data grid in the Editor pane (2026-07-16; removed 2026-07-26 — cut as bloat along with the Polars dependency; data files open in the plain code editor)

- CSV/TSV/JSONL/Parquet files open as an Airtable-style virtualized grid in the
  desktop Editor dock (`app/src/features/files/DataView.tsx`), with server-side
  paging/sorting/searching in a Polars-backed Tauri command module
  (`app/src-tauri/src/commands/dataset.rs`) — the webview only ever holds the
  visible ~200-row pages, so million-row files on disk scroll interactively.
- Cells edit in place (dtype-validated) and write back surgically: CSV/JSONL
  rewrite only the touched record byte-for-byte; Parquet rewrites the file
  under a 256 MB cap and is read-only beyond it. CSV/TSV/JSONL keep a Raw
  toggle into the ordinary code editor.

## Recent — parity pass against oh-my-pi and pi (2026-07-24)

Branch `harness-parity-improvements`; the study and full roadmap are in
`plans/harness-parity-improvements.md`, whose Progress log tracks what shipped.

- **Project conventions in the prompt**: `AGENTS.md`/`CLAUDE.md` (plus Cursor,
  Cline, and Copilot rule files) are discovered and folded into the system
  prompt inside the cached prefix; path-scoped rules ride along on the first
  touch of a file they govern. `/context` shows what was loaded.
- **File-editing safety**: edits are gated on a prior read, refused when the
  file moved on disk since that read, and serialized per path — the last of
  which is what makes parallel fleet lanes survivable at all.
- **`edit_file` takes a batch** of replacements (matched against the original,
  all-or-nothing), and preserves CRLF/BOM.
- **Truncated `run_shell` output is retrievable** rather than destroyed, via
  the existing CCR store; `retrieve_original` is now always registered.
- **Structural reads**: a whole-file read of a big source file returns an
  outline with function bodies elided, and editing into an elided range is
  refused with the range to re-read.
- **Model roles + fallback chains**: `smol`/`summary` route work off the
  session model; a model that keeps failing transiently hands the call to the
  next configured one instead of ending the turn.
- **`run_shell` remembers `cd` and `export`** between calls.
- **Post-edit syntax check**: an edit that leaves the file unparseable says so
  on the tool result, comparing before/after so an already-broken file isn't
  blamed on the edit that touched it.
- **Editing fleets isolate** in per-lane git worktrees and return patches.
- **Stream rules**: user/project regex corrections that watch the reply as it
  streams and interrupt it on a match, with a Settings → Rules page whose
  tester runs the agent's own regex engine (never the browser's) so what you
  see is what will fire. The terminal gets the same capabilities via `/rules`
  (list, guided add, on/off, rm, test), applied to the live session. Written up
  in the README under "Extending the agent". A shared suggestion library
  (`harness_runtime::rules::suggestions`) backs both the desktop gallery and
  `/rules suggest`, so a new user starts from explained examples rather than a
  blank page and a regex field. Rules can also be *drafted* by the model from a
  plain-language description (Settings → Rules, or `/rules draft`), with the
  draft verified against the model's own example and counter-example before it
  is offered. Drafting is a conversation: tokens stream to the editor
  (`rules://draft`), each proposal shows the check that ran on it, and
  follow-ups revise the rule on the table rather than starting over.

## Recent — smoothness pass from the oh-my-pi study (2026-09-01)

A deep read of oh-my-pi (report: the "omp Field Notes" artifact) turned into a
port of the patterns that make an agent feel smooth, all green under
fmt/clippy/nextest (1107 tests) and verified at the pty surface:

- **Loop** — tool calls in one reply run in waves (shared together, exclusive
  alone; `Tool::concurrency`), results folded in call order, `call_id` on
  ToolStart/ToolEnd/protocol. Background tasks auto-deliver their output as
  messages (no polling); a mid-turn user message backgrounds a running shell
  command early (steer channel). Argument repair (heal cut-off JSON, coerce
  to the schema), empty results spelled out, loop guard canonicalizes args,
  stage-1 compaction prunes only what the overflow needs, side agents run
  under a RoundBudget (40/60), every corrective re-call emits `Nudged`.
- **Tools** — non-interactive shell env, grep/find/cat interception, 60 s
  patience, `task_output wait_ms`, live output broadcast, line-addressed
  edit hunks (hashline-inspired), `update_plan`/`ask` hygiene lines.
- **CLI** — streaming command-output card + Ctrl+O, richer sealed summaries,
  Esc cancels, Ctrl+Q/Ctrl+Enter queue + Alt+↑ un-queue, multi-line pastes +
  paste chips, meters with branch/mode/timer/colour-graded fill, terminal
  title + bell, instant startup (pricing off the critical path), recent trails
  in the banner, `/resume` picker + bare `--resume`, `-p` print mode, custom
  Markdown slash commands, `/fork` + `/rewind` on session forks, prompt
  history keeps newlines.
- **Store/app** — session forks (migration 11); the desktop app pairs tool
  chips by `call_id`, appends live output, and shows `agent.notice` lines.

Second round (same day): `@path` completion, double-Esc rewind, `/help` key
table, `spawn_agents wait: false` with aside delivery (registry `Asides`),
loop guard catches interleaved repeats, compaction summaries carry a
`<files>` block, plan mode (gate latch + `/plan on|off|approve|show`),
`/model roles` + a first-run model pick, quiet `-p` when local models
narrate, and a real bug: the kitty-keyboard probe cost 2 s on every prompt
on terminals that never answer (Apple Terminal, ptys) — now once per
process. pty-verified: plan mode refuses a write with a clear message; a
background fleet's report is delivered on the next round.

Images (2026-09-07, from omp's composer/transcript image handling):
downscale to 1568 px / upscale under 200 px before send with dimensions on
the attachment, Finder file-list before bitmap on paste, atomic chip
deletion, `@image.png` mentions attach, `-p` attaches, inline thumbnails on
attach and for tool-produced images (`graphics.rs`: kitty + iTerm2 by env,
`OXEN_HARNESS_IMAGES=off`), `read_file` on an image attaches it for the
model (marker + size line), OSC 8 links, Ctrl+G external editor.

Deliberately not copied: sixty providers, yolo-by-default approvals, magic
keywords, vibe/goal modes, IRC between subagents, in-process TS extensions.

## Recent — fleet hardening, phase 0 of the recursive fleet plan (2026-09-13)

The first phase of the Recursive Fleet Plan (the September study of Claude
Code, Codex, oh-my-pi, Prime's RLM harness and the RLM paper against our
`spawn_agents`): plug the holes before adding depth. Nothing new for the
model to call yet.

- **One subagent config.** `AgentConfig::for_subagent` decides everything a
  lane inherits differently (smol role, non-interactive gate, round budget,
  no re-attached project binaries, trail-free prompt); `side_agent` and the
  fleet spawner both use it. A `spawn_agents` lane previously had no round
  budget at all and re-uploaded every project PDF.
- **Clocks.** `FleetLimits`: a 10-minute lane time limit and a 30-minute
  fleet deadline beside the concurrency cap. Stopped lanes keep what they
  streamed, marked with a `LaneStop`; a lane that ignores its stop for 20 s
  is abandoned. The fleet stops on its own child token, never the caller's.
- **Bounded results.** `combine_outcomes_capped` gives each lane 12k chars
  (or its share of 48k) and parks the whole reply in the registry's overflow
  store behind a `<<ccr:HASH>>` marker for `retrieve_original`. The review
  pipeline keeps whole replies (they feed a fresh side agent).
- **Named, stoppable, bounded fleets.** Every `fleet.*` event and `FleetSink`
  call names its fleet; the host batches lane tokens per (fleet, lane), the
  CLI hub keeps every fleet in flight and paints the oldest, the desktop
  shows one panel per fleet with a Stop button. `cancel_fleet` /
  `POST /v1/sessions/{id}/fleets/{fleet}/cancel` stops one fleet without
  ending the turn. At most three fleets per session in flight.
- **Classification.** `spawn_agents` is `Exclusive` (mutating to the gate,
  alone in its wave); plan mode admits it by name.
- **Attribution.** Lane and review spend is recorded against the spawning
  session (`HistoryStore::usage_for_session`), the seam a tree-wide budget
  hangs off next. Lane shells share the overflow store.

Next phases, in order: a subagent as a persisted, resumable object with a
typed result; depth 2 with a shared tree budget; context-as-variable
(handles for big tool outputs, batched tool-less leaf calls); a declarative
`map_agents`; fork mode; an agent hub.

## Recent — recursive fleets, phases 1–6 of the plan (2026-09-13)

The rest of the Recursive Fleet Plan, same day. A subagent is now an object
with a name, a typed result, a transcript, and a budget, and the tree can
go one level deeper without losing its wallet.

- **A lane is a persisted, resumable object.** A lane is a session under
  `sessions.parent_session` (M13): transcript kept, hidden from every chat
  list, deleted with its parent. Its id is what everything addresses it by:
  `send_to_agent` resumes it with its context for a follow-up, `read_agent`
  reads its full reply (lines / grep), `GET …/agents` lists a session's
  lanes, `…/agents/{agent}/cancel|interject` reach one running lane (the
  live registry, `AgentTree`). `SubagentResult` replaces the prose document:
  done / partial / failed with a coarse failure kind, the reply within the
  cap and the whole reply behind a handle, an optional parsed JSON reply
  (`output_schema`, re-asked twice), the patch handle, spend, rounds, and
  the commands the lane's gate refused. Lane notes (a refusal, a nudge, a
  compaction, a retry) reach hosts; `x` stops the watched lane in the CLI,
  ✕ in the desktop.
- **Depth two, one wallet.** `max_depth` 2: root → orchestrating lanes →
  leaves. A lane below the cap gets its own fleet tools on a child spawner
  (spawns under the lane, stops with it); leaves get none. Every lane of a
  root turn spends from one `TreeBudget` (tokens / calls / spawns; spawns
  admitted against it, calls charged to it), and a lane whose turn hits it
  stops with what it has — a partial result, never an error the root can't
  use. Lane and leaf prompt appendices say what each may do.
- **Context as a variable.** Tool results over 30k chars are parked behind
  a `<<ccr:HASH>>` handle (head shown); `retrieve_original` reads a slice
  (`lines`), a grep, or splits into parked `chunks`; `spawn_agents.inputs`
  hands lanes handles, never content; `ask_model` answers up to 32
  tool-less prompts in parallel on the smol role over named inputs (the
  RLM `llm_query_batched`); siblings stagger 3 s so one request warms the
  prompt cache for the rest.
- **`map_agents`.** One lane (or one cheap call, `leaf`) per item from a
  template, coverage guaranteed by construction, one typed row per item,
  rows memoized by (item, task, schema) so a stopped run re-issued only
  runs what's left; `reduce: "agent"` folds the rows.
- **`fork: true`.** A lane that starts from a copy of the parent's
  conversation (the agent publishes a snapshot right before a forking
  spawn), for work that depends on what was read and decided.
- **The hub.** `fleet_started` / `fleet_finished` trajectory lines in the
  developer log; `/agents` (+ `read <n|id>`) in the CLI; a collapsed
  "finished agents" list under the desktop's fleet panel.

Deliberately not built: an IRC bus between lanes, role-split orchestrators,
a script sandbox before the declarative tool proves insufficient, and a
tree-wide semaphore (a lane holding a slot while waiting on its children
would deadlock — `max_spawns` bounds the tree instead).

**Robustness pass, same day.** Agent-tool results are never re-parked
(a 48k fleet document was being cut to a 4k head by the new tool cap);
`send_to_agent` refuses a lane that is still running; lanes no longer
write the system prompt per transcript and forks start from one snapshot;
the `map_agents` memo persists beside the session; the tree budget defers
its reset while a background fleet is in flight; `fleet.budget` events
show the tree's spend live in both hosts; Enter steers the watched lane in
the CLI; a finished lane opens in the desktop inspector from the hub.

**Background and navigation pass, same day.** The task registry
snapshots itself and bumps a change feed; the host forwards `tasks.changed`
and serves list/kill routes without the agent lock; the CLI has `/tasks`
(`kill <n>`), `/agents show <n>` (a lane's whole transcript), and a watch
pane a third of the terminal tall; `map_agents` runs in the background with
`wait: false`. The desktop follows a running lane live in the inspector,
steers the watched lane from a one-line box, and lists background commands
with a stop each.

**Field-failure pass, same day.** The first real run (a Qwen model
through the Oxen hub, asked to research NFL games) exposed three gaps.
A proxy that hit its upstream timeout mid `spawn_agents` ended the stream
*cleanly* — finish reason, `[DONE]`, no usage — with the call's arguments
stopped at `{"agents": `; the client took that as a finished reply and the
model burned two rounds apologising for "its" malformed call. A tool call
whose arguments end mid-value (serde's EOF class, not healable, not the
reply's own token limit) is now a transient stream failure: the request is
retried like a dropped connection and nothing of the fragment reaches the
transcript (`cut_off_call` in `call.rs`; `finish_reason` joins the
`requests.jsonl` line). A lane's auto-denied command now emits the
resolved-as-denied event, so hosts show "could not run … (needs
approval)" on the lane instead of a quiet lane. And the root model had no
guidance on *when* to delegate — only tool descriptions — so the system
prompt carries a delegation guideline when the agent tools are registered
(`OptionalTools.agents`; stripped for leaves), and the CLI's idle prompt
now keeps painting a background fleet's block, prints a one-line wrap-up
when it finishes (`agents finished: cowboys ✓ 72s · …`), steers a watched
lane on Enter, and notes commands still running in the background.

Still open: an offline TUI scenario for the lane block, and a second
real-model run now that the first one's failures are fixed.

## What's left / next

- [ ] Run-time GUI smoke test of the desktop app (`cargo tauri dev`), incl. live
      theme switching + vibe-code generation.
- [ ] Live end-to-end test against the real Oxen endpoint with a key, and a real
      `llama-server` run of a local model (this machine lacked the binary).
- [ ] Broaden `~/.oxen-harness/config.toml` beyond the active theme
      (host, defaults) — the selected model now persists via `models.json`.
- [ ] Switch local models mid-session (currently chosen at startup via `--local`;
      the desktop starts a fresh session on local switches).
- [ ] Per-theme palette swatches in the app theme list.

---

## Infrastructure TODOs (Cross-Phase)

- [x] CI workflow running the verification loop (fmt + clippy + tests) on push
      (`.github/workflows/ci.yml`, badge in the README).
- [x] Persist/restore previous sessions in the CLI (`--resume <id>` /
      `--continue`) and the desktop app (per-session agents).

## Recent — subagent hardening and agent hub (2026-09-13)

The review findings are fixed across isolation, lifecycle, tool preferences,
budgets, caching, and both front ends. Lane results are saved before completion;
committed and uncommitted edits survive cleanup and isolated follow-ups.
Tool-less leaves share cancellation and request admission with full agents.
Map resumption is explicit through `run_id`, with source/configuration checks
and `refresh`.

The CLI now has an `/agents` chooser, stable IDs, numbered live rows, previous/
next shortcuts, fleet switching, explicit message targets, and watch/send/stop/
follow-up/patch commands. The desktop keeps live and finished descendants in
one minimal panel with retained drafts, acknowledged stop/send controls,
scroll-follow control, and reviewed patch application.

Verification: 1,259 Rust tests passed (3 skipped); workspace fmt and Clippy passed;
466 frontend tests and TypeScript passed; Tauri bridge Clippy passed. Browser
inspection covered light/dark and a 390px viewport with no horizontal overflow.
The dedicated review/refactor pass is complete and documented in
`plans/subagent-hardening.md`.

## Composer responsiveness — 2026-09-18

Removed synchronous textarea layout reads and toolbar rerenders from typing.
Native content sizing has a frame-batched fallback for older webviews, including
rewrapping when the chat width changes. Chrome/WebKit checks and all 591 frontend
tests passed. Wider Rust check blockers and the review record are tracked in
`plans/composer-typing.md`.

## Chat scroll following — 2026-09-13

Fixed unexpected loss of automatic scrolling: streaming and layout changes follow
until the reader scrolls up; returning to the bottom, using the arrow, sending a
prompt, or switching chats resumes following. Twelve regression tests and real
browser checks cover the behavior. See `plans/chat-scroll.md` for verification
and existing workspace check blockers.

## Prairie arcade — 2026-09-18

All three existing cabinets now have richer pixel scenery and distinct mastery
mechanics: Dodge's earned Stampede, Hunt's focused shots and hit streaks, and
Trail's camp recovery/foraging/scouting with visible resource and river risks.
Cabinet controls sit outside the playfield, with explicit play/pause/menu buttons
and automatic pause when returning to the composer. River crossings no longer
skip the following landmark. See `plans/arcade-delight.md` for research,
verification, remaining workspace blockers, and the dedicated polish pass.

Arcade polish verified: 88 game tests, TypeScript, production build, and
Chrome/WebKit checks pass. The full frontend has 606 passing tests and two
unrelated sizing-baseline failures; current Rust checks and cache GC are
blocked by the existing API/lint failures documented in the feature plan.

## Recent — subagent budgets that scale (2026-09-19)

Diagnosed from a real run (session `18c059a7`): nineteen research agents spent
the 1.5M-token tree wallet in fifty seconds because the wallet charged the
gross prompt of every tool round, then every lane died at once with a notice
it could not act on, and the parent redid the work itself. Landed, one commit
each, in `crates/harness-agent`:

- the tree budget charges billable tokens (uncached prompt + cache writes +
  completion);
- a budget-stopped turn makes one tool-free final-report call, and a round
  cap is reported as `LaneStop::Rounds`;
- every lane opens with a wallet carved from its parent's remaining budget,
  folded back on close; admission refuses fleets the budget can't fund;
- lanes compress stale tool output and compact past 300k chars;
- lanes are warned at a fifth of their allowance, the subagent prompt names
  the allowance, and `spawn_agents` results carry a budget line;
- lane usage is recorded per lane, with `usage_for_tree` for the roll-up.
- 2026-09-22: a reply that "never arrived" after a fleet was a canvas call
  the model sent with no arguments; re-sending it drew a 400 the turn could
  not retry. Arguments that arrive as a JSON object (not a string) are now
  kept by the stream assembler, empty or cut-off arguments are re-sent as
  valid JSON, the tool result says the call arrived empty, and the desktop
  shows a refused canvas call as the error it was.
- 2026-09-25: an `open_file` (or canvas) the agent made landed in a right
  column the user had folded to its rail, so "they are looking at it now"
  was false. A tool-driven open for the chat on screen now expands the
  column the way a click on the rail does; a pinned work view says in the
  chat what it kept out of sight.
- follow-ups the same day: lane model calls are capped in flight across the
  whole tree (`max_tree_parallel`, default 4); tool-less leaves spend from
  their parent's remaining allowance instead of slicing it; a lane that
  failed on the provider is retried once from where it stopped; `map_agents`
  lanes are named for their items.

- 2026-09-29: a desktop chat sat "paused" for good after a dev-server reload
  (a commit touching `app/src` while the agent waited on an
  `ask_user_question`): the question event had gone out before the reload,
  the fresh webview never saw it, and the turn stayed parked on an answer
  nobody could give — with a blank model button, since the mid-turn resume
  placeholder carried no model, and boot's `session_info` blocked on the
  turn's agent lock. Now: the host remembers what each parked round-trip
  asked and `SessionView.pending` replays it on resume; the mid-turn info
  carries the stored model and `session_info` never waits on a running
  turn; a stop drops the parked channels so a turn blocked on the user
  unwinds; the desktop marks a rejoined chat running (Stop works), settles
  it from `turn.completed`/`turn.failed` or the thread snapshot, and a
  cold resume of a transcript ending on unanswered tool calls gets
  synthetic results so the next turn is a valid request. A killed
  background task's clock now stops at its exit.

Verification: harness-agent 189 unit + 12 integration tests, harness-store 65,
workspace clippy and fmt clean.

## Trail of Understanding — the codebase study game (2026-09-30)

A fourth cabinet in the hero and the GameDock ("Study"), beside the untouched
Oxen Trail: while an agent works, it quizzes you on the project the chat is
rooted in, and keeps a per-project understanding level that fades without
practice.

- **Play:** pick a trail — Expedition (whole workspace, weakest region first),
  Fresh tracks (uncommitted diff, else the last three commits), Ride-along
  (files the chat's agent read or edited), Review (missed questions, faded
  regions). Eight questions a run; multiple choice and true/false answer with
  1-4, short answers are typed into a box under the screen and graded by the
  model with partial credit. `H` (or `?`) shows the source excerpt for half
  the points; misses come back at the fort after leg 4; the over screen shows
  score, streak, understanding before → after, and the tokens spent.
- **Backend:** new `harness-study` crate (territories, mastery with a two-week
  half-life, question cache, one-completion question writing, grading) behind
  `SessionService::study_*`, Tauri commands, and
  `/v1/sessions/{id}/study/{profile,batch,answer}`. Nothing waits on the
  chat's turn: model calls run on a detached agent.
- **Model:** a `study` role (`limits.json` `study_model`, `/model roles
  study`, Settings → Models → Model roles) falling back to `smol`, then
  the session model. Spend is billed to the chat under call kind `study`.
- **Agent:** an `understanding` tool reports the level and per-region mastery
  so the model can pitch its explanations.
- **Checked live** against the hub with `deepseek-v4-1-flash`: a five-question
  batch in ~16 s (~9k tokens), a free-text grade in ~1.5 s (~550 tokens), a
  cached replay at zero tokens. That run found and fixed four things canned
  tests could not: a missing reply ceiling truncating the JSON, all-or-nothing
  array parsing, the correct option always written first, and diff line
  numbers being read as file lines.

A review pass then fixed a lost-update race between a prefetching batch and
an in-flight answer (study files are now rewritten under one lock, from a
fresh read), per-question region credit for diff and ride-along batches, and
several ways a run could end early or get stuck.

Verification: 1463 Rust tests (harness-study 32), workspace and app clippy and
fmt clean, TypeScript clean, 721 frontend tests (study cabinet 17, wrapper 13).

Not done: a TUI version (the HTTP routes are there for one); weighting
understanding by region size; the Usage page splitting out `study` spend.

### Study game, second pass (2026-09-30)

After a first real session: the cabinet is now as wide as the composer with
type measured from the live font, and the weaknesses listed after the first
build were worked through.

- **Questions:** material is a window of one focus file plus the places other
  files use what it defines; a second completion checks fresh questions and
  drops the ones it rejects; `F` on a result card flags a question as wrong
  (retired, its answers struck); ride-along quizzes the agent's actual edits;
  formats lean on recall (typed answers, a new ordering kind, predictions,
  which-file).
- **Mastery:** each question has its own review schedule (1/3/7/14/30 days, a
  miss due in ten minutes); guessable formats and big regions earn less per
  answer; understanding weighs regions by size.
- **Cabinet:** `O` opens the question's file in the editor; three oxen as a
  bonus-only stake; due reviews shown on the mode screen; a one-line offer
  above the composer when a turn runs long, and a ride-along offer when a
  long turn ends.
- **Live check** (`deepseek-v4-1-flash`): a batch is now ~22 s and ~14k
  tokens (was ~16 s, ~9k) — the verification call.

Verification: 1410 Rust tests (harness-study 41), 749 frontend tests, clippy,
fmt, and TypeScript clean in both workspaces.

Still open: no TUI version; the Usage page doesn't split out `study` spend;
with a local model active the study role's cloud id goes to the local server;
the editor opens the file but can't jump to the question's line.

**Playing while the agent runs (2026-09-30).** Verified end to end and made
one step: a "Study while it works" button under the composer during a turn,
⌘J to toggle the dock, and a dock whose study cabinet starts itself with the
keyboard (press 1-4). `the_study_game_answers_while_a_turn_is_running`
(harness-server) parks a turn and plays profile → batch → answer → flag
against it. Closing the dock mid-run still discards that run (answers already
given are recorded).

**The game moved into the work panel (2026-09-30).** The floating dock is
gone; the cabinet is the `study` work view (`features/chat/StudyView.tsx`,
registered in `modules/builtins`). ⌘J, the titlebar button, the composer's
"Study while it works", and the long-turn offer open it
(`features/chat/studyPanel.ts`). While it is the work view, agent-driven
opens are held back with a notice, as for a pinned view. 754 frontend tests.


## On-device image generation (2026-10-12)

`local/` image models run on the machine through stable-diffusion.cpp:
Iris-3B Turbo (~21 s per 1024² image on a 36 GB M4 Max), FLUX.2 klein 4B
(~37 s, edits references), Z-Image-Turbo (~110 s). New crate
`harness-media-local` (catalog, checksummed weight store, `MediaEngine`
trait, managed `sd-server`, GPU queue); `harness-media` routes `local/` ids
through the `LocalMedia` seam with no key, upload, or spend prompt. All three
hosts install it at boot (nothing loads until used). `oxen-harness media
list | pull | remove | path`. Verified: unit + mock-server tests, real renders
of all three models and a klein reference edit (`tests/real_models.rs`,
ignored by default), and real agent turns through `oxen-harness -p`.
Benchmarks and what's left: `plans/local-media-generation.md`.

## Memory guard, progress, and offline local models (2026-10-13)

Every local model load is checked and watched (`harness_local::memory`):
warnings before a tight load, a watchdog that stops the newest model before
macOS thrashes, `memory.notice` to every host, and a lifeline so no server
outlives its host. Memory is visible: the CLI meter's `🧠` segment, the
desktop meter + breakdown + banner. Local renders report step progress (CLI
bars, desktop tile bars); Settings → Media lists on-device models with
download progress. `oxen-harness ui --local <id> --prompt …` opens a desktop
chat. Verified offline with real models in the CLI and desktop (see
`plans/local-media-generation.md`); 1516 Rust + 835 frontend tests green.
