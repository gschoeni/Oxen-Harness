# The oxen-harness wire protocol

For Paseo or a child process over stdio, see [ACP and native RPC](RPC.md).

How to build a UI on the harness without touching the desktop app: one SSE
stream of events plus a small REST surface, served by `harness-server` and
spoken natively by the desktop app (its Tauri events are the same shapes on a
different bus).

The layering:

```
harness-protocol   the wire types: ProtocolEvent + command DTOs (serde + JSON Schema)
harness-host       SessionService — multi-session orchestration, generic over EventSink
harness-server     axum: REST + SSE over a SessionService        ← HTTP UIs start here
app/src-tauri      Tauri: IPC commands + webview events over the same service
```

`crates/harness-protocol/tests/wire.rs` and `crates/harness-server/tests/http.rs`
are the executable spec; this document is the map.

## Running the server

```sh
cargo run -p harness-server -- --token dev-token          # 127.0.0.1:4770
oxen-harness-server --port 4770 --project ~/code/my-app   # binary form
```

Without `--token` a random token is generated and printed. Configuration
(connection + API keys, model catalog, tool/skill prefs, permission rules)
comes from the same `~/.oxen-harness` the CLI and desktop use. The server
binds `127.0.0.1` by default — v1 is a single-user, local protocol.

Try it: `examples/web-chat.html` is a dependency-free single-file client that
exercises everything below.

## Authentication

Every `/v1` route requires `Authorization: Bearer <token>`. The SSE endpoint
also accepts `?token=<token>` because browser `EventSource` cannot set
headers. Failures return `401 {"error": "…"}`; all errors share that shape.

## The event stream

```
GET /v1/events                 all sessions, session-tagged
GET /v1/events?session=<id>    one session (app-wide events still included)
```

Server-sent events; each frame is `id: <n>` plus `data: <ProtocolEvent JSON>`.
Reconnecting with `Last-Event-ID` (which `EventSource` does automatically)
replays missed events from a 4096-event buffer.

Every event carries a `type` tag and, when session-scoped, a `session` field.
The catalog (see `harness-protocol/src/event.rs` for the exact fields):

| type | meaning |
|---|---|
| `turn.started` / `turn.completed` / `turn.failed` | turn lifecycle (completed carries the final `text`) |
| `turn.interjected` | a message sent with `…/interject` just reached the model (`text`); until then it is only queued |
| `session.stage` | a chat on a combo moved to another stage: `{combo, stage, model, reason}`. Sent for a pick, for plan mode turning on or a plan being approved, and when the harness advances a stage by itself |
| `session.plan_mode` | plan mode turned on or off for a chat (`on`): while on, the working tree is read-only |
| `plan.ready` | a plan-mode turn wrote a plan (`path`, relative to the workspace, and its `text`), waiting for `POST …/plan/approve`. The plan is the one that turn's own tool calls wrote, never another chat's in the same workspace |
| `turn.delivery_ready` | background work (a `wait: false` generation or fleet, a background shell task) finished; a running turn delivers it itself, an idle chat needs `POST …/turns/deliver` |
| `agent.token` | streamed assistant text (batched ~512 bytes) |
| `agent.tool` | tool call start (`detail` = args) / end (`detail` = result) |
| `agent.tool_delta` | streaming fragments of a tool call's JSON args |
| `agent.tool_progress` | a running tool's live output (a shell command streaming), keyed by `call_id` |
| `agent.usage` | live token usage around each model call |
| `agent.throughput` | generation speed of the model call in flight: `{model, output_tokens, tokens_per_sec, overall, decode_ms, ttft_ms, exact, done}` — live readings ~4×/s (estimated; reasoning and tool-call arguments count), then one `done` reading per call with the endpoint's exact count. `tokens_per_sec` is the decode rate (null until timeable); time to first token is `ttft_ms`. A finished call whose reply arrived in one burst (hidden reasoning, a buffering endpoint) reports its rate over the whole call instead, with `overall: true` |
| `agent.memories_used` | saved project copies included in the turn context (`session`, `revisions` array of opaque IDs). Titles and note text stay out of the event. |
| `agent.compacted` / `agent.compression` / `agent.retry` | context + resilience notices (`agent.compacted` carries `total`, the run's compactions so far, for a context meter; `agent.retry` names the failed call's `model` and `endpoint`, its HTTP `status` when there was a reply, and `detail`: the provider's raw error body or the transport error chain — the material behind the one-line `error`, for a client's error-detail view) |
| `agent.notice` | A one-line notice. Kinds include `background_task` for delivered output, `nudge` for a corrective retry, `fleet` for a completed background fleet and `memory` for a save, correction or learning error. Memory notices omit note contents. |
| `agent.question` | `ask_user_question` — answer via `POST /v1/questions/{id}/answer` |
| `agent.approval_request` | permission gate — answer via `POST /v1/approvals/{id}/answer` |
| `agent.approval` | pending/resolved thread markers for gated calls |
| `agent.canvas` / `agent.canvas_writing` / `agent.open_file` | host-surface documents/files (`agent.canvas` carries `path` when the model showed a project file: a client that watches files re-reads it on change instead of waiting for another call) |
| `fleet.started` / `fleet.agent` / `fleet.agent_activity` / `fleet.budget` / `fleet.completed` | parallel subagent lanes (`budget`: where the turn's shared tree budget stands — tokens, model calls, spawns against their caps — after a lane's spend changed); every event names its `fleet` (a `wait: false` fleet can overlap another in one session), `fleet.started` names the `call` (the model's tool-call id) when a model's `spawn_agents` / `map_agents` / `send_to_agent` started it — so a client places the lanes beside that call in the thread — and `fleet.agent` names the `lane` (its session id — lanes persist under the parent session, so `send_to_agent` / `read_agent` and the `…/agents/{agent}` routes address it); `agent_activity` `kind: note` is a one-line notice (a refused command, a nudge, a compaction, a retry) |
| `tasks.changed` | the session's background shell tasks after one started, ended, or was killed — the whole list (`TaskSummary`), so a client never merges |
| `media.changed` | the project's media library after a generation was queued, progressed, finished, or failed — `root` names the project and `items` is the whole library (`MediaItem`, newest first), so a client never merges; `session` is the chat whose generation changed |
| `review.progress` / `review.token` / `review.tool` | code-review pipeline progress; on a combo, `review.progress` carries the step's `stage` and `model` |
| `preview.status` / `preview.console` | dev-server lifecycle + page errors |
| `local.status` / `models.progress` | local-model loading / downloads (app-wide, no `session`) |

## REST surface

Sessions and turns:

```
GET    /v1/sessions                     list (SessionSummary[])
POST   /v1/sessions                     new chat → SessionInfo
GET    /v1/sessions/{id}                resume → SessionView {info, messages, running, pending, stages} — `stages` says which combo stage and model did each stretch of `messages`; `pending` replays the `agent.question`/`agent.approval_request` a running turn is parked on, for a client that missed the live event
DELETE /v1/sessions/{id}
GET    /v1/sessions/{id}/messages       raw persisted transcript (JSON values)
GET    /v1/sessions/{id}/stages         [{message, combo, stage, model}] — where the work moved to another combo stage or model, from the usage ledger; `message` indexes `/messages`, and an empty `stage` is a return to a single model
POST   /v1/sessions/{id}/turns          {prompt, attachments?} → {text}
POST   /v1/sessions/{id}/turns/retry    re-drive the trailing user turn → {text}
POST   /v1/sessions/{id}/turns/deliver  run a turn that starts from finished background results → {text}, or null when none are pending (or a turn is running)
POST   /v1/sessions/{id}/interject      {text} → {accepted} — steer the running turn
POST   /v1/sessions/{id}/cancel         stop the in-flight turn (no-op when idle)
POST   /v1/sessions/{id}/fleets/{fleet}/cancel   stop one `spawn_agents` fleet (named on its `fleet.started`) without ending the turn; 404 once it has ended
GET    /v1/sessions/{id}/agents          every subagent lane of the session, running and finished → [AgentSummary {id, label, fleet, status, summary, tokens, rounds, elapsed_secs, created_at}]
GET    /v1/sessions/{id}/tasks           the session's background shell tasks → [TaskSummary {id, command, running, exit_code, killed, elapsed_secs, last_line}]
POST   /v1/sessions/{id}/tasks/{task}/kill   kill one background task (its whole process group); 404 when unknown
GET    /v1/media?root=                  the project's image/video generations, newest first → [MediaItem {id, session, kind, model, prompt, params, refs, sources, parent, path, poster, status, cost_usd, created_at, provider, …}] (`sources` traces each reference to the chat attachment, earlier generation, or project file it came from; `provider` is the hub's completed record) (defaults to the active project)
POST   /v1/media/{generation}/cancel    cancel an in-flight generation by its hub id
DELETE /v1/media/{generation}?root=     remove a failed, cancelled, or timed-out generation from the project's library (400 while it's rendering or once it has an output)
GET    /v1/media/prefs                  media preferences → MediaPrefs {default_image_model, default_video_model, output_dir, per_generation_usd, per_run_usd}
PUT    /v1/media/prefs                  replace the media preferences (applies to new/resumed chats)
GET    /v1/media/models?kind=&refresh=  the hub's image/video models (cached a day; refresh=true refetches) → [MediaModelSummary {id, display_name, kind, price, developer, summary, inputs}]
GET    /v1/media/destination?root=      where the project's generations go on the hub → MediaDestination {repo, source: project|global|hub_default, web_url}
PUT    /v1/media/destination            {root, repo} — send the project's generations to `namespace/name` (400 unless the key can write there or the hub will create it); repo null clears the choice; applies to the next generation in open chats too
GET    /v1/media/namespaces             where the key can send generations → [MediaNamespace {name, kind: user|org|shared, role, can_create, repos}]
POST   /v1/sessions/{id}/agents/{agent}/cancel     stop one running lane (its id rides on `fleet.agent`); the rest of its fleet carries on; 404 once it has ended
POST   /v1/sessions/{id}/agents/{agent}/interject  {text} → {accepted} — steer one running lane
GET    /v1/sessions/{id}/agents/{agent}/patch     saved isolated patch as a JSON string
POST   /v1/sessions/{id}/agents/{agent}/patch     JSON string containing the exact reviewed patch → 204; rejects stale artifacts, running lanes, or conflicts
POST   /v1/sessions/{id}/agents/{agent}/follow-up {text} → JSON result string; continues the saved lane (fleet events stream while it runs)
POST   /v1/sessions/{id}/refresh-client rebuild the agent's client (after saving a key)
```

`POST …/turns` stays open until the turn settles and resolves with the final
text; the streaming happens on `/v1/events`, so fire-and-forget + SSE is the
normal UI pattern. Only one turn (or review/loop) runs per session at a time;
different sessions run concurrently.

`POST …/interject` delivers a user message *into* the running turn: it enters
the transcript at the turn loop's next safe point (between model rounds), and
a message that lands while the final reply streams forces one more model
round rather than being dropped. `accepted: false` means no turn was running
— send the text as an ordinary `…/turns` prompt instead.

An accepted message is *queued*, not yet delivered: `turn.interjected` fires
when it reaches the model, so a client keeps showing it as pending until
then. Three ways it resolves:

- **Next step** — the usual case: delivered between rounds, mid-turn.
- **Send now** — cancel the turn (`…/cancel`): a stopped turn ends cleanly,
  and whatever was still queued runs at once as a follow-up turn (announced
  with `turn.interjected`, then a second `turn.started`), all inside the
  original `…/turns` request.
- **Dropped** — a turn that *fails* (`turn.failed`) discards what it had not
  delivered. No `turn.interjected` was sent for it, so it is still the
  client's to send.

Threads (the overview every project page and chat list reads):

```
GET    /v1/threads                   → ThreadSnapshot {entries, running}
POST   /v1/sessions/{id}/seen        record "the user just looked at this thread" → new mark (unix secs)
POST   /v1/sessions/{id}/title       name a chat: {title} (blank = title by first message again)
GET    /v1/sessions/{id}/rewind      the messages a chat can be rewound to: [{turn_seq, preview}]
GET    /v1/sessions/{id}/rewind/plan?turn_seq=N   the files a rewind there would change: {changes:[{path, action}]}
POST   /v1/sessions/{id}/rewind      rewind on a fork: {turn_seq, restore_files} → {view, restored, undo_token}
POST   /v1/sessions/{id}/rewind/undo put back the files a rewind replaced: {undo_token}
POST   /v1/sessions/{id}/finish      mark a thread finished → finished_at (unix secs)
DELETE /v1/sessions/{id}/finish      reopen it
```

Each `ThreadEntry` is derived truth about one native session: title, freshness
(`last_activity_at`), whether the transcript stops mid-turn (`mid_turn` — the
reply never arrived), the opening of its newest reply (`last_reply`), the
training-data curation verdict (`review_status`), when the user last looked at
it (`seen_at` — activity newer than this is "finished while you were away",
per thread), and `finished_at` — the one piece of human-authored state, set by
the finish route and cleared by reopening (or by the thread running again; a
running thread can't be finished). `running` comes from the host's in-flight
registry, so it is correct even after a client restart.

Round-trips (ids arrive on the stream):

```
POST /v1/questions/{id}/answer   {answers: [{header, question, selected: [..]}]}
POST /v1/approvals/{id}/answer   {decision: "once"|"session"|"project"|"trash"|"bypass"|"deny", message?}
```

An unanswered id is simply forgotten server-side if its chat goes away; UIs
can answer late without error (it returns 200 and does nothing).

Runners:

```
POST /v1/sessions/{id}/review    {base_branch?} → ReviewResult (events: review.*, fleet.*)
POST /v1/sessions/{id}/loop      {name?, goal?} → LoopResult   (events: agent.*)
```

The study game (a codebase quiz played while a turn runs — none of these
wait on the session's turn):

```
GET  /v1/sessions/{id}/study/profile   → StudyProfile (level, understanding %, mastery per territory)
POST /v1/sessions/{id}/study/batch     {mode, count?, exclude?} → StudyBatch
POST /v1/sessions/{id}/study/answer    {question_id, answer, hint_used?} → StudyAnswerResult
POST /v1/sessions/{id}/study/flag      {question_id} → StudyProfile (the question is retired, its answers struck)
```

`mode` is `expedition` (the whole workspace, weakest territory first),
`fresh_tracks` (uncommitted changes, else the last commits), `ride_along`
(the edits the session's agent made, else the files it read), or `review` (due reviews and faded
territories). Questions never carry their answer: submit one and read the
`grade` (`full` / `partial` / `wrong`, with feedback) plus the updated
profile. `answer` is the option index for choice questions, the option
numbers in sequence for `order` questions (`"3142"`), free text otherwise. A mode with nothing to ask about answers 400 with the reason.

Models and connection:

```
GET  /v1/models        cloud-model catalog: [{id, name, selected, hosted, custom, released_at}] — the tool-capable chat models the endpoint hosts, newest first, then the user's additions
POST /v1/model         {model, session?} → SessionInfo — swaps that chat (default: the current one) in place; each chat keeps its own model, the new-chat default is untouched, and a chat mid-turn refuses (400)
POST /v1/service_tier  {session, tier?} → SessionInfo — runs that chat's model on a catalog-listed service tier (e.g. `ultrafast`; null = default). `SessionInfo.service_tiers` lists what the model offers; a model switch resets the tier
GET  /v1/usage?by=     spend from the usage ledger grouped by `model` (default), `stage`, `combo`, `session`, `day` or `kind` → `{by, rows:[{key, models, calls, prompt_tokens, cached_prompt_tokens, completion_tokens, usd, complete, unpriced_models}], total}`. `usd` is null when nothing in a row is priced; `complete: false` means it is a floor
GET  /v1/connection    host + key presence (never the secrets)
GET  /v1/connection/top-up   the billing page of the account the key spends from, for an out-of-credits (402) turn → URL string, or null when the endpoint isn't Oxen's hub
PUT  /v1/connection    {host, api_key, brave_api_key} → 204 (then refresh-client per live session)
```

Combos (a model for each stage: `plan`, `implement`, `review`, `verify`, `fix`):

```
GET    /v1/sessions/{id}/combos           the combos this chat can pick: the user's, then its project's, each with `scope` (400 naming the file when a combos file can't be parsed)
PUT    /v1/sessions/{id}/combos           {combo, scope?: "user"|"project"} → the refreshed list (400 names what is wrong)
DELETE /v1/sessions/{id}/combos/{name}    ?scope=user|project → the refreshed list
POST   /v1/sessions/{id}/combo            {name} a saved combo, {combo} an unsaved one, or {} to go back to one model → SessionInfo
POST   /v1/sessions/{id}/stage             {stage} → SessionInfo — move by hand to `plan` (turns plan mode on), `implement` (turns it off) or `fix`; `review` and `verify` run with `…/review` and are refused here (400)
POST   /v1/sessions/{id}/plan-mode         {on} → SessionInfo
POST   /v1/sessions/{id}/plan/approve      {path?, text?} → {path, prompt} — send `prompt` as the chat's next turn. `path` must be a file in the chat's `.oxen-harness/plans/` (the newest when absent; anything else is 400). Pass `text`, the plan as shown to the user: if the file has changed since, the call is refused and `plan.ready` is sent again
GET    /v1/sessions/{id}/usage?by=         this chat's spend, subagents included, by `stage` (default) or any `/v1/usage` grouping
```

`SessionInfo.combo` is `{name, stage, auto, seats:[{stage, model, effort?, tier?, own}]}`
for a chat on a combo and absent otherwise; `SessionInfo.plan_mode` says
whether the tree is read-only. A stage's model is the chat's `model` while
the chat is in that stage. `POST /v1/model` takes a chat off its combo.
With `auto` on a combo, one `…/turns` call may run several turns (plan,
implement, a review, a fix); each announces itself with `turn.started`.

Attachments (for non-local clients that can't pass file paths):

```
POST /v1/attachments?filename=note.png   body = raw bytes → {path, bytes}
```

The returned `path` goes into a later turn's `attachments` array.

Misc: `GET /v1/health` → `{status: "ok", protocol: "v1"}`.

## Typed clients

The protocol self-describes. Generate the JSON Schema and feed it to any
schema-to-types generator:

```sh
cargo run -p harness-protocol --bin protocol-schema > protocol-schema.json
npx json-schema-to-typescript protocol-schema.json   # for example
```

## What is deliberately not in v1

- **Multi-user / remote deployment** — one bearer token, no tenancy; bind
  stays loopback unless you pass `--host` and accept the risk (the agent's
  tools operate on the server's filesystem).
- **Native surfaces** — file dialogs, drag-drop, the desktop's embedded
  preview/browser webviews. `preview.status` carries the dev-server URL; a
  web UI renders it in an iframe or a new tab instead.
- **Settings management** (tools/skills/themes/permissions editing, local
  model downloads) — desktop/CLI only for now; the server reads the shared
  config they write.

### Agent result lifecycle

`fleet.agent.phase` also includes `partial` and `cancelled`; neither means
success. Completion events are emitted after the lane result is saved and its
live registration removed. Clients can fetch history immediately on completion.
`GET …/agents` includes all descendants and reports `parent`, `depth` (direct
children are 0), `model`, `stop`, and `has_patch`, in addition to the existing
fields. Cancel and interject acknowledgments must be checked: an agent may
finish between selection and delivery. Keep unsent text when delivery fails.


## Workbench API

`POST /v1/sessions/{id}/workbench/{action}` uses the normal bearer authorization
and binds all paths and runs to the recorded session workspace. The same actions
are exposed by the desktop `workbench_request` command. See
[the workbench guide](app/WORKBENCH.md) for payloads and lifecycle behavior.

`view.open` emits `{session, view, path}` and requests a view change within that
conversation. `view.context` emits `{session, path, text}` to add context to the
composer without sending a message automatically. Renderer state is explicitly
reported through `report`; opening a file does not imply that it was rendered.

`register_views` accepts `{views: ViewDefinition[]}` from the trusted renderer to
advertise bundled modules for the current session. Each definition contains
`id`, `title`, `description`, `file_patterns`, `requires_file`, optional `priority`
and `document_schema`. It does not execute code or install packages. The installed
package bridge does not expose this action.

`develop` accepts `{action, source, id?, title?, digest?}`. `source` is a
workspace-relative package directory. Actions: `scaffold`, `check`, `preview`,
`status`, `test`, `install`, `pause`, `resume`, `rollback`, `stop`. Preview/install require
an exact checked digest. The response includes candidate/preview revisions,
capabilities, diagnostics, runtime/test results, and a project `report_path`.
`generation` changes on each preview restart, including unchanged source; clients
remount on this value. `previous` identifies the rollback snapshot. Rollback pauses
updates without editing source. Reports are scoped to source and conversation and
restore as inactive after a host restart.
Native package-only diagnostic and retained-state methods are instance-bound;
they are not exposed through the general HTTP dispatcher.
