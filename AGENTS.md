# AGENTS.md — How we build oxen-harness

This project is developed with a tight, objective-check-driven cycle.
Never assume success — rely on test/build output.
Persist state in files on disk (code, tests, docs) rather than in context.

## The loop

Each iteration:

1. **Read the task / spec** (and the relevant `*.md` — start at `DOCUMENT-MAP.md`,
   then `00-project-brief.md`, then `02-status.md`).
2. **Write or update a test that encodes the change in behavior** — *before* the
   code where practical. A test net first makes refactors safe.
3. **Make the smallest change** that moves toward green.
4. **Write to the filesystem directly** — don't hold large diffs in conversation.
5. **Run the checks** (below) and *read the actual output*.
6. **On failure, fix the root cause**, not the symptom; iterate.
7. **Stop when all checks pass** and the requirement is met — then stop editing.
8. **Commit the change** with a clear, concise message that explains the *why*,
   not just the *what*. Keep commits small and logical — one coherent change each.

When you add a capability, add the test in the same iteration.

## Learning from benchmarks and traces

Apply these rules to benchmark results, user sessions, trace reviews and
model suggestions before changing harness code, prompts, tools or defaults.

1. **Diagnose the failure or waste.** Describe the behavior users should see
   across projects. Find the first wrong decision or needless step. Compare
   with a similar success and reproduce the mechanism in a small, sanitized
   case. Distinguish harness defects from model variance, provider failures,
   environment issues and grader bugs. If the cause is uncertain, propose a
   check that could disprove it and record what is missing.
2. **Fix the mechanism where it lives.** Use signals available in ordinary
   sessions. Never teach the harness a task ID, fixture path, prompt fragment,
   expected answer or verifier clue. Keep benchmark plumbing in the adapter.
   Never weaken checks, hide failures or change scoring to improve a result.
   Justify new heuristics and thresholds against unrelated workloads.
   Would this change still help if the benchmark disappeared tomorrow?
3. **Prove the boundary.** Write a regression test that fails before the fix
   and passes after it. Exercise the same cause in a different workflow and
   include a similar valid case that must stay unchanged. For prompt or policy
   changes, check agent behavior before claiming an improvement. A mock
   response only verifies how the harness sends and handles a request.
4. **Separate diagnosis from evaluation.** Cases used to design or tune a fix
   are development data, including fresh retries of those tasks. Reserve
   independent tasks or real sessions before tuning. Keep the running batch
   pinned. Compare builds under matched conditions and report regressions,
   quality, cost and latency. Without independent evidence, limit the claim
   to the behavior reproduced and leave broader impact unverified.

Include the cause, evidence, controls and limitations in the change summary.
See the [benchmark guide](benchmarks/README.md#validate-a-harness-change)
for a worked example and comparison checklist.

## The end-of-feature polish pass

A feature isn't done at the first green commit. Once the behavior is complete and
committed, do **one dedicated review/refactor pass** before moving on:

1. **Review** — have the LLM read the feature's diff and critique it for
   **modularity, maintainability, readability, idiomatic Rust / frontend code, and
   pragmatism** (simplicity over cleverness; no over-engineering). Produce a
   concrete list of suggested changes.
2. **Fix** — feed that review back to the agent and apply the changes that are
   genuinely worth it (skip nitpicks that don't improve the code).
3. **Re-verify** — run the full check suite again (`fmt`, `clippy`, tests) and read
   the real output; everything must stay green.
4. **Commit separately** — land this as its own commit (e.g.
   `refactor: polish <feature>`), distinct from the feature commit(s), so the
   behavioral change and the cleanup stay reviewable on their own.

## The checks (verification loop)

Run these and read the real output before declaring done:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run          # or: cargo test --workspace
```

A change is "green" only when all three pass.

The desktop app is a separate Cargo project (the root workspace excludes it), so
changes under `app/` get their own loop:

```bash
cd app/src-tauri && cargo clippy -- -D warnings   # the Tauri bridge
cd app && npx tsc --noEmit && npx vitest run       # the React frontend
```

### Garbage-collect the build cache after a test run

Cargo never deletes anything from `target/`: every dependency bump, feature
change, or toolchain update leaves the previous set of artifacts behind, and
a checkout that runs the check suite all day grows past 100 GB. So **after the
test suite has run, garbage-collect the target directory**:

```bash
scripts/gc-target.py             # keeps only what the check suite uses
scripts/gc-target.py --dry-run   # to see what would go first
```

It asks cargo which artifacts the clippy and test commands above actually use
(both workspaces share `<repo>/target`) and deletes the rest, plus incremental
caches idle for a week. Everything it removes is rebuildable, so the only cost
of running it too often is a rebuild; the cost of never running it is the disk.

## Keeping tests fast

The Rust suite (~1,500 tests) runs in about 3 seconds and the frontend suite
(~850) in about 7, and that only holds if every test stays light. A test
should finish in tens of milliseconds and run safely in parallel with all the
others. A test that waits on the wall clock is slow, and it tends to flake
under load. Check the slowest tests after adding some:

```bash
cargo nextest run --workspace --status-level all 2>&1 | sort -t'[' -k2 -rn | head
```

- **Wait for events, not for time.** Don't `sleep` to let something happen
  or to prove that it didn't. Wait on the signal itself: a channel, a
  `Notify`, a `Barrier`, a mock's `matched_async()`, or a stream event (see
  `wait_for` and `next_matching` in the host and server tests). To prove
  something *didn't* happen, make something later happen and check the
  ordered stream up to that point (`filters_events_by_session`). To prove
  calls overlap, use a barrier they can only pass together. Don't time them
  (`shared_tool_calls_in_one_reply_overlap…`).
- **Test timing logic in paused time.** Pull debounce, backoff, and poll loops
  into a function and drive it with `#[tokio::test(start_paused = true)]`
  (tokio's `test-util` feature as a dev-dependency), which advances virtual time
  instantly (`watch::tests::one_edit_batch_becomes_one_reload`). Don't use
  paused time around real sockets or processes, because their timeouts would
  fire early.
- **Shrink production delays in tests through a seam, never by deleting the
  wait.** In order of preference:
  - an injected value: `RetryPolicy`/`fast_retry`, `Backoff::instant`,
    `Backoff::without_waits`, `OxenClient::with_done_grace`;
  - a crate-local `if cfg!(test)` constant with the same shape and a shorter
    unit: `LANE_RETRY_DELAY`, `POLL_UNIT` in harness-media, the preview
    `WATCHDOG_INTERVAL`, sd-server `POLL`.

  Keep the attempt counts and code paths the same. Only the waits shrink.
- **Use the smallest input that exercises the behavior.** An image one pixel
  over the edge limit proves the resize as well as a 4000×2000 one does, and
  costs a fraction of the encode time. Image codecs, `sha2`, and `base64` are
  built with `opt-level = 3` even in dev/test (`[profile.dev.package]` in
  `Cargo.toml`). Add a crate there if a number-crunching dependency shows up
  in the slow list.
- **Don't spin up heavy OS machinery the test doesn't check.** File watchers
  (macOS serializes FSEvents setup across the whole system, so each one costs
  0.5–1.5s under parallel tests), real servers, and model processes. Let the
  caller opt in (`PreviewSink::wants_reloads`), or stand in a mock.
- **Kill whole process trees.** A `sh -c` child that times out must take its
  grandchildren with it (process group + `kill_process_group`). Otherwise
  they hold the output pipes open, and both the test and the user wait for
  the drain to give up.
- **Heavy or real-world tests are `#[ignore = "why; how to run"]`.** That
  covers real filesystem watchers, live network, real models, and multi-second
  settling. Before ignoring a test, cover the logic it guards with a fast
  test, and run the ignored one with `--run-ignored all` when you touch that
  code. Real processes and real `git` are fine when they're what's under test
  (preview servers, worktrees), as long as each test stays well under a
  second.
- **Frontend:** `*.test.ts` files run in plain node (no jsdom to build). A
  `.test.ts` file that needs a DOM (localStorage, the store, React hooks)
  starts with `// @vitest-environment jsdom`, and component tests are
  `.test.tsx`. Use fake timers (`vi.useFakeTimers`) instead of real waits.
  For bulk text entry where keystroke behavior isn't under test, prefer
  `user.paste`/`fireEvent.change` over per-character `userEvent.type`.

When you speed up a test, prove it still catches the bug: break the code it
guards (drop the group kill, disarm the cancel guard, let the filter pass
everything) and check that the test fails. Then restore the code.

## Project conventions

- **Provider:** Oxen.ai only. Base URL `https://hub.oxen.ai/api/ai`, default model
  `claude-opus-4-8`. Models are swappable; the provider is not.
- **Files are the source of truth.** Update the knowledge base as you go:
  - `02-status.md` when phase status changes.
  - `03-decisions.md` when you make a load-bearing decision.
  - `DOCUMENT-MAP.md` when you add or rename a file.
- **Crates stay focused.** Heavy dependencies (e.g. `liboxen`) are isolated to the
  crate that needs them (`harness-llm`).
- **No narrating comments.** Comments explain intent/trade-offs, not what the code
  literally does.

## Error handling and panic safety

- **Production code must not use `unwrap()` or `expect()`** on `Result` or
  `Option`, or `panic!`, `todo!`, `unimplemented!`, or `unreachable!` as error
  handling. Use `?`, `ok_or_else`, or explicit matching. Express proven
  collection invariants with pattern matching instead of a panic.
- **Bubble useful errors to the user.** Preserve the original cause in the
  crate's error type and add the failed operation plus relevant path, session,
  tool, or model. Carry that error through the agent/host to the CLI, HTTP, or
  desktop error surface. Never include secrets or full request bodies.
- **Do not disguise failures as success.** Avoid `.ok()`, `let _ =`, and
  `unwrap_or_default()` when they discard an operational failure. Fallbacks
  must be intentional, documented, and safe; report degraded behavior when it
  affects the user. A missing optional value is different from a failed read.
- **Poisoned locks are errors**, especially for history, permissions, budgets,
  and workspace edits. Propagate them; do not blindly recover possibly
  inconsistent state with `into_inner()` or swap lock implementations merely
  to remove the check. Callbacks that cannot return errors must deliver them
  through the host's error/event channel.
- **Prefer safe Rust.** Keep unavoidable platform FFI narrowly scoped, document
  each `unsafe` block's `SAFETY` invariants, validate pointers and identifiers,
  and check syscall return values. Propagate failures at normal call sites;
  signal handlers and destructors require documented best-effort reporting.
- Tests may use `expect`/`unwrap` for setup and assertions, and deliberate
  panics when testing failure recovery. Add regression coverage for meaningful
  error paths, including the error users receive, alongside the fix.

## Codebase orientation

Read these in order — it follows a single prompt from keypress to reply, and by
the last file the architecture clicks:

1. **`ARCHITECTURE.md`** — the map: how the crates stack, the lifecycle of a
   turn, and a table of "to add X, touch Y". **Start here.**
2. **`crates/harness-tools/src/lib.rs`** — the `TypedTool` trait and
   `ToolRegistry`. The smallest complete concept in the codebase, and the thing
   you're most likely to extend; each tool (fs, shell, git, web, canvas, …)
   lives in its own file beside it.
3. **`crates/harness-agent/src/agent/turn.rs`** — `Agent::run_turn`, the loop
   that wires the LLM client, the tools, and the history store together. This
   is the heart, and it reads top-to-bottom: *make room in the context → stream
   the reply → run any tool calls → repeat*. The crate root (`src/lib.rs`)
   maps the surrounding modules (config, events, compression, budgeting).
4. **`crates/harness-llm/src/types.rs`** — the wire types (`ChatMessage`,
   `ToolCall`, streaming events) that flow through that loop.
5. **`crates/harness-cli/src/main.rs`** — how a real session boots: resolve
   the model + endpoint and build the tools (`endpoint.rs`), create the agent,
   then hand off to a REPL driver (`repl_loop.rs`). The desktop front end in
   `app/` drives the *same* `harness-agent` (see `app/README.md`).

Every crate's `src/lib.rs` opens with a `//!` comment stating what it owns, and
`DOCUMENT-MAP.md` is the one-line-per-file index for the full layering. Tests
live in a `#[cfg(test)] mod tests` right beside the code they cover, so they
double as usage examples.

Other useful entry points:

- **Skills machinery**: `crates/harness-tools/src/skill.rs` (SKILL.md parsing +
  the `skill` tool) and `crates/harness-runtime/src/skills.rs` (discovery,
  preferences, authoring). Skills reference tools by their backticked names;
  the desktop editor autocompletes and lints those references.
- **The fleet**: `crates/harness-agent/src/fleet.rs` (`run_fleet` — N parallel
  detached subagents, one multiplexed event stream) and `fleet_tool.rs` (the
  `spawn_agents` tool + the `FleetSink` hosts implement to render lanes). The
  review pipeline in `crates/harness-review/` is its biggest consumer, and
  `crates/harness-cli/src/fleet_ui.rs` shows a full host-side display.
- **Theme hero scenes**: the scene registry in
  `app/src/features/chat/scenes.tsx` — a new scene is a one-function drop-in.

## Adding a built-in tool

Each tool is a small Rust type in `crates/harness-tools/src/`, one file per
concern. A tool has three parts: a **name** the model calls, a **description**
telling the model when to use it, and a **typed args struct** whose doc comments
become the JSON Schema the model reads. The schema is derived from the struct,
so the advertised interface and what your code parses can never drift. A tool
that mutates the workspace or runs a process also overrides `concurrency()` to
`Exclusive` — the loop runs shared tools from one reply together and exclusive
ones alone, so an edit can never race a read of the same file. (This
recipe also ships as the `add-a-tool` skill in
`.oxen-harness/skills/add-a-tool/SKILL.md`; user-facing extension points —
skills and no-code HTTP tools — are covered in the README.)

Here's a complete built-in tool, start to finish:

**1. Create `crates/harness-tools/src/word_count.rs`:**

```rust
//! `word_count` — count the words in a workspace file.

use async_trait::async_trait;
use serde::Deserialize;

use crate::sandbox::Workspace;
use crate::{CallContext, ToolError, TypedTool};

/// Tool name for [`WordCountTool`].
pub const WORD_COUNT_TOOL: &str = "word_count";

/// Arguments to `word_count`. Field doc comments are shown to the model.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct WordCountArgs {
    /// Path relative to the workspace root.
    pub path: String,
}

/// Count words in a file, confined to the workspace sandbox.
pub struct WordCountTool {
    workspace: Workspace,
}

impl WordCountTool {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

#[async_trait]
impl TypedTool for WordCountTool {
    const NAME: &'static str = WORD_COUNT_TOOL;
    type Args = WordCountArgs;

    fn description(&self) -> &str {
        "Count the words in a UTF-8 text file. Use it when the user asks how \
         long a document is."
    }

    async fn run(&self, args: WordCountArgs, _call: &CallContext) -> Result<String, ToolError> {
        let path = self.workspace.resolve(&args.path)?;
        let text = tokio::fs::read_to_string(&path).await?;
        Ok(format!("{} words", text.split_whitespace().count()))
    }
}
```

**2. Register it** in `crates/harness-tools/src/lib.rs`: add
`pub mod word_count;` to the module list, then one line in
`default_for_workspace_with_web_key`:

```rust
.with_typed(word_count::WordCountTool::new(workspace.clone()))
```

**3. Add its name** to the `default_registry_contains_every_shipped_tool` test
in the same file (the test fails with a clear message until you do — that's it
catching the register-it step for you).

**4. Run `cargo test -p harness-tools`.** Done. The tool now shows up in both
front ends, appears on the desktop app's **Settings → Tools** page, and the
model can call it in the next new chat. Dispatch is by name — nothing else
needs to change.

Conventions worth copying from the existing tools:

- **Write field doc comments for the model, not for rustdoc** — they are the
  schema descriptions the model reads. Put defaults and units in them
  ("Timeout in milliseconds (default 120000)").
- **Optional arguments are `Option<T>`** (or `#[serde(default)]`); required ones
  are plain fields. Enums (`#[serde(rename_all = "snake_case")]`) become JSON
  `enum`s, and invalid values are rejected before your `run` is ever called.
- **All file access goes through `Workspace::resolve`** so a tool can't escape
  the project directory.
- **`run` also receives a `CallContext`**: the session, the turn (the seq of
  the user message that started it), and the model's id for the call. A tool
  that makes something durable (a generated image, a canvas document) stamps
  it with those so it traces back to the exact request; most tools ignore the
  argument. Tests and hosts holding a concrete tool use `tool.invoke(args)`,
  a call from nowhere, or `invoke_from(args, &call)` to say who is asking.
- **Tests live right beside the tool** in a `#[cfg(test)] mod tests` — invoke it
  with `tool.invoke(serde_json::json!({...}))` exactly as the model would (see
  `fs.rs` for examples).
- **Schemas are resent on every model call**, so keep descriptions tight; a
  budget test in `lib.rs` fails if the tool block balloons.

**Editing an existing tool:** change the behavior in `run`, or change the
interface by editing the args struct — the schema updates itself. The
`description()` string is prompt engineering: it's how the model decides *when*
to use the tool, so edit it deliberately. Two caveats: a tool's `NAME` is its
stable id (renaming one orphans users' saved preferences in `tools.json`), and
tools that need UI — like `ask_user_question` and `canvas` — define only their
data and a host trait in this crate, with each front end (CLI, desktop)
implementing and registering its own version.

## Knowledge base entry points

| File | Load when |
|------|-----------|
| `DOCUMENT-MAP.md` | First — index of everything |
| `00-project-brief.md` | Always — orient any session |
| `02-status.md` | Active work — phases, tasks, what's next |
| `03-decisions.md` | Implementation — decisions + rationale |
| `04-backlog.md` | Planning — ideas and future exploration |
