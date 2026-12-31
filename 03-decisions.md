# Working Decisions & Rationale

**Purpose:** Currently relevant decisions with enough "why" to be useful during implementation. For full deep-dive analysis, cite the source in each entry.
**Updated:** 2026-12-31

---

## Stdio clients and permissions — 2026-12-31

Use ACP v1 for Paseo and a separate native JSONL surface for Oxen events,
questions and steering. Both use the same dispatcher, one SessionService
per open chat and a shared history store. This isolates client MCP tools,
permissions and model choices while preserving cross-process resume.
A bounded FIFO orders events before completion. Overload ends the connection
because dropping an approval or a final event could strand a client.
Only the outer run settles a prompt, including multi-stage combos.
See the [audit](plans/rpc-mode-audit.md) and [client contract](RPC.md).

## Concurrent evaluation limits — 2026-12-31

Treat task storage declarations as a conservative admission estimate
above the jobs filesystem reserve. When the next task cannot fit, check
one worker pool's worth of original queue positions within its pass.
This lets a smaller task use an idle worker while bounding how many tasks
can overtake the blocked one. See the [scheduler replay](benchmarks/harbor/failure-review.md#worker-utilization--fast31).
Keep the existing model queue deadline for
both capacity and cooldown waits. Record timings only in the private ledger.
The [interrupted run](benchmarks/harbor/failure-review.md#interrupted-single-pass--fast27)
showed why a stale report and local rate limits can obscure the cause of
missing grades. The agent's general tool repair stays independent of Harbor.

## Combo planning — 2026-12-29

A checked Plan starts each new request in read-only mode, even when both
steps use one model. Approved plans and the follow-up fix turn bypass it.
The utility check is opt-in (`smart_plan`) so the default checklist predicts
the order of work. Existing combos inherit this behavior. Its impact on
live cost and quality remains unmeasured.

## Model combo steps — 2026-12-28

Save a nonempty list of steps separately from stage models so turning a
step off preserves model settings and inheritance. Missing lists select
Plan and Implement. Review is opt-in because it starts multiple fresh
contexts. Verification belongs to Review and fixing also needs Implement.
Auto and unattended runs respect the same selection. An existing read-only
plan lock always requires explicit release when switching off Plan.

## Released history migrations are frozen — 2026-12-28

A schema change is always a new step at the end of the chain, and a test pins
the schema after each released step. Two front ends can upgrade the shared
history at the same moment; the slower one retries once instead of failing to
open. An older build still can't open a newer history, so it says to update
and the desktop app shows that over its empty chat list.

## Watch running evaluations locally — 2026-12-27

The host meter already sees the model stream. Mirror visible replies and
tool calls there so opening [Live](benchmarks/explorer/README.md#watch-a-running-trial)
requires no extra inference or changes to the agent binary. Pair results by
call ID on the next request. Keep live previews bounded and separate from
portable reports. Only the loopback server can stream a selected pending
task to the app. The verifier and completed recording remain authoritative.

## Distinguish execution evidence from a grade — 2026-12-27

A successful filter can hide a failing producer. Preserve the shell status
and warn only when the command contains a recognizable piped check and the
output contains a failure marker. Match unchanged edit anchors against the
same original file and apply the same read and overlap guards as for changes.

The [trial review](benchmarks/harbor/failure-review.md) also found that Harbor
can return success before an agent starts. Stop new dispatch on launch failure
and let existing trials finish. A full client retry window of gateway errors
pauses new jobs until recovery or manual resume. Keep every hold and grade.
Pin Git defaults per batch to avoid changing a resumed experiment.

## Benchmark isolation and comparability — 2026-12-25

Treat failures and trace summaries as leads. Aggregate counts cannot locate
the first bad decision, and tuning on a task makes retries of that task
dependent on the diagnosis. The [validation guide](benchmarks/README.md#validate-a-harness-change)
separates reproduction from evidence of transfer. The optional reviewer
can request a diagnostic when the data does not support a change.

Use the [release trials](benchmarks/explorer/README.md#snapshot-provenance)
for public comparisons. The trajectory index missed 13 of 450 pilot attempts.
Validate coverage and totals before publishing a snapshot. Compare suite
batches only on the intersection of graded tasks and keep the public board
separate. Use a stable ID for each evolving suite report. The host ledger
reserves the worst-case request cost before forwarding, so simultaneous
workers and process restarts share one budget. Keep raw jobs off the site.

Keep the benchmark meter responsible for coordinating retries across
workers sharing one key. The CLI decides whether to retry its own request.
An ambiguous gateway error retains the full reservation. Report holds
separately so the safety margin cannot be mistaken for provider billing.

Only publish completed tool batches in a partial trajectory. Downloading
a checkpoint is diagnostic and must never replay the task, turn a deadline
into success or substitute partial usage for the final metrics.

Keep valid verifier grades even if a timeout prevented token capture.
Missing usage cannot establish a zero cost. For the Pareto frontier, use
only tasks with complete usage on both axes for every harness. Show the
coverage beside the plot so readers can reconcile it with the ranking.
Preserve the full task ID when matching Harbor's shortened directory names.
For parallel runs, limit model streams separately so a busy verifier
can release its model slot.
Reserve funds only after admission and settle a rejected request before
its caller retries. Keep the same binary across attempts and use a new
batch to measure follow-up fixes.

Keep the offline pilot as a fallback. Use one redacted report per group
of Harbor trial IDs so rerunning the reporter or combining checkouts
doesn't duplicate scores. Reports can travel with the experiment in Git.
Keep native eval summaries in the user's harness directory and serve
recordings on demand to the local app. Each uses a separate same-origin
request. Neither is part of a static build. The public snapshot stays
independent of local evaluations.

Keep task-specific examples and verifier diagnostics out of the coding prompt.
When the agent has a shell, ask for evidence of cleanup on partial failure
and cancellation. For parsers, compare valid and mutated input against a
reference across input modes. Keep verification within the existing turn.
For unattended coding, allow one additional attempt on a rate limit.
With no server hint the first five waits can total just 31s
after jitter. The sixth brings the minimum to 61s. Keep the existing
Retry-After cap, fallback models and limits on other transient errors.

An async generator may own a second generator that stays suspended when
the outer consumer stops. The Python edit check flags a new or changed
`async for` over a call with a `yield` in its body. Ownership is uncertain,
so report one advisory and keep the edit. Skip named iterators, which may
be borrowed or already guarded. No runner, task or verifier data enters the
tool result. Syntax errors take priority.

Use the shipped coding profile and normal agent loop in a disposable task
container. Keep the Oxen.ai credential with the host meter. Set the model's
context, reply reserve and effort explicitly so an empty catalog cache cannot
change the run. Export ATIF from session history to retain compacted steps.
Keep raw traces local. Count ungraded attempts separately, average scored
attempts per task and weight suites equally. Use one rate card to compare
token consumption and meter usage for actual spend estimates.

The [benchmark explorer](benchmarks/explorer/README.md) runs locally from a
dated snapshot so inspecting results needs no provider access. Package only
reviewed categories and counts from private traces. Show public full-suite
ranks with their statistical ties separately from six-task pilot comparisons.
Load full ATIF only when the user selects a matching file or configures a
private jobs folder on the local server. Keep recordings out of static assets.
Use the recorded step and call ID to pair each result with its tool.

[DeepSeek's tool protocol](https://api-docs.deepseek.com/guides/thinking_mode/)
can resume computation across tool calls. Oxen.ai accepted this for V4.1 Flash.
For this model, return complete blocks only inside the active turn, bound to
the originating tool call and model. Use spare context up to 512 KiB. Drop
older blocks before squeezing the task, and disable replay after an overflow.
Keep them out of messages, saved history, debug output, logs and ATIF.

## Empty generations and retry cost — 2026-12-22

Gemini Neon returned ten empty stops across two turns, reporting 68,218
completion tokens. A completion total can include reasoning. The original
logs cannot distinguish an upstream failure from a lost stream event.

The Hub reports generation failures through the same error detail over
HTTP and SSE. A recognized malformed call or empty generation gets one
short corrective in the next request. A bare empty stop from an older
Hub shares that limit. Neither the corrective nor an incomplete assistant
message goes into history. Content filters end the turn, and transport
failures retain their separate backoff. An output cap keeps the existing
two chances to split a large write.

Request logs distinguish observed reasoning, answer bytes and tool counts.
The reasoning count is part of the completion total and is never added
twice. No reasoning text is recorded.

## Native memory and portability — 2026-12-22

Keep native notes separate from imported snapshots. Local learning can
correct a narrowly identified preference without overwriting a reviewed
Claude or Codex copy. An opaque revision identifies each save. Retain one
previous body per note for undo. Delete it on forget. Use the main checkout
as owner only after validating the linked worktree's backlink. Global scope
requires a deliberate choice. Modes and undo targets stay workspace-local.

Keep recall bounded, with exact terms weighted ahead of related terms.
Only opt-in assisted learning uses an extra request. Limit the model to
selecting an existing excerpt by position, check the current mode again
before saving and validate revision and project on replacement.

Re-read the chosen source at commit time. A folder override is scoped to
one interactive review. Export to a new private directory so another app's
files cannot be silently replaced. The two layouts contain the same
project notes and exclude personal entries.

## Reviewed project memory — 2026-12-22

Keep imported notes separate from conversation imports, transcript exports
and system instructions. Require explicit approval for each revision. At
save time re-read the allowlisted sources and bind selections to their
project, source and preview. Track skipped versions by fingerprints only.
Store approved snapshots so a source edit cannot silently affect a turn.

The source version in SQLite controls discovery. Derive the saved version
from the approved text and origin, so a correction invalidates cached
excerpts without prompting about the same upstream version. Bind incoming
updates to the saved copy they would replace. Send only opaque revision
IDs in recall events. Resolve them locally when the user opens the list.

Count saved copies plus unsaved origins in the terminal inventory. An
update replaces one copy. Sync all preselects every available revision
for the usual approval step. Keep a project flag in `app_meta` so people
who skipped the old prompt can see the expanded choice once. Future
prompts still follow the source fingerprints.

Model critique is separate from import. Require a preview of the destination
and selected drafts before a bounded, tool-free request. Check the destination
again on submission. Suggestions refer to positions in that request. Resolve
them to revision IDs before acting on any merge. Each proposed change stays
a draft until the user approves the final copies.

Rank matching passages locally and quote them as untrusted context on
the outbound user turn. Keep each excerpt anchored there across follow-ups
to preserve the prompt prefix. Drop excerpts with compacted turns and
recheck approvals on the next turn. Attribute earlier excerpt removals
to `memory` in prefix diagnostics. Keep an active file read longer when
another result will free enough space. Allow it to be pruned if necessary.

A stable client prefix helps diagnose a cache miss. It cannot establish
that a provider will reuse it. The [synthetic control](plans/harness-eval-2026-12-22.md#large-prompt-cache-control)
does not justify delaying follow-ups or paying for extra warm-up calls.

## Trace review — 2026-12-22

Keep real usage separate from synthetic trials. Compute fixed metrics
locally, scope tool IDs to each reply, and classify failures in SQLite.
Only an explicit `--review` sends the projected numbers to a tool-free
model. Benchmark strings are untrusted too. Match runs on task and attempt
before counting regressions. Permit a change of draft policy with the
same primary model so the extra work and failed repairs remain visible.

## Cold resumes — 2026-12-22

Use the latest turn ledger entry to restore idle age across process
restarts. A large append-only cache hit after the configured lifetime
extends that estimate to the observed gap, up to four times the base
lifetime in this session. Reset on a miss or a model change. While cold,
prune stale tool outputs even below the normal recovery band if a
quarter of the resident budget is already occupied. Keep the latest
three user turns during this additional prune. Record suspected sources
of prefix changes for diagnosis, without logging message contents.

## Sharing reads — 2026-12-22

Group explicit windows for the same file after gating within one shared
wave. Never share over a mutation. Stream the file once, retaining one
bounded page per call and a common whole-file fingerprint. Delta rendering
compares numbered lines against a full, visible earlier result. Same path
or requested coordinates alone are insufficient. Keep the full record
for restore, audit and the loop guard.

## Verified headless turns — 2026-12-22

A stopped turn and a failed check must both fail automation. The user
selects the check before any model edits and it runs in a fresh shell under
the same permission gate. Recheck once after repair. Only opt into a
second model with a concrete verifier. Carry over the session and its
spend so escalation cannot renew the allowance.

## Usage accounting — 2026-12-22

Normalize reported prompt tokens per request, before adding them to the
usage ledger. As in context calibration, count cache reads and writes as
included when both fit inside the reported prompt count. Add them when
they exceed it. This preserves the cached subset for pricing and budgets
even when a proxy reports only uncached input. Existing aggregate rows
cannot distinguish those cases and are left intact. Evaluation prices
come from that trial's in-memory ledger, including summary requests.
Only use cached Hub rates for Hub trials. When a request lacks usage,
estimate the outgoing messages after compression and any one-shot
reminders. Use the same messages for cache diagnostics.

Keep the file verifier independent of how a turn ends. A turn can land
the requested edit and exhaust its budget before checking it. Count
that file outcome and separately report how many correct attempts
finished normally. Carry repeated tool loops through the same stop signal
so a structured lane cannot try to turn a stop notice into a verdict.

## Repeated reads and command output — 2026-12-22

Compare fresh results at request time. A filesystem cache could miss an
external change or skip approval. Only replace a later copy of the same
numbered read, with identical arguments and output, within 12 messages
and before the next user message. Rechecking after compaction restores
the full text if the original disappears. Keep the full history for
resume, review, and the loop guard.

Sequential commands in one reply all feed the same next model request.
Share the byte allowance with reads and keep both ends of a long log.
The overflow store retains the full log for selective retrieval.

## Unattended coding — 2026-12-21

The [Hugging Face Oppi experiment](https://huggingface.co/blog/harness-hub/introducing-oppi-a-pi-plugin-optimized-for-the-har)
changed prompt and tool design together. Its results varied by model.
Measure the changes separately here. A fresh coding turn opts into a fixed
roster so the prompt cache stays stable. An inferred profile could hide
tools the task needs. Keep the regular interactive mode, project context,
permissions, checkpointing and tool preferences intact.

The `editing-v1` suite isolates file editing. Use the same short prompt
and six fixed file tools across attempts, with a fresh directory and
in-memory history each time. Keep the answers outside the workspace.
Checking exact bytes detects collateral edits without executing generated
code. It also rejects alternative correct solutions, so use these results
to compare revisions on narrow edits. A model ranking or a broader coding
claim would require independent functional tests on real projects.

Build edit previews and track which lines were read from the same disjoint
blocks of changed text. An insertion touches zero original lines, and a
deletion can produce zero new lines. Counting either as one can authorize
an edit to an unread neighbour. A cumulative line shift per block also
avoids rescanning every match for each replacement in a large batch.

## Focused reads — 2026-12-21

[Goose Code Mode](https://goose.vcorp.ai/docs/guides/managing-tools/code-mode/)
lets a model batch operations and select the useful part of their results
locally. Oxen already schedules independent reads in parallel. For several
sections of one file, `read_file` now takes a list of ranges. This keeps
one schema, one permission check, one file scan and one consistent
fingerprint for all the lines. No script runtime or additional model is
needed. The tool skips gaps and merges overlap before rendering.

On resume, restore numbered lines only where their text still matches the
file. A complete write that still matches can restore the entire file. A
patch on its own cannot establish what the rest of the file looked like,
so a resumed edit may need another read. Compaction treats disjoint ranges
conservatively and never uses them as proof of a whole-file reread.
A partial read can authorize a targeted edit to visible lines. A complete
rewrite needs coverage of every line, including gaps between ranges.

## Budget parallel reads together — 2026-12-21

Goose [keeps related tool calls together during compaction](https://github.com/aaif-goose/goose/blob/d7dcf763dfddd8e2fe123320fcee593c555406e6/crates/goose/src/agents/state_machine/ops_tool_pair_compaction.rs)
and [retains both ends of shell output](https://github.com/aaif-goose/goose/blob/d7dcf763dfddd8e2fe123320fcee593c555406e6/crates/goose/src/agents/platform_extensions/developer/shell.rs).
Oxen keeps the IDs and output order of every parallel call. Until the
assistant answers, their results are exempt from stale-result pruning and
compression. A shared page allowance for file reads, searches, web fetches
and retrievals keeps a batch from spending the per-result cap many times.
The target is 80% of estimated free space in UTF-8 bytes up to the configured
result cap. A minimum batch of 2,400 bytes and a 512-byte minimum per call
leave room for continuation hints, subject to the configured cap. A file page
always advances at least one requested line. Long lines, large batches,
conventions and attachments can still exceed a small window.

Source reads stop at a line boundary before recording what can be edited.
Command previews keep both the status and the final diagnostic. Parked
output can be queried locally by JSON Pointer or paged by character after
selection, so returning one long line cannot bypass the retrieval limit.
Turning off optional compression leaves the registry's overflow retrieval
tool in place. The overflow store remains session-local and bounded.

## Research subagents — 2026-09-29

Research is an opt-in per-lane allowlist, not a permission-mode shortcut or
schema-only filter. Persist `LaneProfile` as `lane_profile` session state
(no database migration); missing state means legacy/full, invalid state is an
error. Agent constructors and session loads enforce the allowlist so a cold
restore cannot silently widen capabilities. Registry filtering preserves
metadata/preferences and creates an independent roster. Research has no shell,
custom HTTP actions, media/UI or tool-bearing delegation, while read/search/web
and `retrieve_original` remain available. Keep inherited system/project
instructions intact, strip the known built-in delegation sections, and append
the capability contract once rather than guessing where custom sections start.
Map item lanes share the same profile machinery; reduce lanes remain full so
synthesis can use the parent's enabled tools. Tool-less leaves ignore the profile.
Research memo keys are separate; legacy/full keys stay compatible. Keep the
unfiltered host registry on the agent, including compression-tool changes, so
loading a restricted session does not permanently narrow later sessions.
Further prompt-core reduction is deferred until hosts expose those sections
structurally. Network reads are allowed; this is
not an offline or general-purpose security sandbox.

## Provider & Models

**Oxen.ai is the only provider** (2026-06-21)
The harness targets the Oxen.ai OpenAI-compatible chat completions API (`https://hub.oxen.ai/api/ai`, endpoint `/chat/completions`). Any model with tool calling works; the provider is fixed but the model is swappable. Default model is `claude-opus-4-8`.
-> *Full context: https://docs.oxen.ai/examples/inference/chat_completions*

## Auth & Config

**Projects are the desktop navigation root** (2026-07-11)
The desktop opens on the Projects page. Selecting a directory enters that
project's chats; its sidebar leads back to Projects, and Settings leads back to
that active project through a matching upper-left rail control. Full-window
surfaces do not use top-right close affordances for primary navigation.

*Why:* the workspace determines where agents execute, which chats belong
together, and which project-local skills are visible. Making it the first and
durable piece of context prevents the UI from treating that boundary as an
incidental detail. This is a navigation decision, not a config migration:
connection, model, tool, review, compression, usage, appearance, and training
settings remain global; chats, execution, and project skills retain their
existing workspace scope.

**Projects are durable repo-local agent context, not only recent folders** (2026-07-14)
The global `~/.oxen-harness/projects.json` remains the user's recent-project
index, active-project pointer, and preferred parent directory for creating new
projects. A project's shareable identity now lives in
its own repository at `.oxen-harness/project.json`: display name, goal,
instructions, and a manifest of durable references. External references are
copied content-addressed into `.oxen-harness/context/`; text stays available to
`read_file` on demand, while PDFs/images are attached to the first user prompt
of a new chat. Both desktop and CLI compose this same project section into the
agent prompt.

The desktop treats the project home as getting-started/settings, not the default
return destination. A project without chat history lands there, where its
instructions/context are visible and editable and the user can stage the cloud
or local model for the first chat. An established project resumes its newest
chat directly; a files button in the chat titlebar reopens the project page on
demand. Sending from that page still starts a fresh chat so a persisted
transcript's original system prompt stays truthful rather than being silently
mutated. Existing folder-only projects need no migration file: their directory
basename is the default name and the new fields are empty.

*Why:* the working directory controls execution, but it does not communicate
the user's goal or stable constraints. Keeping this metadata with the codebase
makes project behavior portable across machines/front ends, reviewable in
version control, and explicit at the point a conversation begins.

**Lightweight auth; no `liboxen` dependency** (2026-06-21, revised)
Auth resolves from `OXEN_API_KEY`, falling back to parsing the Oxen
`auth_config.toml` directly (`$OXEN_CONFIG_DIR` or `~/.config/oxen/`, looked up
by host `hub.oxen.ai`). This is the same file the `oxen` CLI writes on login, so
`oxen login` interoperates — without taking the dependency.

*Why revised:* we initially chose a hard `liboxen` dependency, but empirically
`liboxen` does not compile with `default-features = false` (its source imports
`duckdb` unconditionally — 74 compile errors), so a real dependency forces the
full bundled **DuckDB + RocksDB C++ build**: a multi-minute first compile plus a
`cmake`/C++ toolchain prereq on every platform — all just to read an API token
from a TOML file. We dropped it in favor of a ~40-line parser with identical
behavior. `liboxen` can return later behind an optional feature for genuine data
versioning (see `04-backlog.md`).

**Configurable API host** (2026-06-21)
The base URL is resolvable, not hardcoded. Precedence: `--base-url` > `--host` >
`OXEN_BASE_URL` env > `OXEN_HOST` env > default `https://hub.oxen.ai/api/ai`. A
bare host (`localhost:3001`) expands to `http://<host>/api/ai` for local/loopback
hosts or explicit non-443 ports, `https://<host>/api/ai` otherwise; a value with a
scheme is used as-is. The auth token is looked up by the *resolved* host (e.g.
`localhost:3001`), matching how the `oxen` CLI keys tokens, so self-hosted/dev
servers work with `OXEN_API_KEY` or a per-host login. Helpers live in
`harness-llm::auth` (`resolve_base_url`, `base_url_from_host`, `host_from_base_url`).

**Config lives in `harness-config`; secrets live in `.env`** (2026-06-25)
The `~/.oxen-harness` base dir and every file under it (`history.sqlite`,
`connection.json`, `projects.json`, `config.toml`, `themes/`, `loops/`,
`models/`, `canvas/`, `.env`) is resolved in one place — `harness-config::paths`
— overridable with `OXEN_HARNESS_DIR` for tests/sandboxes. It previously lived in
~8 copies across crates and the two front-ends and could drift.
- *JSON config is atomic + versioned.* Writes go through a temp-file+rename
  (`atomic_write`) so an interrupted write never leaves a torn file, and each
  file carries a `schema_version` via a flattened `Versioned<T>` envelope. Files
  written before versioning read back as version `0` (`UNVERSIONED`), so a future
  migration can detect and upgrade them. `#[serde(flatten)]` keeps the JSON shape
  backward compatible (the CLI's raw-JSON reads of `connection.json` still work).
- *Secrets are not versioned.* API keys move out of `connection.json` into
  `~/.oxen-harness/.env`, loaded into the process env at startup with `dotenvy`
  (never overriding a var already set). This keeps the JSON config safe to commit
  to an Oxen repo and share. The `.env` is written `0600`. (Migration of existing
  plaintext keys out of `connection.json` lands with the runtime extraction.)
-> *Why `.env` over the OS keychain: portable across the CLI + desktop app + cloud/headless runs, and trivially scriptable, without a platform-specific secret-store dependency.*

## History & Storage

**Versioned history DB via `rusqlite_migration`** (2026-06-25)
The history store no longer creates its schema with bare `CREATE TABLE IF NOT
EXISTS`; it runs an ordered migration chain tracked by SQLite's `user_version`.
- *M1* is the original schema, declared with `IF NOT EXISTS` so a database
  created before migrations existed (tables present, `user_version` still 0)
  adopts the chain without error rather than colliding.
- *M2* replaces the plain `(session_id, seq)` index with a **UNIQUE** one
  (one row per sequence number) and adds session-metadata columns: `provider`,
  `base_url`, `mode` (local/cloud), `context_window`, `system_prompt_version`,
  `theme`, `transcript_version`. New columns default to empty/NULL so existing
  rows migrate without backfill.
- *M6* repairs the first Usage release's version-5 `model_usage` aggregate
  table into the timestamped `usage_events` ledger. Its totals are preserved as
  `unpriced` events at the former row's update time; the original schema did
  not retain enough information to recover a provider or a cost. This is a
  forward-only repair because released databases already recorded version 5.
- *M10* adds typed per-session state beside the transcript. Stream-rule repeat
  history lives there so a cold resume cannot make a once-per-session rule
  eligible again; the foreign key removes it with its owning session.
-> *Why: changing `ChatMessage`, adding columns, or repairing derived fields was
  unsafe once users had real history; and resuming an old session was ambiguous
  with only `workspace` + `model` recorded as local models/tools/providers evolve.*

**Derived `content`/title handles multimodal messages** (2026-06-25)
`append_message` populated the queryable `content` column only when the
top-level `content` was a JSON string, so a user message with an attachment
(content serialized as a `Parts` array) recorded `NULL` and lost its title.
`derive_content_text` now flattens the `text` parts of an array so titles come
from the words the user typed. Kept as a JSON walk in `harness-store` rather than
calling `ChatMessage::content_text()` so the store stays decoupled from
`harness-llm`.

**Attachments stored on disk, hydrated for sending** (2026-06-25)
Image/PDF attachments were base64-encoded inline in the message JSON, so
`history.sqlite` and JSONL exports ballooned with every screenshot. They now go
through `AttachmentStore`: bytes are written content-addressed (sha256) to
`<project_root>/.oxen-harness/attachments/<hash>.<ext>` and the message records
only a path *relative to the project root*. `Agent::outbound_messages`
re-inflates those references to `data:` URIs (`hydrate_content`) just before each
provider request, so the wire format to the model is unchanged.
- *Why under the project root:* attachments are versioned by Oxen alongside the
  code the conversation is about, and the relative path stays stable across
  machines/clones.
- *Back-compat:* references already inline (`data:`) or remote (`http(s):`) — old
  transcripts — pass through hydration untouched; a missing file becomes a short
  text note rather than a broken request.
- *Gated by `AgentConfig::attachment_root`:* `None` keeps the legacy inline
  behavior (used by tests). Text/video/opaque attachments are still inlined as
  before (their content is small text or just a note).
- Neither front end displayed attachment images inline (the desktop `ContentPart`
  is text-only; the terminal can't show images), so storing paths is display-neutral.

**Oxen versioning via the `oxen` CLI, not `liboxen`** (2026-06-25)
`harness-oxen` versions everything outside the history DB — config, project
data, and shareable conversation traces — by shelling out to the `oxen` binary
(`init`/`add`/`commit`/`set-remote`/`push`/`clone`), confirming the earlier
"no `liboxen` dependency" call: `liboxen` drags in Polars + Arrow + the AWS SDK +
a bundled DuckDB C++ build, while the verbs we need are the stable CLI surface,
and the CLI shares `~/.config/oxen` auth so `oxen config --auth` already enables
push/share.
- *Testability:* all commands go through a `Runner` trait; tests inject a
  `FakeRunner` to assert the exact argv and parse scripted exits without the
  binary installed. `SystemRunner` is the production `std::process::Command`.
- *Graceful degradation:* a missing binary surfaces as `OxenError::NotInstalled`
  with an install hint; callers treat versioning as optional, never fatal.
- *Traces:* `oxen-harness trace export <session> [--out DIR] [--push URL]`
  bundles the session's JSONL transcript with the attachment files it references
  (kept at their project-relative paths so the clone hydrates), commits, and
  optionally pushes to an Oxen hub repo to share.
- *Config-dir versioning* (committing `~/.oxen-harness`) reuses `Oxen::snapshot`
  and is wired where config writes are centralized — the runtime layer.

**Shared runtime for connection/secrets; agent loop stays in `harness-agent`** (2026-06-25)
The review flagged the Tauri bridge accreting app logic that could drift from the
CLI. The genuinely duplicated, drift-prone piece was *connection resolution*: the
CLI (`brave.rs`) and desktop each parsed `connection.json` and built clients
their own way. `harness-runtime::connection` now owns it — one resolution path
both front ends call (`build_client`, `brave_key_override`, `view`) — and the
desktop's `ConnectionConfig`/`ConnectionView`/`configured_client`/`effective_*`
were deleted in favor of it.
- *Secrets moved to `.env`:* keys no longer live in `connection.json`.
  `connection::load()` (run at startup by both front ends) migrates any legacy
  plaintext keys into `~/.oxen-harness/.env` and scrubs them from the JSON, so
  the versioned config is safe to share. `save()` writes the host to JSON and the
  keys to `.env`.
- *Config versioning:* `config_repo` snapshots `~/.oxen-harness` with Oxen after
  connection/projects writes (no-op until opted in via `oxen-harness oxen init`).
- *Scope:* the agent **loop** is already shared (`Agent::run_turn_with_attachments`
  — both front ends call it), so it can't drift. The desktop's concurrent
  per-session agent *cache* (the agents map / evict / current) stays in the Tauri
  layer because it's a desktop concern (the CLI is single-session); it isn't
  duplicated logic. Unifying agent *construction* (tools+config+session) is a
  worthwhile follow-up but was left out of this pass to avoid a blind refactor of
  the desktop session manager (no headless way to runtime-test it here).

## Wire contracts

**Rust↔TS wire types: ts-rs codegen + serde golden tests** (2026-06-25)
`app/src/lib/types.ts` hand-mirrored the `harness-llm` wire types (`ChatMessage`,
the untagged `MessageContent`, the tagged `ContentPart`, …), which was brittle —
exactly the fragile boundary the review flagged.
- *Codegen:* the wire types derive `ts_rs::TS` behind an optional `ts` feature
  (so normal builds don't pull `ts-rs`). `cargo test -p harness-llm --features ts
  -- --ignored generate_bindings` writes `app/src/lib/bindings.ts`; `types.ts`
  re-exports from it instead of declaring its own. A `bindings_are_up_to_date`
  test (run under `--features ts`) fails if a Rust type changed without
  regenerating. The generated `ContentPart` is now an accurate discriminated
  union (the old hand TS was `{type, text?}`); `thread.ts` narrows on it.
- *Golden serde tests* (always on, no feature) pin the exact JSON: text content
  as a bare string, attachments as a tagged-part array, tool calls using the
  `type` field with content omitted, tool results round-tripping. These guard the
  wire shape regardless of the TS toolchain.
- *Scope:* only the `harness-llm` message types are generated (the fragile,
  shared boundary). Other TS types (Theme, ModelStatus, Tauri payloads) stay
  hand-written; generating them would mean `ts-rs` derives across many crates for
  little gain.

## File formats & safety

**Theme & loop files are versioned and validated** (2026-06-25)
Themes and loops are public, shareable, and (for themes) model-generated, so
both now carry a `schema_version` (`THEME_SCHEMA_VERSION` / `LOOP_SCHEMA_VERSION`,
`#[serde(default)]` so older files still load). On load, `Style::sanitize` clamps
the enum-ish style fields (`display_transform`, `shadow`, `hero`, `scene`) to
known values and validates CSS lengths (`radius`, `border_width`,
`display_spacing`), falling back to the default for anything malformed — so a
hand-written or LLM-generated theme can't quietly produce broken UI.

**The workspace sandbox is policy, not a security boundary** (2026-06-25)
`sandbox.rs`'s module docs now say this plainly. `Workspace::resolve` is
*lexical* (normalizes `.`/`..` textually, no `canonicalize`), so a symlink inside
the root pointing outside it is not caught; `run_shell` is only cwd-pinned, not
confined. It's a guardrail against an honest agent wandering, not a sandbox
against a malicious one. Real isolation (containers/seccomp, a permission layer)
is tracked separately in `04-backlog.md`.

**Web-search docs reconciled with code** (2026-06-25)
The registry always registers `web_search`; without a key the call returns the
recognizable `WEB_SEARCH_NO_KEY` error the front ends turn into an inline "add
your Brave key" prompt. `web.rs`, the registry doc comment, and the README
(which all still said the tool was *omitted* without a key) were corrected.

## Tooling parity

**Essential tool set modeled on Claude Code (no MCP, no orchestration/network)** (2026-06-21)
After researching Claude Code's built-in tools (Read, Write, Edit, Bash, Glob,
Grep, plus Task/TodoWrite/WebFetch/WebSearch), we matched the *file + shell*
primitives a strong coding agent needs and deliberately stopped there:

- `read_file` returns `cat -n` line numbers with `offset`/`limit` and truncation
  caps (2000 lines / 2000 chars per line) — mirrors Claude's `Read` so models can
  cite/edit by line and read large files in chunks. Edit args must exclude the prefix.
- `find_files` = Claude's `Glob` (glob via `globset`, gitignore-aware, newest-first).
- `search_files` upgraded from literal substring to a `Grep`-style **regex** search
  (`regex` crate) with `content`/`files_with_matches`/`count` modes + `glob`/`path` filters.
- `run_shell` got a `timeout_ms` (default 120s) and a 30k-char output cap.

*Deliberately skipped* to keep the codebase simple: `TodoWrite`/`Task` (orchestration
+ session state), `WebFetch`/`NotebookEdit`, and anything MCP. New deps were limited
to `regex` + `globset` (both already in the `ignore` transitive tree). MCP remains a
future opt-in (see `04-backlog.md`).

**Web search via Brave (`web_search`)** (2026-06-21)
Added a `web_search` tool backed by the [Brave Search API](https://brave.com/search/api/)
so the agent can research docs, current events, and unfamiliar errors. Brave was chosen
for a clean JSON API and a no-credit-card free tier. The key comes from `BRAVE_API_KEY`
(or `BRAVE_SEARCH_API_KEY`); reqwest (already in the tree via `harness-llm`) was promoted
to a workspace dependency rather than adding a new HTTP client. The tool is registered in
`default_for_workspace` **only when a key is present**, so the model is never shown a
capability it cannot use. We kept it to a single search call (no `WebFetch`/HTML scraping)
to stay simple — snippet text is returned with Brave's `<strong>` highlight tags stripped.

**Interview the user via `ask_user_question`** (2026-06-21)
Added an `ask_user_question` tool so the agent can stop and ask the user to choose
between genuinely ambiguous approaches instead of guessing. We mirrored Claude Code's
`AskUserQuestion` shape — 1–4 questions, each with a short `header`, the full
`question`, 2–4 `{label, description}` options, and a `multiSelect` flag — because it's
a well-tested schema models already understand, and the host always supplies the
free-text "type your own" escape hatch (so the model must **not** add an "Other" option).

Rendering is host-specific, so `harness-tools` owns only the data types and a
`QuestionAsker` trait; each front end implements it. The **CLI** asker (`harness-cli`)
draws an interactive picker with `crossterm` — the one terminal dependency we added,
since `rustyline` can't build arbitrary key-driven pickers and hand-rolling
cross-platform raw-mode key parsing is error-prone. It runs on a `spawn_blocking`
thread (so the async agent loop never stalls), restores the terminal via an RAII guard,
treats `Ctrl-C` in raw mode as cancel, and returns `None` for non-TTY sessions so the
tool tells the model to proceed with sensible defaults. The **desktop app** asker emits
an `agent://question` event and parks on a `oneshot` channel until the `answer_question`
command delivers the user's selection from the question card. The CLI renderer
special-cases the tool name to suppress the usual tool line + spinner while the picker
owns the screen.

**Tool schemas derive from typed args structs (`TypedTool` + `schemars`)** (2026-07-01)
Every tool used to carry a hand-written `json!` schema *and* hand-rolled argument
extraction — two disconnected encodings of the same interface that could silently
drift. Tools now implement `TypedTool` (`NAME`, `type Args: Deserialize + JsonSchema`,
`run(Args)`); the schema the model reads is generated from the same struct serde
parses, with doc comments becoming the model-facing field descriptions. A blanket
`impl Tool for T: TypedTool` would collide with runtime-schema tools (user-defined
custom tools) under coherence rules, so the registry wraps via a private adapter
(`with_typed`/`register_typed`) instead. `schema_for` strips generator noise and
compacts documented enums to keep the per-request token overhead pinned by the
existing budget test; a registry-completeness test makes forgot-to-register loud.
The old `args.rs` helpers were deleted. Rejected: staying hand-written (drift risk),
proc-macro codegen (a second thing to learn).

**Skills: SKILL.md + progressive disclosure via one `skill` tool** (2026-07-01)
Reusable know-how (house styles, checklists, procedures) is data, not code — so a
skill is a directory holding a `SKILL.md` (YAML frontmatter `name`/`description` +
markdown body), deliberately the same shape as Claude Code skills so existing ones
port over. The interaction copies Claude Code's progressive disclosure: a single
built-in `skill` tool advertises only each skill's name + one-line description
(a few tokens per skill); the full instructions enter context only when the model
invokes the skill. Discovery is global (`~/.oxen-harness/skills/`) + per-project
(`.oxen-harness/skills/`, committed to the repo — project shadows global by name);
enable/disable prefs live in `skills.json`; the desktop Settings → Skills page and
the CLI `/skills` command surface them. Rejected: injecting all skills into the
system prompt (pays for every skill on every call), a per-skill tool (tool-list
bloat), and a bespoke format (Claude Code compatibility is free adoption).

**MCP servers' tools, over HTTP** (2026-12-23)
The June tool set left MCP out to keep the codebase simple, as a future opt-in. Since then the Oxen
Hub has started serving its own MCP server, for generating media and working with a project's files,
and the harness couldn't use it. The client speaks streamable HTTP, which is how remote servers like
the Hub's are reached. Running servers as local commands (stdio) would mean spawning and supervising
processes, and nothing has needed it yet, so those entries are skipped with a note. The tools register
beside the built-ins, named `mcp__<server>__<tool>` the way Claude Code names them. Only the terminal
connects to servers for now; the desktop app doesn't.
The client is handwritten because the official crate, `rmcp`, would add 39 crates to the harness's 419,
among them `aws-lc-sys` (a C library) and a second `reqwest`.

Servers come only from the user's own `~/.oxen-harness/mcp.json`. A repository's file (Claude Code reads
`.mcp.json`) could add a server the user never agreed to, whose instructions join the system prompt and
whose tools run without asking, or take the name of one the user already has. Claude Code asks before
using a project's servers, and reading those files here should wait for the same question.

A server's tool asks the first time it is used, in `relaxed` mode too, unless the server marks it
read-only (2026-12-25). `relaxed` works because what it lets through is local and can mostly be undone.
These tools act on someone else's server, where they can spend money without the budget check our own
media tools have. Listing a server isn't approving each tool it has or adds later. A grant covers one
tool and can be kept for the project, because asking every session would push people to `yolo`. Custom
HTTP tools still don't ask, since the user wrote each one. Redirects are followed only on the same host,
since a key in a custom header would otherwise go along.

## Attachments (drag-and-drop)

**Dropped files become content parts; text documents are inlined** (2026-06-23)
Both front ends let the user drag files into the chat. `harness-llm::Attachment`
reads a file, classifies it, and serializes it the way the model expects: images
as `image_url` data URIs, PDFs as `file` data URIs, **text documents inlined as
text**, and anything the model can't read natively (video, opaque binaries) as a
short text note so the transcript still records the drop. Files are capped at
20 MiB; inlined document text is further capped at `MAX_TEXT_CHARS` (100k chars)
so a large file can't swamp the context window.

- *Text vs binary is sniffed, not extension-mapped.* `from_extension` only names
  the media types; any other file is decided by `from_bytes` via a cheap
  text/binary heuristic (valid UTF-8 + no NUL byte). This catches Markdown, CSV,
  JSON, source, and extension-less files (a bare `README`) without a brittle
  allowlist, and treats true binaries as opaque notes.
- *CLI extraction is path-shaped to avoid hijacking edit prompts.* The CLI has
  no separate attach affordance, so `harness-cli::attach` tokenizes the prompt
  line (shell-style, honoring quotes/escaped spaces) and pulls out file paths.
  **Media** files attach however they're referenced, but a non-media file is only
  attached when written as an **absolute path** — the signature of a terminal
  drag-and-drop — so typed *relative* references like `README.md` or
  `src/main.rs` stay in the prompt for the agent's file tools instead of being
  swallowed. The desktop app passes dropped paths explicitly, so it has no such
  ambiguity.
- *Live composer uses bracketed paste.* The sticky-bottom composer runs the
  terminal in raw mode, where a drag-drop would otherwise arrive as a fragile
  burst of keystrokes. It enables bracketed paste (`\x1b[?2004h`, disabled on
  drop) and handles `Event::Paste` by inserting the block into the focused
  single-line editor (newlines flattened to spaces), so a dropped path lands
  intact in one event.

## Theming

**Configurable, shareable themes (palette + voice) in `harness-theme`** (2026-06-21)
The CLI/app personality was hardcoded Oregon Trail. We extracted a `harness-theme`
crate so a **theme is data**, shared by both front ends. A `Theme` is `Meta` +
`Palette` (7 terminal foreground colors + app `background`/`surface`/`border`, each
a `#rrggbb` `Color`) + `Voice` (prompt icon/label, spinner glyphs, thinking phrases,
per-tool verbs with a `default` fallback, "death"/quit lines, banner art/wordmark/
labels, help items, and the exit screen). Built-ins: **Oregon Trail** (the `Default`,
preserving the original look verbatim), **Midnight**, **Synthwave**.

*Format & partial overrides:* themes serialize to a single self-contained **TOML**
file (also readable as JSON) — trivial to export/import/share. Loading is tolerant:
the file is parsed to a `serde_json::Value`, **deep-merged over the serialized
default**, then deserialized — so a file may set only a few fields and inherit the
rest. This makes hand-written and model-generated themes robust to omissions without
per-field `serde` defaults or duplicate "patch" structs.

*Persistence:* everything lives under `~/.oxen-harness/` (alongside history/models,
not a separate `~/.config` tree): `config.toml` records the active theme slug;
`themes/<slug>.toml` holds installed themes. An installed file **shadows** a built-in
of the same slug, so users can fork a built-in by saving over its name.

*CLI integration:* `Ui` now carries an `Arc<Theme>` (it became `Clone`, not `Copy`)
and resolves all colors/phrases from it; the spinner owns `Vec<String>` verbs.
`/theme` reuses the `ask_user_question` picker (extracted into a shared `picker.rs`).
A top-level `oxen-harness theme …` subcommand covers list/use/export/import/path/remove
for scripting and dotfiles; switches hot-swap the live UI.

*Vibe-coding:* `/theme new` (CLI) and the app's 🎨 panel run a short interview, then
ask the model — via `Theme::generation_system_prompt()` (schema + the default theme as
a worked example) — to emit a complete theme. `Theme::from_model_output` strips code
fences/prose, tries TOML then JSON, and only injects a fallback name when the model
omitted one (so a nameless generation can't silently shadow a built-in). The CLI uses
the session's `Agent` (a new `Agent::complete` one-shot that isn't persisted to the
transcript); the app uses the same via a `new_theme` command. The app applies the
palette to its CSS variables and uses the voice phrases for status + tool chips.

## Local models (llama.cpp)

**Run open-weight models locally via `llama-server`** (2026-06-21; revised 2026-07-14)
Added a `harness-local` crate so the agent can run GGUF models on the user's own
machine, fully offline. llama.cpp's `llama-server` was chosen because it exposes
the *same* OpenAI-compatible chat-completions API the harness already speaks — so a
local model is just `OxenClient::new("http://127.0.0.1:<port>/v1", "local", id)`
with a throwaway key, **no client changes**. `--jinja` is passed so the model's
chat template (and thus tool calling) works.

- **Catalog is data, not Rust**: built-ins live in `assets/catalog.json`; users
  add or override entries in `~/.oxen-harness/local-models.json`. It includes
  Qwen3 `Q4_K_M` models from 0.6B → 32B plus 30B-A3B, and the July 2026 Bonsai
  27B release: the 3,803,452,480-byte `Q1_0` binary GGUF and the
  7,585,330,240-byte mainline-compatible `Q2_g64` ternary GGUF, both with a
  262,144-token native window. The standard Q8→Q3 filename ladder is explicitly
  opt-in per entry (`derive_quants`); native/one-off formats get exactly their
  published file. This keeps adding a model a JSON-only change without making
  guessed URLs part of the UI.
- **Low-bit discovery is first-class**: Q1/Q2/PQ2 names parse like conventional
  quants, while optional `mmproj` vision projectors and DSpark speculative
  drafters are filtered from the generic standalone-model picker.
- **Downloads are managed in-process** (streamed via `reqwest` to a `.part` file,
  atomically renamed) rather than delegated to `llama-server --hf`, *specifically*
  so the CLI and UI can show real download progress and per-model disk usage — the
  feature the user asked for. Weights live in `~/.oxen-harness/models/`.
- **`llama-server` resolution** prefers `LLAMA_SERVER`, then the desktop-managed
  runtime, then `PATH`/Homebrew. The managed Apple Silicon build is deliberately
  pinned (now llama.cpp `b13580`, the first build with Muse Glimmer 1.5's
  vision/video projector and token-aware chat parser; Qwen4 needs `b12969`+
  for `qwen4exp`, Inkling 2 Mini `b12600`+, Flint `b11803`+, Muse Glimmer
  `b10353`+, Bonsai Q1 and mainline Q2
  CPU/Metal have worked since `b10002`); other platforms get an actionable
  install hint rather than a cryptic spawn error.
- **Context is planned from a model's measured KV cost when the catalog has
  one** (`kv_bytes_per_token`, Nov 2026). The planner's flat 128 KiB/token
  cover is safe for an unknown model but 4x too high for Inkling 2 Mini, whose
  attention is mostly sliding-window: measured on llama-server, 8K, 32K, and
  131K contexts cost 1.3, 1.9, and 5.2 GB beyond the weights (~32 KiB/token).
  At the default its 17.6 GB build planned an 8K window on a 36 GB Mac, less
  than the harness's ~11K-token prompt, so no turn could start. The catalog
  records 40 KiB/token for it. Both hosts plan through
  `ModelStore::load_plan`, matched on the weights' repo + file. Measure before
  adding the field to another entry: start `llama-server` at two context
  sizes and compare `footprint -p <pid>`.
- **No host-RAM prompt cache** (`--cache-ram 0`, Oct 2026). llama-server
  defaults to an 8 GiB host-memory cache of idle prompts. A harness server
  serves one chat, and its live prompts already sit in the KV slots, so the
  cache buys little. On `b11803` its growth mid-turn pushed Gemma 4 Q3 (12.7 GB)
  on a loaded 36 GB laptop past the watchdog's swap limit in 3 of 4 runs. With
  the cache off it passed every run with little or no swap growth. Recursive's
  Flint card gives the same advice. The flag needs llama.cpp from Oct 2025 or
  later.
- **Server lifecycle**: a free port is picked, the process spawned, `/health`
  polled until the model loads, and the process killed on `Drop` so a session never
  leaks a background server. Selected at startup via `--local`; mid-session
  switching is deferred (see `04-backlog.md`).
- **A drafter that ships with the weights is part of the model** (Dec 2026).
  Muse Glimmer 1.5's repo publishes a DFlash-2 drafter beside the weights
  (`dflash-…-INT4-Q4_K.gguf`, 1.75 GiB). It is downloaded with them as
  `{id}.drafter.gguf_file` — the same non-`.gguf` suffix shards use, so it never
  appears as a standalone model — and handed to `llama-server` as
  `--spec-draft-model` with `-ngld 999`. No `--spec-type` is hardcoded:
  llama.cpp reads the draft type from the GGUF's `general.architecture`
  (`common_speculative_types_from_gguf`). The drafter's bytes count in
  `size_bytes` and in `disk_bytes` because it is both downloaded and loaded;
  `remove` and `partial_downloads` cover it like a shard. Catalog entries name
  it with the optional `drafter` field.
- New deps stayed minimal: `reqwest` (already in the tree) gained `stream`, plus
  `futures-util` + `dirs`. `mockito` (dev) tests the streaming download loop.

## History & Export

**SQLite, stored verbatim, JSONL export** (2026-06-21)
Conversation messages and tool inputs/outputs are persisted verbatim (no truncation caps) in SQLite, so traces are complete enough to fine-tune on. A JSONL exporter emits one message object per line for dataset building. Verbatim storage means large file/shell outputs are stored in full — acceptable for a local, single-user tool.

## Agent Loop

**Objective-check-driven (Ralph Wiggum) loop** (2026-06-21)
Development follows a tight test-first loop: read spec → write/adjust a test → smallest change → write to disk → run `fmt`/`clippy`/tests → fix root cause → stop on green → commit with a clear message. At the **end of each feature** there's a separate **review/refactor pass**: the LLM critiques the diff for modularity / maintainability / readability / idiomatic / pragmatic code, the agent applies the worthwhile fixes, the checks are re-run, and that cleanup lands as its own commit. The *runtime* agent loop mirrors the build loop: call model → execute any `tool_calls` → append `tool` messages → repeat until `finish_reason` is `stop`/`length`.
-> *Full context: `AGENTS.md`*

**Bounded by context window, not a fixed iteration cap** (2026-06-22, revised)
The runtime loop has **no max-iterations limit**. Instead it budgets against the
model's **context window**: before each model call it estimates the prompt's
token cost (transcript + tool definitions) and stops with `ContextWindowExceeded`
if it would overflow `window − response_reserve`. Token counts are estimated
client-side (`harness-agent::budget`, ~4 chars/token) so it works for every
endpoint — remote or local — without bundling a tokenizer. The window is derived
from the model name (`context_window_for`), or set explicitly via
`AgentConfig.context_window` — local `llama-server` sessions pass the server's
real `--ctx-size` (`LocalServer::context_size`), which is far smaller than the
model's theoretical maximum. The agent tracks cumulative `tokens_used`, and the
CLI prints a subtle `🧭 context X / Y (Z%)` trailer after each turn.

*Why revised:* a hard 25-iteration cap killed long-but-legitimate tool-heavy
turns ("died of measles: reached max iterations"). The real constraint on a
chat-completions loop is the context window, so we bound on that instead.

**Context overflow compacts instead of erroring** (2026-07-05)
When the calibrated estimate says the next request won't fit the window, the
agent frees context in two stages before giving up: prune stale tool output
(cheap, no model call), then summarize the oldest turns into a single note via
`Agent::complete` — cut on a *user-turn boundary* so no tool result is orphaned
from its call. Only if a compacted transcript still can't fit does
`ContextWindowExceeded` surface. Compaction mutates only the in-memory
transcript; the store keeps the verbatim record, so exports and resume are
unaffected. The client-side token estimate is **calibrated** against the real
prompt sizes the endpoint reports (`token_ratio`), so the budget check tracks
reality rather than the crude 4-chars/token heuristic.

**Reversible compression over summarization for stale tool output** (2026-07-05)
`harness-compress` shapes *outbound requests only*: stale tool results are
crushed (JSON-array sampling, log/line collapsing) and replaced with a digest
plus a `<<ccr:hash>>` marker; the `retrieve_original` tool restores any marker,
so nothing the model might need is unrecoverable — unlike summarization, which
is lossy and needs a model call. Three modes (`off`/`audit`/`on`) because
trust is earned: `audit` runs the identical pipeline and reports would-be
savings without changing a byte on the wire. The most recent tool results are
always protected (the model is still working with them), as are errors, small
outputs, and `retrieve_original` results (re-compressing them would loop).
The in-memory transcript and the store always keep the originals.

**Transient model-call failures retry with backoff inside the agent** (2026-07-06)
Provider 5xx, rate limits, and streams that die mid-reply are facts of life on
any endpoint; making every host implement recovery would drift. `stream_reply`
retries per `RetryPolicy` (default 4 attempts, 1s → 2s → 4s), emitting
`AgentEvent::Retrying` so UIs show the pause as a hiccup rather than a hang.
Retrying a dead stream is safe because nothing is persisted until a reply
assembles — the UI may show some text twice, which the event explains.
Exhausted retries return `RetriesExhausted{attempts, model, endpoint, source}`
so the failure is debuggable from the message alone; non-transient errors
(auth, credits, bad request) fail fast and keep their original shape so the
hosts' 401 handling (`/auth` card) still matches. Recovery on top: `/retry`
re-drives a transcript that ends mid-turn via `Agent::continue_turn` (no user
message re-appended, so history and fine-tuning exports stay clean), and
`--continue` reopens the newest session.

**A tool call cut off mid-arguments is a stream failure, not a model mistake** (2026-09-13)
A proxy that hits its upstream timeout can end the stream *cleanly* — a
finish reason, `[DONE]`, no usage chunk — with a tool call's arguments
stopped mid-value (`{"agents": ` in the field). `is_complete` can't see
it, so the reply was accepted and the model spent two rounds apologising
for "its" malformed call. `cut_off_call` (in `call.rs`) now classifies
such a reply as `LlmError::Stream` — retried with backoff, nothing
persisted — but only when the arguments fail with serde's EOF class,
`heal_json` can't close them (one bracket short still heals in place, no
round trip), and the finish reason isn't the reply's own token limit
(`length` — that one is the model's to fix by emitting less). A finished
but malformed call (`{"a":1,}`) is still bounced to the model as a tool
error; a user stop keeps whatever assembled. `finish_reason` joins the
`requests.jsonl` line so the next such case is visible without a
transcript dump.

**Loop gates are named and conditional (`run_when`)** (2026-07-06)
A loop's `verify` became a list of *named* gates, each with `run_when`:
`always`, or `on_change` with glob patterns checked against a git content
snapshot of the workspace. A docs-only pass no longer pays for the full test
suite, while failed or blocked gates always re-run regardless of change
detection (a gate must never stay red because nothing changed). Single-gate
TOML files still load (serde back-compat), so shared loops keep working.

**Big files split by module-per-concern, fields stay private** (2026-07-07)
When a file outgrows ~1000 lines it splits into submodules by concern, not by
kind: `harness-agent` became `error`/`event`/`config` + an `agent/` directory
whose `turn` and `compression` children hold the loop and compression `impl`
blocks — *child* modules, so `Agent`'s fields stay private to the module tree
(Rust privacy is module-scoped; descendants see an ancestor's private items,
siblings don't). The CLI's `live/` and `main.rs` split the same way
(`turn`/`events`/`paint`/`completion`; `endpoint`/`turn`/`repl_loop`/`*_cmd`).
Public APIs are preserved via re-exports at the old paths; tests move beside
the code they exercise with shared `cfg(test)` `test_support` helpers.

**Goal-driven loops live in their own `harness-loop` crate** (2026-06-22)
A *loop* (distinct from a single agent turn) hands the agent a job, a gate that
decides when it's done, and a give-up rule, then drives DISCOVER → QUESTION →
PLAN → EXECUTE → VERIFY → ITERATE. Design choices:

- **The gate is the point.** [`Verify`] is either a **command** (shell exit 0 =
  pass — objective, the model can't talk past it) or a **rubric** (a *separate*
  strict checker turn via `Agent::complete` scores 1–10 against the criteria;
  passes only if every score clears the threshold). When a loop has no command,
  it falls back to the rubric but the CLI nudges toward a command. We deliberately
  recompute pass/fail from the scores rather than trusting the checker's own
  "pass" field, and fail *closed* on unparseable checker output (never a silent pass).
- **State that learns.** A [`LoopJournal`] records each pass (summary + verify
  outcome) and is fed back as a digest so the agent doesn't repeat a failed
  approach; it's persisted per-iteration under `loops/runs/<slug>.json` for resume.
- **Two stop conditions** beyond success: an iteration cap (default 8) and an
  optional cumulative token budget — so a loop can't run all night for nothing.
- **Reuse, not a parallel stack.** The runner drives the existing `Agent`
  (tools + `ask_user_question` already work for the QUESTION phase) and forwards
  `AgentEvent`s wrapped in `LoopEvent`, so the CLI renders a loop identically to a
  normal turn (shared `render::TurnRenderer`). Loops are shareable TOML in
  `harness-loop`'s `LoopStore`, mirroring the theme store; built-ins ship with the
  `default` "make the checks green" loop this repo runs on itself.
- **Scope:** core engine + CLI now (`oxen-harness loop …` and in-REPL `/loop …`);
  Tauri UI is a follow-up.

## UX & Scope

**CLI first, Tauri later; stream from day one** (2026-06-21)
Ship a `claude`-style interactive REPL with live SSE token streaming first; add the cross-platform Tauri v2 desktop app once the core loop is stable. Sessions are scoped to a single working directory. Shell commands run in a sandboxed working directory where possible, but the model decides. File edits are allowed by default. Cross-platform support is a constraint from day one.

**Oregon-Trail-themed CLI, hand-rolled styling** (2026-06-21)
The REPL's structure follows modern coding CLIs (welcome panel, in-place status
spinner, transparent tool lines) and its voice is the 1980s Oregon Trail game —
a natural fit since *oxen* pull the trail's wagons and Oxen.ai powers this one.
All flavor + rendering lives in `harness-cli/src/theme.rs`. Styling is hand-rolled
(24-bit ANSI, a tiny block-letter "figlet", a time-seeded xorshift for phrase
picks, a background-thread spinner) rather than pulling `owo-colors`/`ratatui`/
`indicatif` — it keeps deps minimal and the build fast, and the surface is small.
Color auto-disables for non-TTY / `NO_COLOR` / `TERM=dumb` so piped output is clean.

## Tooling

**Single Cargo workspace, focused crates** (2026-06-21)
`harness-core` (base types) / `harness-llm` / `harness-tools` / `harness-store` /
`harness-local` (local models) / `harness-theme` / `harness-agent` (orchestration
loop) / `harness-loop` (goal-driven self-verifying loops, atop `harness-agent`) /
`harness-cli`. Tests use `mockito` to fake HTTP endpoints (deterministic, offline).
`cargo nextest` is the preferred test runner.

**Orchestration lives in `harness-agent`, not `harness-core`** (2026-06-21)
The loop depends on the llm/tools/store crates, which all depend on `harness-core`
for shared types. Putting the loop in `core` would create a dependency cycle, so a
dedicated `harness-agent` crate sits above them. `harness-core` stays a leaf of
shared domain types.

**`HistoryStore` is `Send + Sync`** (2026-06-21)
The SQLite connection is wrapped in a `Mutex` so the store can be shared via `Arc`
across threads (the agent loop today, the Tauri app later).

**Subagents are one fan-out level deep** (2026-07-08) — *superseded 2026-09-13
by "Depth two, and one wallet for every agent of a turn" below.*
`spawn_agents` lets the model run 2-6 parallel subagents, but a subagent can
never spawn its own fleet: the `FleetSpawner` snapshots the tool registry
*before* the fleet tool registers, and `Agent::side_agent` strips it again.
Recursion would turn one prompt into an unbounded tree of model calls — a cost
and debugging hazard with no compelling use we could name. Revisit only with a
depth budget and per-tree token accounting.

**Fleet transcripts are ephemeral; the display is the record** (2026-07-08) —
*superseded 2026-09-13 by "A lane is a session under its parent" below.*
Subagents run on in-memory stores: you watch their lanes live (TUI focus keys,
desktop panel) and only their *results* land in the session — as labeled tool
output or the injected review exchange. Persisting every subagent transcript
would bloat history.sqlite with reasoning nobody re-reads and clutter the
sidebar with sessions that aren't conversations. If post-hoc inspection is ever
needed, the seam is a `kind` column on sessions, not a behavior change.

**A stopped lane is a partial result, not a lost one** (2026-09-13)
Fleets carry two clocks (`FleetLimits`: a per-lane time limit and a
whole-fleet deadline) because a wedged lane otherwise held the parent turn
open indefinitely. When either fires, the lane is stopped cooperatively and
whatever it streamed is kept, marked with a `LaneStop` the combined document
prints beside it; only a lane that ignores its stop for a grace period is
abandoned. Best-so-far over error: every RLM-style harness we surveyed
converged here, and an error would hand the model nothing for the spend.
The fleet stops on a child of the caller's token so a deadline never cancels
the review or turn around it.

*Amended 2026-12-23: a lane's clock counts quiet time.* The lane limit was
there for a stalled stream or a hung tool, and it counted ten minutes in
total. A stream that goes silent now gives up on its own, which left the limit
mostly stopping lanes that were still working. It is now twelve quiet minutes,
and they start over with every event the lane emits: text, thinking, and tool
calls from the model, output from a running tool, a tool finishing. A retry
after a failed model call is the exception. Twelve is there because the client
waits ten for a stream's first byte before it sends the request again, and a
lane stopped at ten never reached that resend. The clock holds while a lane
waits on agents of its own, since each of those has a clock. A working lane
still ends at its round cap, its token allowance, the calls the turn's agents
share, or the fleet deadline.

**What a fleet hands the parent is capped; the rest is one retrieve away**
(2026-09-13)
`spawn_agents` used to paste six whole replies into one tool message while
the same fleet run in the background was clipped at 48k by the aside
delivery. Now every path through the parent's context is bounded the same
way (12k per lane or its share of 48k), and the cut part goes to the
registry's overflow store under a `<<ccr:HASH>>` marker — the same store
truncated shell output and compression already use, so `retrieve_original`
is the one recovery tool. The review pipeline keeps the uncapped form: its
fan-out output feeds a fresh side agent, not the parent.

**Fleets are named on the wire** (2026-09-13)
A `wait: false` fleet can overlap a later one in the same session, so every
`fleet.*` event and `FleetSink` call carries a fleet id, hosts key lanes and
stop buttons by it, and a fleet can be stopped on its own
(`POST /v1/sessions/{id}/fleets/{fleet}/cancel`) without ending the turn. A
session holds at most three fleets in flight.

**A lane is a session under its parent** (2026-09-13)
Subagent transcripts persist after all — as sessions whose `parent_session`
names the chat that spawned them, kept out of every chat listing and deleted
with the parent. The July worry (history bloat, sidebar clutter) is answered
by the column, not by discarding the record: a persisted lane can be read
back (`read_agent`), resumed with its whole context (`send_to_agent`), and
listed in a hub, none of which an in-memory lane could offer, and all of
which every surveyed harness had converged on. Review side agents stay in
memory: nobody resumes a verifier.

**A lane's result is typed, and short by construction** (2026-09-13)
The parent reads a `SubagentResult` — status, failure kind, the reply's head,
handles for the rest — not prose. A failure is a kind the model can act on
(auth needs the user, a rate limit a retry, a context overflow a smaller
task); commands the lane's gate refused come back as a list, found in the
lane's transcript by one shared denial constant. An optional `output_schema`
asks for a JSON object with given keys and re-asks up to twice; after that
the prose stands rather than failing the lane.

**Depth two, and one wallet for every agent of a turn** (2026-09-13)
A lane may spawn one level down (`max_depth` 2) because a depth cap alone
does not bound cost: every lane of a root turn spends from a `TreeBudget`
of tokens, model calls, and spawns, shared through the config, reset at the
root turn, charged by lanes only (the root's spend is the session budget's).
Exhaustion returns best-so-far — the lane stops with what it has, reported
partial — never an error. There is no tree-wide concurrency semaphore: a
lane holding a slot while it waits for its children would deadlock the
tree; `max_spawns` bounds it instead. Depth three was declined: the RLM
paper's results are all depth one, and deeper mostly buys cost variance.

**Big tool results are parked, not pasted** (2026-09-13)
A tool result over `tool_result_cap` (30k chars) lands in the overflow store
and the model sees its head and a handle. This is the recursive-language-
model move: the context stays for decisions, and the parked thing is read
through `retrieve_original` as a slice, a grep, or chunks handed to agents.
The cap is deliberately high — a whole file or build log still reads inline;
only listings and dumps park — because the RLM follow-ups measured a
regression when short tasks were forced through the recursive shape.

**Fan-out over items is a program, not a request** (2026-09-13)
`map_agents` makes exactly one lane per item from a template, so coverage
is guaranteed by construction and a failed item is a typed row rather than
a missing one; rows are memoized so a stopped run re-issued only runs what
is left. The declarative tool shipped first; a script sandbox (loops,
conditionals) waits until a real workload shows the declarative form is not
enough, since it would be a week of work and a permanent attack surface.

**Forks are for decisions, fresh lanes for reading** (2026-09-13)
`fork: true` starts a lane from a copy of the parent's conversation; the
agent publishes the snapshot only when a `spawn_agents` call actually asks
for a fork (one clone per such call, never per tool wave). It exists for
work that depends on what has been read and decided — "try the other
approach" — and is documented as the wrong tool for reading, where a fresh
lane with handles is cheaper. A fork's tools are the lane set, so it does
not share the parent's prompt cache; the value is the inherited decisions.

**Usage is a timestamped call ledger; spend is a catalog-rate estimate** (2026-07-11)
Usage is captured inside `Agent`, immediately after a model call has a settled
provider count (or the calibrated fallback). This is the only layer that sees
every request: ordinary turns, repeated tool-loop prompts, detached review/fleet
agents, and one-shot completions. Detached transcripts stay ephemeral, but they
inherit the parent history store as a separate aggregate-usage destination.

`harness-store` persists one `usage_events` row per call with model, endpoint
source, input/output tokens, and timestamp. Append-only events make lifetime,
per-model, and local-calendar daily aggregation exact without reconstructing
dates from chat messages. Dollar values are not persisted as fact: model
catalog rates can change. Both front ends price any recorded model that appears
with token rates in the *configured endpoint's* catalog, so a self-hosted
Oxen-compatible endpoint can advertise its own prices. Models absent from that
catalog remain `—` rather than being silently called free.

**One process-wide `FleetHub` coordinates the CLI's fleet display** (2026-07-08)
The `spawn_agents` sink and the live composer must agree on who paints the
lanes (a background painter fights raw-mode composers for the cursor). Rather
than threading a handle through six call sites, `FleetHub::global()` is a
singleton slot: the sink publishes state, `set_live` says who owns the
terminal, and whichever display is active reads it. A global is defensible
here because the terminal itself is a process-wide singleton; the review
pipeline still uses a local hub since it owns both state and painter.

**The review pipeline runs on isolated side agents** (2026-07-08)
Each `/code-review` step gets a fresh `side_agent` (fleet lanes too): the
verifier must judge the finders' candidates against the *code*, not be
anchored by the finders' reasoning, and a review must never pollute the
session's context window. Step outputs thread through `{{previous}}` only.
All side agents resolve the configured `smol` role before construction, so
review passes and fleet lanes share the same explicit cost-routing policy.

**Durable history is unbounded; active memory is not** (2026-07-12)
The SQLite transcript remains verbatim and authoritative, while active agent
context has a resident ceiling and saves compacted context checkpoints. Cold
resume loads the checkpoint plus newer rows rather than materializing every
historical JSON value. Attachments, event payloads, desktop threads, inactive
sessions, and streaming channels have independent bounds because they serve
different model and UX constraints.

**Large producers are drained through bounded projections** (2026-07-12)
Child stdout/stderr and HTTP bodies are consumed incrementally while retaining
only a useful head and tail; process readers drain concurrently to avoid pipe
deadlocks. Durable history remains the source of truth, while transient UI
events carry capped display copies. Compression originals use workspace disk
storage with only a bounded CCR index in memory.

**The data grid pages datasets server-side; the webview never holds the file** (2026-07-16; removed 2026-07-26 — the grid didn't pull its weight against the Polars dependency it dragged into the app build, so data files now open in the plain code editor)
`dataset_query` windows CSV/TSV/JSONL/Parquet through Polars' lazy engine
(slice/sort/filter pushdown, ≤128 MB files cached as DataFrames keyed by
mtime, bigger ones re-scanned per request), so grid latency is independent of
file size. Polars lives only in the app's Cargo project, keeping the core
workspace's verification loop fast. Cell edits are format-aware: CSV/JSONL
splice exactly one record (every other byte preserved, so diffs stay
reviewable — the csv crate's CRLF positions needed one-byte normalization);
Parquet has no record to splice, so it rewrites the file behind a size cap and
turns read-only past it. Rows are addressed by a physical row-index column
injected before filter/sort, so edits land on the right record whatever the
view order.

**Prompt caching anchors the transcript tip, never the system message** (2026-07-17)
Outbound requests to Anthropic-family models (`PromptCacheMode::Auto`, the
default) carry `cache_control: {type: ephemeral}` breakpoints on the last two
content-bearing user/assistant messages. Placement was verified empirically
against hub.oxen.ai: a breakpoint caches the whole prefix — system prompt and
tool definitions included — so markers belong at the tip; a parts-form
`system` message is rejected by the proxy ("use the top-level 'system'
parameter"); a marker on a `tool` message is accepted but produces no caching;
and a content-less assistant tool-call message has nowhere to carry one. The
measured effect: a ~4.3K-token prompt bills 4,346 input tokens unanchored vs
3 anchored (~99.5% cheaper), and the harness's own two-turn probe
(`cargo test -p harness-agent --test live_cache_probe -- --ignored`) bills 3
prompt tokens per call on a ~1.1K-token context. Markers are applied to the
serialized JSON body (`ChatRequest::to_body`), keeping the typed message
structs provider-neutral, and non-Anthropic models send byte-identical plain
requests.

**Calibration ignores usage reports that exclude cached tokens** (2026-07-17)
The Oxen proxy reports Anthropic-style `prompt_tokens` that *exclude* cached
tokens and strips the cache-detail fields (a fully-cached 4K prompt reports
`prompt_tokens: 3`). Calibrating the client-side estimate on such a report
would collapse the budget estimate and disable compaction, so
`account_for_usage` recalibrates only when the reported full prompt
(prompt + cached + cache-write) is at least half the estimate. A side effect
worth knowing: `tokens_used` and the `usage_events` ledger now track *billed*
tokens on cache-hitting sessions, which keeps catalog-rate cost estimates
truthful on this endpoint.

**Cost observability is per-call attribution plus a request log** (2026-07-17)
`usage_events` (M8) gained session, call kind (turn/summary/oneshot),
cached/cache-write token splits, latency, and retry count — every model call
is attributable without new tables. A best-effort `~/.oxen-harness/requests.jsonl`
(same shape as `errors.jsonl`) records each call's estimated prompt size,
prefix classification against the previous request (`first`/`append_only`/
`diverged` + first changed index, via per-message fingerprints), tool-hash
changes, latency, retries, and reported usage — so a cache miss is diagnosable
to the message that invalidated it. Compaction summaries route to
`limits.json`'s `summary_model` (default: session model) and are accounted
under their own kind. A successful fallback records the model that actually
answered in both the usage ledger and request log, rather than attributing its
tokens and price to the failed session model.

**Runaway spend is stopped by a loop guard and a session token budget** (2026-07-17)
Consecutive identical (tool, arguments, result) triples — zero new information
per full-context round — get one corrective nudge at 3 and end the turn with an
explanation at 6; polling with changing output never trips it. A session-level
token ceiling (`limits.json` → `max_session_tokens`, off by default) refuses a
model call whose prompt would cross the cap, logs a warning at 80%, and ends
with a normal assistant message explaining the stop — state preserved, no new
event variants (the CLI's exhaustive `AgentEvent` matches stay untouched).

**Context windows come from the catalog; the name table is a fallback** (2026-07-18)
The Oxen models API now describes each model's `context_length` and
`max_output_tokens` (fields present but still null for most entries as the
rollout lands). `harness_local::limits` caches them per model id in
`~/.oxen-harness/model-limits.json`, refreshed as a side effect of *every*
hosted-catalog fetch (`fetch_oxen_models`: model search, pricing warm-ups,
usage reports, the TokenMeter's cost lookup) so no session-start network
round-trip is needed — and null-reporting rows are skipped, never erased, so
a partial rollout can't wipe known-good values. Both hosts resolve the window
as: explicit override (a local `llama-server`'s real size) → cached catalog
value → the name-derived table in `harness_agent::budget` (now documented as
the fallback of last resort). Live model switches (`set_model`,
`use_local_model`, the CLI `/model` picker) re-resolve both values.
`max_output_tokens` clamps the per-request `max_tokens`
(`AgentConfig::effective_response_reserve`) so the harness never asks a model
for more output than it can produce; the Cloud Models settings page shows a
`1.0M ctx · 64.0k out` badge per catalog hit.

**The new backend reports inclusive prompt counts; calibration handles both styles** (2026-07-18)
Verified against the localhost:3001 deployment (the upcoming backend): the
catalog populates `context_length`/`max_output_tokens` for 108 of 257 models
(e.g. claude-opus-4-8 → 1M ctx / 128K out), and chat usage switches to
OpenAI-style reporting — `prompt_tokens` is the *full* prompt with
`prompt_tokens_details.cached_tokens` as the cached subset — where the current
hub reports the Anthropic-style *uncached remainder* with cache fields
stripped. `budget::reported_full_prompt` reconciles the two (cache detail that
fits inside the count means inclusive; larger means exclusive-sum), so the
token-ratio calibration neither doubles on the new backend nor collapses on
the old one. Both live probes (`live_limits_probe`, `live_cache_probe`) take
`OXEN_BASE_URL` so future deployments are verifiable the same way. Observed
and worth tracking upstream: the new backend's usage `cost` field bills cached
prompt tokens at the full input rate (identical cost with 0 vs 4,343 cached).

**Read-before-edit is enforced, and outlines are only safe because of it** (2026-07-24)
Two changes from the oh-my-pi/pi parity pass are load-bearing together. Edits
now require that the model has read the file this session and that the file
still matches what it read; separately, a whole-file read of a large source
file returns a tree-sitter outline with function bodies elided. The second
trades tokens for the risk of editing code nobody looked at — exactly the
failure the first one closes — so `FileState` records which line *ranges*
reached the model, and an edit landing inside an elided body is refused with
the range to re-read. Shipping the outline without the range tracking would
have been a net regression, however good the token numbers looked.

**Fleet isolation is opt-in per call, and declines rather than pretending**
(2026-07-24) `spawn_agents` gained `isolate_edits`, which cuts a detached git
worktree per lane. It is not the default: most fleets read, and worktrees cost
a checkout each. When the project isn't a git repository the fleet still runs,
shared, with a NOTE saying so — silently sharing a workspace after isolation
was requested is worse than declining, because the model would report clean
parallel edits that actually collided. A selected repository subdirectory
remains the lane's workspace boundary; lane-local file state preserves the
parent's path-scoped conventions without inheriting its read licenses. Patches
use Git's binary format, and RAII owns every checkout so cancellation removes
lanes as reliably as normal completion.

**A model switch reuses the retry event rather than adding an event kind**
(2026-07-24) Fallback chains needed to tell the user "this call moved to
another model". A new `AgentEvent` variant would have rippled through
event.rs → host translate → harness-protocol → the CLI renderer → the desktop
TS types for what is, in the end, a retry with a different endpoint. The
payload gained an optional `switching_to` instead: serde-optional keeps the
wire backwards compatible, and both hosts render "N attempts spent, continuing
on X" rather than "attempt 5 of 4", which would read as a bug.

**Stream rules reuse the nudge channel rather than inventing one** (2026-07-24)
The harness already had three hard-coded correctives that arm a one-shot,
never-persisted message for the next request. User-defined stream rules are the
same shape with a different trigger, so they go through the same `TurnState`
slot instead of a parallel mechanism — which means one place decides how a
correction reaches the model, and the built-in nudges and user rules can't
drift apart. An interrupting rule additionally cancels the in-flight stream
through a child of the turn's token, so a rule abort and a user stop end the
same way, and the turn's own cancellation still reaches the request. The
partial reply is dropped but its tokens are still counted: the provider
generated them whether or not we keep them. While any interrupting rule is
eligible, presentation events are buffered until the round is accepted, so
CLI and desktop hosts never need a rewind event. Repeat eligibility is applied
when the watcher is built—before it can cancel a stream—and history is durable
per session. Non-interrupting matches still arm the shared one-shot nudge and
therefore always reach the following model round.

**Temporary shell state stays owned through background completion**
(2026-07-25) A foreground shell call that exceeds its wait budget becomes a
background task, but its directory/environment carrier remains owned until
that task settles. Cleanup follows the task's completion watch rather than the
tool future's lifetime, preventing normally completed timed-out commands from
leaving full environment snapshots—including credentials—in the temp
directory.

**The CLI and the desktop app release on independent tag lines**
(2026-07-26) Tags are `cli-vX.Y.Z` and `app-vX.Y.Z`, never a shared `vX.Y.Z`,
because the two are separate Cargo workspaces with separate cadences: a CLI
patch shouldn't wait on a four-platform Tauri build, and an app fix shouldn't
force a new CLI binary. Each line has one version source of truth — the root
`[workspace.package]` version for the CLI (every crate inherits it), and
`app/src-tauri/tauri.conf.json` for the app (it's what gets baked into the
bundles), with `scripts/bump-version.sh` mirroring the app version into
package.json and the bridge Cargo.toml so the three can't drift. The release
workflows refuse to build when the tag disagrees with the committed version,
so a stale tag can never ship a binary reporting the wrong `--version`.
Cut-release (the Actions-UI path) invokes the release workflows as reusable
workflows rather than relying on the tag push, because GITHUB_TOKEN pushes
deliberately don't trigger other workflows. CLI releases publish
automatically; app releases stop at a draft so installers get one human look
before going public. `bundle.active` flipped to true in tauri.conf.json —
it only affects explicit `tauri build` runs, and CI needs the bundles.

**The CLI opens the desktop app with plain argv, not a deep link**
(2026-07-26) `oxen-harness ui [dir]` hands the project directory to the app as
a positional argument. Cold start reads it from `std::env::args` and makes it
the active project before any state is built (no event, no race with the
webview); a launch while the app is already open is absorbed by
tauri-plugin-single-instance, which forwards argv + cwd to the running
instance — it focuses the window and emits `project://open`, and the frontend
enters the project. Deep links were rejected: macOS only registers URL
schemes for bundled apps (dev builds silently break), and the payload is one
path string. Finding the app is per-platform: `open -n -b ai.oxen.harness` on
macOS (works wherever the .app lives; `-n` because `open` won't deliver
--args to a running app), the `oxen-harness-app` binary from PATH on Linux,
the default per-user NSIS location on Windows, with `OXEN_HARNESS_APP`
overriding everything for dev builds. The bundle binary is renamed to
`oxen-harness-app` (`mainBinaryName`) because the Linux packages would
otherwise install a second `oxen-harness` over the CLI's name on PATH.

## Subagent execution and recovery (2026-09-13)

A lane owns a lifecycle guard that persists its result and workspace artifact
before publishing completion, and releases its live registration on every exit.
Tool-less leaves use the same execution path so cancellation and request
admission have one implementation. Requested isolation fails closed.

An isolated lane stores a patch against an immutable baseline pinned under
`refs/oxen-harness/lanes/<session-id>`. Follow-ups restore that baseline and patch;
Git commits inside a lane cannot erase its deliverable. Baseline refs remain
available for recovery even after a lane checkout is removed. Removing session
history does not currently prune these refs.

Hosts and nested spawners register agent tools through one helper and snapshot
the enabled family after preferences. Re-rooting preserves that capability set.
Map caching requires an explicit run ID and includes source content, rendered
index, effective model, leaf mode, session, and schema in its key.

The CLI uses a chooser plus stable IDs, numbered live rows, and a visible
message target. The desktop has one Agents panel with persistent results and
acknowledged controls. Patch application requires the exact artifact reviewed
by the user and lets Git reject conflicts atomically.

## Desktop styling (2026-09-18)

**Sizes come from token scales, enforced by a ratchet** (2026-09-18)
`app/src/styles/tokens.css` owns every size the desktop app uses: the 4pt
space scale, the type scale, radii, the control-height family, and the chat
column (`--chat-column` + `--chat-gutter`, so the thread, the panels stacked
above the composer, and the composer share one edge). Feature CSS references
the tokens and never writes a pixel size on a property that has a scale
(`font-size`, `line-height`, `gap`, `padding*`, `margin*`, `border-radius`).

*Why a ratchet:* ~300 literal sizes predate the rule, and rewriting them blind
risks visual regressions. `styles/tokens.test.ts` counts the literals per
stylesheet against a checked-in baseline: a file may only go down, a new file
starts at zero, and the test fails with the offending declarations. The chat
column width is banned outright. Migrate a file, lower its number — the
remaining work is listed in `04-backlog.md`.

## Media provenance (2026-09-18)

**Every generation records where it came from, in the manifest row itself.**
`refs` only ever held the content-addressed copies under `generations/refs/`,
which loses what the file was: a `MediaSource` per reference now keeps the
origin (`attachment` from the chat, an earlier `generation` named by id, or a
project `file`), the chip label the request used, the original path, the kind,
and the full SHA-256. The row also keeps `agent_prompt` (what the agent wrote,
when rewriting `[Image #N]` labels changed what the hub got) and `provider`,
the hub's completed record verbatim. `refs` stays for readers that only need
paths; rows written before this read back with empty provenance.

*Why:* a generated asset is user state that outlives the chat. Tracing it to
its inputs, the chat that asked, and the exact request the provider served has
to work from the project folder alone, without the harness's history database.
A generation used as a reference resolves to its library item even when it
reached the request through a chip (the user dragged it back into the chat), so
the trail links generations to generations, not to hashes. Lineage in the
other direction (what was made *from* an asset) is derived at read time from
the library, never stored, so it can't go stale.

**Tools are told who is asking.** (2026-09-19) Every tool call now
receives a `harness_tools::CallContext`: the session, the turn (the persisted
`seq` of the user message that started it, the same address the rewind API
uses), and the model's id for the call. The agent builds it in
`prepare_tool` and carries it with the prepared call through execution and
schema repair; `ToolRegistry::invoke`, `Tool::invoke`, and `TypedTool::run`
all take it, and `TypedTool::invoke(args)` stays as the call-from-nowhere
convenience for tests and hosts. Media rows record `turn_seq` and `call_id`
and take their `session` from the call, so a lane's generation names the
lane, not the root chat whose tools it shares.

*Why an explicit argument, not a task-local:* the context is part of a
tool's contract, and a library that other hosts build on should say so in
the signature. Everything a call may need later (a progress sink, a
cancellation token, the call's position in the reply) has a home in the same
struct, added with `..Default::default()` compatibility.

**The Gallery dock shows one thing at a time.** The grid, or one generation in
full with the header turned into back / prev / next. The old pane-below-the-grid
overlay couldn't give the frame room without hiding the metadata, and vice
versa; the single view gives the lineage trail and the raw row the space to be
read.

## Pluggable right-hand views: product direction (2026-09-18)

**One top tab owns the agent conversation and its right-hand context.** The
existing tabs above the agent are the only work-context tab strip. Selecting a
tab switches its conversation and current view/app/context together. The planned
view host replaces separate right-dock and nested Editor/Canvas tab strips with
navigation inside the selected context, such as a view picker, breadcrumbs, and
back/forward. Project documents can be shared across contexts; their active view
and selection belong to the top tab.

**Support bundled and installable views, starting with bundled views.** The
agent and visual modules read/write the same project files. First migrate the
existing views behind a common contract, then expose that contract to packaged
views that users can install without rebuilding the app.

These are user-confirmed product requirements, not shipped behavior. API,
packaging, isolation, migration, and verification proposals are in
[`plans/workbench-views.md`](plans/workbench-views.md).


## Workbench implementation — 2026-09-18

- A work context belongs to a conversation; only the top conversation tabs
  switch contexts. The right column owns a picker/history, never another tab strip.
- Bundled modules are discovered from `modules/*/index.tsx` and consume the
  public WorkbenchAPI. The Oxen workflow is also built independently as an
  installed package to exercise the boundary.
- Shared editable documents use revision compare-and-save, process-wide path
  locks and atomic replacement. A user draft cannot silently overwrite agent
  edits. Previous saved content is retained; unsaved drafts live for the app session.
- Graph execution uses a saved immutable snapshot, typed dependencies and
  sequential Oxen operations. Explicit Run is the billing boundary. Stop
  finishes the current paid operation before skipping later nodes. No automatic
  retry after failure/restart; jobs might have been billed.
- Installed JavaScript runs in a dedicated native webview. Package assets are
  copied after exact-hash review, with no install scripts. The only child-view
  invoke is an instance-bound capability bridge; main core permissions target
  the main webview specifically. An iframe in the privileged view is not a
  portable isolation boundary. Package rendering is native-desktop only;
  document/workflow APIs remain transport-independent.

- Bundled modules publish serializable descriptors (patterns, priority, optional
  document schema) to their session's host. Agent discovery/opening therefore
  works for contributor views without another Rust registration branch. Host
  descriptors for shipped views remain available to CLI/server clients without
  a renderer; installed packages are discovered from reviewed manifests.

## Live view authoring — 2026-09-18

- Development uses the installable-package boundary, not a privileged app-code
  loader. Agent-created UI therefore runs without rebuilding the desktop app and
  has the same filesystem/action grants as a released package.
- A conversation owns one authoring context. Source remains in the project;
  each successful refresh snapshots exact bytes. Invalid code keeps the previous
  structural revision, while changed permissions require a new explicit preview.
- Runtime diagnostics and registered browser tests are revision-scoped, bounded,
  and persisted as project reports. Structural validation cannot stand in for a
  real renderer. Tests execute only when requested.
- Retained drafts are isolated by package and conversation and preserve their
  original document revision. Hot reload must not turn a stale draft into an
  unconditional save.
- The portable browser SDK is a separate local package with no React dependency.
  HTML starters need no build tool; frameworks can watch their own output folder.
- Preview generations are distinct from content hashes: an explicit restart of
  unchanged code still revokes the old lease and requires a new native surface.
  Mounted packages serve a verified in-memory bundle; subsequent cache writes
  cannot alter the running revision. Rollback changes only the preview snapshot.
- Source-specific diagnostic reports survive restarts, but restoring state never
  executes package code. Browser test payloads preserve every result within a
  UTF-8 byte budget, and uncaught runtime errors fail the smoke check.

## Subagent budgets (2026-09-19)

**The tree budget counts what the provider bills, carved into a wallet per
lane** (2026-09-19)
A run of nineteen research agents emptied the 1.5M-token tree wallet in
fifty seconds and every lane came back as a stop notice. Four things were
wrong, and each is now a rule:

- *Bill, not traffic.* The wallet is charged uncached prompt + cache writes +
  completion (`budget::billable_tokens`), not prompt + completion. A lane
  re-sends its whole context every tool round; charging that made a lane's
  spend quadratic in rounds while the bill, with the prefix cached, grew
  linearly.
- *A wallet per lane.* A lane opens with an equal share of what its parent has
  left (the root pool at the top, the spawning lane's allowance below), funds
  its own fleet from that share, and folds its spend back into its parent
  when it closes. One greedy lane cannot starve its siblings, and admission
  refuses a fleet the remaining budget can't fund at `MIN_LANE_TOKENS` a lane
  — with the number — instead of starting lanes that stop after a call.
- *A stopped turn reports.* A lane stopped by any budget (tree, allowance, or
  round cap) gets exactly one more call with no tools and a reminder to write
  up; that reply is its result. A lane stopped before its first round has
  nothing to report and gets the notice alone. Round-cap stops are labeled
  as such (`LaneStop::Rounds`), not as a spent wallet.
- *Nobody learns of the budget by dying of it.* A lane is warned once at a
  fifth of its allowance left; the subagent prompt says the allowance exists;
  every `spawn_agents` result ends with what the turn's agents have spent and
  what remains to fund more from here.

*Amended 2026-12-01 — a lane answers to its own wallet.* The tree's token
ceiling also used to stop lanes, so siblings that each ran a call past
their allowance (the check precedes a call; the write-up is never refused)
crossed it together and stopped a slow lane at 77k of its own 250k (aether-av
fleet, 1.67M spent of 1.5M). A lane holding an allowance is now bounded by
that allowance alone; the ceiling still binds admission and wallet-less
callers. The trade: a turn can overrun the ceiling by at most one call plus
one write-up per lane, in exchange for every lane getting the share it was
promised.

Lanes also compress stale tool output (unless compression is explicitly off)
and compact past `LANE_RESIDENT_CHARS`, and a persisted lane records usage
under its own session (`HistoryStore::usage_for_tree` rolls a chat up), so
where a fleet's tokens went can be read back afterwards.

*Why not simply raise the limit:* the limit was never the problem; the unit
and the cliff were. A bigger wallet under the old rules bought a bigger
collapse.

**Concurrency is capped at the tree, and lanes recover from the provider**
(2026-09-19)
- *One cap the provider sees.* Per-fleet parallelism bounds one fleet; three
  fleets at two depths ran a dozen calls at once and drew 429s. A semaphore
  on the tree budget bounds lane model calls in flight across every fleet at
  every depth (`TreeLimits::max_parallel`, default 4, `max_tree_parallel` in
  `limits.json`). A lane holds its slot only around a model call, never
  across a tool call or a wait on its own fleet, so a parent can't starve
  its children.
- *Leaves don't take slices.* A tool-less leaf (`ask_model`, `map_agents`
  with `leaf`) makes one call: it spends against its parent's whole
  remaining allowance instead of carving it (`TreeBudget::open_as_leaf`).
  Three one-shot questions from a parent with 16k left each got 5k before.
- *A provider failure is retried once, from where the lane stopped.* A lane
  that fails on a rate limit or with its transient retries spent is resumed
  after a pause with a follow-up ("continue, don't start over"); its second
  attempt is what the parent sees. Failures a lane can't outrun — auth, a
  context that won't fit, a tool — are reported as they are, and the user
  takes over from the agent view: its composer follows up any finished
  lane, failed ones included.
- *Details that came out of the bug pass.* The call cap is taken in the
  one place every model call passes through (`stream_reply`, compaction
  summaries, one-shot completions), never in the loop above it, so no path
  holds two slots. A retry runs as its own fleet (`<id>-retry`): hosts key a
  fleet's lane list by id, and a second "started" under the first id would
  replace the lanes that finished. Per-fleet concurrency is clamped to the
  tree cap, so a lane past it queues at the fleet with its clock stopped,
  not at a call slot with its clock running. A resumed lane stopped on its
  first round still gets its report (it did its work last time). A review
  resets the tree wallet when it starts, since only a root turn did before
  and reviews run outside one.

**A fleet's lanes live in the thread, beside the call that started them**
(2026-09-22)
The desktop kept every lane of a chat in one strip pinned under the thread,
finished ones included, so a run's agents sat at the bottom of the chat
detached from the turn that spawned them. `fleet.started` now carries the
model's tool-call id, and the spawn card in the thread (`spawn_agents`,
`map_agents`, `send_to_agent`) renders its own lanes: live from the fleet
tied to it while it runs, and from the saved records its result names
("agent id: …") for good, so a resumed chat still shows each spawn's agents
where they happened, with the working count, shared spend, and stop-all in
a bar over its lanes while they run. The strip under the thread is kept
only for fleets no call started — a review's fan-out — so nothing shows
twice.

## Canvas shows project files (2026-09-22)

**`canvas` takes a `path` as well as `content`.** A page or document the
model wrote to the project used to have two bad ways to be seen: `open_file`,
which shows source (an HTML page as markup), or `canvas` with the whole body
resent, which doubles the output and hit the token cutoff on a real page.
Now `canvas {path}` reads the file through the workspace sandbox, infers the
format from the extension (title and id default from the file, so showing it
again updates the same panel), and the document carries `path` on the wire.
The desktop panel re-reads the file whenever the watcher reports it changed,
so later edits land without another call; hosts that can't watch still get
the content the tool read. The system prompt and both tool descriptions
steer an HTML page to this path; `open_file` stays what it was, source.

*Why not make `open_file` render HTML:* the editor is where a file is edited,
and a user opening a page from the tree usually wants the markup; the canvas
is the "show it to me" surface, and it already knew how to render html.

## Background results reach an idle chat (2026-09-23)

**A result that finishes after its turn ended runs a turn of its own, and
the client starts it.** `generate_video` (and `wait: false` fleets,
background shell tasks) tell the model the result "will be delivered to you
automatically", but the agent only drained finished work inside a running
turn — so a video that landed after the model said "I'll show it the moment
it lands" sat in the aside queue until the user spoke again. Now every push
to a session's aside queue, and every task that settles undelivered, emits
`turn.delivery_ready`; an idle client calls `deliver_pending` (Tauri
command, `POST …/turns/deliver`), which runs `Agent::deliver_pending` — the
normal turn loop, whose first drain puts the result in the transcript. The
desktop drives it through the same `driveTurn` as a prompt (a reply bubble,
no user bubble) and holds a delivery that lands mid-turn until the chat
settles.

*Why the client starts the turn, not the host:* the desktop tracks a turn's
running state from the promise of the call that started it; a turn the host
began on its own would stream into a chat that thinks it is idle. The CLI
REPL still delivers at the next prompt.

## Work panel customization is a release flag (2026-09-28)

**Keep built-in file viewing, but default customization off until hardened.**
`SessionService` captures `OXEN_WORKBENCH_CUSTOMIZATION` at startup (`1` or `true`
enables it), and the desktop loads that same flag before the registry and store.
The picker, welcome cards, View Studio, installed package discovery/mounting and
agent authoring all follow this switch. Native/host authoring requests also
check it, so hiding the UI does not leave a working authoring endpoint behind.
Built-in viewers, file resolution and workflow documents remain available.

A startup environment flag avoids a second frontend/backend configuration that
can disagree, and allows hardening without recompilation. This is a release
scope switch, not a security boundary against the agent's normal filesystem or
shell tools. Existing source files, installed packages and saved history are
preserved; disabled history targets get a safe display fallback.

## Work panel visibility follows explicit opens (2026-09-29)

**A conversation alone does not open the work panel.** Saved work contexts keep
file/view history, while `rightTab` starts empty on each app run and records
explicit opens from the user or agent. The dock only reserves space for a
requested target in the active conversation. Passive filesystem events and
preview status hydration do not reveal it. A background request remains in its
own conversation. This avoids a second visibility map alongside navigation.

View registration belongs to the app lifecycle, independently of the panel's
mount lifecycle, so the agent can discover modules while the panel is hidden.

## A parked turn must survive the client that asked (2026-09-29)

**Host round-trips are replayable state, not fire-and-forget events.** A turn
blocked on the user (`ask_user_question`, a permission approval) emits its
request once; a client that arrives later — a reloaded webview, a fresh HTTP
subscriber — used to see a chat that looked idle with a blank model while the
backend waited forever. The `PendingMap` now records each parked request under
its session, `SessionView.pending` replays them on resume, and the desktop
re-raises them exactly as the live event would. The same map lets a stop unpark
the tool (dropping the channels reads as "no answer"), and the turn's end drops
whatever is left.

The alternative — making the client re-request questions, or timing questions
out — either adds a second delivery path or answers on the user's behalf.
Replaying the one request the turn is actually waiting on keeps a single
source of truth (the parked oneshot) and lets the user answer late.

Two corollaries: a client that *rejoins* a running turn holds no promise for
it, so it settles from the stream's `turn.completed`/`turn.failed` (or the
thread snapshot's running set when it missed those too); and a cold resume of
a transcript that ends on unanswered tool calls settles them with persisted
synthetic results, because the provider rejects a `tool_use` without a
`tool_result` and the model must know the call did nothing.

## `--yolo` is a session switch, not a saved one (2026-09-30)

**A CLI flag that turns the permission gate off must not outlive the run.**
`--yolo` starts the session in `bypass` mode through
`PermissionGate::set_session_mode`, which changes the shared in-memory policy
(so the resume factory, the fleet spawner, and every subagent gate follow) and
never writes `permissions.json`. `/permissions bypass` remains the persisting
form. The distinction matters because the flag's main use is an unattended
`-p` run in a script: that script should not quietly flip the default for the
person's next interactive session.

The boot notice is unconditional and loud (red, under the banner; on stderr
for `-p` so stdout stays the model's answer), and the meter reads `bypass` for
the whole run. Circuit breakers fire in every mode, `--yolo` included.

## The desktop permission picker is `--yolo` per chat (2026-10-01)

**The composer's permission picker switches one chat's live gate and saves
nothing.** It sits beside the model picker (replacing the Review dropdown;
code review is still `/code-review`), shows the mode the chat is running under,
and calls `SessionService::set_session_permission_mode`, which reaches the
session's gate through its workbench rather than its agent. Three consequences
follow from that:

- **It works mid-turn.** The gate reads the mode per tool call and a turn holds
  the agent lock, not the gate, so a run that keeps asking can be let loose (or
  reined in) without stopping it. Subagent lanes share the policy and follow.
- ~~It is per chat and unsaved~~ — **superseded 2026-10-13: a pick is
  remembered.** Greg wants his permission preference kept, so the picker
  switches the chat *and* saves the global default (the one Settings →
  Permissions edits and the CLI's `/permissions` already saved). `--yolo` and
  the approval card's "allow everything" stay session-only: those are
  one-run escapes, the picker is a preference.
- **`SessionInfo.permission_mode` is the readout**, so the picker also follows
  "Dangerously allow everything" on an approval card and a rejoined running
  turn. Bypass renders in the danger color; circuit breakers still fire.

## `bypass` is shown as "yolo" (2026-10-13)

**People see `yolo`; files and the wire keep `bypass`.**
`PermissionMode::display_name` renders it (CLI meter, `/permissions`, desktop
picker and Settings), described as "bypasses every prompt". The saved id stays
`bypass` so existing `permissions.json` files and clients keep working, and
`yolo` parses as an alias.

## The study game: keeping the developer in the loop (2026-09-30)

**The Trail of Understanding is a second cabinet on the Oxen Trail's bones, not
a reskin of it.** The trail game stays as it was; the shared screen pieces
(readout line, cards, landmark strip, seeded top-5) moved to
`games/terminal.tsx` and both cabinets import them.

**The model never explores the workspace; the host hands it a slab of source.**
A batch is one tool-less completion over ~14k characters the host gathered (a
territory's files, the git diff, or the files the session's agent touched). A
tool-using agent would ground questions no better and would turn "a few
seconds" into a multi-round loop per batch. Hints are read back from the real
file by line, so they can't be invented — except for diff material, whose
line numbers aren't file lines, so those questions quote the diff instead.

**The game must not wait on the chat.** It exists to be played *while* a turn
runs, and a running turn holds its session's agent lock. So study calls use
`Agent::detached`: a tool-less agent built from the client alone, billed to
the session's ledger under call kind `study`. That is the "separate bucket":
the chat's cost stays honest, and the spend is still tellable apart.

**Answers stay on the server.** A `StudyQuestion` never carries its answer;
the client submits and reads a grade. Choice questions are graded locally,
free text by the model with partial credit. Options are shuffled at parse
time (keyed on the prompt, so a cached question keeps its layout) because a
live run showed the model writing the correct option first every time.

**Mastery is derived, not stored.** `progress.json` is only the attempt log
per territory; mastery is replayed from it at read time with a two-week
half-life. Changing the formula needs no migration, and "fading" is just the
gap between a territory's peak and its value now. Understanding is the mean
across *all* territories, unexplored ones at zero, so it reads as coverage as
much as depth.

**Progress is personal.** It lives in `~/.oxen-harness/study/<project-key>/`,
never in the repository: what one developer understands is not project state.

**The agent reads the profile through a tool, not the prompt.** The
`understanding` tool costs nothing until the model asks, and a prompt section
would go stale within a turn of play.

**Games stay pure; the backend is a queue.** A cabinet can't call ipc, so it
appends to `state.requests` the way it appends sound cues, and the wrapper
performs them through an injected host and calls `deliver`. A reply whose id
the state isn't waiting on is dropped, which is what makes backing out of a
run mid-request safe.

**A `study` model role, falling back to `smol`.** Question writing is the
same kind of cheap side work as fleet lanes, so an install that already set
`smol` gets a sensible study model for free; Settings → Cloud models now
assigns all three roles (previously CLI-only).

**Study files are rewritten under one lock, never across a model call.** The
game overlaps its own requests (a prefetch while an answer is graded), and
both files are saved whole. A batch plans under the lock, calls the model
without it, and re-reads before saving; an answer grades first, then records.

## Study game, second pass (2026-09-30)

**The checker is a second opinion, not a gate.** Fresh questions go through
one more completion that may reject them. If that call fails, can't be read,
or rejects the whole batch, the questions are kept: a broken checker must
not be able to stop the game, and the player's `F` flag is the backstop.

**Flagging voids, it doesn't just hide.** A flagged question stays in the
bank (so the writer is told not to produce it again) but every attempt at it
is removed from the progress log, since mastery is replayed from that log.

**Stakes are bonus-only.** Oxen are lost to wrong answers and pay a bonus at
the end; nothing ends a run early or takes points away. Punishing a wrong
answer in a learning tool trades honesty for score-keeping.

**Ride-along means the agent's edits.** Reading files the agent read teaches
the codebase; explaining the agent's diff is what lets you accept its work.
The edits come from the transcript's `edit_file`/`write_file` arguments, so
no git state or snapshot is needed.

**Columns are measured, not assumed.** Themes pick the readout font, and
their advance widths differ by half; text cabinets ask `textCols` how many
characters fit rather than hard-coding a count for the widest face.

**The game is a work view, and it holds the panel against the agent.** It
replaced a floating dock. Because the cabinet is played *while* the agent
works, the agent opening a file would otherwise swap the view and discard
the run, so a work context whose current view is `study` is treated like a
pinned one for agent opens (the chat notes what was held back). A user's own
open still navigates away — that is a choice, not an interruption.


## The reply cap follows the model, and an empty reply is an error (2026-09-30)

A session asked for an HTML page and got a blank reply: the `write_file`
call needed more than the fixed 4096-token `max_tokens`, the hub buffers a
tool call until it closes and so dropped the partial one, and it still
reported `finish_reason: "stop"`. The harness saw "a provider anomaly",
re-sent the identical request twice, and ended the turn on an empty message.

**The cap is derived, not fixed.** With no configured `response_reserve`, a
model whose `max_output_tokens` the catalog knows asks for up to 32k tokens
(clamped to that ceiling); an unknown model keeps 4096, which no endpoint
rejects. 32k rather than the model's full ceiling because the same number is
reserved out of the prompt budget, and a reply is one tool call's worth.

**Spending the whole cap is evidence of a cut-off, whatever the finish
reason says.** An empty round whose completion tokens reached the cap is
re-asked with a corrective (write the file in parts), not re-sampled as is.

**An empty turn fails.** Past the re-sample bound the turn returns
`AgentError::EmptyReply` naming the limit, and stores no blank assistant
message. A silent empty reply read as "done" in both front ends.

## A chat owns its model (2026-10-01)

Picking a model in one tab changed every other tab: the model lived only on
the in-memory agent, switching tabs evicts the idle agent, and the rebuild
used the global "last picked" model. The session row never learned of a
mid-chat switch, so the history list was wrong too.

**The session row is the model's home.** A switch writes `model`, `base_url`,
`mode` (`local`/`cloud`) and `context_window` to the row before swapping the
live agent, and a cold resume rebuilds from the row (`client_for_session`).
The CLI's `/model` writes the row too, so `--resume` comes back on it.

**A switch names its chat and touches nothing else.**
`set_session_model(session, model)` for cloud, `set_session_local_model` for
local — both in place, same conversation. The desktop passes the tab's
session id; `POST /v1/model` takes an optional `session`. Neither changes
what new chats start on: that is the Settings star (and a project's starting
model). A chat mid-turn refuses the switch instead of blocking until the
reply ends, and the picker shows the refusal as a notice in that chat.

**Opening a chat loads nothing; sending to it does.** A local-model chat
whose server isn't up is rebuilt *dormant*, and `ready_agent` starts the
server right before its next model call (also covering a server that
crashed). Everything that calls the model on a chat's agent goes through it:
a turn, a code review, a lane follow-up. One local model runs at a time:
replacing a server that is mid-reply in another chat is refused, not done —
and a new chat that wanted a different local model then starts on the cloud
model, leaving that server (and the local default) in place.

**The local server lives only while something needs it**: its model is the
new-chat default, or a chat held in memory (in view, or mid-turn) is recorded
on its model. `evict_idle` drops it otherwise — the weights are gigabytes,
and the chat reloads them on its next send. The cost is a reload after
tabbing away from a local chat and back.

**A model that can't be reached falls back, out loud.** An imported
transcript, a chat from a since-changed connection, or a local model since
deleted reopens on the default. Opening it rewrites nothing; the first turn
that runs emits a `model_unreachable` notice and updates the row, so the
history list and the picker agree. "Somewhere else" is judged by endpoint as
well as model id: the same id on a different connection is still a move.

**Compression mode is global and now behaves like it**: `ready_agent`
applies the saved mode at every turn, so a chat that was in memory when the
setting changed no longer keeps the old one.

`crates/harness-host/tests/service.rs` has an opt-in live test of the local
lifecycle (`OXEN_HARNESS_LIVE_LOCAL=<model id>`, `--run-ignored only`).

## A chat can run its model on a service tier (2026-10-12)

The Oxen models API prices some models on more than the default tier:
`pricing.token_cost_by_service_tier` (e.g. `gpt-6-1-sol` and `gpt-6-astra`
offer `ultrafast` at 6× the default rate), and chat completions take a
`service_tier` field. The harness follows the catalog: nothing about tiers
is hard-coded.

**The catalog is the source of truth.** Every catalog fetch records each
model's tier ids in the limits cache (`ModelLimits.service_tiers`) and
`OxenModelHit.service_tiers` carries each tier's rates. `SessionInfo`
reports `service_tiers` (what the chat's model offers) and `service_tier`
(what it runs on); the desktop's speed picker beside the model picker only
appears when the list is non-empty. The host refuses a tier the catalog
doesn't list for the model rather than letting it run, unpriced, as
something else (the hub itself 400s an unknown tier, and quietly ignores a
valid tier on a model that doesn't offer one).

**A tier is the chat's, and belongs to its model.** It is stored in
`session_state` (`SERVICE_TIER_STATE`, no migration; forks carry it), and a
resume re-applies it only if the model still offers it. Any model switch
clears it: the next model starts on its default, and switching back doesn't
resurrect a 6× price. Subagent lanes never inherit it (a fleet would
multiply an opt-in nobody made for it), and a fallback model is called
without it.

**Spend is ledgered under a billing key.** A tiered call's usage row records
`{model}@{tier}` (`harness_core::billing_key`), and every pricing catalog
carries a `{model}@{tier}` entry with the tier's rates — so the session
meter, Settings usage, and the CLI trailer price ultrafast calls correctly
without knowing tiers exist. Usage breakdowns show the tier as its own row.

Transports: Tauri `set_service_tier(session, tier)`, `POST /v1/service_tier
{session, tier?}`. The CLI has no tier switch yet.

## Local image generation runs on stable-diffusion.cpp behind an engine seam (2026-10-12)

**Runtime: stable-diffusion.cpp's `sd-server`, not mflux/diffusers/ComfyUI.**
It is a single prebuilt Metal binary (no Python — a hard preference), its
native API has async jobs with step progress and real cancel, it supports all
three shipped models (Iris-3B only runs on a Mac through it), and it manages
like `llama-server` does. The cost is speed: ~5 effective TFLOPS on an M4 Max,
probably ~2× slower than MLX. Accepted for now; the engine seam is where a
faster runtime goes.

**Two seams, not one.** `harness-media` sees only `LocalMedia` (models +
generate + cancel), installed once per process by the host because the GPU is
a machine-wide resource. Inside `harness-media-local`, runtimes implement
`MediaEngine` and catalog entries pick one by id, so a from-scratch engine or
a video engine never touches the tools, the gallery, or the manifest.

**Memory-mapped weights, always.** Measured on a loaded 36 GB laptop: resident
weights hit critical memory pressure at ~7.9 GB; `--mmap` held the footprint at
~0.7 GB at the same speed, because file-backed pages are evicted instead of
the user's apps being swapped. A load is refused under critical pressure.

**Only commercially licensed weights ship built in** (all Apache-2.0); others
can go in the user's `local-media-models.json` overlay. Weight files are
addressed by repo + path and shared between models, sized and sha256-checked.

**Never loaded at boot; never outlives the host.** The server starts on the
first local generation, unloads after 5 idle minutes, is in the pid registry
(`runtime/sd-server.pids`, reaped at boot), and a lifeline watcher stops it
within ~2 s of its host exiting — the service is a process-wide static that is
never dropped, so `kill_on_drop` alone leaked a server after every CLI run.

**Local is free and needs no key.** No spend prompt, no upload (references are
read from disk), no hub. With no API key an installed local model stands in
for a hosted default, with a note in the result.

## Local models are guarded by memory, not trusted to fit (2026-10-13)

A model that doesn't fit doesn't fail on a Mac — it swaps the user's apps out
and the machine stutters. So every local load is checked first and watched
while it runs (`harness_local::memory`), for chat and image models alike.

**Warn, don't refuse, a tight load.** A model bigger than what's free can
still run (idle apps page out); the user hears the cost in GB. Refusal is for
critical pressure or a model larger than ~85% of the machine.

**Stop the newest model, with a reason.** The watchdog's signals are critical
pressure, warn pressure while swap grows, large swap growth, or <5% kernel-free
(kept low: memory-mapped weights read as used). Swap caps are wider while a
model is loading (>6 GB under warn pressure, >12 GB overall) so macOS can do a
one-time eviction of idle browser tabs to fit a large model into unified memory,
then re-baseline and tighten (>2 GB under warn pressure, >6 GB overall) once
the server reports healthy so runaway runtime growth still trips quickly.
`OXEN_HARNESS_MEMORY_MAX_SWAP_GB` scales both the hard cap and the warn-pressure
cap (at half) across both phases. When it trips, the newest load is stopped
first and the others re-measure from there, so an image render that doesn't fit
beside a chat model loses, not the chat. The reason is recorded and published
*before* the signal.

**A dead local server fails the turn at once, with the reason** (Dec 2026).
When the guard stops a model mid-turn, its port refuses connections. Retrying
there only burns the backoff against a closed port and buries the cause under
"error sending request for url (…): Connection refused". So a connect failure
(`LlmError::is_connect_failure`) on a loopback endpoint
(`is_loopback_base_url`) skips the retry wait entirely and ends the turn with
`AgentError::LocalServerGone`, carrying the guard's stop reason when there was
one (supplied by the host through `AgentConfig::local_stop_reason` — a
newtype, since `AgentConfig` derives `Debug`). A remote endpoint that can't be
reached keeps the normal backoff: that is a network blip, not a dead server.

**Local chat models are text-only.** We never start llama-server with a vision
projector, so image parts are replaced by notes; otherwise one generated image
breaks every later request in the chat.

**No server outlives its host.** A shell lifeline polls host and server pids
and stops the server within ~2 s of the host exiting by any means.

## New chats start on the model last used (2026-10-13)

Amends "A chat owns its model": the default new chats start on was only the
Settings star, so every new chat (and every launch) reverted to it no matter
what the user had been chatting with.

**The last model used is the default.** Sending a message in a chat, or picking
a model in a chat's picker, makes that model what new chats start on — here
(`remember_last_model` in the host) and in `models.json` (`selected` for
cloud, `active_local` for local), so the next launch starts there too. A
chat's switch still moves no *other* chat. The Settings star now simply
shows the current default.

**A remembered local model is a name, not a load.** Launch restores
`active_local` (if still installed) as the default, but nothing starts: a new
chat on it is built dormant (`DORMANT_LOCAL_URL`, reporting the window it will
get) unless the server already serves that model, and `ready_agent` loads it
on the chat's first send. Picking a local model in the picker, and "Use model"
in Settings, are dormant too. One-shot side tasks the user starts (theme
generation, the study game) use `ready_default_client`, which does load.

## Every request says it is the harness, never "oxen" (2026-10-14)

So Oxen can track harness traffic, every outbound client comes from
`harness_http::client()`/`client_builder()` and sends
`User-Agent: ox-harness/<version> (<cli|desktop|server>; <os>; <arch>)`. Each
front end names itself once at boot (`harness_http::set_client_name`). This
replaces the ad-hoc agents (`harness-media/0.1`, `oxen-harness`,
`OxenHarness-WebFetch/…`) and the many bare `reqwest::Client::new()` calls
that sent none.

**The agent must not contain "oxen", in any case.** The hub's
`IsFromOxenCli` plug matches that substring on every `/api` route and then
treats the request as the Oxen CLI: different auth handling and a version gate
that answers 426 (this broke media result downloads once, and the old
`oxen-harness` agent on `/models` was already being read as the CLI). A test in
`harness-http` pins this. Rename the product token only to something that
still avoids the word.

## Self-update without the Tauri updater plugin (2026-10-20)

Both front ends update themselves from GitHub releases through one crate,
`harness-update`: newest published `cli-v*`/`app-v*` tag, compare with the
running version, download this platform's archive, check it against the
release's `SHA256SUMS`, swap it in place (CLI binary; macOS `.app` bundle),
restart. The launch check is cached for an hour (`update-check-*.json` in the
base dir) so GitHub's unauthenticated rate limit is never a concern.

**Why not `tauri-plugin-updater`:** it requires a minisign keypair whose
private half lives in CI secrets, and the repo has none (no Apple identity
either). It also reads one `latest.json` endpoint, while this repo publishes
CLI and app releases side by side, so "latest release" is ambiguous. HTTPS
to github.com plus the published checksum is the same trust the README's
install steps already ask for. Move to signed updates when signing secrets
exist.

**Scope:** in-place install on macOS (app) and macOS/Linux (CLI). Windows and
the Linux app bundles (deb/rpm/msi, owned by package managers) get a
"Download" link to the release page. A release without a checksum line for
the archive is refused, never installed unverified, which is why
`release-app.yml` now publishes `SHA256SUMS`. The updater first ships in
v0.0.9, so the first in-place app update is v0.0.9 → v0.0.10 (the CLI's
releases already carried checksums).


## Skills save as you type, as drafts until complete (2026-10-20)

**Decision:** creating a skill asks only for its name and where it's
available, and writes an empty `SKILL.md` straight away. From then on the
editor saves the description and instructions on every pause in typing
(600 ms), whenever focus leaves the fields, and when the editor closes.
Renaming or moving a skill is a separate action that moves the whole folder.

**Why:** the old editor wrote nothing until "Add skill", so leaving the page
lost the work. Autosave needs a file to save into from the first keystroke,
which is why naming comes first.

**Consequence:** a `SKILL.md` with no description or no instructions now
parses as a **draft** instead of being skipped. Drafts are listed (marked
"draft" in the desktop and CLI) but `SkillTool` never advertises them, so a
half-written skill can't misfire. `create_skill` and `rename_skill` refuse to
overwrite an existing skill. Saves run one at a time, in order, and rename
and delete wait in the same queue, so no save can land in a folder after it
has moved or been deleted.

## Skills share as claude.ai-shaped zips (2026-10-20)

**Decision:** export writes `<name>.zip` with one top-level `<name>/` folder
holding `SKILL.md` and its supporting files, which is the layout claude.ai's
"Upload skill" takes. Import takes that zip, a `.skill` package (a zip that
often has `SKILL.md` at its root), or a lone `SKILL.md`. Codex and Claude Code
keep skills as the same folder (`~/.codex/skills/<name>/`,
`.claude/skills/<name>/`), so one archive works with all of them and no
format is ours alone.

**Compatibility:** frontmatter written elsewhere uses YAML this harness didn't
read: quoted values, `>` block descriptions, and nested `metadata:` keys
(whose indented `name:` was misread). `skill::frontmatter` now reads
top-level keys and those scalars, and quotes on write when YAML needs it
(`description: "Use when: …"`). Saves keep the keys they don't interpret
(`license`, `allowed-tools`), so editing an imported skill doesn't strip
them. Checked against all 63 skills in `anthropics/skills` and
`openai/skills`: names and descriptions match PyYAML.

**Safety:** imports unpack into a hidden staging folder beside the skills and
move into place in one step. They refuse to overwrite an existing skill,
skip `..`/absolute paths and symlinks, and are capped at 50 MB and 2,000
files.

## Each project picks where its generations go on the hub (2026-10-25)

**Decision:** the hub repository a generation is written to (the queue's
`target_namespace`/`target_repo`) is chosen per project and switched in
place: `project.json` `media_repo`, set from Settings → Connection (a section
scoped to the open project), the Gallery's "Saving to" picker, or
`/repository` in either front end. The user-facing name is "repository",
not "media repo": it is meant to hold all of a project's assets, media
first. Resolution, most specific first:
project `media_repo` → project `remote_repo` → global `media.json`
`hub_repo` → the hub's own default (`<username>/playground`). The picker
names which one decided.

**Live, not per chat:** media contexts carry a `HubTarget` resolver that
re-reads the project on every enqueue and reference upload, so a switch
reaches chats that are already open. Budgets and default models still apply
from the next chat.

**What's on offer mirrors the hub's rules** (`MediaGeneration.authorize_destination`):
any name, existing or new (the hub creates it), in the key's own namespace
or an organization where the user is `admin`/`editor`
(`GET /users/{u}/orgs` `access_level`); otherwise only existing repositories
the user was added to (`GET /user/repos`), and only with repo `access_level`
`admin`/`editor` (`GET /repos/{ns}/{name}`). The hub has no "my namespaces"
call (`/api/namespaces` 404s on hub.oxen.ai), so the list is built from
those three. A choice is checked against the hub before it is saved, and the
refusal (read-only, or a new name outside a creatable namespace) is the
error the user sees.

**Release hardening (2026-10-25):** a picked repository that doesn't exist
yet is created by the uploader before the first reference goes up (the
hub's workbench upload needs an existing repo; only the queue creates one).
Names that are all dots are refused everywhere, since they land in URL
paths. The CLI resolves the hub endpoint (`endpoint::hub_base_url`)
independently of the chat model: a local-model chat still generates media
and picks repositories on Oxen.ai, never on its llama-server. Who-am-I is
`GET /api/authorize`; the hub has no `/users/me`.

## Tests never touch the developer's terminal or home (2026-10-25)

**Decision:** test code must not reach the real terminal or
`~/.oxen-harness`. Terminal mode changes go through the live layer's
`Sink` (a capture sink is a no-op), because a `tcsetattr` from a test binary
run as a background job stops it with SIGTTOU indefinitely (one sat for 26
days). Default cache paths are `None` under `cfg(test)`; a test that
exercises a cache passes its own path. Renderers take the terminal width as
a parameter instead of reading it.

**How to check:** run the suite under a throwaway `HOME` and list what
appears outside `.cargo`/`.rustup` (should be nothing), and run the CLI test
binary as a job-controlled background process under a pty (`script` +
`set -m`) — it must finish, not stop.

## A queued message goes at the turn's next step, in both front ends (2026-11-17)

**Context:** the desktop queue held a message until the whole turn ended —
minutes, on a long agentic run — while the TUI's Enter already steered into
the running turn. Claude Code folds a queued prompt in at the next tool-call
boundary; Codex does the same on Enter ("steer") and sends pending steers at
once when the turn is interrupted.

**Decision:** one mechanism, `Interjections`, for both. A message queued
mid-turn is handed to the running turn and delivered between model rounds;
`AgentEvent::Interjected` / `turn.interjected` marks the moment it reaches
the model, and until then a UI shows it as queued. "Send now" is a cancel:
a stopped turn ends cleanly and the host runs what was still queued as a
follow-up turn (TUI: a bare ⏎ on the empty composer; desktop: the queue's
**Send now** button, or Stop). A turn that *fails* drops what it had not
delivered — the client still holds it (no event arrived) and sends it
again, so nothing can be delivered twice. The host therefore keeps no
steering across turns.

**Limits:** the channel carries text, so a desktop prompt with attachments
(and anything queued behind it, to keep the typed order) still waits for the
turn's end. The TUI's Ctrl+Q queue is unchanged: it means "after this turn".

## Side work asks for low reasoning effort; the bill follows the hub (2026-11-30)

The hub now forwards `reasoning_effort`, reports cache writes, and names the
tier it billed. Three harness changes follow:

- **Reasoning effort per role** (`limits.json` → `reasoning_effort`):
  `summaries` and `side_tasks` default to `"low"`; `subagents` defaults to
  none, since a lane's reasoning is the work. `null` sends nothing. The turn
  loop sends no effort. The *live* compaction summary resends the turn's own
  effort, because a different thinking setting invalidates Anthropic's
  message cache, which is the call's whole point; only the from-scratch
  fallback summary asks for the summary effort. A model may refuse a level
  without naming the field (gpt-5.5-pro takes no `low`), so
  `OxenClient::stream_chat` resends a 400 (not a context overflow) once
  without the effort and flags the reply, which the agent records in
  `errors.jsonl`. The resend also leaves out any kept thinking, and it keeps
  the effort when the refusal is about the thinking alone (see "A reply keeps
  its thinking" below). A sweep of every chat model on the hub found that the
  only refusal of a level.
- **Cache writes bill at 1.25× input** (`ModelPricing::cost_of_call`), with
  the hub's clamp to the uncached tokens. One-hour writes (2×) aren't priced,
  because the harness never asks for that lifetime.
- **The served tier is the billed tier** (`harness_core::billed_tier`): the
  hub falls back to the default tier when a model lacks the one asked for,
  so the requested tier is ledgered only when the endpoint reports serving
  it (or reports nothing). Any other reported tier ledgers at the base
  rates, since pricing catalogs list only tiers a chat can ask for.

## Split GGUFs and streamed tables (2026-12-04)

- **A split model stays one store entry.** The first file is `{id}.gguf`
  and each further file `{id}.shard{n}.gguf_file` beside it, so every
  existing "is it installed / what is it called" path keeps keying on one
  id. The odd extension keeps a shard, which is not a model, out of the
  `.gguf` listings. `llama-server` gets the shards through `--shard`
  (alias `--ple`) because the store names don't follow llama.cpp's
  `-0000N-of-0000M` pattern, which it would otherwise find on its own.
- **Shards download first, the weights last.** `{id}.gguf` is what marks a
  model installed, so it appears only once everything it needs is on disk,
  and a download stopped between files resumes with the missing ones.
- **Streamed bytes are not resident bytes.** Qwen4's 11.5 GB n-gram table
  is read from disk on demand (`--lazy-mode auto`, llama.cpp's default), so
  the catalog records it as `streamed_bytes`. Memory fit and load planning
  leave it out, and disk accounting counts it. Never pass
  `-ot per_layer_token_embd=CPU` (Unsloth's README suggests it): it pins the
  whole table in RAM and swapped a 36 GB laptop in 15 s. Weights placed by
  hand without a sidecar get these facts from the catalog entry that owns
  their store id.

## One project repository setting (2026-12-04)

**Decision:** the two project repository settings — the project page's
"Repository" card (`remote_repo`) and Settings → Connection's "Project
repository" (`media_repo`, which used to win) — are one setting: `project.json`
`remote_repo`, the field name the CLI (`project set-repo`) and the agent's
system prompt already used. `media_repo` is dropped from the struct; old
project files that carry it are read as a fallback (the merged value), and it
is never written again. Resolution collapses to project `remote_repo` →
global `media.json` `hub_repo` → the hub's default; `DestinationSource` loses
its `ProjectRemote` variant, and the picker's "Saving to" names which of the
remaining two decided.

**Why one field, not two:** both were `namespace/name` on the hub, both meant
"where this project's assets live", and the old precedence made the
media-specific one silently win over the one the user set on the project
page — the exact confusion the release review flagged. The merged setting
keeps the richer write path: every editor (project page, Settings section,
Gallery, `/repository`, `project set-repo`) goes through
`media::choose_destination`, so a picked repository is hub-checked (or
created on first use) before it lands, and the project page's card now uses
the same checked path instead of writing the field raw.

## The price meter counts settled calls only (2026-12-05)

**Decision:** both chat meters (the CLI trailer and the desktop
`TokenMeter`) take their dollar figure from the usage ledger alone, which
holds settled calls with their cache-read and cache-write split. A call in
flight still adds its prompt to the token count the moment it is sent, but
not to the price. The desktop's `session_cost` fallback, which priced the
chat's own counters before the ledger read landed, is gone. And the chat
meter's ledger read (`session_tree_usage`) fails when the price catalog
can't be fetched, so the store keeps the last figure instead of blanking it.

**Why:** only the provider's reply says how much of a prompt was a cache
hit. The CLI priced the in-flight prompt at the full input rate, which on a
model with a cache discount overshoots badly: a 199k-token Gemini 4 Neon
request (98.8% cached at 5% of the input rate) showed +$0.60 at send and
settled at +$0.06, so the meter rose and fell on every call. A price that
only ever counts billed calls never goes down. The token count can still
move at send, because those tokens are certain.

## Compaction is priced by the rewrite, not by the tokens it frees (2026-12-11)

**Decision:** compaction is planned around the provider's prompt cache.

- A rewrite has to buy a margin: the distance from the recovery band (now
  70% of the budget, was 80%) to the budget. A prune runs only when there
  is that much stale tool output to stub. When there isn't, the oldest
  turns are summarized instead of stubbing the few results that are left.
- Over a target the provider doesn't enforce (the resident cap), a
  compaction that can't free the margin is skipped: the transcript grows
  past the target until enough stale output has built up, a turn boundary
  makes a summary possible, or the window forces the issue
  (`Pressure::Soft` / `Hard`).
- The background summary starts at 85% of the budget compaction works to
  (the resident cap for large-window models), not 85% of the window.
- A request sent after `AgentConfig::prompt_cache_ttl` of silence (5 min)
  is treated as a cold cache: a prepared summary is spliced in and stale
  tool output goes to the band before it is sent.
- A turn that ends with background work still running prepares that
  summary while the cache is warm, when the transcript is at least 25% of
  the budget. A wake-up inside the cache's lifetime leaves the
  conversation untouched.
- A scheduled check-in's reply tells the model how to wait for a change
  inside one command instead of polling on a timer.

**Why:** a $134 Gemini 4 Neon session (aether-av, Dec 7–11, 1,003 calls)
spent 71% of its bill on uncached input, against about $8 if every call had
paid only for its new tokens. Three causes, from `requests.jsonl`:

1. Any edit to a message already sent drops the provider's cache hit to the
   system prompt, wherever the edit is, so the next request is billed in
   full (~$0.60 at 200K tokens). Once old tool output was all stubbed, each
   round stubbed the one result that had just left the keep-recent window:
   46 rewrites that freed 7K tokens apiece ($21), during which the model
   could see only its last two tool results. The five summaries cost $0.65
   between them, because what they re-bill is small.
2. The summary never pre-warmed: the prefire line was 85% of the 1M window
   while compaction ran at the 250K resident cap.
3. 110 background wake-ups (`sleep 3000 && check`) each re-read 200K+ tokens
   30–60 minutes after the cache expired: $67, half the session.

**Trade-offs taken:** a soft target can now be overshot inside one long
turn (cached reads are 5% of the input rate; a rewrite per round is not).
A wake-up after a long wait starts from a summary plus the last three turns
rather than the verbatim conversation, the same shape compaction produces
at the cap, only earlier. Tool-call arguments (`write_file`/`edit_file`
bodies) are still never stubbed: a model shown elided arguments may start
writing them.

**Not done:** Gemini is cached implicitly by the provider and missed about
$16 of unchanged prefixes in that session with under five minutes idle;
explicit caching would be a hub change. A human who walks away with nothing
running in the background still returns to a cold, uncompacted context
(only stale tool output is pruned for free).

## A reply keeps its thinking, for the model that wrote it (2026-12-23)

**Decision:** when a model streams its thinking beside a reply, the history
saves it with that message as `kept_reasoning`, along with the model's name
and the field it came in. Later requests send it back in the same field, and
only to that model. A server that answers 400 is asked once more without it.

**Why:** a model remembers nothing between calls. Without its thinking,
every step after a tool call works the problem out again. Another model may
refuse the thinking or be misled by it. The name is the model's alone, without
the server's address, because a local server starts on a new port each time and
would look like a stranger after every restart.

**Exception:** DeepSeek V4.1 Flash. Its thinking stays within the active turn
(`ToolContinuation`) and is never saved, as decided for its tool rounds.

**Limits:** a refusal isn't remembered. A server that won't take thinking
back refuses one request at every step.

**Training data:** the fine-tuning export includes this thinking, under the
same `reasoning` field as the thinking of imported chats.

## The CLI conversation has its own screen — 2026-12-25

The conversation is drawn from the history store on the alternate screen, so it
can scroll, fold and search while a turn runs. `--inline` keeps the old view,
and Windows always uses it, because output capture and signals are Unix-only.

What the terminal's scrollback used to give is kept in these ways:

- A selection is made on a frozen copy of the document, not on the window, so
  it can be longer than the window and new text can't move it.
- **Ctrl+T** prints the conversation into the real scrollback instead of
  imitating the terminal's own find. Each message is printed once per level of
  detail, there and on exit, so the scrollback doesn't fill with copies.
- Pictures are rows that carry a mark, and the painter draws only the slices in
  view. Scrolling and folding need no picture code.
- A process killed outright can't print. A second, idle process holds a pipe
  and prints the conversation from the store if the pipe closes without a word.

Compaction adds no line to the conversation. The meter's count covers it.

## The pinned CLI meter holds only what a glance needs (2026-12-25)

**Decision:** two lines. The first is the context fill, the compaction count
once there is one, the model, branch and permission mode. The second is total
tokens, price and tok/s. Memory adds a third line only while a local model
runs. Compactions are no longer announced in the transcript.

**Why:** the lines are on screen all the time, so each figure has to be worth
reading every turn. The $/M rates are in `/model` and per-model input and
output totals are in `/usage`. Time to first token, the speed sparkline and
the empty speed placeholder changed nothing a user would do.

**Limit:** `/usage` is all-time, so the CLI no longer shows this session's
own input/output split.

## The cloud model list comes from the endpoint, not from the user (2026-12-28)

**Decision:** `harness_runtime::models::catalog()` is the endpoint's agent
models (chat models it can run and flags `capabilities.tools`), newest first,
then models the user added by id, then the default if neither lists it. Every
picker, role, settings page and `GET /v1/models` reads that one list. Picking a
hosted model no longer copies it into `models.json`, which now holds only the
default and the user's own additions.

**Why:** the list used to hold only what the user had added, so each new model
had to be added by hand, and a retired one stayed until it was removed.

**How it stays current:** each catalog fetch replaces the list cached in
`agent-models.json`. The CLI fetches at startup and when `/model` opens, the
app at startup and when the picker or Settings → Cloud models opens, the server
at startup and hourly. A failed fetch keeps the last list. The cache is kept per
endpoint, because a `--host` or `--local` session fetches its own server's
catalog, which used to replace the hub's.

**Limit:** the hub sets the tools flag by hand and leaves older models out,
including `DEFAULT_MODEL` (`claude-opus-4-8`). Those can still be added by id.

## Model combos: a named model for each stage, and a ledger that explains itself (2026-12-26)

**Decision:** a chat can run on a combo, a named set of stage models (plan,
implement, review, verify, fix, plus the utility roles). Plan and implement
share the conversation, with one model swap when a plan is approved. Review
and verify run in fresh contexts through the existing review pipeline, and
their findings return to the chat for the fix model. Stages are gated (plan
approval, choosing findings) unless the combo is `auto` or the run is
headless, in which case the whole pipeline runs once under an optional dollar
cap. The name is "combo" because "workflow" is the media node graph.

**Why this shape:** the survey of other harnesses (Plandex packs, Kilo and
Zed modes, Amp's oracle, Claude Code's opusplan) put the costs in two places:
every same-conversation switch re-reads the transcript uncached, and
reasoning does not cross providers. So the conversation switches models once,
at the point where a plan file already carries everything forward, and the
stages that benefit from independence get a fresh context anyway.

**The stage's model is the chat's model.** A stage change goes through the
same session-row swap as a model pick, so cold resume, dormant local models
and the unreachable-model notice all keep working. What differs from a pick:
it never becomes the default for new chats (the combo's name is remembered
instead), and the chat's own model is kept in the combo state to return to.

**The plan check** (Greg delegated this one): before a new prompt, one small
call on the utility model answers PLAN or DIRECT. Letting the implementing
model escalate relies on a cheap model knowing its limits, and the
`--draft-model` escalation run did not recover its one persistent failure.
A planner-as-consultant tool has no approval gate. The check fails open.
**Unmeasured:** it has not been compared with always-plan and never-plan on
held-out tasks, so its default-on status rests on reasoning, not evidence.

**The ledger came first.** A combo spreads one task over models whose
prices differ by an order of magnitude, so each usage row now carries its
combo, stage, requested model, turn, a request id shared with
`requests.jsonl`, and its cost frozen at the rates in force when the call was
made. This reverses part of M5's "price at read time" rule: a row with a
known rate freezes it, a row without one stays unknown and is priced when
read, and unknown is never recorded as zero. A usage row that cannot be
written is reported and turns every total into a floor. One pricing module
(`harness_store::spend`) replaced the CLI's and the desktop's.

**Also fixed on the way:** a subagent on another model used to inherit no
limits and the parent's client, so a role model on a different endpoint went
to the wrong server. `AgentConfig::endpoints` gives each model its own
endpoint and limits. `/model` in the CLI now sets the image flag and swaps
the client when leaving a local model.

**Limits:** `--draft-model` is still there (the plan said it would be
replaced; eval depends on it). The desktop UI is covered by component tests
only. A combo alternating two local models reloads at every move, and the
terminal cannot review on a local model the chat is not already running.
A headless run prints its per-stage cost table to stderr as text; there is
no JSON form of it yet (`usage --session <id> --by stage --json` has one).

**After review (same day):** an independent read of the branch found that
an auto run kept going after a stopped turn, that a retry or a background
delivery could spend the one-turn fix stage, that moving to a stage by hand
was undone by the next turn, that the dollar cap passed when spend couldn't
be priced, and that a malformed `combos.json` would be saved over. All
fixed, with regression tests. Two rules came out of it. What follows a turn
is one function, `harness_runtime::combos::follow_up`, that both hosts
call, so they cannot disagree about when a run continues. And a model the
host knows but cannot reach is an error (`AgentError::ModelUnavailable`),
never a call sent to the session's endpoint under that model's name.

**After a second review (Codex, same day):** eleven findings, all valid, all
fixed with tests. The ones that changed a rule: a plan belongs to the turn
whose own tool calls wrote it (`Agent::plan_written_this_turn`), not to
whichever file in the shared plans directory is newest; a client can only
approve a file inside the plans directory, and approves the text it was
shown; and a dollar cap lets a run continue only on a complete figure under
the cap (`Price::under_cap`), so a floor or a lost usage row stops it. Also:
a stage that moves a chat onto an unloaded local model now wakes it, the
plan check can be stopped with the turn, an auto fix runs only if the chat
reached its fix stage, and the terminal restores plan mode in both
directions and before `--combo` is applied.

**After a third review (Codex, 2026-12-28):** eight findings, all valid, all
fixed with tests. The rules that came out of it:

- "Did this turn change anything" is `harness_review::tree_fingerprint`,
  which hashes the changed files. It used to hash the review's diff, which is
  cut to a budget and leaves untracked files out, so an auto run could skip
  the review of a new file.
- A turn that fails before it starts has not used up its message. The host
  keeps it for Retry (in memory, so not across a restart), or records it
  ahead of the next message; the terminal hands it back to the prompt.
- Each stacked message in the terminal is a message of its own: its stage is
  settled before it runs, and what follows it finishes before the next one.
- An unattended run whose review failed, was stopped or can't be read exits
  non-zero. The `--verify` repair turn is under the dollar cap.
- Only a successful write or edit makes a plan this turn's, and only a chat
  on a saved combo writes its edits back to the file.

**A cap stop is a failure for a script (Greg, 2026-12-28):** a headless run
its dollar cap stops before any remaining stage (or the `--verify` repair)
exits 1. A run with nothing left to do exits 0 whatever it spent. The cap is
respected by default; `--ignore-cap` lifts it for one run and leaves the
combo alone. At the prompt, a stop is still only a message.

**Renamed from "lineups" (Greg, 2026-12-28), before any release:** "model
combo" in headings and first mentions, "combo" after that and in code,
`/combo`, `--combo`, `combos.json`, `/v1/…/combos` and the ledger's column.
M16 keeps the old column name because databases already ran it; M17 renames
the column and the chats' saved state.

**One way into managing models (same day):** the desktop picker is for
picking, so its footer is one row, **Manage models…**. It opens Settings →
Models, one rail entry whose three pages (cloud, local, combos) link to each
other. The picker used to end in four separate setup rows, which took over
half its height.

**A chat shows which model did which step (Greg, 2026-12-28):** one thin line
where the work changes hands (stage, model, why), in the desktop thread and
the TUI, plus the model beside the activity line and the meter. It replaces
the notices that said the same in prose. The desktop draws a line when a turn
starts on a stage, not when the stage is entered, and rebuilds the lines from
the usage ledger on reopening, so they say what answered rather than what the
combo configures. The reasons are live only: the ledger does not keep them. A
review that was stopped leaves no request in the transcript, so its line is
not rebuilt.
