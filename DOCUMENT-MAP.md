# Document Map

**Purpose:** Central index of all project files — structure, descriptions, and loading guidance.

---

## Directory Structure

```
oxen-harness/
  00-project-brief.md        — Condensed project context. Load this first. (Tier 1)
  02-status.md               — Phase status, TODOs, what's next. (Tier 2A)
  03-decisions.md            — Working decisions & rationale. (Tier 2B)
  04-backlog.md              — Ideas, links, future exploration. (Tier 2C)
  DOCUMENT-MAP.md            — This file. File index and loading strategy.
  ARCHITECTURE.md            — Crate layering, the lifecycle of a turn, and how to extend.
  RPC.md                     — Connect Paseo, launch an ACP client or stream native JSONL.
  PROTOCOL.md                — The wire protocol (SSE events + REST) for building UIs on harness-server.
  AGENTS.md                  — The Ralph Wiggum dev loop + project conventions.
  CONTRIBUTING.md            — Contributor front door: orientation, build/verify, what a good change looks like.
  README.md                  — Public-facing repo README.
  LICENSE                    — Apache-2.0.
  install.sh                 — `curl … | sh` installer: latest CLI + desktop app from GitHub releases.
  Cargo.toml                 — Cargo workspace manifest.
  rust-toolchain.toml        — Pinned toolchain + components.
  crates/
    harness-core/            — Shared message/role types, defaults, bounded stream text, and copied-around helpers (slug/ellipsize/tail_chars, format_bytes/human_tokens, lenient JSON extraction). Leaf crate.
    harness-config/          — Single source for ~/.oxen-harness paths; atomic + schema-versioned config IO; .env secrets (dotenvy); startup release flags (features.rs).
    harness-http/            — Retry schedule (`Backoff`), `Retry-After` parsing, and `send_with_retry` for every HTTP call. Leaf crate over reqwest so tools share it without linking the LLM client.
    harness-llm/             — Oxen.ai chat client: tool calling + SSE; lightweight auth; attachment store (content-addressed on-disk files) + hydration.
    harness-compress/        — Reversible context compression for tool output: JSON-array crushing, log/line collapsing, CCR store (`<<ccr:hash>>` markers resolved by retrieve_original).
    harness-tools/           — TypedTool trait, bounded process/HTTP capture, fs read/write/edit, glob/search, shell, git, web, questions, canvas, plans, skills, and custom HTTP tools.
                                 fs/ is one module per tool — read (windows, disjoint ranges, outlines), write, edit (batch hunks, CRLF/BOM), find (glob + grep) —
                                 over shared state.rs (what the model has read, per-path locks, path-scoped conventions), symbols.rs (definitions and identifier hits), outline.rs (tree-sitter
                                 structural reads), and syntax.rs (new syntax errors and Python async iterator lifetime hints). Edit hunks may be line-addressed (line_start/line_end, insert_after_line).
                                 shell/session.rs carries cwd + env between commands; shell/intercept.rs redirects bare grep/find/cat to the dedicated tools; every command runs
                                 under the non-interactive env (PAGER=cat, CI=true…). tasks.rs: background tasks with settled-task announcements + live output broadcast; steer.rs: the
                                 host's "user spoke mid-turn" signal a foreground wait races against.
    harness-permissions/     — The tool-call gate: tree-sitter shell classification, relaxed/cautious/bypass modes, circuit breakers, trash + snapshots, and the plan-mode latch that holds the tree read-only in every mode.
    harness-store/           — SQLite history (verbatim) + JSONL export; rusqlite_migration schema versioning; rich session metadata; session forks (fork_session/forked_from/user_turns).
      src/diagnostics.rs     — Read-only tool and edit diagnostics for native sessions.
    harness-oxen/            — Version config/data + export/share traces via the `oxen` CLI (testable Runner shell-out; no liboxen).
    harness-local/           — Local models: extensible GGUF catalog (Qwen3 + Bonsai), downloads + disk tracking, llama-server launcher; limits.rs / rates.rs cache the hosted catalog's per-model limits and per-token rates on disk (model-limits.json / model-rates.json).
    harness-theme/           — Configurable themes (palette + voice): built-ins, TOML/JSON load/save with partial overrides, active-theme store.
    harness-agent/           — The agent (Ralph) loop (llm + tools + store); the fleet (run_fleet: N parallel detached subagents, FleetLimits clocks) + the model-facing spawn_agents tool (FleetSpawner/FleetSink);
                                 lane.rs (a lane's typed SubagentResult + the AgentTree of running lanes), lane_tools.rs (send_to_agent / read_agent), tree.rs (the TreeBudget: one billable-token pool per root turn, carved into a wallet per lane),
                                 ask_tool.rs (ask_model: batched tool-less leaf calls), map_tool.rs (map_agents: one lane per item, memoized);
                                 lane_profile.rs (persisted full/research tool allowlist), fleet_research_tests.rs (profile lifecycle, dispatch, preferences and request-overhead regressions);
                                 worktree.rs (per-lane git checkouts for editing fleets); config.rs ModelRoles (route work to cheaper models) + RetryPolicy fallback chains;
                                 rules.rs (stream rules: regex corrections that watch the reply and fire only on a match, plus DRAFT_SYSTEM/DraftedRule — model-written rules, self-verified). agent/ splits the loop: turn (the cycle),
                                 call (one model call), results (shared read budget, command previews, parked output), tools (gate → waves: shared calls together, exclusive alone; live ToolProgress), repair (heal cut-off JSON, coerce args to the schema), fork (session forks), compaction.
                                 Background tasks that finish are delivered to the model as messages (never polled); every re-call with a corrective emits Nudged; side agents run under a RoundBudget.
                                 throughput.rs (ThroughputMeter: per-call time-to-first-token + decode tok/s, live readings then the exact final one, learned chars-per-token).
                                 examples/context_cost.rs compares prompt and result sizes and times cache diagnostics on synthetic data offline.
    harness-protocol/        — The transport-neutral wire types every UI speaks: the tagged ProtocolEvent enum + command DTOs (serde + JSON Schema); tests/wire.rs is the spec.
    harness-host/            — The transport-agnostic host layer: SessionService (multi-session agent cache, turn driving, question/approval round-trips, model swaps, review/loop runners), generic over an EventSink; the Tauri app and HTTP server are both thin adapters over it.
    harness-rpc/             — Stdio modes. src/lib.rs dispatches and orders requests, transport.rs bounds frames and queues, wire.rs decodes ACP and native commands, session.rs opens and lists chats, mcp.rs connects client tools, events.rs translates ACP updates and replay.
    harness-cli/tests/rpc.rs — Process tests with a local scripted model.
    harness-server/          — The agent backend as a standalone HTTP server (axum): REST commands + an SSE protocol-event stream with Last-Event-ID replay; bearer-token auth; see PROTOCOL.md.
    harness-runtime/         — Front-end-agnostic services shared by CLI/desktop: connection settings + secrets (.env), cloud-model catalog, tool prefs + custom tools, skill discovery/prefs/authoring, opt-in Oxen versioning of ~/.oxen-harness,
                                 context_files.rs (AGENTS.md/CLAUDE.md/Cursor/Cline discovery → prompt section + path-scoped rules), rules.json discovery (global + per-project stream rules),
                                 commands.rs (custom slash commands from Markdown templates: .oxen-harness/commands + .claude/commands, $ARGUMENTS expansion).
    harness-loop/            — Goal-driven, self-verifying loops (discover→verify→iterate): LoopSpec/Verify, runner, journal, shareable store + built-ins.
    harness-review/          — Configurable code-review pipeline: ordered prompt steps (find→verify→report default), diff targets (uncommitted / vs base branch), isolated side-agent runner (fan-out steps run as a parallel fleet), structured findings.
    harness-study/           — The study game's backend ("Trail of Understanding"): territories.rs (best-first split of a workspace into regions), progress.rs (attempt log → mastery with a two-week half-life, the StudyProfile),
    harness-update/          — Release checks + self-update for both front ends: newest `cli-v*`/`app-v*` GitHub release (cached an hour), SHA256SUMS-verified download, in-place swap of the CLI binary or the macOS `.app` bundle (install.rs).
                                 bank.rs (per-project question cache), material.rs (source slabs per mode: a territory's files / the git diff / files the session's agent touched), generate.rs + grade.rs (prompts and lenient JSON parsers),
                                 service.rs (StudyService: profile, batch, answer; the model behind a Completer trait), tool.rs (the `understanding` tool). Files live in ~/.oxen-harness/study/<project-key>/.
    harness-cli/             — The `oxen-harness` interactive REPL binary. Slash-command handlers live in commands/ (auth, compression, location, model [+ /model roles], oxen, permissions, plan [/plan read-only mode], preview, queue, resume, rewind [/fork, /rewind], review, rules, theme, trace, ui, usage, print [-p headless]);
                                 picker/catalog.rs provides searchable model selection for /model and combo stages. live/completion.rs handles inline selection and paging.
                                 custom_commands.rs holds the workspace's Markdown commands; graphics.rs draws inline images (kitty / iTerm2, env-detected) and OSC 8 links; the live sticky-bottom composer in live/ (card.rs: the streaming command-output card + Ctrl+O results;
                                 keys: Esc cancels, Ctrl+Q/Ctrl+Enter queue, Alt+↑ un-queue, Ctrl+O expand); screen/ is the harness's own (alternate) screen: doc.rs lays the stored conversation out as folding items, mod.rs scrolls, selects and steps out to the terminal (Ctrl+T), pictures.rs draws images in it, guard.rs is the second process that prints the conversation back after a kill, capture.rs and logs.rs collect what others print; the meters (branch, mode, timer) in turn.rs, priced from the session tree's usage ledger by spend.rs, with the ⚡ tok/s gauge + sparkline from speed.rs; the fleet lanes display in fleet_ui.rs/fleet_sink.rs.
                                 Top-level subcommands include theme, loop, trace, oxen and eval.
                                 commands/trace/analyze.rs combines local activity with optional tool-free model review. commands/trace/bench.rs validates complete paired eval files.
                                 commands/eval/mod.rs runs and grades independent editing attempts and generates the long fixture, tasks.jsonl holds the small fixtures, workflows.rs generates multi-file and large-file projects and tests.rs exercises the grader and scripted model.
  app/                       — Tauri v2 desktop app (separate project, excluded
                               from the core workspace). See app/README.md.
    src-tauri/src/           — Rust bridge, a thin adapter over harness-host:
                               lib.rs (module map + run()), state.rs (AppState =
                               SessionService + TauriSink + native-preview hooks),
                               events.rs (the few Tauri-only payloads), commands/
                               (the #[tauri::command] handlers, one module per
                               feature, delegating to the service), cli_open.rs
                               (`oxen-harness ui <dir>` handoff: argv on cold
                               start, single-instance forward when running).
    src/                     — React + TS chat UI (features/, lib/, components/).
                                 features/rules/ — the Rules settings page: RulesPage (data flow), RuleRow (a rule at rest), RuleEditor (+ the live
                                 tester that runs the agent's own regex engine), RuleChat (write a rule by talking to the model), RuleSuggestions, starters.ts.
                                 features/settings/PageNav.tsx — the card row linking sibling Settings pages: TeachingNav.tsx (Tools/Skills/Rules) and ModelsNav.tsx (cloud, local, combos; one "Models" rail entry).
  examples/
    agent.py                 — Dependency-free native RPC streaming and resume example.
    web-chat.html            — Dependency-free single-file web client for the HTTP
                               protocol (SSE + REST); the "build your own UI" demo.
  plans/                     — Actionable execution docs. Pull in per-topic.
    rpc-mode-audit.md        — Pi and Paseo integration audit, proposed ACP adapter, native RPC and SDK options.
    harness-eval-2026-12-22.md — Paired hosted results, offline replay, routing failures and reproduction commands.
    archive/                 — Deprecated plans, kept for historical reference.
  RELEASING.md               — Tag/version strategy + the release walkthrough (both paths).
  scripts/test-paseo.mjs     — Smoke check using Paseo’s generic ACP provider and a loopback model.
  scripts/harness-replay.py  — Offline model replays against the compiled CLI.
  scripts/                   — Release tooling: version.sh (print), bump-version.sh
                               (rewrite version files + lockfiles), release.sh (tag + push),
                               release-local.sh (build + install CLI/app for this machine, local-* tag),
                               gen-icons.sh (icon set from assets/app-icon.png; inset icns for macOS).
  .github/workflows/         — ci.yml (fmt/clippy/test/doc + frontend + bridge);
                               release-cli.yml (cli-v* tags → 5-platform binaries + release);
                               release-app.yml (app-v* tags → Tauri bundles, draft release);
                               cut-release.yml (one-button bump→commit→tag→build from the Actions UI).
```

## Harness Leaderboard pilot

- `crates/harness-cli/src/headless.rs` — per-run endpoint limits and private ATIF export.
- `crates/harness-llm/src/continuation.rs` — bounded, turn-local DeepSeek tool continuation on the wire.
- `benchmarks/README.md` — end-to-end local harness, suite, results and static site runbook.
- `benchmarks/harbor/{suite.py,test_suite.py}` — pinned downloads, scoped scheduling, resumption and live reports.
- `benchmarks/harbor/{meter.py,test_meter.py}` — host-only Oxen.ai forwarding and a persistent shared budget.
- `benchmarks/harbor/{live.py,test_live.py}` — per-trial previews of public replies and tool activity in private jobs storage.
- `benchmarks/harbor/{relay.py,test_relay.py}` — model stream over Docker stdio for offline task environments.
- `benchmarks/harbor/failure-review.md` — interrupted single pass and first full run, trial evidence, offline checks and limits.
- `benchmarks/harbor/README.md` — local runner, meter requirements and release staging.
- `benchmarks/harbor/{run.py,test_run.py}` — batch pilot tasks and report just the finished jobs from this invocation.
- `benchmarks/harbor/runs/harbor-*.json` — generated redacted reports to share alongside experiments.
- `benchmarks/harbor/oxen.py` and `test_oxen.py` — Harbor adapter, sandbox boundary and ATIF validation.
- `benchmarks/harbor/manifest.py` and `test_manifest.py` — versioned Linux release manifest and digest.
- `benchmarks/harbor/report.py` and `test_report.py` — per-task and per-suite scoring, comparable token costs and coverage.
- `benchmarks/harbor/pilot.csv` — trial IDs, rewards and token counts for the six-task comparison.
- `benchmarks/harbor/repeat.csv` — three fresh attempts per task on the revised coding profile.
- `benchmarks/explorer/README.md` — Oxen Bench setup, interpretation and snapshot provenance.
- `benchmarks/explorer/{index.html,package.json,package-lock.json,tsconfig.json,.gitignore}` — standalone Vite app and toolchain.
- `benchmarks/explorer/public/{oxen.svg,marks/}` — Oxen Hub mascot and public harness marks.
- `benchmarks/explorer/src/{brand.css,bwseidoraw-medium-webfont.woff2}` — Oxen Hub light theme and local heading font.
- `benchmarks/explorer/{snapshot.py,test_snapshot.py,src/snapshot.json}` — structured trace extraction, privacy checks and offline data.
- `benchmarks/explorer/src/{stats.ts,stats.test.ts}` — scoring, ranking, distributions and frontier checks.
- `benchmarks/explorer/src/{main.tsx,ui.tsx,Terrain.tsx,style.css}` — navigation, controls and responsive presentation.
- `benchmarks/explorer/src/{Charts.tsx,Explore.tsx}` — interactive comparisons, tasks, leaderboard and trace inspection.
- `benchmarks/explorer/vite.config.mjs` — portable report builds and loopback access to eval summaries and known recordings.
- `benchmarks/explorer/src/Results.tsx` — suite coverage, per-task grades, export and matched comparison.
- `benchmarks/explorer/src/{Live.tsx,live.css,liveStream.ts,liveStream.test.ts}` — running task picker, streaming conversation and tool details.
- `benchmarks/explorer/src/Reports.tsx` — automatic updates and run history.
- `benchmarks/explorer/src/toolNames.json` — shared list of tool names allowed in portable summaries and their display labels.
- `benchmarks/explorer/src/{trace.ts,trace.test.ts}` — match ATIF recordings and group messages with tool results.
- `benchmarks/explorer/src/{TraceDialog.tsx,TraceTools.tsx,trace.css}` — conversation, tool inspection and JSON navigation.
- `benchmarks/explorer/smoke.mjs` — offline Chromium checks of the production build.
- `crates/harness-core/src/pricing.rs` — per-token rates and the cost arithmetic every crate prices with.
- `crates/harness-store/src/{usage.rs,spend.rs}` — usage-ledger reports (by stage, model, combo, session, day, kind; call listing) and the one module that turns ledger rows into dollars.
- `crates/harness-runtime/src/combos.rs` — the combo file format, the user-plus-project merge, stage inheritance, and which stage a turn runs in.
- `crates/harness-agent/src/{plan_mode.rs,agent/plan_check.rs}` — plan mode shared by every front end, and the one-call check that decides whether a prompt is planned first.
- `crates/harness-review/src/fingerprint.rs` — whether a turn changed the working tree, for hosts that review unasked.
- `crates/harness-host/src/combo.rs` and `crates/harness-cli/src/combo.rs` — each host's side of combos: swapping the agent between stage models, auto runs, the dollar cap, `/combo`.
- `crates/harness-host/src/stage_log.rs` — which stage and model did each stretch of a chat, read back from the usage ledger; the desktop draws it with `app/src/features/chat/StageMark.tsx`.
- `app/src/features/combos/` — the desktop's combo builder, step checklist, shared model choices (`useComboModels.ts`), plan button and plan card, and the spend views (`SpendReport.tsx` draws cost against tokens, `SpendTable.tsx` holds the figures).
- `scripts/mock-combo-endpoint.py` — an offline model endpoint that answers by model name, for trying combos with no key or spend.
- `plans/combos.md` — named sets of stage models (plan, implement, review, verify, fix): decisions, cost-tracking rules, and build order.
- `plans/harbor-pilot-2026-12-23.md` — pilot results, discarded experiments, limitations and release checks.
- `plans/harness2-lessons-2026-12-23.md` — Harness² findings, HTTPX and TOML evidence, and new evaluation proposals.

## Loading Guide

Context is finite. Load what's relevant, not everything.

### Tier 1 — Always loaded

| Document | Description |
|----------|-------------|
| `00-project-brief.md` | Vision, goals, architecture, current phase. Enough to orient any conversation. |

### Tier 2 — Pull in for working sessions

| Document | When to pull in |
|----------|-----------------|
| `02-status.md` | Any active work — phase status, TODOs, what's next |
| `03-decisions.md` | Implementation work — current decisions with rationale |
| `04-backlog.md` | Planning sessions — ideas, links, future exploration |
| `AGENTS.md` | Any contribution — the dev loop and conventions to follow |

### Plans — Pull in per-topic

| Document | When to pull in |
|----------|-----------------|
| [plans/workbench-views.md](plans/workbench-views.md) | Proposed right-panel extension architecture, unified agent/view tabs, filesystem-backed state, view SDK/packages, migration phases, and acceptance gates |
| [plans/workbench-implementation.md](plans/workbench-implementation.md) | Active implementation checklist, baseline checks, verification and review record for pluggable views |

### Reference — Pull in when you need specifics

| Document | When to pull in |
|----------|-----------------|
| _(none yet)_ | API summaries / research land here |

## Maintenance

When adding a new file to the project, update this document map.

## Project memory and cache diagnosis (2026-12-22)

- `crates/harness-store/src/memories/native.rs` — SQLite notes, worktree ownership, learning modes and revision-safe undo.
- `crates/harness-store/src/memories/portable.rs` — scoped import and export to new Claude and Codex Markdown folders.
- `crates/harness-agent/src/agent/learn.rs` — local learning from standalone user signals.
- `crates/harness-agent/src/agent/assisted.rs` — opt-in batched model selection from exact excerpts.
- `crates/harness-cli/src/commands/memories/actions.rs` — memory commands shared by the shell and REPL.
- `app/src/features/settings/MemoryControls.tsx` — learning, note creation, undo and source shortcuts.
- `scripts/bench-memory.py` — synthetic cross-session recall, correction, isolation and prompt cost checks.
- `crates/harness-store/src/memories.rs` — review transactions, saved copies and notification metadata.
- `crates/harness-store/src/memories/sources.rs` — bounded discovery of Claude files and Codex sections.
- `crates/harness-store/src/memories/tests.rs` — privacy, project isolation, stale approvals and scan limits.
- `crates/harness-agent/src/agent/memory.rs` — relevance ranking, snippet budget and outbound projection.
- `crates/harness-cli/src/commands/memories.rs` — review entry points and the numbered fallback.
- `crates/harness-cli/src/commands/memories/onboarding.rs` — startup inventory, keyboard menu and project reminder behavior.
- `crates/harness-cli/src/commands/memories/picker.rs` — search, selection, drafts, model review and confirmation.
- `crates/harness-cli/src/commands/memories/picker/screen.rs` and `tests.rs` — alternate screen, paging and keyboard tests.
- `crates/harness-agent/src/agent/advice.rs` — bounded review of user-selected drafts and validation of model suggestions.
- `crates/harness-agent/tests/live_memory_review.rs` — opt-in synthetic merge exercise with a hosted model.
- `app/src/features/settings/MemoryReview.tsx` — final copy list, destination confirmation and individual suggested edits.
- `app/src-tauri/src/commands/memories.rs` — project validation and native review commands.
- `app/src/features/settings/MemoriesPage.tsx`, `MemoriesPage.test.tsx` and `memories.css` — chat notice, review page, UI tests and layout.
- `crates/harness-agent/tests/live_cache_probe.rs` — opt-in hosted cache probes.
- `crates/harness-cli/src/commands/trace/analyze.rs` — local diagnostics, including warm misses, and optional aggregate review.

## Subagent hardening (2026-09-13)

- `plans/subagent-hardening.md` — review findings, acceptance checks, and verification record.
- `crates/harness-agent/src/lane_lifecycle.rs` — lane registration cleanup and durable result/workspace finalization.
- `crates/harness-agent/tests/subagent_regressions.rs` — cancellation, construction cleanup, persistence ordering, request admission, and worktree recovery regressions.
- `crates/harness-host/src/agents.rs` — recursive agent history, follow-up, and reviewed patch access/application shared by transports.
- `app/src/features/chat/agents.css` — minimal Agents panel presentation across themes and narrow windows.

## Chat scroll following (2026-09-13)

- `app/src/features/chat/SpeedMeter.tsx` — live tok/s readout in the usage row (rate, fixed-width sparkline track, settled rate + first-token wait); state folded from `agent://throughput` by `lib/speed.ts`.
- `app/src/features/chat/useChatScroll.ts` — scroll intent, layout observation, and return-to-latest behavior; integration tests in `Chat.test.tsx`.
- `plans/chat-scroll.md` — auto-scroll diagnosis, behavior, regression coverage, and review record.

## Error handling audit (2026-09-13)

- `plans/error-handling-audit.md` — propagated-error fixes, remaining lock/FFI findings, regression coverage, and verification record.

## Composer responsiveness (2026-09-18)

- `app/src/features/chat/useComposerSize.ts` — frame-batched textarea sizing for webviews without native content sizing; regression coverage in `Composer.test.tsx`.
- `plans/composer-typing.md` — typing-path diagnosis, browser checks, and review record.
- `app/src/lib/promptInput.ts` — native text-service opt-outs and IME key handling shared by chat and project prompts.

## Media provenance and the gallery's single view (2026-09-18)

- `crates/harness-media/src/library.rs` — `MediaSource` / `SourceOrigin`: each reference traced to the chat attachment, earlier generation, or project file it came from; `agent_prompt` and the hub's `provider` record on every manifest row.
- `app/src/features/media/GalleryPanel.tsx` — the Gallery dock shows the grid or one generation, never both; a labelled "All" button leads up to the grid, a ‹ n of N › stepper moves between siblings (replacing the pane-history entry, so the pane's Back is the grid), arrow keys.
- `app/src/features/media/GalleryLink.tsx` — the standing way into the Gallery: a row at the top of the Files column whenever the project has generations.
- `app/src/features/files/FileMenu.tsx` — the file tree's right-click menu (open, add to chat, download, reveal, copy path, rename, duplicate, move to Trash); built on the shared `ContextMenu` in `components/ui/Menu.tsx`, backed by `fs_*` commands in `app/src-tauri/src/commands/files.rs`.
- `app/src/features/media/GenerationDetail.tsx` — one generation in full: prompt, request, output, the lineage trail (inputs above, outputs below, library items open in place), identity, and the raw manifest row.
- `app/src/features/media/CompareView.tsx` — A/B comparison in the gallery detail: a draggable divider between two of a generation's inputs/output, pick-a-side-then-a-picture selection, clips kept in step.
- `app/src/features/video/VideoPlayer.tsx` — the Files dock's video player: custom transport bar over a native `<video>`, frame-accurate stepping on the demuxed frame index (`useVideoFrameEngine.ts`, `videoFrames.ts` via mediabunny), scrubbing, save-frame-as-PNG to Downloads (`fs_save_download`), and a theater mode that re-parents the same element to fill the window below the title bar.
- `app/src/features/media/useDownload.ts` — the Download gesture (gallery tiles + detail view): copy the file to ~/Downloads, report on the button.

## Prairie arcade — 2026-09-18

- `plans/arcade-delight.md` — game-design research, mechanics, browser checks, and review record for all three cabinets.
- `app/src/features/chat/games/arcadeArt.tsx` — deterministic pixel vistas, terrain texture, trees, wagon, and title plaques.
- `app/src/features/chat/games/arcade.css` — cabinet controls outside the playfield, explicit play/pause buttons, and dock sizing.
- `app/src/features/chat/games/{tumbleweed,hunt,oregonTrail}.tsx` — runner Stampede, focused hunting, and the Trail's camp/river decisions; regression tests beside each game.

## Study game — 2026-09-30

- `crates/harness-study/` — the backend (see the crate list above); `examples/territories.rs` prints a workspace's split.
- `crates/harness-host/src/study.rs` — `SessionService::study_profile/batch/answer` on a detached agent with the `study` model role; never waits on the chat's turn.
- `app/src-tauri/src/commands/study.rs` — the study commands plus `get_model_roles` / `set_model_role`.
- `app/src/features/chat/games/terminal.tsx` — the terminal-screen kit both text cabinets share: readout line, cards, landmark strip, word wrap, seeded top-5.
- `app/src/features/chat/games/study.tsx` — the cabinet: modes, eight legs, fort replay, hints, level; pure state that queues backend requests.
- `app/src/features/chat/games/studyHost.ts` — maps the cabinet's requests onto ipc for the chat on screen.
- `app/src/features/chat/games/gameKit.tsx` — `requests` / `deliver` / `textEntry`: how a pure game reaches the backend and collects typed input.
- `app/src/features/chat/StudyButton.tsx` — the always-present Study button at the far end of the composer toolbar; the only invitation into the study game.
- `app/src/features/settings/ModelRoles.tsx` — Settings → Models → Model roles (study, smol, summary).

## Workbench modules and workflows

| File | Purpose |
|------|---------|
| `app/WORKBENCH.md` | User workflow guide, bundled-module SDK, installed package contract. |
| `app/src/workbench-sdk/` | Public view/document API, shared draft store; portable browser SDK lives in `packages/view-sdk/`. |
| `app/src/features/workbench/` | Conversation contexts, registry, host chrome, package manager/native mounting. |
| `crates/harness-config/src/features.rs` | Default-off work-panel customization flag, captured by the host and enforced by authoring/package entry points. |
| `app/src/lib/features.ts` | Host feature flags loaded before the UI/store; startup failure and opt-in coverage in `features.test.ts`. |
| `plans/workbench-release-flag.md` | Release-scope gate, verification and dedicated review record. |
| `plans/work-panel-visibility.md` | On-demand panel visibility, verification and review record. |
| `app/src/features/workbench/useWorkbenchRegistration.ts` | App-scoped view discovery independent of panel visibility. |
| `app/src/features/workbench/startup.test.tsx` | Saved history starts hidden without preventing agent view discovery. |
| `app/src/modules/` | Auto-discovered bundled view adapters and Oxen workflow reference. |
| `app/src/modules/oxen-workflow/{NodeCard,NodeInspector}.tsx` | Graph cards, typed handles, model parameters and output previews. |
| `app/src/features/workbench/api.test.tsx` | Late module callbacks retain their originating conversation. |
| `app/scripts/build-workflow-view.mjs` | Builds the graph as an independent installed package. |
| `app/src-tauri/src/view_packages.rs` | Constrained native package surfaces, IPC bridge and asset protocol. |
| `app/src-tauri/src/commands/workbench.rs` | Desktop transport for common workbench actions. |
| `crates/harness-runtime/src/documents.rs` | Revision checks, atomic writes, previous-version recovery, path validation. |
| `crates/harness-runtime/src/workflow.rs` | Versioned graph schema, typed node/edge validation and ordering. |
| `crates/harness-runtime/src/workflow_run.rs` | Explicit execution and durable immutable run snapshots/results. |
| `crates/harness-runtime/src/views.rs` | Host view discovery and file routing. |
| `crates/harness-runtime/src/view_packages.rs` | Reviewed content hashes, local package snapshots and permission manifests. |
| `crates/harness-host/src/workbench.rs` | Session-scoped host tools, Oxen executors, document and workflow transport API. |
| `crates/harness-tools/src/views.rs` | Host-neutral list/open/inspect/run workflow tool contracts. |
| `crates/harness-tools/src/mcp.rs` | Shared MCP tool registration and streamable HTTP client. |
| `crates/harness-tools/src/mcp/stdio.rs` | Private MCP helper process, framing and cleanup. |
| `crates/harness-cli/src/mcp.rs` | Terminal startup: connects the servers in `~/.oxen-harness/mcp.json`. |
| `crates/harness-tools/src/path_lock.rs` | File-write locks shared by independent agent and UI writers. |
| `examples/views/notes/` | Ready-to-install plain-JavaScript document view. |
| `examples/views/workflow/` | The bundled Oxen graph built and installed through the package SDK. |

## Live view authoring

- `packages/view-sdk/` — portable browser contract, injected bridge, draft retention, in-preview tests and SDK tests.
- `crates/harness-runtime/src/view_development.rs` — scaffolding, preview revisions, capability freezes, diagnostic/test reports and promotion.
- `crates/harness-runtime/templates/view/` — no-build starter, theme, tests and agent authoring guide.
- `crates/harness-host/src/view_development.rs` — shared session/agent/transport authoring operations and retained package state.
- `app/src/modules/view-studio/` — create, preview, test, diagnose and install from the current conversation.
- `app/src/features/workbench/PackageSurface.tsx` — native surface lifecycle shared by development previews and installed packages.
- `app/src/features/workbench/PackageSurface.test.tsx` — preview generations remount without rebuilding surfaces during status polling.
- `plans/view-studio.md` — implementation and review record for the live builder loop.

## Shared selectors — 2026-09-19

- `app/src/components/ui/Select.tsx` — default single-choice selector over shared menus; icons, descriptions, keyboard/typeahead and viewport positioning.
- `app/src/components/ui/Select.test.tsx` — selection, accessible descriptions, dismissal, disabled options and keyboard behavior.
- `app/src/components/ui/select.css` — theme-aware selector trigger and menu styling.
- `app/src/features/workbench/Workbench.test.tsx` — module presentation and compatible resource preservation when selecting a view.
- `app/src/features/workbench/WorkEmpty.tsx` — the work view before a chat has opened anything: ask-the-agent starter chips (sent verbatim) plus Open a file / Gallery links.
- `plans/shared-select.md` — implementation, dedicated review and verification record.

## On-device image generation (2026-10-12)

- `crates/harness-media/src/local.rs` — the `LocalMedia` seam: `local/` ids, `LocalInfo` on catalog rows, `LocalJob`/`LocalOutput`/`LocalProgress`, and the process-wide provider hosts `install` at boot. `tools.rs` routes local models around the key, upload, spend, and queue steps through the same batch/report tail as hosted ones.
- `crates/harness-media-local/` — the provider: `catalog.rs` (embedded `assets/catalog.json` + user overlay → hub-shaped rows and resolved `Settings`), `store.rs` (shared, checksummed weight files under `~/.oxen-harness/media/weights/`), `engine.rs` (the `MediaEngine` trait a runtime implements), `sdcpp.rs` (managed stable-diffusion.cpp `sd-server`: pinned runtime, mmap'd weights, idle unload, pid registry + exit lifeline), `service.rs` (`LocalMediaService`: GPU queue, cancel tokens). `tests/real_models.rs` renders with real weights (ignored by default).
- `crates/harness-cli/src/commands/media.rs` — `oxen-harness media list | pull | remove | path`.
- `plans/local-media-generation.md` — the scoping study, benchmarks on a 36 GB M4 Max, and what is left.
- `crates/harness-local/src/memory.rs` — the memory guard: system snapshot (Activity Monitor's "used"), per-process footprint, `assess`/`preflight` before a load, the `Watchdog` (newest-first, shared swap baseline), and `memory.notice` broadcast. `server.rs` registries record each server's model; `spawn_lifeline` stops a server when its host dies.
- `crates/harness-host/src/local_media.rs` — memory status, on-device image model list/pull/remove with `local_media.progress`, notice forwarding; shared by the Tauri commands and `harness-server` routes (`/v1/memory`, `/v1/local-media*`).
- `crates/harness-cli/src/memory_gauge.rs` — the `🧠` meter segment and the generations block's memory line.
- `app/src/lib/memory.ts`, `features/chat/MemoryMeter.tsx`, `features/chat/MemoryNotices.tsx`, `features/media/GenerationProgress.tsx`, `features/settings/LocalMediaSection.tsx` — the desktop's memory meter, notice banner, per-render progress, and Settings → Media → On-device models.


## Media destination switching (2026-10-25)

- `crates/harness-media/src/destination.rs` — what the API key can send generations to (`HubRepos::destinations`: own namespace, admin/editor orgs, shared repos) and `check_destination` (write access or a creatable namespace); `MediaContext::with_destination` re-reads the target per generation.
- `crates/harness-runtime/src/credits.rs` — `top_up_url`: the billing page to link when a turn dies out of credits (CLI failure report, desktop retry card, `/v1/connection/top-up`).
- `crates/harness-runtime/src/media.rs` — `destination_for` (project repository → global → hub default), `choose_destination` (hub check + save), `destination_resolver`.
- `crates/harness-cli/src/commands/repository.rs` — `/repository` (`/repo`): show, namespace → repository picker, `ns/name` to switch, `clear`.
- `app/src/features/media/RepositoryBrowser.tsx` — search-across-namespaces repository chooser (two columns in Settings, compact in the Gallery popover); namespaces cached in the store (`loadMediaNamespaces`, refresh button).
- `app/src/features/media/MediaDestinationPicker.tsx` — the repository picker (Gallery's "Saving to", Settings → Connection); `app/src/features/settings/ProjectRepositorySection.tsx` is the project-scoped Connection section. Desktop `/repository` switches directly, or opens Settings → Connection. Host: `media_destination`/`set_media_destination`/`media_namespaces` (Tauri commands, `/v1/media/destination`, `/v1/media/namespaces`).
