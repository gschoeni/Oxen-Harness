# Use Oxen Harness from another app

Choose **`oxen-harness acp`** for Paseo or any Agent Client Protocol v1 client.
Choose **`oxen-harness rpc`** for Oxen's native JSONL events, questions and
mid-turn steering. Both run the same agent locally and use the existing
Oxen history database. They need no listening port. For a long-running HTTP
service see [REST and SSE](PROTOCOL.md).

## Connect Paseo

1. Install a CLI build that has `oxen-harness acp --help`. From this checkout,
   `cargo install --locked --path crates/harness-cli` installs into Cargo's bin
   directory. For development use `cargo build -p harness-cli` and substitute
   `./target/debug/oxen-harness` below.
2. Run `oxen-harness config` once if you need an Oxen key. A saved login or
   `OXEN_API_KEY` in the launching process also works. A desktop launcher
   might not inherit a shell export. Never put the key on the command line.
3. Run `oxen-harness acp --paseo-config`. This prints a provider entry with
   the absolute executable path. Merge the `oxen` entry under
   `agents.providers` in `~/.paseo/config.json`, preserving other entries.
   For a new file use the entire output. For a CLI on Paseo's PATH this works too.

```json
{
  "agents": {
    "providers": {
      "oxen": {
        "extends": "acp",
        "label": "Oxen Harness",
        "command": ["oxen-harness", "acp"]
      }
    }
  }
}
```

4. Restart the Paseo daemon, pick **Oxen Harness** in a project or run
   `paseo run --provider oxen "Summarize this project without editing files"`.
   A real prompt uses the configured model and may incur charges.

Paseo's **Add provider → Custom command** also accepts `oxen-harness acp`.
Use an absolute executable path when the launcher cannot find it. If model
discovery or startup fails, verify credentials and run the handshake below.
To isolate MCP startup problems, add `"options": {"supportsMcpServers": false}`
to the provider. This disables tools supplied by Paseo. See
[Paseo custom providers](https://paseo.sh/docs/providers/custom).

## See what a build offers

`oxen-harness capabilities` prints JSON and exits: the version, both stdio
protocols with their commands and approval decisions, and what a launcher of
the terminal session can rely on, such as `--prompt` and the `pending` entry
of the [status file](README.md). An older build that lacks the command exits
with an error, which is itself the answer.

## Check the connection without calling a model

```sh
echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}' | oxen-harness acp
```

Expect one JSON-RPC response with `protocolVersion: 1` and `agentInfo.name`
equal to `oxen-harness`. The process exits on EOF. Keep stdin open in an app.
Use [ACP's client libraries](https://agentclientprotocol.com/libraries/rust)
or the TypeScript package `@agentclientprotocol/sdk`. Follow this sequence.

1. `initialize`, then `session/new` with an absolute `cwd` and `mcpServers`.
   Save `sessionId`. Select a model from the returned `configOptions` via
   `session/set_config_option` with `configId: "model"` and a listed `value`.
   `oxen-harness --model <id> acp` sets the starting cloud model.
2. Send `session/prompt` with `sessionId` and `prompt: [{"type":"text","text":"…"}]`.
   Add `{"type":"image","mimeType":"image/png","data":"<base64>"}` blocks to
   send PNG, JPEG, GIF or WebP images with the text.
   Process `session/update` messages and reply to `session/request_permission`
   while awaiting the result. Every request offers `once`, `session` and
   `deny`. `session` stops the same kind of action asking again until the
   process exits, and the option's name says what it covers. Some requests
   also offer `project`, which saves the grant in the project's
   `.oxen-harness/permissions.json`, or `trash`, which moves files to the
   trash instead of deleting them. Only an option that request listed
   authorizes anything. A cancellation, error or unknown selection grants
   nothing. Do not auto-approve unless you trust every proposed action.
   The result's `_meta.oxen.usage` lists what the prompt spent by model.
3. Send a `session/cancel` notification with `sessionId` to interrupt. The
   original prompt gets one final stop reason after updates. Wait for this
   result before submitting the next prompt in the same chat. Other chats
   can run concurrently.
4. `session/close` releases an idle chat without deleting it. Reopen with
   `session/load` using the same workspace, ID and MCP configuration. History
   streams as updates before the load response. `session/list` accepts an
   optional `cwd` and `cursor`, returning up to 100 nonempty native root chats
   per page, most recently active first. Each has `updatedAt`, and
   `_meta.oxen` adds `createdAt`, `model` and `messageCount`. Use `nextCursor`
   for the next page.

### Scope and trust

- The only supported global override is `--model` before `acp` or `rpc`.
  Use saved connection settings or `OXEN_BASE_URL` to choose the endpoint.
  Pass the workspace and session through the protocol.
- Launch from a **trusted local client**. It selects workspaces and can
  supply MCP executables and HTTP endpoints. A working directory is not OS
  isolation. Tools can execute commands as your account. Keep the pipes private.
- Sessions start in cautious permission mode, subject to existing policy
  rules. The wrapper's model choice is saved per chat and leaves the global
  default unchanged. New chats start on one model. Resumed chats retain their
  stored settings. Avoid driving the same chat from two processes at once.
- Text and image prompts and text/tool replay are supported. The ACP adapter omits
  synthetic context, system messages and private reasoning. It disables
  interactive question tools and declines unsupported spend prompts.
  It does not implement Pi's wire format, extension runtime, audio or file blocks
  or client-side terminal/filesystem delegation. Older histories lack tool
  failure metadata, so replay can show a failed tool as completed. Check the
  result text when opening pre-RPC sessions.
- MCP tool discovery and invocation support stdio and streamable HTTP.
  Server definitions come from the client for each session. Stdio helpers
  inherit basic path, home, locale and temporary directory variables plus
  explicit `env` entries. Pass any required server credentials explicitly.
  Legacy SSE transport is unsupported. Setup errors identify the server.
- Close stdin on shutdown. EOF, interrupt and Unix termination or hangup
  initiate cleanup. Cancellation is best effort for work already in progress.
  Already applied edits persist. Killing process groups requires Unix.

## Native RPC v1

Try the [Python example](examples/agent.py) with a configured CLI. It uses only
the standard library, denies unattended permission requests and prints the
session ID to stderr. Set `OXEN_HARNESS_BIN` to use a local build.

```sh
python3 examples/agent.py "Describe this repository"
python3 examples/agent.py --resume "SESSION_ID" "What should I read first?"
```

Spawn `oxen-harness rpc` with piped stdin/stdout. Use a unique string or
integer `id` on each command. Send one UTF-8 object per LF, up to 8 MiB
including the delimiter. CRLF works. Read continuously, split **only** at LF
and keep diagnostics on stderr. An invalid frame returns a parse error.
A slow reader can terminate the connection if bounded queues fill.

Send these in order, waiting for each `response`. Substitute the absolute
directory and the returned `data.session_id`.

```jsonl
{"type":"initialize","id":1}
{"type":"new_session","id":2,"cwd":"/absolute/project"}
{"type":"prompt","id":3,"session":"SESSION_ID","prompt":"Explain the code"}
```

A prompt response like `{"type":"response","id":3,"success":true,"data":{"run":1}}`
acknowledges admission. A failed command returns `success:false`, `code` and
`error`. No run starts for a rejected prompt. Read until `run.settled` for the
accepted run, including after cancellation. A combo can emit several
`turn.completed` records before settlement. Example records with intervening
events omitted follow.

```jsonl
{"type":"event","seq":2,"session":"SESSION_ID","run":1,"event":{"type":"agent.token","session":"SESSION_ID","token":"Hello"}}
{"type":"run.settled","seq":6,"session":"SESSION_ID","run":1,"stopReason":"end_turn","text":"Hello","error":null}
```

Events carry [Oxen protocol events](PROTOCOL.md#the-event-stream) scoped by
session. Sequence and run numbers are connection-local. Idle events can have
a null run. Tool previews can be truncated. Use `call_id` for start, progress
and end. Use `failed` on end when present. The final text can repeat streamed
content. `run.settled` carries `usage`, what the prompt spent by model. Only `end_turn` indicates a complete reply. Handle `cancelled`,
`max_tokens` (partial output), `max_turn_requests` (round limit) and
`error` (read the accompanying message). ACP returns a JSON-RPC error
for failures. If the connection drops before settlement, reload the chat
and check its history and any tool side effects before resubmitting.

| Command | Additional fields |
| --- | --- |
| `list_sessions` | Optional `cwd` and `cursor`. Returns the same page as ACP. |
| `read_session` | `session`, optional `after`. Returns `entries` with `seq`, `createdAt`, `synthetic` and the raw stored `message`, without opening the chat: no tool server starts and its settings stay as they are. Pass the last `seq` as `after` to follow a chat another process is running. Raw history may contain private context. |
| `get_usage` | `session`. Returns `usage` by model for the chat and its subagents, open or not: token counts, `calls` and `cost_nanos` where the price was known. |
| `new_session` / `resume_session` | `cwd`, optional `mcpServers`. Resume also requires `session`. |
| `get_state` / `get_messages` | `session`. State includes the active `run` (null when idle), pending requests and the model catalog. Messages return raw stored history, which may contain private context. |
| `set_model` | `session` and `model` from the catalog, while idle. |
| `prompt` | `session` and `prompt` text. Optional `attachments`, a list of absolute paths to files the harness can read. |
| `interject` | `session` and `text`. Check `accepted`, then watch `turn.interjected` for actual delivery. |
| `answer_approval` | `session`, `run`, `request` from the inner event's `id` and a `decision` from that event's `decisions`: `once`, `session`, `deny`, and `project` or `trash` when offered. Optional `message` on denial. |
| `answer_question` | `session`, `run`, `request` and `answers` containing `header`, `question` and `selected` strings per answer. An empty list skips. |
| `cancel` / `close_session` | `session`. Cancel targets the current prompt. Close requires an idle chat. |

## Reproduce the Paseo integration check

With Node 22 and a debug build, install the tested Paseo server in a temporary
directory. The [smoke test](scripts/test-paseo.mjs) uses its real generic ACP
provider with a loopback mock model and an isolated project. It checks model
discovery, approves a scripted file write, verifies the reply, closes and
restarts the agent, checks history and continues the chat. It uses internal
Paseo imports, so keep the version pinned. It requires no real model key.

```sh
cargo build -p harness-cli
deps=$(mktemp -d)
npm install --prefix "$deps" --ignore-scripts --omit=optional @getpaseo/server@0.23.2
node scripts/test-paseo.mjs target/debug/oxen-harness "$deps/node_modules"
```
