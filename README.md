# oxen-harness 🐂

[![CI](https://github.com/gschoeni/oxen-harness/actions/workflows/ci.yml/badge.svg)](https://github.com/gschoeni/oxen-harness/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

An open source, hackable agentic coding harness, built in Rust and powered by [Oxen.ai](https://oxen.ai).

<p align="center">
  <img src="assets/oxen-trail-cli.png" alt="The Oxen Trail — the oxen-harness CLI welcome screen" width="760">
</p>

## Install

One command installs both the `oxen-harness` CLI and the desktop app from the
[latest GitHub releases](https://github.com/gschoeni/Oxen-Harness/releases)
(macOS and Linux):

```bash
curl -fsSL https://raw.githubusercontent.com/gschoeni/Oxen-Harness/main/install.sh | sh
```

The CLI goes to `~/.local/bin/oxen-harness`. The desktop app goes to
`/Applications/oxen-harness.app` on macOS, or `~/.local/bin/oxen-harness-app`
(an AppImage) on Linux x86_64. Want only one of them? Add
`-s -- --cli-only` or `-s -- --app-only` after `sh`. Re-run the same command to
upgrade.

**Windows:** download `oxen-harness_<version>_x64-setup.exe` (desktop app) and
`oxen-harness-<version>-x86_64-pc-windows-msvc.zip` (CLI) from the
[releases page](https://github.com/gschoeni/Oxen-Harness/releases).

## Get started

All you need is an [Oxen.ai](https://oxen.ai) API key. Save it once and both
the CLI and the desktop app will pick it up:

```bash
oxen-harness config      # prompts for the key (masked)
```

That writes the key to `~/.config/oxen/auth_config.toml` (the file `oxen login`
uses). An existing key is kept unless you pass `--force`.

(`export OXEN_API_KEY=...`, or a line in `~/.oxen-harness/.env`, works too and
overrides the saved keys for every host. If no key is set, the CLI and desktop
app ask for one.)

Then, from any project folder:

```bash
oxen-harness          # chat with the agent right here in the terminal
oxen-harness ui .     # open the desktop app on this folder
```

That's it — you're on the trail.

**No API key or internet handy?** Run an open-weight model fully offline instead
(see [Running models locally](#running-models-locally-llamacpp)):

```bash
oxen-harness --local qwen3-0.6b
```

### Use with Paseo or another app

Run `oxen-harness acp --paseo-config` to print a provider entry with the
absolute path to your CLI. Merge `agents.providers.oxen` into
`~/.paseo/config.json`, restart Paseo and select **Oxen Harness**.
Other ACP clients can launch `oxen-harness acp` directly.

For your own scripts, `oxen-harness rpc` streams JSON over stdin/stdout.
See the [setup guide and protocol](RPC.md) and [Python example](examples/agent.py).

### Building from source

```bash
git clone https://github.com/gschoeni/oxen-harness && cd oxen-harness
export OXEN_API_KEY=...
cargo run -p harness-cli            # the CLI
cargo run -p harness-cli -- --local qwen3-0.6b
```

To run the desktop app from source, see [`app/README.md`](app/README.md).

`oxen-harness` runs an agent loop against any model exposed through the Oxen.ai OpenAI-compatible chat completions API, with first-class tool calling for editing code, running commands, and more. Every turn is persisted so you can later export your sessions and fine-tune a model on your own coding traces.

## Why

- **Hackable & open source (Apache-2.0).** A small, readable Rust workspace you can fork and extend.
- **Extend it at three levels, no forking required.** Teach the agent reusable workflows with [skills](#extending-the-agent) (a markdown file — no code), connect your own HTTP endpoints as [custom tools](#extending-the-agent) from the desktop app's Settings, or add a built-in tool in Rust ([`AGENTS.md`](AGENTS.md#adding-a-built-in-tool) has a start-to-finish recipe).
- **Bring your own model.** Anything with a chat completions endpoint and tool calling — default is `claude-opus-4-8` via Oxen.ai, or run models **locally** with llama.cpp (`--local`).
- **Your data, exportable.** Full conversation + tool-call history in SQLite, with a JSONL exporter for fine-tuning.
- **Two front ends.** A `claude`-style interactive CLI and a cross-platform [Tauri](https://v2.tauri.app/) desktop app.

## Architecture

For the layering, the lifecycle of a turn, and how to extend the harness, see
[`ARCHITECTURE.md`](ARCHITECTURE.md). At a glance, it's a single Cargo workspace
of focused crates:

| Crate | Responsibility |
|-------|----------------|
| `harness-core` | Shared domain types (messages, roles) and defaults |
| `harness-config` | Shared config plumbing: `~/.oxen-harness` paths, versioned JSON files, secrets in `.env` |
| `harness-llm` | Oxen.ai chat completions client: tool calling + SSE streaming, lightweight auth |
| `harness-tools` | The `TypedTool` trait + built-in tools: read/write/edit files, glob find, regex search, sandboxed shell, git, web search, web page fetch, interactive questions, canvas documents, plans, skills, and user-defined HTTP tools |
| `harness-media` | Image and video generation over the Oxen.ai async queue: the hosted model catalog with per-model parameter schemas and cost estimates, the `generate_image` / `generate_video` / `media_models` / `media_status` tools, reference media (dropped files → the model's own request fields), spend limits, and the per-project `generations/` library with its `manifest.jsonl` |
| `harness-compress` | Reversible context compression for stale tool output before it goes on the wire |
| `harness-store` | SQLite history (verbatim) + JSONL export for fine-tuning |
| `harness-local` | Local models: config-file GGUF catalog, downloads + disk tracking, offline-first resolution, `llama-server` launcher |
| `harness-theme` | Configurable, shareable themes (palette + voice + style): built-ins, TOML/JSON load/save, partial overrides |
| `harness-oxen` | Version control for config, project data, and shareable traces, via the `oxen` CLI |
| `harness-agent` | The agent loop, wiring the LLM, tools, and store together |
| `harness-runtime` | Front-end-agnostic runtime services shared by the CLI and desktop app |
| `harness-cli` | The `oxen-harness` interactive REPL binary |

A cross-platform [Tauri](https://v2.tauri.app/) desktop app lives in [`app/`](app/) (a separate project, excluded from this workspace) and reuses `harness-agent`. It needs the Tauri CLI, which is **not** bundled with cargo — install it once, then run from `app/`:

```bash
cargo install tauri-cli --version "^2" --locked   # provides `cargo tauri`
cd app
OXEN_API_KEY=sk-... cargo tauri dev
```

See [`app/README.md`](app/README.md) for the npm-based alternative (`npm install && npm run dev`) and platform webview prerequisites.

## Configuration

| Setting | Source | Default |
|---------|--------|---------|
| API key | `OXEN_API_KEY` env, or `~/.config/oxen/auth_config.toml` (`$OXEN_CONFIG_DIR` to override) | — (required) |
| Base URL | `--base-url` flag, `OXEN_BASE_URL` env, or `--host`/`OXEN_HOST` (expanded) | `https://hub.oxen.ai/api/ai` |
| Model | `--model` flag | `claude-opus-4-8` |
| Resume | `--resume <SESSION_ID>` flag (id printed on the death screen), or bare `--resume` for a picker | new session |
| Web search | `BRAVE_API_KEY` env (or `BRAVE_SEARCH_API_KEY`), or `~/.oxen-harness/.env` | always offered; key enables results |
| Local model | `--local <MODEL_ID>` flag (runs llama.cpp instead of a remote endpoint) | remote Oxen.ai |
| Permissions | `/permissions` in the REPL (`relaxed` / `cautious` / `bypass`, persists to `~/.oxen-harness/permissions.json`); `--yolo` starts one run in `bypass` without saving it, and says so under the banner; the desktop composer's permission picker (next to the model picker) does the same per chat, mid-run included | `relaxed` |
| Theme | `/theme` in the REPL or `oxen-harness theme use <name>` (persists to `~/.oxen-harness/config.toml`) | Oregon Trail |

### Pointing at a different Oxen host

To use a local or self-hosted Oxen server, override the base URL — by host or full URL:

```bash
# Convenience: just the host[:port] (http is used for local hosts, /api/ai appended)
oxen-harness --host localhost:3001

# Explicit full base URL (any scheme/path)
oxen-harness --base-url http://localhost:3001/api/ai
```

Precedence: `--base-url` > `--host` > `OXEN_BASE_URL` > `OXEN_HOST` > default. The
API key is looked up by the resolved host (e.g. `localhost:3001`), so `OXEN_API_KEY`
or an `oxen` CLI login for that host works automatically. The desktop app honors
the same env vars.

### Web search (Brave)

The `web_search` tool uses the [Brave Search API](https://brave.com/search/api/)
and is always available. Set `BRAVE_API_KEY` (or `BRAVE_SEARCH_API_KEY`) in the
environment or `~/.oxen-harness/.env` — or just paste a key when prompted after
a failed search; both front ends turn the missing-key error into an inline
prompt so you can enable it mid-conversation and retry.

### Web page fetch

The `web_fetch` tool reads a single page into context — the "read" half that
pairs with `web_search`'s "find": the agent searches, then fetches a promising
URL for its full text. It does an HTTP GET (defaulting a missing scheme to
`https://`), and when the server returns HTML it converts the page to clean
Markdown ([`htmd`](https://crates.io/crates/htmd) — dropping `<script>`,
`<style>`, `<nav>`, and `<head>`), so the model gets prose instead of markup.
Markdown/plain-text responses pass through untouched. Results are capped
(default 100K chars, overridable per call via `max_chars`) so one fetch can't
dominate the window, and the compression layer shrinks them further. No API key
required. It fetches `localhost`/private addresses too, so the agent can pull in
docs from a dev server or internal wiki.

### Clarifying questions

When a decision is genuinely ambiguous, the agent can interview you with the
`ask_user_question` tool instead of guessing — 1–4 questions, each with 2–4
options, mirroring Claude Code's `AskUserQuestion`. The CLI renders an
interactive picker (with a row for typing your own answer), the desktop app a
question card. Piped/non-interactive sessions skip the prompt and the agent
proceeds with sensible defaults.

### MCP servers

In the terminal, the harness can call the tools of
[MCP](https://modelcontextprotocol.io) servers it reaches over HTTP. The desktop app
doesn't connect to them yet. List your servers in `~/.oxen-harness/mcp.json`:

```json
{
  "mcpServers": {
    "oxen": { "url": "https://hub.oxen.ai/mcp" },
    "docs": {
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer ${DOCS_KEY}" }
    }
  }
}
```

The first entry is the Oxen Hub's own server, which works with a project's files and
media. It isn't open to every account yet, and an account without access gets a note at
startup saying so. A server on the Oxen host the harness talks to gets your Oxen API key,
unless its entry sets its own `Authorization` header.

A header value can name an environment variable as `${NAME}`, which keeps keys out of the
file. A server whose variable isn't set is skipped with a note, and so is one run as a
local command (stdio), which isn't supported yet. The first prompt waits up to 10 seconds
for the servers to connect.

A tool that can change things asks the first time it is used, since it may spend money or
change a repository. You can allow it once, for the session, or for the project, which is
saved as `allow_tools` in the project's `.oxen-harness/permissions.json` (or put it in
`~/.oxen-harness/permissions.json` to allow it everywhere). Tools their server marks
read-only never ask, and in `yolo` mode nothing does. Subagents and `-p` runs can't ask, so
they can only use what those files allow.

Each tool reaches the model as `mcp__<server>__<tool>`, and what a server says about
itself goes into the system prompt. Those names work in `~/.oxen-harness/tools.json` too:

```json
{ "disabled": ["mcp__oxen__generate"] }
```

## Running models locally (llama.cpp)

Instead of a remote endpoint, `oxen-harness` can run open-weight models on your
own machine via [llama.cpp](https://github.com/ggml-org/llama.cpp)'s
`llama-server`, which speaks the same OpenAI-compatible API — so the agent (and
all its tools) work identically, fully offline, with no API key.

**1. Install `llama-server`** (one time):

```bash
brew install llama.cpp                       # macOS
# Linux/Windows: a release from https://github.com/ggml-org/llama.cpp/releases
# Or point at any build: export LLAMA_SERVER=/path/to/llama-server
```

Use a current build for newer formats. On Apple Silicon both the CLI
(`--local` and `models pull`) and the desktop setup automatically download and
verify the pinned build (`b13580`) when no `llama-server` is installed. If you
already installed one via Homebrew, run `brew upgrade llama.cpp` before using
Bonsai 27B, Muse Glimmer 30B, Muse Glimmer 1.5, Flint, Inkling 2 Mini, or Qwen4
(Muse Glimmer 30B needs `b10353` or newer, Muse Glimmer 1.5 `b13580`, Flint
`b11803`, Inkling 2 Mini `b12600`, Qwen4 `b12969`).

**2. Browse and download a model.** The catalog lives in configuration files,
not code: Qwen3 at `Q4_K_M` (0.6B through 32B and 30B-A3B),
[Bonsai 27B](https://huggingface.co/collections/prism-ml/bonsai-27b) at its
native 1-bit and ternary formats, plus Meta's
[Muse Glimmer 30B](https://huggingface.co/collections/meta-models/muse-glimmer)
(reasoning, native tool calling, 128K context) at `Q4_K_M` and `Q4_K_XL`,
Muse Glimmer 1.5 30B (1M context, image and video input, DFlash-2 speculative
decoding), and the October 2026 agent models: gpt-oss 20B, Gemma 4 26B A4B,
Qwen3.8 27B, Qwen3.6 35B A3B, and GLM-4.7 Flash, plus Qwen4 35B A3B (see
[Picking a local model for your hardware](#picking-a-local-model-for-your-hardware)).
Your own additions live in `~/.oxen-harness/local-models.json`:

```bash
oxen-harness models list            # catalog + everything downloaded, sizes, disk used
oxen-harness models pull qwen3-8b   # download with a live progress bar
oxen-harness models pull bonsai-27b # 27B reasoning/tool calling in ~3.8 GB
oxen-harness models pull muse-glimmer-30b # Meta's agentic 30B, ~16.8 GB
oxen-harness models pull muse-glimmer-1.5-30b # 1.5: 1M context, ~16.4 GB
oxen-harness models pull qwen4-35b-a3b-iq2 # Qwen4 MoE, ~12 GB in memory
oxen-harness models remove qwen3-8b # reclaim the disk (also clears stale .part files)
```

To add your own model (or override a built-in by reusing its `id`), drop an
entry in `~/.oxen-harness/local-models.json` — only `id`, `repo`, and `file`
are required:

```json
{
  "schema_version": 1,
  "models": [
    { "id": "my-model", "repo": "owner/My-Model-GGUF", "file": "My-Model-7B-Q4_K_M.gguf" }
  ]
}
```

An entry names one exact GGUF by default. If—and only if—the repository ships
the standard sibling filenames (`Q8_0`, `Q6_K`, …, `Q3_K_M`), add
`"derive_quants": true` to offer that ladder. This makes a new native format a
safe JSON-only addition instead of guessing download URLs. The Bonsai entries
use the standalone language weights for text, reasoning, and native tool calls;
optional vision projectors and speculative-decoding drafters are not presented
as standalone models.

`bonsai-27b` is the broadly supported stock-llama.cpp choice.
`ternary-bonsai-27b` uses the higher-quality mainline `Q2_g64` file and currently
targets CPU or Metal; CUDA users should use the 1-bit entry or point
`LLAMA_SERVER` at PrismML's fork. See the
[official demo compatibility table](https://github.com/PrismML-Eng/Bonsai-demo#upstream-status-for-ternary).

**3. Ride it.** `--local` starts `llama-server` for the session (auto-downloading
the model first if needed) and points the agent at it:

```bash
oxen-harness --local bonsai-27b
```

Anything already downloaded — a catalog model at any quant, a model installed
from the desktop app's Hugging Face search, or a GGUF you dropped into the
models directory yourself — starts **fully offline**: `--local <id>` resolves
weights on disk first and only reaches for the network when there's nothing to
serve. Weights live in `~/.oxen-harness/models/`. The desktop app exposes the
same catalog under **🐂 Local models**.

### Picking a local model for your hardware

What matters is how much memory is free *while you work*, not the total on the
box. On a Mac the model shares unified memory with everything else, and the
weights take most of the model's footprint. The context window (KV cache) adds
only ~0.5–2 GB at the 16–32K windows the harness plans. A good rule is to keep
the download size at or below **total RAM minus what your apps use, minus
~6 GB**. Past that, macOS starts swapping your apps out to make room.

| Your machine | Pick | Download | Why |
|---|---|---|---|
| 8–16 GB | `qwen3-4b` / `qwen3-8b`, or `bonsai-27b` | 2.5–5 GB / ~3.8 GB | Bonsai's 1-bit 27B does reasoning + tool calls in a small footprint |
| 24 GB, or 32–36 GB with a dev stack open | **`lfm2.5-24b-a2b`** | ~13.6 GB | Fastest tested by far, passed every agent run |
| ″ | **`qwen4-35b-a3b-iq2`** | ~23.4 GB (~11.9 GB in memory) | Newest pick: passed every agent run at ~63 tok/s. The 11.5 GB n-gram table is read from disk, not loaded into RAM |
| ″ | `gemma-4-26b-a4b-q3` | ~12.7 GB | Passed every agent run; a third the speed of LFM2.5 |
| ″ | `qwen3.6-35b-a3b-iq3` | ~13.2 GB | Close second: fast and consistent |
| ″ | `glm-4.7-flash-iq3` | ~12.9 GB | Reliable, a bit slower |
| ″ | `gpt-oss-20b` | ~12.1 GB | Fast, but its file edits are clumsy |
| ″ | `flint-40b-a2.5b-q2` | ~13.6 GB | Passed every agent run, but at 2-bit it reasons long and sometimes loops, so runs are slow |
| 32 GB+ with little else running (e.g. on a plane) | `gemma-4-26b-a4b`, `qwen3.6-35b-a3b`, `glm-4.7-flash` | ~16–18 GB | Q4 builds: same models at higher quality |
| ″ | `qwen3.8-27b` | ~16.5 GB | Strongest 27B on agentic-coding benchmarks, but dense, so slow |
| ″ | `inkling-2-mini` | ~17.6 GB | Thinking Machines' looped coding MoE, ~32 tok/s on an M4 Max; needs ~19 GB free |
| ″ | `muse-glimmer-1.5-30b` | ~16.4 GB | Meta's 1.5: 1M context, image and video input, DFlash-2 speculative decoding. Untested here; wants a 32 GB Mac with little else running |
| 48 GB+ | `flint-40b-a2.5b` | ~26 GB | Recursive's official INT4 build of Flint (untested here: needs a 48 GB Mac) |

**Measured results.** Each of the 12–13 GB builds above was run end to end on a
36 GB M4 Max with Docker, a terminal, browsers, and a debugger open. Each did
three headless bug-fix turns (`oxen-harness -p … --local <id>`: find the bug,
edit the file, run the tests) plus `llama-bench`:

| Model | Agent runs passed | Time per run | Generation | Prompt |
|---|---|---|---|---|
| `lfm2.5-24b-a2b` | 4/4 | 22–33 s | 139 tok/s | 1449 tok/s |
| `qwen4-35b-a3b-iq2` | 4/4 | 21–45 s | 63 tok/s | — |
| `gemma-4-26b-a4b-q3` | 3/3 | 35–40 s | 45 tok/s | 960 tok/s |
| `qwen3.6-35b-a3b-iq3` | 3/3 | 39–42 s | 34 tok/s | 585 tok/s |
| `glm-4.7-flash-iq3` | 3/3 | 66–116 s | 29 tok/s | 524 tok/s |
| `gpt-oss-20b` | 2/3 | 44–51 s | 37 tok/s | 906 tok/s |
| `qwen3.8-27b-iq3` | 3/3 | 149–230 s | 8 tok/s | 89 tok/s |
| `flint-40b-a2.5b-q2` | 7/7 | 28–341 s | 92 tok/s | 231 tok/s |

On that machine the ~16 GB Q4 builds did not fit beside the open apps. Loading
`glm-4.7-flash` pushed ~7 GB of them into swap within seconds. So the Q4 rows
in the picker table assume the model has the machine mostly to itself.

**Tips:**

- **Prefer mixture-of-experts (MoE) models on a laptop.** LFM2.5 A2B, Flint A2.5B,
  Qwen4 A3B, Gemma 4 A4B, Qwen3.6 A3B, GLM-4.7 Flash, and gpt-oss have only 2–4B parameters active per
  token. That makes them 4–5× faster than a dense 27B like Qwen3.8 at the same
  file size, and kinder to the battery.
- **Going offline?** Run `oxen-harness models pull <id>` while you still have
  good Wi-Fi: the downloads are 12–24 GB and an interrupted one restarts from
  zero. Anything already downloaded starts with no network at all.
- **Seeing heavy swapping or a sluggish machine?** Drop to the `-q3` / `-iq3`
  build of the same model before switching to a smaller model.

### On-device image models

Image generation runs locally too, with no key, no network, and no cost:
ask the agent for an image with a `local/` model. The engine is
[stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp) on
Metal (no Python), and only commercially licensed (Apache-2.0) models ship
built in. Times are per 1024² image on a 36 GB M4 Max, with the model loaded:

| Model | Time | Disk | Good for |
|---|---|---|---|
| `local/iris-3b-turbo` | ~21 s | 8.5 GB | Fastest; sharp detail and legible text |
| `local/flux-2-klein-4b` | ~37 s | 5.1 GB | Editing and combining up to 4 reference images |
| `local/z-image-turbo` | ~110 s | 6.7 GB | Photoreal finals (shares klein's text encoder) |

```bash
oxen-harness media list                       # installed, sizes, licenses, speed
oxen-harness media pull local/iris-3b-turbo   # weights + the engine, checksummed
oxen-harness media remove local/z-image-turbo # files another model shares stay
```

The desktop app does the same in **Settings → Media → On-device models**,
and its chat cards show each render's progress step by step.

### Memory: what local models cost your machine

Local models share memory with everything else on the Mac, so the harness
watches it for you:

- **Before loading** a model it checks free memory and macOS's pressure
  level. It warns when the load will push other apps into swap, and refuses
  only when the machine is already at critical pressure or the model can't
  fit at all.
- **While a model loads and runs** a watchdog samples memory twice a second.
  If macOS reaches critical pressure, or starts paging your apps out under
  pressure, it stops the newest model (the one that tipped it over), tells
  you why, and leaves the rest running. Tune it with
  `OXEN_HARNESS_MEMORY_MIN_FREE` (percent) and `OXEN_HARNESS_MEMORY_MAX_SWAP_GB`.
- **You can see it.** The terminal meter shows `🧠 used/total GB · local
  models` while one runs, and the desktop shows a memory meter beside the
  token count (click it for the breakdown) plus a banner when a model is
  stopped. If the guard stops a model mid-turn, the turn fails at once with
  that reason — it does not sit retrying a closed port.
- **Nothing is left behind.** A model server stops within seconds of the
  app or CLI exiting, however it exits.

A chat model and an image model together need room: Gemma 4 26B (~17 GB with
its context) plus an image model fits a 36 GB Mac with heavy apps (Docker,
browsers) closed. With everything open, pair the image models with a small
chat model such as `qwen3.5-4b`.

## Theming — make it yours

The whole personality of the harness is a **theme**: a *palette* (named semantic
colors), a *voice* (the prompt, spinner phrases, per-tool verbs, banner art), and
a *style* (the desktop app's typography and framing). Both front ends render from
the active theme. Five ship built in — **Oregon Trail** (default, 8-bit pixel),
**Synthwave**, **Midnight**, **New York Times**, and **Cupertino** — and they
look genuinely different, not just recolored.

Themes are a single self-contained TOML file (also readable as JSON), so they're
trivial to export, import, and share. Files can be *partial* — override just a
few colors or phrases and the rest inherits the default. They live in
`~/.oxen-harness/themes/`.

```bash
oxen-harness theme list
oxen-harness theme use Synthwave
oxen-harness theme export Synthwave ./synthwave.toml   # share this file
oxen-harness theme import ./a-friends-theme.toml
```

Inside the REPL, `/theme` opens an interactive picker. To **vibe-code** a
brand-new theme, run `/theme new` (optionally with a description): a short
interview asks for the mood, color inspiration, and voice, then the model
designs a complete theme, saves it, and activates it live. The desktop app has
the same controls under **🎨 Theme**.

## On the trail (the CLI experience)

The REPL borrows its structure from modern coding CLIs (a welcome panel, an
in-place status spinner, transparent tool lines) and its *voice* from the 1980s
**Oregon Trail** game — because oxen pull the wagons on the trail, and Oxen.ai
powers this one. While the model thinks or a tool runs, you'll see trail-flavored
status lines animate in place ("Fording the river…", "Yoking the oxen…"), tools
show what they're doing, and errors are reported as the classic "You have died
of dysentery."

```
🐂 trail ❯ add a test for the parser
✶  Caulking the wagon to float across…  (3s)
  ◆ Reading the trail guide  read_file(src/parser.rs)
  └─ 142 lines forded.
```

The menu mirrors the game's title screen (`/help`):

```
You may:
  1. Travel the trail        — just type what you want done
  2. Learn about the trail   — /help
  3. See the Oregon Top Ten  — /export [path]  (save the journey as JSONL)
  4. Trade your oxen         — /model [name]  (/model roles: summary, smol, study, fallbacks)
  5. Change your colors      — /theme  (select, create, import, export)
  6. Pack the wagon          — /queue add <msg> … then /queue run
  7. Set the wagon rolling   — --coding --verify auto -p "task"  (work until the gate is green)
  8. Inspect the wagon       — /code-review [branch]  (find → verify → report)
  9. Make camp / End         — /exit  (or Ctrl-D)
```

### Remember something across chats

Say “Remember that integration tests need Redis.” To save a note without
starting a model request, open **Settings → Memories → Add memory** or type
`/remember Integration tests need Redis` in the terminal. Project notes
persist in local SQLite and are shared with linked Git worktrees. Turn on
**All projects** or use `/remember --personal Keep answers concise` to
make a note available to other projects on this device.

The terminal confirms a save or correction once. Use `/memories undo` or
**Undo last save** to remove a new note or restore its previous text. Open
**Saved** to find, edit or forget individual notes. Forgetting a personal
note affects every project. Duplicate saves in the same scope are silent
in chat. Recall is driven by the words and related terms in each request.
Use project rules for instructions that must apply to every request.

Choose **Learning** in Settings or use one of these per-workspace commands.

| Setting | Terminal command | What happens |
| --- | --- | --- |
| Local (default) | `/memories auto` | Saves explicit requests and short, standalone preferences, decisions and corrections such as “I prefer pnpm” or “Actually, use yarn instead.” No extra model calls. |
| On request | `/memories manual` | Learns only when asked to remember something. Existing notes remain available for recall. |
| Model assisted | `/memories assisted` | Adds a periodic model review. This can use credits and send additional text to the configured endpoint. |
| Off | `/memories off` | Pauses chat learning and recall. Existing notes remain available for manual management. |

Automatic capture uses English phrases and skips questions, multiline
pastes and turns with attachments. It can miss a fact or misread intent.
Use Add memory for exact wording. Avoid saving secrets. Credential checks
are a precaution and can miss sensitive text.

Assisted review runs after four eligible exchanges in a chat when there
are candidates. The configured `smol` model (or the chat model if unset)
can see short user excerpts, selected lines from replies and up to eight
recent short native project notes. Personal and imported library entries
are excluded from that list. Chat excerpts can still mention them. The
model can select one excerpt as written, or select a user correction
to replace a project note. It has no tools. Review is skipped under an
explicit session or round budget.

### Bring project memories from Claude or Codex

**Quick start.** Choose **Review Claude** or **Review Codex** in
**Settings → Memories** to preview all available copies from one source,
including skipped revisions. Use **Back to notes** to refine the selection.
In a terminal chat, type `/memories claude` or `/memories codex`. Press
Space to pick notes or `*` to select all visible notes, Enter to review
and `y` to import.

From the shell, run these from the destination project. Omit the folder
to use automatic discovery, or point to a memory directory you copied
from another machine.

```sh
oxen-harness memories import claude
oxen-harness memories import codex
oxen-harness memories import claude ~/transfer/claude
oxen-harness memories import codex ~/transfer/codex
```

To take a copy with you, run `oxen-harness memories export ~/transfer`
from the source project. Choose a new directory. It creates two Markdown
representations of the same notes, `claude/*.md` and `codex/MEMORY.md`.
Import one of them. Export includes saved project copies, excludes personal
notes and leaves other apps' stores untouched. Review the files before
sharing. This is a one-time transfer. There is no background sync.

**Desktop.** In a new chat, **Review memories** opens **Settings → Memories**.
The New list contains just the new and updated notes. All includes skipped
ones. Search by title, source or contents and group by source or topic.
Select all affects only visible matches in that group. **Changes** compares
incoming text with your saved copy. **Edit copy** lets you remove private or
irrelevant details. Rescanning keeps your picks when their versions still
match. **Review selected** shows every chosen copy, including any hidden
by a filter. **Import selected** saves them in the current project.

**Terminal.** New chats count the whole collection by source, including
saved copies and previously skipped notes. An update counts once. Use ↑ ↓
or Tab to move, then Enter to choose. Number keys choose directly.

1. **Review & choose** opens All, with new changes first. Tab to Saved
   to inspect copies already in this project.
2. **Sync all** preselects every addition and update, including skipped
   versions. Unchanged copies keep your edits. Check updates with `d`
   because they replace the saved text. Space removes a selection and
   `y` confirms the one-time import.
3. **Not now** or Esc defers the prompt until your next new chat.
4. **Skip these versions** silences the prompt until memories change.

If you skipped everything in the older prompt, the new menu offers the
full collection once. When everything is saved or skipped, startup shows
a count and continues into chat. Reopen with `/memories` or run
`oxen-harness memories` offline. Scripts and resumed chats skip onboarding.

| Key | Action |
| --- | --- |
| ↑ ↓ / ← → | Move through notes / page through the preview |
| `/`, then Enter | Search, then browse the matches |
| Tab | Switch between New, All and Saved |
| Space / `*` | Toggle one note / all visible matches |
| `d` / `e` | Compare an update / edit a copy in `$VISUAL`, `$EDITOR` or vi |
| Enter, then `y` | Review selected drafts, then confirm the import |
| `f` in Saved | Preview removal of a saved copy and confirm with `y` |
| Esc | Clear search, go back or leave |

Small or limited terminals use a numbered list. Enter `1,3-5` to preview
a selection or `f 1` to review a saved copy for removal. Confirm with `y`.

**Optional model review.** In the selection review, choose **Ask model**
or press `a` in the interactive picker. Check the model, host and copies,
then choose **Send for review** or press `y`. Hosted reviews use credits.
The tool-free request contains review instructions and the selected titles
and current draft text. No chat history is included. Select at most 12 notes
and 48 KiB of encoded text. A local credential check catches some common
patterns. Always inspect the text yourself. The model can flag conflicts,
sensitive or outdated details, duplicates and useful notes. Accept individual
suggestions (`m` in the picker) or ignore them. Merging edits one draft and
deselects the related duplicate. You still confirm the final import.

Discovery reads local Markdown in the current project's
`~/.claude/projects/<project>/memory/` and sections of
`~/.codex/memories/MEMORY.md` and `memory_summary.md`. Absolute
`CLAUDE_CONFIG_DIR` and `CODEX_HOME` overrides work too. Codex notes may
span projects. Logs, linked files and raw memory dumps are excluded.
Check previews for secrets. Importing or skipping silences reminders for
the versions you reviewed. Changed notes need fresh approval. The original
files are never modified.

Approved copies live in local SQLite, scoped to the project path. On a
matching prompt the agent can send up to two excerpts to your model.
The current conversation can retain up to four excerpts (6,000 bytes
combined) across follow-ups. Selection runs locally without a model call.
The terminal confirms imports and recalls saved notes silently. Open
`/memories` and switch to Saved to see which copies were active in the
last request. On desktop, click **Used … project memories** to inspect
or correct those copies. Forgetting a copy removes it from future recall.
It cannot retract past requests or remove material already quoted in
replies or summaries.

### Steering, queuing, and watching the work

While the agent is thinking, streaming, or running tools, the composer stays
live. What you type goes one of two ways:

- **Enter steers** — the message is delivered *into* the running turn at its
  next safe point (between model rounds), so a "no, the other file" lands
  mid-work; a `🗣 sent:` line marks the moment it reaches the model. If a
  shell command is in the way, it moves to the background at once and its
  result is delivered to the model when it finishes. Can't wait for the next
  step? **Enter again** on the empty composer interrupts the turn and sends
  what's waiting right now.
- **Ctrl+Q (or Ctrl+Enter) queues** — the message runs *after* this turn
  (the prompt shows the depth: `[2 queued] ❯`). Queued messages render as a
  navigable list above the composer: **↑** steps into it, **Enter**/**e**
  edits one inline, **d** removes it, and **Alt+↑** pulls the newest one back
  into the composer.

**Esc** cancels the running turn and never touches your draft (and **Esc Esc**
on an empty idle composer opens the rewind picker); **Ctrl-C** is the staged
clear → confirm → exit. Multi-line pastes keep their lines, and a big paste
collapses to a `[Paste #1, +240 lines]` chip that expands on send. Type `@`
and a few letters to complete a workspace path (`look at @src/ma` → `@src/main.rs`),
and the help page lists every key and command: press `?` with nothing typed, or
**F1** anywhere, or click `? help`.

The whole conversation stays in reach, at three levels of detail. **Ctrl+O**
moves between them:

- **conversation** is what you said and what the agent answered.
- **steps** adds one line for each thought, tool call, and agent on the way.
- **everything** opens them all.

Scroll with the wheel or **PgUp**/**PgDn**, even while a reply is streaming or
a question is waiting: what you are reading stays where it is. The message being answered stays on the
top line, and clicking it goes there. What arrives meanwhile is counted on the
line above the composer, and clicking that goes to the end. **Ctrl+P** and
**Ctrl+N** jump between your messages and **Ctrl+F** finds text, even inside
folded steps, without leaving your draft.

**Tab** on an empty composer moves the keys into the conversation. From there
**↑**/**↓** walk it, **Enter** opens or folds the item you are on (an agent
opens as a whole conversation of its own), **r** shows the stored JSON, **y**
copies, and **Esc** goes back to writing. Click a web link to open it in your
browser or click a step to fold it. Drag across the conversation to copy text
to the clipboard on release. **Ctrl+C** copies the highlighted text again and
clears the selection. **Ctrl+V** pastes into the composer. When you leave, the
conversation is printed into your terminal at the level it was showing.

A drag held at the window's edge keeps scrolling, so a selection can be longer
than the window. A double click takes a word and a triple click a line. For the
terminal's own select, copy, and find, **Ctrl+T** puts the conversation into its
scrollback, even during a turn, and any key comes back. If the harness is
killed, the conversation is printed into the terminal too, and
`oxen-harness -c` reopens it.

`--inline` (or `OXEN_HARNESS_INLINE=1`) prints the conversation straight into
the terminal's scrollback, where Ctrl+O shows the last tool result. Windows
always uses that view.

While a shell command runs, its last few lines of output stream
under the conversation, so a build or a test run is visibly working instead
of hiding behind a spinner. The meter above the prompt shows the git branch, the permission
mode, an elapsed timer while a turn runs, the context fill, and what the
session has cost (`/usage` and `/model` have the breakdowns); the terminal
title reads `🐂 ⠋ project` while working and `🐂 ! project` when a question
is waiting for you, and the bell rings when a turn ends.

Two things happen on their own and are always announced: a background
command that finishes has its output delivered to the model at the next
round (`⚙ background task 3 finished — output delivered to the model`), and
when the harness re-calls the model with a corrective — a reply that
announced work without doing it, a stalled plan, a repeated call — a
`↻ nudge: …` line says why. The desktop app has the same live queue and
tool chips.

Long waits never hold the chat. A foreground command gets two minutes at
most (whatever the model asks for), then carries on as a background task.
When the agent wants to look at something later — a deploy, a training
sweep — it runs `sleep 1200 && ./status.sh`, which is scheduled as a
**check-in**: the turn ends at once, the prompt is yours, and the line
above it counts down (`⏰ check-in in 14m · ./status.sh`). When it fires, or
any background command finishes while you're idle, the agent wakes on its
own to act on the result, with your half-typed message left in place. It
keeps doing that for as long as the work goes on, so a run can be watched
overnight. Only a tight loop pauses it: a dozen wake-ups back to back with
no wait between them, and further results wait for your next message.
`/tasks` lists background commands, `/tasks watch <n>`
follows one's output live (Ctrl-C detaches; it keeps running), and
`/tasks kill <n>` stops it.

Independent tool calls in one reply run at the same time (reads, searches,
fetches); anything that changes the workspace or runs a process waits its
turn and runs alone. A `spawn_agents` fleet started with `wait: false` runs
in the background too, and its report is delivered to the model when it
finishes.

For distant sections of one file, the agent can send one `read_file` call
with `{"path":"src/lib.rs","ranges":["1-12","92","210-235"]}`. It sees
numbered lines in file order, with duplicates removed. Up to 32 ranges
share the usual read limits. If a page fills, the result gives the next
offset. An edit inside a skipped section still requires reading it first.
A whole-file overwrite requires seeing every line. If a line exceeds
the 2,000-character display limit, the guard blocks a whole-file overwrite.
Use `edit_file` for changes to the other lines.

Use `search_files` with `output_mode: "definitions"` and a regex such as
`^parse_config$` for declaration spans. Mode `references` finds identifier
occurrences outside those declaration names, including names in other
scopes. Both modes cover Rust, Python, Go, JS and TS up to 2 MiB per file.
Read one unambiguous definition with `read_file` using `path` and `symbol`.
If several match, use the returned line ranges instead.

Reads, searches, fetches, retrievals and command logs from one reply share
space in the next prompt. Explicit windows on one file in a single batch
share a scan after their individual permission checks. Later calls read
from disk again. For large overlapping results the model sees new and
changed lines plus a reference to unchanged rows still visible this turn.
The transcript keeps both results. Long command previews show the status and
last diagnostic. When a result has a `<<ccr:…>>` handle, `retrieve_original`
can read selected lines, find text with `grep`, or pull one value from a
JSON document with `"pointer":"/items/0/title"`. A long result gives a
`start_char` for the next page, even for single-line data.

### Images

Drop a screenshot onto the terminal, paste one with **Ctrl+V**, or type
`@shot.png`, and it becomes an `[Image #1]` chip in the composer (Backspace
removes the whole chip). At send time the image is shrunk to a 1568 px
longest edge (tiny icons are grown to 200 px, which some providers insist
on), and the echo says what went — `shot.png (1568×882, from 4000×2250)`. For
images the agent reads, `read_file` on a PNG hands the model the picture
instead of bytes. A terminal that draws pictures (kitty, Ghostty, WezTerm,
iTerm2) shows the ones you attach and the ones the agent makes or reads, in
place in the conversation. Any other shows where each one is saved. Set
`OXEN_HARNESS_IMAGES=off` to keep them out of the transcript. Copying a
file in Finder and pasting attaches the file, not Finder's icon. Links in
replies are clickable where the terminal supports it, and **Ctrl+G** opens the
draft in `$EDITOR`.

### Images and video (generation)

The agent can make pictures and clips with the image/video models on
[Oxen.ai](https://oxen.ai) — flux, nano-banana, gpt-image, seedance, kling,
veo, wan and the rest — using the same API key as the chat model. Ask for one
("make me a 16:9 hero image of…", "animate that as a 5-second clip") and it
works like an art director: brainstorms, drafts cheaply, renders the pick with
a stronger model, and saves everything under `generations/` in the project
(readable names, a date folder per day, an append-only `manifest.jsonl`).

- **References.** Drop images, video, or audio into the chat and they show up
  labeled `[Image #1]`, `[Video #1]`, `[Audio #1]`; the agent passes those
  labels in `refs`, each file is uploaded to your `playground` repository on
  the hub (with a progress bar in the chat and the terminal) and its signed URL
  goes into the chosen model's matching request field (a first frame, a style
  reference, a soundtrack). A file you've uploaded before is reused, not sent
  again. Earlier generations are references too, by path — so "make a
  variation of that one" just works. The agent will ask you for a reference
  when one would help.
- **Budgets.** `~/.oxen-harness/media.json` (Settings → Media in the desktop
  app) holds a per-generation and a per-run limit in dollars; anything at or
  under both runs without asking, anything over asks you first with the
  estimate from the catalog's pricing. Set a limit to "always ask" to approve
  every call.
- **Seeing it.** The desktop shows each generation in the chat and in a
  Gallery dock (a Midjourney-style feed of the project's media, with
  use-as-reference, open, and copy-prompt). The terminal draws images inline
  (kitty, ghostty, WezTerm, iTerm2) and `/gallery` opens a picker over past
  generations to open one or stage it as a reference chip. Videos render in
  the background and their result is delivered to the agent when done.
- **From the terminal to the desktop.** `oxen-harness ui <dir> --gallery`
  opens the desktop app straight on that project's gallery (also
  `--settings media` and `--session <id>`), and `/gallery`'s "desktop" action
  does the same for the current project. `--local <id>` and `--prompt "…"`
  open a new chat on a local model and send it a first message.
- **Models.** `media_models` browses the catalog (39 image and 80 video
  models at the time of writing) and returns any model's exact parameters, so
  the agent can fill `extra` with seedance's shot lists or gpt-image's quality
  tiers without you looking anything up.

### Plan mode

On desktop, choose **Plan first** before sending a request. In a combo,
check **Plan** in **Combo options** beside the model name. The read-only bar
explains whether implementation waits for approval or starts automatically.
**Keep planning** collapses the draft. **View plan** brings it back.
**Approve and run** starts implementation from the displayed plan.
**Exit plan mode** leaves without running it. After a reload, the desktop
can show the plan written in this chat's last turn.

`/plan` holds the working tree read-only — no edits, writes, state-changing
git, or shell commands that change anything, in every permission mode — and
asks the model to explore and write a decision-complete plan (Context,
Approach, Critical files, Verification, Assumptions) to
`.oxen-harness/plans/<slug>.md`, the one writable place. `/plan show` prints
it, `/plan approve` unlatches the tree and runs the plan as an authoritative
brief, and `/plan off` just unlatches. The meter reads `plan` while it is on.

Piped / non-interactive sessions fall back to explicit commands: `/queue add
<msg>`, `/queue` to list, `/queue edit|up|down|rm <n>`, and `/queue run`.

### Model combos: a model for each stage

One model doing everything is the expensive default. A **model combo** puts a
different model on each stage of the work, so the strong one is paid only
where its judgement matters:

| Stage | What its model does | With no model of its own |
|---|---|---|
| `plan` | researches read-only and writes the plan you approve | same as implement |
| `implement` | writes the code | the chat's model |
| `review` | looks for problems in the diff, in a fresh context | same as implement |
| `verify` | checks each finding is real, in a fresh context | same as review |
| `fix` | fixes the findings you choose | same as implement |

**Plan and Implement** are on by default, including for older saved combos
without a `steps` list. Review adds calls for finding and verifying problems.
Enable it under **Combo options** or with `/combo steps`. Naming a reviewer inline also enables Review unless you give
an explicit list such as `steps=implement+review`. Turning a step off keeps
its model settings for later.

Keep at least one step. Plan alone stays read-only. Implement alone skips
the planning check. With Implement off, use **Review changes** or
`/code-review` to inspect an existing diff without starting fixes. If the
chat was already planning, leave plan mode explicitly to unlock it.

In the terminal, press **/** then **Enter** to open **`/model`**. Combos
and individual models have separate sections. The first choice is highlighted
and the current selection stays marked. Type or paste a model ID or display
name to filter. Move with ↑/↓, Page Up/Page Down or
the mouse wheel. Home and End jump to the first and last rows. Enter selects
the highlighted row. Esc clears a filter, then closes the picker.

Pick a saved combo here or in **`/combo`**. Select **+ New combo…** or type
`/combo new` to choose the steps and models first. Review the lineup, then
press Enter to save the suggested name, edit it, or press Ctrl-U to replace
it. Esc cancels without saving.

The live composer also filters as you type. An exact model ID wins in
`/model`. Use `/combo use NAME` to select a combo whose name is also a
command, such as `off`. A saved choice carries over to new chats.

```
/combo new frugal plan=claude-fable-5-2 implement=deepseek-4.1-flash review=gpt-6.3-astra
/combo                 pick a saved combo, or build one stage by stage
/combo steps           choose the steps for this combo
/combo steps implement skip planning and review
/combo show            this chat's combo: each stage, its model and its rate
/combo stage fix       move by hand: plan (locks the tree), implement or fix
/combo smart on        let a utility model decide whether to plan first
/combo auto on         run enabled steps without stopping for approval
/combo cap 5           stop an auto run once the chat has spent $5 (or its spend can't be priced)
/combo off             return to the original model (or pick a single model in /model)
```

In the desktop app, combos sit above the models in the composer's model
picker. **Manage models…** at the bottom of that menu opens Settings → Models,
where you make and edit combos, set up local models and choose cloud ones.

Open **Combo options** beside the model name to check steps, pick each
model, set automatic approval and cap spending. Changes save automatically
to the combo. Click its name to rename it. Press Enter or click away to
apply the name, or Escape to cancel. **Edit combo…** opens the full editor
for additional settings such as separate Verify and Fix models.
In the terminal, use `/combo steps`, move with the arrow keys, toggle with
Space and confirm with Enter.

- **Plan.** When checked, each new request starts with a read-only plan,
  even when both steps use one model. For conditional planning, enable
  **Plan only when needed** in the full editor, use `/combo smart on` or
  add `smart` to an inline combo. This asks the utility model whether to
  plan and goes straight to implementation if the models match or the
  check fails.
- **Implement.** `/plan approve` (or **Approve and run** on the plan card)
  hands the plan to the implementing model.
- **Review and verify.** `/code-review` runs its finders on the review model
  and its verifier on the verify model.
- **Fix.** The turn after a review that found problems runs on the fix
  model; the chat then returns to implement.

With `auto`, a plan is approved when Implement is enabled. With Review
also enabled, changes are reviewed once and confirmed findings are fixed. Stopping a turn
stops the run: nothing follows a turn you interrupted, or one a budget ended. A headless run
is always unattended, and ends with what each stage cost. It exits non-zero
when its changes couldn't be reviewed, or when the combo's dollar cap stopped
it before the work was done. The cap is checked between stages, so one stage can
overshoot it. Add `--ignore-cap` to finish whatever it costs:

```sh
oxen-harness --combo frugal -p 'Add rate limiting to the upload endpoint'
oxen-harness --combo 'plan=claude-fable-5-2,implement=deepseek-4.1-flash,max=3' -p '…'
oxen-harness --combo frugal --ignore-cap -p '…'
```

Combos are saved in `~/.oxen-harness/combos.json`. `/combo new … --project`
saves one in `<project>/.oxen-harness/combos.json` so it travels with the
repository; a name in both resolves to the project's.

```json
{ "combos": [{
  "name": "frugal",
  "steps": ["plan", "implement", "review"],
  "stages": [
    { "stage": "plan", "model": "claude-fable-5-2", "effort": "high" },
    { "stage": "implement", "model": "deepseek-4.1-flash" },
    { "stage": "review", "model": "gpt-6.3-astra" }
  ],
  "utility": { "smol": "deepseek-4.1-flash" }
}] }
```

What to know before relying on one:

- Each move to a stage on a different model re-reads the conversation
  uncached, once. Reasoning never crosses models, so a plan has to be in the
  plan file to reach the implementer.
- One local model loads at a time. A combo that alternates two local models
  pays a reload at every move, and in the terminal a review can use a local
  model only when the chat is already on it.
- Whether the automatic plan check pays for itself has not been measured
  against always planning or never planning. Compare combos on your own
  work with `usage --by combo`.

### What it cost, by stage

Every model call is recorded with the combo and stage that made it and its
cost at the rate in force when it ran, so a later price change never re-prices
history. A model with no rate on record makes a total a floor (`$1.20+`),
never free.

```sh
oxen-harness usage --by stage             # or model, combo, session, day, kind
oxen-harness usage --by combo --since 7d --json
oxen-harness usage --session <id> --by stage --csv
oxen-harness usage explain <id>           # every call: stage, model, tokens, rates, cost
```

In the TUI, `/usage session` shows the current chat and its subagents by
stage. Use `/usage session model` to group by model or `/usage explain` to
inspect individual calls. `/usage sessions` compares all sessions.
`/usage here` still works as an alias for `/usage session`.

Each call's `request` id in `usage explain` is the `request_id` on its line in
`~/.oxen-harness/requests.jsonl`. In the desktop app, click a chat's price
for the same breakdown.

### Verify unattended changes

```sh
oxen-harness --coding --verify 'cargo test --workspace' -p 'Fix the failing parser test'
oxen-harness --coding --verify auto --draft-model SMALL --model LARGE -p 'Fix the failing test'
```

A headless turn exits nonzero on an error, repeated tool loop or exhausted budget.
With `--verify`, success also requires the specified command to exit zero. The
check runs at the workspace root, under the shell permission gate, with a
five-minute timeout. Use this only in trusted projects. The command can run
project code and bounded failure output goes to the model for one repair.
A second failure ends the run. A refused or timed-out check ends it immediately.

`auto` picks the first root marker it recognizes in order — Cargo, Go, npm,
then pytest. For mixed projects pass the command explicitly. With a multi-model
endpoint, `--draft-model` tries your chosen model first and uses `--model` for
the repair only. Both calls use the same workspace, transcript and session budget.
Choose the draft based on measured cost per verified task.

### Code review (find → verify → report)

`/code-review` runs a **configurable multi-step review pipeline** over your
changes — the working diff by default, or PR-style against a base branch:

```
🐂 trail ❯ /code-review            # staged + unstaged + untracked
🐂 trail ❯ /code-review main       # everything vs. the merge base with main
🐂 trail ❯ /code-review steps      # show the configured pipeline
```

The default pipeline borrows the shape the strongest production reviewers
(Claude Code, Codex) converged on, with every reviewer running on a **fresh,
isolated agent** so nothing anchors the next step:

1. **find** — three recall-biased reviewers **in parallel**, each with a
   narrow lens: a line-by-line *diff scan*, a *removed-code* audit (what
   invariant did each deleted line enforce, and where is it re-established?),
   and a *callers* trace (which call sites does the change break?). All are
   told explicitly not to self-censor: every candidate with a nameable
   failure scenario goes through.
2. **verify** — an adversarial pass that tries to *refute* each candidate
   against the actual source, returning CONFIRMED / PLAUSIBLE / REFUTED with
   quoted evidence. Only CONFIRMED and PLAUSIBLE survive.
3. **report** — dedups, ranks most-severe first (P0–P3), caps the list, and
   emits structured findings: `file:line`, a one-line title, and the concrete
   failure scenario.

While the finders run, each one is a live **lane** — a themed status line with
what it's reading, its token spend, and its clock. Press **1-9** to watch any
lane's output stream, **esc** for the overview, **ctrl-c** to stop. Any step
can be split into parallel agents (or back) in Settings → Code review.

The findings then land **in the conversation** as a settled exchange, so the
natural next message — `fix 1 and 3` — hands them straight to the agent to
repair. Every step's prompt is editable: the pipeline lives in
`~/.oxen-harness/code-review.json` (add, remove, reorder, or rewrite steps),
with a full editor in the desktop app under **Settings → Code review**. The
desktop composer has the same pipeline behind its **Review** button.

### Parallel subagents (`spawn_agents`)

The model can delegate work from a chat or loop with `spawn_agents`: up to
six agents at a time, each with its own context and the tools you enabled.
Agents may delegate within the configured depth limit (two levels by default).
All descendants share token, request, and spawn budgets.

For read-only investigation, set `profile: "research"` on each agent spec. It
exposes only enabled `read_file`, `find_files`, `search_files`, `web_search`,
`web_fetch`, and `retrieve_original` tools. Shell, edits, delegation, custom
HTTP actions, UI and media tools are unavailable, even if the model tries to
call them. The profile persists through follow-ups and cold resumes; omission
(or `"full"`) preserves current behavior. Mixed-profile fleets are supported.
Research retains project instructions and the inherited system prompt, so the
savings come from smaller tool schemas, not discarded conventions. Web access
is still allowed: this is not an offline sandbox.

Ask naturally: “Review the filesystem code; split the work across a few agents.”

**CLI:** type `/agents` to open the chooser. Use ↑/↓ and Enter to watch a
working agent or read a finished answer. During a turn, the numbered live rows
show the current selection and where Enter sends your message. Navigation
works like Claude Code's agent view: with an empty composer, ↑/↓ walk the
agents, and Esc steps back to the main chat before it ever cancels the turn.

| Action | Control |
| --- | --- |
| Previous / next agent | ↑ / ↓ (empty composer) · Alt+← / Alt+→ (any time) |
| Jump to a numbered row | Alt+1–9 |
| Return to main chat | Esc while watching an agent · Alt+0 |
| Switch active fleets | Alt+[ / Alt+] |
| Send a direction to the watched agent | Enter |
| Stop the watched agent | Alt+X |

Once you have typed a draft, ↑/↓ belong to the draft again (caret row,
history); the Alt chords still switch, and each agent keeps its own draft.

`/agents list` prints stable short IDs. Use an ID or a unique name with
`/agents watch`, `read`, `show`, `stop`, or `patch`. Send text with
`/agents send <id> <message>`; continue a finished agent with
`/agents follow-up <id> <message>`. `/agents drafts` recovers unsent directions;
`/agents follow-up <id>` sends that agent's saved draft. `/agents help` shows examples. In terminals
that use Option for special characters, configure Option as Alt/Meta or use the
commands. Plain terminals print milestones and the agent list.

**Desktop:** the Agents strip under the thread keeps working and finished
agents together, with descendants indented. Click a row and the agent opens in
place of the thread column: its full transcript (the brief it was given, its
tool calls, its reply), a bar with its state and actions, and the same
composer as the chat. While it works, Enter sends a direction it picks up on
its next step; once it has finished, Enter follows it up and the agent runs
again. Esc, or the chip at the top left, returns to the chat, which keeps
streaming underneath. Step between agents with the arrows in the bar. Failed sends keep the draft; stop requests show “Stopping…” until
the agent settles. Scrolling upward pauses output following. Isolated edits
have **Review changes**, then **Apply changes** for the exact reviewed patch.
Conflicts leave the workspace unchanged.

**Isolation:** `isolate_edits: true` requires Git and fails if a checkout cannot
be created. Each lane starts with the current workspace, including uncommitted
files, and returns its committed and uncommitted changes as a saved patch.
Nested agents inherit that workspace; isolated follow-ups restore it. Nothing
is merged automatically. If capture fails, the checkout is retained for recovery.

**Batches:** `ask_model` and `map_agents` with `leaf: true` run tool-less calls
with the same cancellation, request admission, and history as other agents.
`map_agents` starts fresh by default. To resume, pass the returned `run_id`;
completed rows are reused only when their input content and configuration still
match. `refresh: true` recomputes them. Background work belongs to the turn
that started it; descendants finish their own children before returning.

### Resuming an expedition

Every session is saved to `~/.oxen-harness/history.sqlite`. When you quit, the
tombstone screen engraves your session id and the command to pick the trail
back up:

```
  Your trail journal was saved. Resume this expedition with:
    oxen-harness --resume 8f3c…
```

Resuming restores the full transcript (so the model keeps its memory) along with
that session's working directory and model; override either with `--workspace`
or `--model`. Inside a session, `/resume` opens a picker over this project's
recent trails (they are also listed in the banner), and a bare `--resume`
does the same before the REPL starts.

**Forks and rewinds.** `/fork` continues on a copy of the session, and
`/rewind` (pick a message, or `/rewind 3`) goes back to just before an earlier
message you sent — both leave the original trail complete and move you onto
the copy, so a wrong turn is retried without losing the record.

**Headless.** `oxen-harness -p "summarize src/lib.rs"` runs one turn with the
plain renderer and exits; with no prompt it reads stdin (`git diff | oxen-harness
-p`), so the agent slots into scripts and pipelines. A headless run cannot
answer a permission prompt, so anything the gate would ask about is declined;
add `--yolo` to run it in `bypass` mode for that one invocation (the warning
goes to stderr, so stdout stays the model's answer).

**Plain answers for scripts.** `oxen-harness -p --bare "name this branch: ..."`
makes one model call and prints the reply: no tools, no project instructions,
and no session saved, only a usage row. It uses the small model when one is set
and `--model` is not given. Add `--system "..."` to set the system prompt and
`--json-schema '{...}'` to get JSON back and nothing else. The reply is checked
against the schema (`type`, `enum`, `required`, `properties`,
`additionalProperties: false`, `items`, `minLength`, `maxLength`); a miss gets
one retry, then exit code 1.

**Session status.** An interactive session keeps
`~/.oxen-harness/sessions/<pid>.json` current while it runs, so a terminal
multiplexer or session board can tell what it is doing without reading the
screen. `status` is `busy`, `waiting` (on an approval or a question, named in
`waitingFor`) or `idle`; the file also holds `sessionId`, `cwd`, `lastPrompt`,
`lastMessage` and `statusUpdatedAt` in unix milliseconds. It is removed when
the session ends.

While a session waits, `pending` describes the request so an app can show it
and answer it: `kind` (`approval` or `question`), `question`, `multiSelect`,
and `options` in the order the terminal shows them, each with a `label` and a
`description`. An approval also has the `tool`, the `command`, and a `role` on
each option (`allow_once`, `allow_session`, `allow_project`, `trash`,
`allow_all`, `deny`), so nothing has to match a label. The answer goes in
through the terminal the session runs in: type an option's digit (1 for the
first) to pick it. In a `multiSelect` question a digit checks or unchecks its
option and Return sends the answer. Escape declines.

**A first message for a new session.** `oxen-harness --prompt "fix the flaky
test"` opens the interactive session with that message already sent. It is for
a launcher that collects the prompt before it opens the terminal. Unlike `-p`
the session stays open, and with `--resume <id>` it continues that session.

**Focused coding runs.** Use `oxen-harness --coding -p "Fix the failing parser test"`
for a fresh, unattended coding task. The agent gets a short prompt plus the
enabled file, search, shell, task-control and output retrieval tools. It keeps
project instructions, read-before-edit checks and normal permissions. Use
plain `-p` for web access, media, custom tools, skills or delegation. A
headless run omits the interactive question tool. With shell access, the coding
profile asks for checks of cleanup after partial failure and cancellation.
For parser changes it also asks for comparisons against a reference on
valid and mutated input.
When a model request hits a rate limit, `--coding` allows seven attempts
including the first request. Interactive sessions keep six. The coding
selection applies to this invocation only.

For a fresh `-p` run, `--context-window` and `--max-output-tokens` set the
token limits for the endpoint. The reply limit also reserves room when
compacting. `--reasoning-effort low` sets effort for the run and its
summaries. `--trajectory FILE` saves a new ATIF v1.6 trace with prompts,
tool inputs, results and token totals. Treat it as private.

### Benchmarks

List tasks with `oxen-harness eval` or run one with
`oxen-harness eval --run inclusive-bound --attempts 1`. Hosted runs use credits.

See the [benchmark guide](benchmarks/README.md) for Terminal-Bench, DeepSWE,
trace analysis and the Oxen Bench dashboard.

## Extending the agent

Three concepts cover everything the agent can be taught:

- **Tools are what the agent can *do*** — read a file, run a command, search
  the web, call your API. Every tool's name, description, and schema are sent
  to the model on every request.
- **Skills are what the agent *knows how to do*** — a workflow, a house style,
  a procedure, written as markdown. The model sees only each skill's name and
  one-line description, and pulls the full instructions into the conversation
  on demand via the built-in `skill` tool.
- **Rules are what the agent *must not do*** — a pattern to watch for and a
  correction to send when it appears. Rules cost nothing until they match, and
  an interrupting rule stops the model mid-sentence so the correction lands
  before the work does.

In the desktop app these are one group in Settings — **Teaching the agent** —
and each page opens with the trio so it's clear which of the three you're
looking at.

| You want the agent to… | Add a… | How |
|---|---|---|
| Run the same prompt often (`/review-pr 42`, `/standup`) | **Command** (a markdown template) | Drop `<name>.md` in `.oxen-harness/commands/` (or `~/.oxen-harness/commands/`) |
| Follow your release-notes format, review checklist, deploy runbook | **Skill** (markdown, no code) | Settings → Skills, or drop a `SKILL.md` folder |
| Stop reaching for `.unwrap()`, `--force`, or a generated directory | **Rule** (a regex + a sentence) | Settings → Rules, or `/rules add` |
| Call your internal API or webhook | **Custom tool** (no code) | Settings → Tools → New tool (HTTP POST) |
| Do something new on the machine (parse a format, drive a CLI…) | **Built-in tool** (Rust) | The recipe in [`AGENTS.md`](AGENTS.md#adding-a-built-in-tool) |

A command is one Markdown file: `.oxen-harness/commands/review-pr.md`
becomes `/review-pr`, its body is the prompt, and `$ARGUMENTS` (or `$1`, `$2`)
is filled from whatever follows the command. Existing `.claude/commands`
trees are read as-is, so a team's Claude Code commands work unchanged.

A skill is a folder holding a `SKILL.md` (the same shape as Claude Code skills):

```markdown
---
name: release-notes
description: Writes release notes from the git log in our house style.
---

1. Run `git log --oneline` since the last tag.
2. Group changes into Added / Fixed / Changed.
3. One crisp line per change — no commit hashes, no filler.
```

Add one from the desktop app (**Settings → Skills → New skill**), drop a folder
in `~/.oxen-harness/skills/<name>/` for a global skill, or commit one to a repo
at `.oxen-harness/skills/<name>/` so everyone who opens that project gets it.
The description is the trigger — write it like "does X, use when Y" — and tools
are referenced by their backticked names ("read it with `read_file`"), which
the desktop editor autocompletes and lints. This repo ships
[`add-a-tool`](.oxen-harness/skills/add-a-tool/SKILL.md), a skill that teaches
the agent to extend itself with new tools.

In the desktop app every enabled skill is also a slash command:
`/release-notes since v0.4` runs it straight away, even in a chat that was
already open when the skill was written.

Skills share as files. **Export** on a skill's page saves a `<name>.zip`
holding its folder, the layout claude.ai's "Upload skill" takes; unzipped, it
drops straight into `~/.codex/skills/` or `.claude/skills/`. **Import skill**
takes that zip, a `.skill` package, or a lone `SKILL.md`, so a skill written
for Claude or Codex works here as-is (extra frontmatter such as `license` or
`allowed-tools` is kept).

### Rules — catching mistakes as they're written

Some corrections don't belong in the system prompt. "Never use `.unwrap()`
here" is worth saying only when the model is about to write `.unwrap()`; the
rest of the time it's paying rent on every request for a situation that hasn't
come up. A rule inverts that: it sits dormant, watching the reply as it
streams, and speaks only when its pattern appears.

```jsonc
// ~/.oxen-harness/rules.json — yours, in every project
// <repo>/.oxen-harness/rules.json — the project's, committed and shared
{
  "rules": [
    {
      "name": "no-unwrap",
      "when": "\\.unwrap\\(\\)",     // a regular expression
      "scope": ["tool"],            // "tool" (tool-call arguments), "text" (prose), or both
      "message": "This project doesn't unwrap outside tests — return a Result.",
      "interrupt": true,            // throw the reply away and ask again
      "repeat": "once",             // or "after:5" rounds
      "prompt": "don't unwrap",     // what was asked for, if the model wrote it
      "sample": "x.unwrap()"        // a line it should catch, for the tester
    }
  ]
}
```

**What happens when one matches.** The rule's `message` is injected as a
`<system-reminder>` — the same channel the built-in correctives use — and the
model tries again. An `interrupt: true` rule (the default) also abandons the
reply in flight, so a bad edit is stopped while it's being written rather than
after it's applied. `interrupt: false` lets the reply finish and corrects
before the next step, which is right for style notes that aren't worth
discarding work over.

**Where to watch.** `scope: ["tool"]` matches the arguments the model writes
into a tool call — the earliest place a bad `edit_file` or `run_shell` becomes
visible, and usually what you want. `["text"]` matches its prose. Omit `scope`
to watch both.

**How often.** `"once"` (the default) fires a rule once per session: a reminder
the model has already seen and worked around is noise. `"after:5"` lets it
return after five more rounds, which suits rules the model tends to drift back
into.

**Writing good rules.** A rule is a regular expression, so it catches text, not
intent — which makes narrow, literal patterns the ones that work:

- Match something unambiguous: `\.unwrap\(\)`, `generated/`,
  `push\s+--force`, `TODO\(nobody\)`.
- Say what to do instead, not just what's wrong. "Return a Result" beats "don't
  unwrap" — the model has to act on it.
- Prefer `["tool"]` scope for anything about *changes*. A rule watching prose
  fires when the model merely discusses the thing.
- Expect false positives and choose `interrupt` accordingly. A pattern that
  fires on a legitimate mention costs a round trip each time it does.
- Patterns use Rust's [`regex`](https://docs.rs/regex) syntax: no lookahead, no
  backreferences. The editor tells you if a pattern won't compile — a rule that
  can't compile is skipped, so it protects nothing while looking like it does.

**Where to start.** Neither front end ships rules turned on — a rule that
interrupts is the kind of thing you want to have chosen — but both offer the
same short library, each entry saying what it catches and why:
**Settings → Rules** lists them with an Add button, and `/rules suggest` prints
them with `/rules suggest <name>` to take one.

**Or write it by talking to the model.** Regexes are the part of this people
bounce off, so **Settings → Rules → New rule** opens a conversation and the
terminal has `/rules draft <what you want>`:

```
/rules draft don't remove files from outside the project without asking
```

It's a back-and-forth, not a one-shot. The model's sentence streams as it
writes ("Watching for `rm` with a path that leaves the project root"), the rule
it produces appears as a card showing what it catches and what it deliberately
ignores, and the fields below fill in. Then you keep going — *"also catch mv"*,
*"make it stricter"*, *"just remind, don't interrupt"* — and each message
revises the rule on the table rather than starting over. The form and the
tester stay visible throughout, so the conversation is about something you can
see and edit yourself.

Reopening a rule picks the conversation back up: what you asked for is in the
thread, the rule you saved is the card under it, and the tester holds a line
this rule is actually about — so a follow-up revises what's on disk instead of
writing a stranger. That's what `prompt` and `sample` in the file are for; both
are optional, and a rule written by hand still resumes from the rule itself.

Every draft is checked before you see it: the model must supply an example its
pattern catches *and* a near-miss it shouldn't, and the harness runs both
through the real engine. A pattern that doesn't compile, misses its own
example, or is broad enough to catch the near-miss is retried once — visibly,
in the thread — and reported rather than saved if it fails again.

**Trying one before you trust it.** Both front ends run candidate patterns
through the *agent's own* regex engine, not the editor's, so what you see is
what will fire:

- **Desktop** — Settings → Rules. Type what the model might write and the
  match highlights in place, with the exact reminder the model would receive
  and what happens to the reply.
- **Terminal** — `/rules` lists what's in force, `/rules add` walks through
  writing one (and offers to test it), `/rules test <name>` runs a saved rule
  against text you paste (pre-filled with the sample it was written against), `/rules on|off <name>` and `/rules rm <name>` do the
  rest. Edits apply to the running session immediately.

Project rules travel with the repository and override a rule of yours with the
same name, so a team can standardise on "don't touch the generated client"
without anyone configuring anything.

## Contributing

This is a small, layered Rust workspace — you can hold the whole thing in your
head in an afternoon. [`CONTRIBUTING.md`](CONTRIBUTING.md) is the front door;
from there, [`ARCHITECTURE.md`](ARCHITECTURE.md) covers the layering and the
lifecycle of a turn, [`AGENTS.md`](AGENTS.md) is the contributor protocol — the
verification loop, project conventions, a codebase reading order, and the
add-a-built-in-tool recipe — and [`DOCUMENT-MAP.md`](DOCUMENT-MAP.md) indexes
every file.

## License

[Apache-2.0](LICENSE).

---

<p align="center">Powered by <a href="https://oxen.ai">Oxen.ai</a> 🐂</p>
