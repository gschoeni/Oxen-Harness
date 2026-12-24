# Backlog & Future Exploration

**Purpose:** Ideas, links, tools, half-formed thoughts, things to consider later. Pull in during planning sessions, not implementation.
**Updated:** 2026-09-18

---

## Ideas

- **Finish the desktop sizing-token migration** (2026-09-18) — `app/src/styles/tokens.test.ts` ratchets literal px on scaled properties per stylesheet (~300 sites, most in `settings.css` 48, `chat.css` 46, `files.css` 40, `agents.css` 34, `rules.css` 26). Do it a file at a time with a before/after screenshot, then lower that file's baseline. Scale gaps to settle while migrating: 2px/6px/10px half-steps below and between the 4pt space scale (`gap`/`padding` use them ~90 times), off-scale type sizes (9, 10.5, 11.5, 14, 18–22px) that should snap to `--text-*` or earn a token, the 28px square control that sits between `--control-h-sm` (26) and `--control-h` (32) at 20 sites, and a `--size-*` family for the small squares (dots, avatars, bars) that `width`/`height` literals repeat.
- **Subagent budgets, next steps** (2026-09-19) — the six fixes in `03-decisions.md` → *Subagent budgets* landed; still worth doing: a narrower tool set for research lanes is shipped via `profile: "research"` (prompt-core reduction remains deferred to preserve custom conventions); still open: a smaller default page size for lane `web_fetch` calls, per-lane usage in the agents hub and usage page (the rows now exist under each lane's session), and a `limits.json` knob for `MIN_LANE_TOKENS`.
- ~~**MCP support**~~ ✅ shipped (2026-12-23): in the terminal, tools from servers listed in `~/.oxen-harness/mcp.json`, over streamable HTTP. Still open: the desktop app, servers run as local commands (stdio), and a project's own `.mcp.json`. The Oxen Hub's MCP server isn't open to every account yet.
- ~~**Sub-agents / parallel tasks**~~ — ✅ shipped as the fleet (2026-07-08): `harness_agent::fleet::run_fleet` + the `spawn_agents` tool, review find fan-out, live lanes in both front ends. (`wait: false` background fleets with automatic delivery shipped 2026-09-01. The Recursive Fleet Plan shipped in full 2026-09-13: hardening, persisted + resumable lanes with typed results, depth two under one tree budget, parked results + ranged retrieval + `ask_model`, `map_agents`, `fork: true`, the agents hub — see 02-status.) Still open: a script sandbox for orchestration if `map_agents` proves too narrow; persisted transcripts for review side agents; a desktop lane inspector that opens a finished lane's transcript.
- **Permission modes** — optional "ask before edit/shell/commit" mode for cautious use, even though edits are allowed by default.
- **Checkpoints / undo** — snapshot the working dir per turn so a bad edit can be rolled back. (Conversation-level undo shipped 2026-09-01 as `/rewind`/`/fork` on session forks; this item is the *working-tree* half.)
- **Session replay** — re-run a recorded JSONL transcript against a different model to compare behavior.
- ~~**Prompt caching**~~ — ✅ shipped (2026-07-17): `cache_control` anchors on the last two content-bearing user/assistant messages (`PromptCacheMode::Auto`, Anthropic-family models), verified ~99% billed-input reduction through hub.oxen.ai; cached-usage parsing, per-call attribution on `usage_events` (M8), `requests.jsonl` cache diagnostics, loop guard, session token budgets, summary-model routing — see `03-decisions.md`. Remaining ideas: surface cache stats in TokenMeter//usage, cache-rate-aware pricing for OpenAI-style endpoints, Settings page for `limits.json`.
- **Switch local models mid-session** — today `--local <id>` is chosen at startup; allow `/model <local-id>` to stop the current `llama-server` and start another without restarting the session. Could also auto-detect GGUFs already in `~/.cache/huggingface`, `~/.lmstudio/models`, or `~/.ollama/models`.
- **Per-model llama-server tuning** — expose context size / GPU layers / quant choice per catalog entry, and a way to add custom (non-catalog) GGUFs.
- **Theme gallery + sharing** — a curated, importable set of community themes (e.g. a small index the CLI/app can browse and pull), beyond the five built-ins.
- **Live theme preview while editing** — apply changes as you tweak a theme file; per-theme palette swatches in the app's theme list.
- **Editable/iterate-on themes via the model** — "make the greens warmer", "calmer voice" follow-ups that patch the active theme instead of regenerating from scratch.
- **Theme the banner ASCII art by vibe** — let generation produce custom `banner_art`/`exit_art`/`wordmark` reliably (currently inherits defaults unless the model fills them in well).

## Tools & Resources to Evaluate

- [Oxen.ai chat completions docs](https://docs.oxen.ai/examples/inference/chat_completions)
- [`liboxen` crate](https://crates.io/crates/liboxen) — auth + data versioning
- [Tauri v2](https://v2.tauri.app/) — desktop app shell
- REPL line editing: `rustyline` vs `reedline`
- CLI args: `clap`
- SQLite: `rusqlite` (bundled) vs `sqlx`
- HTTP/SSE: `reqwest` + `eventsource-stream` (or manual SSE parsing)
- Test HTTP mocking: `mockito` / `wiremock`

## Integration / Architecture Ideas

- Use Oxen data versioning to store exported fine-tuning datasets directly in an Oxen repo.
- Share the agent loop core between the CLI and the Tauri app (Tauri commands call `harness-core`).
- Pluggable tool registry so forks can add custom tools without touching core.
- Vision support — the Oxen API accepts image content; could feed screenshots to the agent.

## Release-review follow-ups (2026-10-25)

Found in the pre-release review, judged not release-blocking:

- **Gallery detail: drag a video into chat.** The custom player (007f236)
  dropped the drag source; "Use as reference" still works. Needs a drag
  handle that doesn't fight the scrubber.
- **Lazy video thumbnails.** Every mounted `VideoThumb` decodes a frame
  (`#t=0.1`); large galleries could start dozens of decoders. Attach `src`
  on visibility (IntersectionObserver) or prefer the manifest poster.
- **Typed host errors over HTTP.** Host methods return `String`, so the
  server answers every failure 400 — a hub outage reads as bad input. Keep
  error kinds (e.g. `DestinationError`) and map outages to 502.
- **Skills:** a cross-volume skill move copies without staging and follows
  file symlinks; two import errors misname the cause (duplicate-case roots,
  a symlinked root SKILL.md); renaming into a scope where the name is
  shadowed hides the skill.
- **Media:** fractional durations round silently (and range-check after
  rounding); a file given both as a chip and as a project path uploads
  twice (label paths aren't canonicalized).
- ~~**Repository naming:**~~ ✅ merged (2026-12-04): one project repository
  setting (`project.json` `remote_repo`), edited from the project page, the
  hub-checked Settings → Connection section, the gallery's "Saving to",
  `/repository`, and `oxen-harness project set-repo`; old `media_repo` values
  are read as a fallback and never written.
