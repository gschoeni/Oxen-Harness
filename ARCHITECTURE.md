# Architecture

How `oxen-harness` fits together, and where to reach when you want to extend it.

For a one-line-per-file index see [`DOCUMENT-MAP.md`](DOCUMENT-MAP.md); this
document explains the *shape* of the system and its seams.

## The layers

The workspace is a stack of focused crates. Every crate depends only on ones
below it, so the dependency graph is acyclic and each layer is testable on its
own:

```
                        ┌─────────────┐   ┌────────────────────┐   ┌────────────────┐
  front ends            │ harness-cli │   │ app/  (Tauri v2)   │   │ harness-server │  (HTTP: REST + SSE,
                        └──────┬──────┘   └─────────┬──────────┘   └───────┬────────┘   see PROTOCOL.md)
                               │                    │                      │
                               │              ┌─────┴──────────────────────┴─┐
  host layer                   │              │  harness-host (SessionService │  (multi-session cache,
                               │              │  over an EventSink) +        │   turns, round-trips —
                               │              │  harness-protocol (wire types)│   shared by app + server)
                               │              └─────┬─────────────────────────┘
                               │                    └───────────────┐
  orchestration  ┌─────────────┴─────┐  ┌────────────────┐  ┌───────┴─────────┐
                 │    harness-loop   │  │ harness-review │  │ harness-runtime │  (shared config:
                 │ (goal/verify loop)│  │ (find→verify→  │  │                 │   connection, models,
                 └─────────┬─────────┘  │  report steps) │  └───┬─────────────┘   tool prefs)
                           │            └───────┬────────┘      │
  agent                 ┌──┴────────────────────┴───────────────┴─┐
                        │             harness-agent               │  (the turn loop: llm + tools
                        │      llm + tools + store + budget       │   + store; stream, dispatch,
                        └───┬───────────┬───────────┬─────────────┘   compact)
                            │           │           │
  capabilities   ┌──────────┴─┐ ┌───────┴─────┐ ┌───┴─────────┐ ┌────────────────┐
                 │ harness-llm│ │harness-tools│ │harness-store│ │ harness-theme  │
                 │  (client)  │ │  (Tool reg) │ │  (SQLite)   │ │ harness-local  │
                 └──────┬─────┘ └──────┬──────┘ └──────┬──────┘ │ harness-oxen   │
                        │              │               │        │harness-compress│
                        │              │               │        └──────┬─────────┘
  foundation      ┌─────┴──────────────┴───────────────┴───────────────┴─────┐
                  │  harness-core (Message/Role, slug, format_bytes)          │
                  │  harness-config (~/.oxen-harness paths, atomic versioned  │
                  │                  config IO, .env secrets)                 │
                  └──────────────────────────────────────────────────────────┘
```

- **`harness-core`** — the leaf. Provider-agnostic `Message`/`Role`, the pinned
  Oxen.ai defaults, and the tiny helpers that would otherwise be copied around:
  `text::{slug, ellipsize, collapse_ws, tail_chars}`, `fmt::{format_bytes,
  human_tokens}`, and `json::first_object` (lenient pull-the-JSON-out-of-a-model-reply).
- **`harness-config`** — the single source of truth for where state lives
  (`~/.oxen-harness/…`), atomic + schema-versioned JSON IO, and `.env` secrets.
- **`harness-http`** — the one retry schedule (`Backoff`, `Retry-After`,
  `send_with_retry`) behind every HTTP call: model endpoint, hub, web tools,
  model downloads. A leaf over `reqwest`, so the tool crates share it without
  linking the LLM client.
- **capabilities** — each an independent, self-contained skill: the LLM client
  and streaming (`harness-llm`), the built-in tools (`harness-tools`), verbatim
  history + fine-tuning export (`harness-store`), themes (`harness-theme`),
  local llama.cpp models (`harness-local`), Oxen versioning (`harness-oxen`),
  and reversible tool-output compression (`harness-compress`).
- **`harness-agent`** — the turn loop that wires an LLM client, a tool registry,
  and a store together, plus token budgeting and context compaction. Also home
  to the **fleet**: `fleet::run_fleet` runs N detached subagents in parallel
  (semaphore-capped, clocked, one multiplexed event stream, per-task outcomes),
  and the `spawn_agents` / `map_agents` / `send_to_agent` / `read_agent` /
  `ask_model` tools expose that to the model from any turn — hosts inject a
  `FleetSink` to render the lanes. A lane is a session under its parent
  (`lane.rs`: typed results, the live `AgentTree`), may spawn one level down,
  and spends from the turn's shared `TreeBudget` (`tree.rs`).
- **`harness-study`** — the study game's backend: it carves a workspace into
  territories, keeps a per-project mastery record that fades without practice,
  and has a model write and grade quiz questions from the real source. The
  model call sits behind one `Completer` trait, so the crate depends on no
  agent and tests hand it canned JSON.
- **`harness-update`** — "is there a newer release, and install it": asks
  GitHub for the newest `cli-v*`/`app-v*` release, verifies the download
  against its `SHA256SUMS`, and swaps the CLI binary or the macOS `.app` in
  place. The CLI's banner/`update`/`/update` and the app's title-bar pill +
  Settings → Updates both sit on it.
- **`harness-loop`** / **`harness-review`** / **`harness-runtime`** — the
  goal/verify iteration loop on top of the agent; the configurable code-review
  pipeline (ordered prompt steps — a parallel three-lens find, then verify →
  report by default — every reviewer on an isolated side agent, ending in
  structured findings); and the front-end-agnostic configuration both UIs share.
- **`harness-protocol`** / **`harness-host`** — the wire types every UI speaks
  (one tagged `ProtocolEvent` enum + command DTOs, JSON-Schema-exportable) and
  the transport-agnostic host layer above the agent: `SessionService` owns the
  multi-session agent cache, turn driving with cancel tokens, the
  question/approval round-trips, model swaps, and the review/loop runners —
  generic over one `EventSink` seam.
- **front ends** — the interactive CLI; the Tauri desktop app (a separate
  workspace under `app/`, a thin adapter putting protocol events on the webview
  bus); and `harness-server`, the same service exposed as localhost HTTP
  (REST + an SSE event stream) so third-party UIs need no Rust at all — see
  [`PROTOCOL.md`](PROTOCOL.md) and `examples/web-chat.html`. All drive the
  *same* `harness-agent`, so behavior can't drift between them.

## The lifecycle of a turn

```
user input ─▶ harness-cli ─▶ Agent::run_turn
                                 │
                                 ├─▶ budget check → compact transcript if needed
                                 ├─▶ harness-llm: stream a chat completion
                                 │        └─ emits AgentEvent::{Token, ToolStart, ToolEnd, …}
                                 ├─▶ tool calls run in waves (shared together, exclusive alone)
                                 │        └─ results appended to the transcript in call order
                                 ├─▶ finished background tasks delivered as messages
                                 ├─▶ harness-store: persist every message verbatim
                                 └─▶ loop until the model stops calling tools
```

The agent communicates with the front end through a stream of `AgentEvent`s
(tokens, tool starts/ends, usage), so the CLI and desktop app render the same
run in their own idioms. Tool failures come back as ordinary tool-result
messages, so the model can read the error and self-correct within the turn.

## Extending it

The crate seams are designed so common extensions touch one place:

| To add… | Do this |
|---|---|
| **A tool** | Implement the [`TypedTool`](crates/harness-tools/src/lib.rs) trait (typed args struct; doc comments become the model-facing schema), expose a `*_TOOL` name constant, register it with `with_typed` in the `ToolRegistry`, and add its name to the registry completeness test. Override `concurrency()` to `Exclusive` if it mutates the workspace or runs a process — shared tools in one reply run together, exclusive ones run alone. `run` also receives the `CallContext` (session, turn seq, the model's call id) for tools that stamp what they make. Full recipe: ["Adding a built-in tool"](AGENTS.md#adding-a-built-in-tool) in AGENTS.md. |
| **A read-only mode** | Plan mode is a latch on the permission gate (`PermissionGate::set_plan_mode`, [`harness-permissions/src/lib.rs`](crates/harness-permissions/src/lib.rs)) that outranks every mode; [`harness-agent/src/plan_mode.rs`](crates/harness-agent/src/plan_mode.rs) flips it and turns an approved plan file into a prompt, for the CLI's `/plan`, the desktop's Plan button and a lineup's plan stage alike. |
| **A lineup stage** | A lineup is data: [`harness-runtime/src/lineups.rs`](crates/harness-runtime/src/lineups.rs) owns the file format, which stage inherits from which (`Stage::inherits`) and which stage a turn runs in (`ChatLineup::next_turn`). Hosts do the swap: [`harness-host/src/lineup.rs`](crates/harness-host/src/lineup.rs) (`enter_stage`, `stage_for_turn`, `after_turn`) for the desktop and HTTP server, [`harness-cli/src/lineup.rs`](crates/harness-cli/src/lineup.rs) for the terminal. A stage that runs on side agents takes a `StageModel` through `Agent::side_agent_for`, which reaches the model's own endpoint via `AgentConfig::endpoints`. |
| **A spend report** | Usage rows carry lineup, stage, kind and a frozen cost ([`harness-store/src/store.rs`](crates/harness-store/src/store.rs)); a new grouping is one `UsageGroup` variant in [`usage.rs`](crates/harness-store/src/usage.rs), and every front end prices through [`spend.rs`](crates/harness-store/src/spend.rs). A new kind of model call passes its own `kind` to `record_usage_event` so its cost shows on its own line. |
| **A custom command** | No code: drop `<name>.md` in `.oxen-harness/commands/` (project) or `~/.oxen-harness/commands/` (global); `$ARGUMENTS`/`$1…` are filled in. Discovery + expansion live in [`harness-runtime/src/commands.rs`](crates/harness-runtime/src/commands.rs); the CLI consults them in [`custom_commands.rs`](crates/harness-cli/src/custom_commands.rs). |
| **A media surface** | Image/video generation lives in [`harness-media`](crates/harness-media/src/lib.rs): `MediaContext` (session, workspace, prefs, hub API, `MediaRefs`, `MediaLibrary`, a `MediaSink` for spend confirmation) → `session_tools` → four `TypedTool`s registered per host next to `canvas`/`open_file`. Hosts forward the library's change feed as `media.changed` (whole list) and stage a turn's attachments into `MediaRefs` under `[Image #N]` labels. Prompt gating: `OptionalTools::media`. |
| **A local image model or engine** | A model that runs on the machine is one entry in [`harness-media-local/assets/catalog.json`](crates/harness-media-local/assets/catalog.json) (or the user's `~/.oxen-harness/local-media-models.json`): `local/` id, weight files by role with sizes + sha256, sampling defaults, the engine that runs it. A new runtime implements [`MediaEngine`](crates/harness-media-local/src/engine.rs) (render one output with progress + cancel, unload) and registers in `LocalMediaService::with_default_engines`; `harness-media` reaches it only through the `LocalMedia` trait, so tools, gallery and manifest need no change. |
| **A skill** | No code: drop a `SKILL.md` folder into `~/.oxen-harness/skills/` (global) or `<repo>/.oxen-harness/skills/` (project), or use Settings → Skills in the desktop app. Parsing + the `skill` tool live in [`harness-tools/src/skill.rs`](crates/harness-tools/src/skill.rs); discovery/prefs in [`harness-runtime/src/skills.rs`](crates/harness-runtime/src/skills.rs). See ["Extending the agent"](README.md#extending-the-agent). |
| **A built-in theme** | Add a factory in [`harness-theme/src/builtins.rs`](crates/harness-theme/src/builtins.rs) (overlay a small patch on `Theme::default()`) and list it in `all()`. Theme *data* all lives in that module. |
| **A config file** | Define a serde struct and lean on `harness-runtime`'s `config::{load_or_default, write_and_snapshot}`; you get atomic writes + Oxen snapshotting for free. |
| **A cloud model** | Add an entry to `harness_runtime::models::builtins()`. |
| **A local model** | No Rust required: add an exact GGUF entry to [`harness-local/assets/catalog.json`](crates/harness-local/assets/catalog.json), or install/override one in `~/.oxen-harness/local-models.json`. Set `derive_quants: true` only when the repo publishes the standard Q8→Q3 filename ladder; native formats default to the one declared file. Loading/merging lives in [`harness-local/src/catalog.rs`](crates/harness-local/src/catalog.rs). |
| **A theme/loop field** | Add the field (serde `default`) — partial-override loading means existing files keep working. |
| **A built-in slash command** | Three synchronized spots in `harness-cli`: a `Command` variant + a `SLASH_COMMANDS` entry in [`repl.rs`](crates/harness-cli/src/repl.rs) (completion derives from that registry), and a dispatch arm in [`repl_loop.rs`](crates/harness-cli/src/repl_loop.rs) calling your new [`commands/`](crates/harness-cli/src/commands/mod.rs) module (a test fails if they drift). Model a command with subcommands on [`commands/loops.rs`](crates/harness-cli/src/commands/loops.rs); one that swaps the session on [`commands/rewind.rs`](crates/harness-cli/src/commands/rewind.rs). |
| **A review step** | No code: edit the pipeline in `~/.oxen-harness/code-review.json` or Settings → Code review — steps are ordered prompts (placeholders: `{{target}}`, `{{diff}}`, `{{previous}}`, `{{max_findings}}`), and any step can carry parallel `agents`. Defaults + schema live in [`harness-review/src/config.rs`](crates/harness-review/src/config.rs). |
| **A hero game cabinet** | Implement `HeroGameDefinition` (pure state: keys in, state out) in [`app/src/features/chat/games/`](app/src/features/chat/games/gameKit.tsx) and register it in `HERO_GAMES` ([`heroGames.tsx`](app/src/features/chat/heroGames.tsx)). A cabinet that needs the backend queues `requests` and receives each outcome through `deliver`; one that needs typed input declares `textEntry`. [`study.tsx`](app/src/features/chat/games/study.tsx) does both, and text cabinets share [`terminal.tsx`](app/src/features/chat/games/terminal.tsx). |
| **A subagent fan-out** | Call [`harness_agent::fleet::run_fleet`](crates/harness-agent/src/fleet.rs) with `SubagentTask`s and a spawn source (`\|\| agent.side_agent()`), render its `FleetEvent`s; or let the model do it — the `spawn_agents` tool ([`fleet_tool.rs`](crates/harness-agent/src/fleet_tool.rs)) is registered by both hosts, with a `FleetSink` per host for the lanes display. |

## Conventions

- **Errors** are per-crate `thiserror` enums; capability errors flow up into the
  agent/runtime enums via `#[from]`.
- **Config is never a hard failure** — a missing or unreadable file reads back as
  defaults, so a fresh install just works.
- **Tests live beside the code** they cover, in `#[cfg(test)] mod tests`.
- **Lints**: a shared [`[workspace.lints]`](Cargo.toml) policy every crate
  inherits — `unsafe_code` is a warning (the single audited FFI call is
  annotated), and `dbg!`/`todo!` are denied. `cargo clippy --workspace
  --all-targets` is warning-free.
