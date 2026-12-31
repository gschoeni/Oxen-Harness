# RPC mode audit for Oxen Harness

> This audit predates implementation. See [RPC.md](../RPC.md) for the shipped commands, setup and current scope.

**Recommendation for Paseo** — Ship `oxen-harness acp` as a long-lived stdio
command using Agent Client Protocol (ACP) v1. Paseo already knows how to run
[custom ACP providers](https://paseo.sh/docs/providers/custom). This gives
other ACP clients a way to use Oxen too. Keep SQLite and the existing agent
loop. A client that specifically launches `pi --mode rpc` would still need
a separate adapter.

**Status** — Proposal only, 2026-12-31. Source revisions are Oxen `018010aa`,
[Pi 1.12.0 at 0bf1039](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/package.json) and
[Paseo server 0.23.2 at cd1afa1](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/package.json).
Versions are from those source trees. The Oxen checks exercised the existing
host and HTTP paths. No live Pi or Paseo integration was run.

## What works today

| Caller | Entry point | Boundary |
| --- | --- | --- |
| Script | [`oxen-harness -p`](../crates/harness-cli/src/main.rs#L102) and `--resume <id>` | One invocation per prompt. `--bare` skips tools and persistence. A trajectory file is a trace. There is no live command channel. |
| App running a local service | [`harness-server`](../PROTOCOL.md) and [sample web client](../examples/web-chat.html) | Bearer-authenticated REST and SSE with session filtering and bounded replay. The [CLI release](../.github/workflows/release-cli.yml#L81) builds `harness-cli` separately. |
| Rust embedding | [`SessionService`](../crates/harness-host/src/service.rs#L593) and [`EventSink`](../crates/harness-host/src/lib.rs#L44) | Shared by Tauri and HTTP. Already handles models, tool gates, questions, steering, cancellation, sessions and history. An internal Rust API with no dedicated agent SDK package for Python or TypeScript. |
| Client authors | [`harness-protocol`](../crates/harness-protocol/src/lib.rs) | Tagged events and DTOs. The [schema exporter](../crates/harness-protocol/src/bin/protocol-schema.rs) covers events and selected DTOs. [`@oxen/view-sdk`](../packages/view-sdk/package.json) targets work views. |

To build a custom client now, run `cargo run -p harness-server -- --project /absolute/project`.
Use the startup token, `POST /v1/sessions`, then open `GET /v1/events?session=<id>`
**before** calling `POST /v1/sessions/<id>/turns` with `{"prompt":"…"}`.
Read events while the POST is outstanding. Send question and approval answers
on separate requests or the turn can remain parked. The [HTTP handler](../crates/harness-server/src/lib.rs#L571)
awaits the final result. This is already enough for an app that controls both ends.

## What Pi does and what Paseo assumes

[Pi's CLI](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/src/main.ts#L975) gives its session runtime to
[`runRpcMode`](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/src/modes/rpc/rpc-mode.ts#L55).
[Pi's SDK](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/docs/sdk.md) embeds the session in Node or Bun.
Pi also exports [`RpcClient`](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/src/modes/rpc/rpc-client.ts#L513),
which spawns a process, tracks requests and delivers events.

* **Wire format.** [Pi RPC](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/docs/rpc.md) uses its own `type`-tagged
  JSONL. The [reader](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/src/modes/rpc/jsonl.ts) splits on LF, accepts
  CRLF and preserves Unicode separators. Stdout carries only records.
  Responses repeat optional string IDs. Events can arrive between responses.
  Extension UI requests have their own reply IDs.
* **Lifecycle.** [Prompt preflight](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/src/modes/rpc/rpc-mode.ts#L409)
  emits a single rejection or a disposition of `started`, `queued` or `handled`.
  A handled command may start no run. For a run, `agent_end` can precede a
  retry or more work. `agent_settled` signals idle. Subscribe before sending.
  [Pi's tests](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/test/rpc-prompt-response-semantics.test.ts#L191) cover
  those acknowledgments, queue clearing and shutdown.
* **Control.** The [command set](https://github.com/earendil-works/pi/blob/0bf1039d2114805fbbc88d9f5493b70205f55398/packages/coding-agent/docs/rpc-commands.md) separates
  steering between model calls from a follow-up after the run. It also
  includes abort, state, models, thinking, messages, session switching,
  branching, compaction, retries, shell execution and slash-command discovery.
* **Actual consumer.** [Paseo's Pi runtime](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/pi/cli-runtime.ts#L129)
  sends `streamingBehavior: "followUp"`, uses steer, clear and abort,
  queries state, stats, models and commands, and changes model, thinking
  and compaction settings. Its [event mapper](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/pi/agent.ts#L2416)
  consumes message deltas, tool lifecycle and run boundaries, including
  a fallback for older Pi versions.
* **Compatibility cost.** [Launch flags](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/pi/runtime.ts#L123)
  include `--no-session` for probes, `--session <file>` for resume and
  `--extension`. Paseo [injects Pi extension code](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/pi/agent.ts#L3320)
  even without MCP servers. [History loading](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/pi/cli-runtime.ts#L196)
  reads `get_state.sessionFile` and [parses Pi's transcript](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/pi/transcript.ts)
  directly. An Oxen session ID or a `get_messages` implementation alone
  cannot service that read. A compatible fork would need the file format,
  extension behavior and startup options too. Avoid maintaining a second
  history store solely for this integration.

## First release for Paseo

Proposed entry in `~/.paseo/config.json` for an initial test with MCP injection
disabled. For the current setup with MCP enabled, use [the integration guide](../RPC.md). The option is documented in
[Paseo's provider reference](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/docs/custom-providers.md#adding-a-generic-acp-provider).

```json
{
  "agents": {
    "providers": {
      "oxen": {
        "extends": "acp",
        "label": "Oxen Harness",
        "command": ["oxen-harness", "acp"],
        "options": { "supportsMcpServers": false }
      }
    }
  }
}
```

Add a small `harness-acp` adapter depending on `harness-host` and
`harness-protocol`. Evaluate the [official Rust SDK](https://agentclientprotocol.com/libraries/rust)
with Paseo's [TypeScript client 0.17.1](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/package.json#L138) first. Dispatch from [CLI startup](../crates/harness-cli/src/main.rs#L244)
after shared logging and credentials, before terminal setup or model selection.
Use one `SessionService` per connection with explicit workspace and session
routing. No local HTTP listener or second agent loop is needed.

| ACP v1 exchange | Oxen implementation and gaps |
| --- | --- |
| `initialize` | Negotiate version and capabilities. Use configured Oxen credentials. Report missing auth without prompting on stdin. Advertise only supported content types and actions. |
| `session/new` | Use the supplied absolute `cwd`. Add `new_session_at(root)` so two sessions cannot race on `active_project`. [Paseo probes](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/acp-agent.ts#L1391) with an empty MCP list to discover models. Return model config without inference, loading weights or creating visible empty chats. |
| `session/load` | Validate the stored workspace and resumable native ID before calling `resume_session`. [Paseo prefers load](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/acp-agent.ts#L2355). Replay the full visible conversation via ordered updates **before** replying. Use [`stored_messages_after`](../crates/harness-store/src/store.rs#L1246) for sequence and synthetic flags. Separate injected context from user speech and omit private system data. Avoid replaying the compacted model context as history. |
| `session/prompt` → `session/update` | Start with text. Run `run_turn` off the reader task. Map `agent.token` to `agent_message_chunk` and tool start/progress/end to `tool_call` and `tool_call_update` by call ID. Finish the original request once, after queued updates flush. Never render the returned text twice. |
| `session/request_permission` | Map a [host approval](../crates/harness-host/src/bridges.rs#L66) to a reverse request. Offer allow once and deny once. Bind request ID to session, pending approval and tool call. Deny on disconnect or invalid selection. Questions need a distinct input path. Disable unsupported interactive tools and return no answer to other askers, including spend confirmation. |
| `session/cancel` | Accept during setup, streaming, tools and pending approvals. Send no reply to the notification. Resolve the original prompt with `cancelled` once work stops and updates drain. |
| `session/set_config_option` | Expose available models and apply via `set_session_model` when idle. Keep choices scoped to the wrapper. [`remember_last_model`](../crates/harness-host/src/service.rs#L694) currently persists defaults even on send. Add a host option to suppress those writes. |

See the ACP [transport](https://agentclientprotocol.com/protocol/v1/transports),
[session setup](https://agentclientprotocol.com/protocol/v1/session-setup)
and [prompt lifecycle](https://agentclientprotocol.com/protocol/v1/prompt-turn),
and Paseo's [prompt caller](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/acp-agent.ts#L2489) and
[permission handler](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/acp-agent.ts#L3353). ACP uses JSON-RPC 2.0.
An early Pi-style success reply would end the Paseo turn prematurely.

## Implementation order and acceptance tests

1. **Make a prompt's outcome explicit in the host.** Add a typed run result
   alongside today's text API. Keep one active prompt per session, reserve it
   before spawning and reject overlapping prompts as busy. Keep cancellation
   live across setup and stage transitions. [`execute_turn`](../crates/harness-host/src/service.rs#L2505)
   can run several turns for one prompt. Setup can fail before `turn.started`.
   [`execute_one_turn`](../crates/harness-host/src/service.rs#L2765) reduces
   `TurnStop` to a flag, and a cancelled turn can return partial text as
   `turn.completed`. Use the outer result to distinguish completion, cancel,
   model or request limit, budget, loop guard and error. Map only matching
   ACP reasons and report other failures explicitly. Test an immediate cancel,
   a setup error, a cap, a multi-stage run and concurrent sessions. Preserve
   the existing [stop-and-send behavior](../crates/harness-host/tests/service.rs#L456)
   for interactive clients. An ACP cancel must never start queued work.

   Check the [tool dispatch loop](../crates/harness-agent/src/agent/turn.rs#L1092)
   too. It prepares calls and runs successive waves without checking the turn
   token between them. [Tool supervision](../crates/harness-agent/src/agent/tools.rs#L493)
   waits for output or completion. Test with a blocked first tool followed by
   a write. Cancel, stop the active work, verify the write never starts and
   ensure the transcript still pairs each call with a result on resume.

2. **Prove one full exchange over pipes.** Use a fake endpoint and isolated
   config home. Send initialize, new, two prompts, cancel, then another prompt
   on the same child. Keep stdin responsive to replies and cancellation.
   [`EventSink::emit`](../crates/harness-host/src/lib.rs#L44) is synchronous
   and must stay cheap. Feed one ordered writer with a bounded queue. Coalesce
   adjacent text, fail the run on sustained overflow and never silently drop
   a permission request or terminal result. Test split UTF-8, CRLF, Unicode
   separators, malformed and oversized frames, slow readers, EOF and broken
   pipes. Keep logs on stderr, isolate tool stdio and stop owned processes.
3. **Make tool and permission events reliable.** [Gating precedes tool start](../crates/harness-agent/src/agent/tools.rs#L242).
   Thread the actual call ID through the gate and approval bridge. Today the
   [approval ID](../crates/harness-protocol/src/event.rs#L292) identifies a
   pending answer. Tool start and progress carry call IDs, argument fragments
   lack them, and [display previews](../crates/harness-agent/src/agent/tools.rs#L359)
   may truncate JSON and results. Propagate typed tool success, denial and
   failure before formatting. Skip uncorrelated argument deltas. Test
   overlapping same-name tools, denial, stale answers and cancellation while
   parked. Verify a denied command leaves the workspace unchanged.
4. **Prove resume with the real consumer.** Restart the child, load by Oxen ID,
   verify replay order and continue. Test missing IDs, imported review-only
   sessions, workspace mismatches, synthetic messages and interrupted turns.
   Run Paseo's generic provider against the built CLI with MCP disabled.
   Verify catalog discovery, a streamed edit with permission, stop, restart
   and replay. This is the first useful Paseo milestone. To import chats
   started outside Paseo, follow up with a workspace-filtered, paginated
   [`session/list`](https://github.com/getpaseo/paseo/blob/cd1afa1684b534c9a87bf5bf33985c6ad5458d6c/packages/server/src/server/agent/providers/acp-agent.ts#L1506)
   over native session summaries.
5. **Complete MCP support before claiming ACP v1 compliance.**
   [ACP requires stdio MCP servers](https://agentclientprotocol.com/protocol/v1/session-setup#mcp-servers).
   The provisional configuration above skips that feature. Oxen has an
   [HTTP MCP client](../crates/harness-tools/src/mcp.rs) and
   [CLI-only registration](../crates/harness-cli/src/mcp.rs). Move registration
   into shared session setup, add supervised stdio MCP children and support
   per-session HTTP servers for Paseo tools. Advertise HTTP only once wired.
   Keep server credentials out of logs and history, gate tool use, and clean
   up children on exit. Test with disposable MCP servers, then enable Paseo
   injection and verify tool discovery, approval and isolation across sessions.

Start from the [host tests](../crates/harness-host/tests/service.rs),
[approval tests](../crates/harness-host/tests/bridges.rs),
[wire fixtures](../crates/harness-protocol/tests/wire.rs) and
[HTTP tests](../crates/harness-server/tests/http.rs). Keep the live Paseo
smoke test opt-in. The workspace baseline passed formatting, Clippy and
2,189 nextest tests with 14 skipped. That baseline covers existing behavior only.

## If the aim is a broader developer API

Use ACP clients for common cross-harness operations. For wrappers that need
Oxen-specific events, a TypeScript or Python client can already target REST
and SSE. Give it typed events, subprocess or server lifetime management,
timeouts, approval and question callbacks, cancellation and resume.
[Claude's Agent SDK](https://code.claude.com/docs/en/agent-sdk/overview)
provides a precedent for a library that manages a binary. A language binding
to Rust is optional.

If an app needs **both** pipes and full Oxen semantics, add `oxen-harness rpc`
as a separate, versioned transport sharing the host changes above. Start with
`initialize`, session create/resume/state/history, `prompt`, `interject`,
`cancel`, question and approval answers, and model list/select. Wrap existing
`ProtocolEvent` values with session, run ID when applicable, and sequence.
Correlate each command by request ID. An accepted prompt could begin like this.

```jsonl
{"id":"p1","type":"prompt","session":"s1","prompt":"Summarize this project"}
{"id":"p1","type":"response","success":true,"run":"r1"}
{"type":"event","session":"s1","run":"r1","seq":1,"event":{"type":"turn.started","session":"s1"}}
```

After the streamed turn events, emit one `run.settled` with the outcome.
A rejected request gets one error and no run. Define acceptance as an
admitted run with a cancellation handle. Keep `turn.delivery_ready` separate
from settlement so a client can choose when to deliver background results.

For Pi-like steering, use [`interject` and `retract_interjections`](../crates/harness-host/src/service.rs#L2897).
Distinguish queue acceptance from delivery via `turn.interjected`. Implement
follow-ups separately at the outer run boundary. The [terminal queue](../crates/harness-cli/src/queue.rs)
is an editable batch owned by the REPL. Test clearing both queues on explicit
abort before advertising that behavior. Defer Pi-specific session tree
navigation, shell commands and extension UI emulation. A native protocol
would need its own consumer in Paseo. Build it when a wrapper needs features
ACP and HTTP cannot provide.
