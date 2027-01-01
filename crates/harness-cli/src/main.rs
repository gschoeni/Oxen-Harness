//! `oxen-harness` — an interactive, streaming agentic coding REPL.
//!
//! This file is the entry point: parse the CLI surface ([`Args`] and the
//! `models`/`theme`/`loop`/`trace`/`oxen` subcommands), bootstrap a session
//! (endpoint, tools, store — see [`endpoint`]), and hand control to a REPL
//! driver in [`repl_loop`]. Turn execution lives in [`turn`], each `/command`
//! in its [`commands`] module, and the live bottom-pinned composer in [`live`].

mod almanac;
mod ansi;
mod approve;
mod ask;
mod attach;
mod brave;
mod canvas;
mod combo;
mod commands;
mod custom_commands;
mod diff;
mod endpoint;
mod event_lines;
mod fleet_sink;
mod fleet_ui;
mod graphics;
mod headless;
mod highlight;
mod interrupt;
mod live;
mod local;
mod markdown;
mod mcp;
mod media;
mod memory_gauge;
mod picker;
mod plan;
mod presence;
mod preview;
mod pricing;
mod queue;
mod render;
mod repl;
mod repl_loop;
mod screen;
mod speed;
mod spend;
mod theme;
mod training;
mod turn;
mod width;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use harness_agent::Agent;
use harness_store::SessionMeta;
use harness_tools::Workspace;

use crate::endpoint::{agent_config, build_tool_registry, open_store, resolve_endpoint, Endpoint};
use crate::repl_loop::{run_box_repl, run_classic_repl, ReplContext};
use crate::theme::Ui;
use crate::turn::{ends_mid_turn, live_enabled};

/// Interactive agentic coding harness powered by Oxen.ai.
#[derive(Debug, Parser)]
#[command(name = "oxen-harness", version, about)]
struct Args {
    #[command(flatten)]
    headless: headless::Headless,

    /// Model to use (any Oxen.ai chat-completions model with tool calling).
    #[arg(long)]
    model: Option<String>,

    /// Working directory the agent is scoped to (defaults to the current dir).
    #[arg(long)]
    workspace: Option<PathBuf>,

    /// Full API base URL, e.g. http://localhost:3001/api/ai.
    /// Overrides --host and the OXEN_BASE_URL/OXEN_HOST env vars.
    #[arg(long)]
    base_url: Option<String>,

    /// API host with optional port, e.g. localhost:3001. Expanded to a base URL
    /// (http for local hosts, https otherwise, with an /api/ai path).
    #[arg(long)]
    host: Option<String>,

    /// Resume a previous session by id (printed on the death screen when you
    /// quit). Restores that session's transcript, workspace, and model. Bare
    /// `--resume` opens a picker over this project's recent trails.
    #[arg(long, value_name = "SESSION_ID", num_args = 0..=1, default_missing_value = "")]
    resume: Option<String>,

    /// Start the interactive session with this first message already sent,
    /// as if it had been typed: `--prompt "fix the flaky test"`. For a
    /// launcher that collects the prompt before it opens the terminal. Unlike
    /// -p the session stays open. With --resume it continues that session.
    #[arg(long, value_name = "TEXT", conflicts_with = "print")]
    prompt: Option<String>,

    /// Print the conversation into the terminal's own scrollback, leaving out
    /// the screen that scrolls, folds, and searches it. Also
    /// `OXEN_HARNESS_INLINE=1`.
    #[arg(long)]
    inline: bool,

    /// Run one turn headlessly and exit, printing the model's reply on stdout:
    /// `-p "fix the flaky test"`. With no prompt, the whole of a piped stdin is
    /// the prompt. No banner, no session review — exit code 1 if the turn fails.
    #[arg(short = 'p', long, value_name = "PROMPT", num_args = 0..=1, default_missing_value = "")]
    print: Option<String>,

    /// Answer a -p prompt with one plain model call: no tools, no project
    /// instructions, no session saved. For scripts that want text back, such
    /// as naming or summarizing. Uses the small model when one is set and
    /// --model is not given.
    #[arg(long, requires = "print", conflicts_with_all = ["coding", "resume", "continue_last", "trajectory", "combo", "ignore_cap"])]
    bare: bool,

    /// System prompt for a --bare run.
    #[arg(long, requires = "bare", value_name = "TEXT")]
    system: Option<String>,

    /// Make a --bare run reply with JSON matching this JSON Schema, and print
    /// only that JSON. Checks type, enum, required, properties, items and
    /// string lengths; a reply that does not match gets one retry, then exit
    /// code 1.
    #[arg(long, requires = "bare", value_name = "SCHEMA")]
    json_schema: Option<String>,

    /// Focus a fresh -p turn on local code, search and shell tools. Keeps the permission gate.
    #[arg(long, requires = "print", conflicts_with_all = ["resume", "continue_last"])]
    coding: bool,

    /// Run this project check after --coding. Use "auto" to detect a known test runner.
    /// A failed check gets one repair attempt, including bounded diagnostics.
    #[arg(long, requires = "coding", value_name = "COMMAND")]
    verify: Option<String>,

    /// Run on a model combo: a saved one by name, or `plan=MODEL,implement=MODEL,review=MODEL`
    /// (also `verify=`, `fix=`, `smol=`, `auto`, `max=DOLLARS`). With -p the whole
    /// combo runs unattended and ends with a cost table by stage.
    #[arg(long, value_name = "NAME|SPEC", conflicts_with = "draft_model")]
    combo: Option<String>,

    /// Try this less expensive model first. Use --model for repairs if verification fails.
    #[arg(long, requires = "verify", conflicts_with = "local")]
    draft_model: Option<String>,

    /// Continue your most recent session — transcript, workspace, and model
    /// restored. Handy after a provider outage or lost internet: relaunch with
    /// -c and /retry the turn that died.
    #[arg(long = "continue", short = 'c', conflicts_with = "resume")]
    continue_last: bool,

    /// Run a local model with llama.cpp instead of a remote endpoint, by
    /// catalog id (e.g. qwen3-8b) or any downloaded model's id. Anything
    /// already on disk starts fully offline; a catalog model is downloaded
    /// first if needed. See `oxen-harness models list`.
    #[arg(long, value_name = "MODEL_ID")]
    local: Option<String>,

    /// Start in yolo permission mode, which bypasses every prompt: each
    /// edit, shell command, and git action runs without asking (circuit
    /// breakers still refuse). Applies to this run only — the saved default
    /// is untouched. Handy for `-p` runs, which cannot prompt and would
    /// otherwise decline anything gated.
    #[arg(long)]
    yolo: bool,

    #[command(subcommand)]
    command: Option<TopCommand>,
}

#[derive(Debug, clap::Subcommand)]
enum TopCommand {
    /// Serve Agent Client Protocol v1 over stdin/stdout for Paseo and editors.
    Acp {
        /// Print a ready-to-merge Paseo provider configuration and exit.
        #[arg(long)]
        paseo_config: bool,
    },
    /// Serve the native Oxen JSONL protocol over stdin/stdout.
    Rpc,
    /// Print what this build offers an app that drives it, as JSON: its
    /// version, the stdio protocols and their commands, and the options a
    /// launcher can rely on.
    Capabilities,
    /// Review Claude and Codex memories for this project without starting a model.
    Memories {
        #[command(subcommand)]
        action: Option<commands::memories::Action>,
    },
    /// List built-in editing tasks offline, or run them in isolated temporary workspaces.
    Eval(commands::eval::EvalArgs),
    /// Save an API key for an Oxen host (default hub.oxen.ai) to the oxen CLI's
    /// auth config, and point the harness at that host. Prompts for the key
    /// when --api-key is left out; keeps an existing key unless --force.
    Config(commands::config::ConfigArgs),
    /// Manage local models run with llama.cpp (list / pull / remove / path).
    Models {
        #[command(subcommand)]
        action: local::ModelsAction,
    },
    /// Manage on-device image models (list / pull / remove / path).
    Media {
        #[command(subcommand)]
        action: commands::media::MediaAction,
    },
    /// Manage themes (list / use / export / import / new).
    Theme {
        #[command(subcommand)]
        action: commands::theme::ThemeAction,
    },
    /// Analyze aggregate activity or export a conversation as an Oxen repo.
    Trace {
        #[command(subcommand)]
        action: commands::trace::TraceAction,
    },
    /// Version your harness config (~/.oxen-harness) with Oxen (init/snapshot/status).
    Oxen {
        #[command(subcommand)]
        action: commands::oxen::OxenAction,
    },
    /// Inspect or set a project's metadata, e.g. its remote Oxen repository
    /// (show / set-repo / clear-repo).
    Project {
        #[command(subcommand)]
        action: commands::project::ProjectAction,
    },
    /// Report spend from the usage ledger by model, stage, combo, session
    /// or day, or list a session's model calls (`usage explain <id>`).
    Usage(commands::usage::UsageArgs),
    /// Show the installed and latest versions and install a newer release
    /// from GitHub (`--check` only looks).
    Update(commands::update::UpdateArgs),
    /// Open the desktop app on a project directory (defaults to the current one).
    Ui {
        /// The project directory to open.
        path: Option<std::path::PathBuf>,
        /// Open the project's media gallery (generated images and videos).
        #[arg(long)]
        gallery: bool,
        /// Open a Settings page (e.g. `media`, `connection`, `tools`).
        #[arg(long, value_name = "PAGE")]
        settings: Option<String>,
        /// Resume a chat by session id (as printed on the death screen).
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Send this prompt in the app: in a new chat, or in the `--session`
        /// chat when one is given.
        #[arg(long, value_name = "TEXT")]
        prompt: Option<String>,
        /// Start the new chat on this local model (see `models list`); works
        /// offline. Combine with --prompt to send one right away.
        #[arg(long, value_name = "ID")]
        local: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Before anything that belongs to a run, like reaping its servers.
    if std::env::args().nth(1).as_deref() == Some(screen::guard::ARG) {
        return screen::guard::wait();
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    // Tag every outbound request (model calls, media, downloads) as the CLI's.
    harness_http::set_client_name("cli");

    // Load ~/.oxen-harness/.env into the environment (without overriding vars
    // already set) so saved API keys are available before anything reads them.
    harness_config::secrets::load();

    let mut args = Args::parse();
    let protocol = match args.command {
        Some(TopCommand::Acp { paseo_config: true }) => {
            return harness_rpc::print_paseo_config();
        }
        Some(TopCommand::Capabilities) => return harness_rpc::print_capabilities(),
        Some(TopCommand::Acp { .. }) => Some(harness_rpc::Mode::Acp),
        Some(TopCommand::Rpc) => Some(harness_rpc::Mode::Native),
        _ => None,
    };
    if let Some(mode) = protocol {
        if args.workspace.is_some()
            || args.base_url.is_some()
            || args.host.is_some()
            || args.local.is_some()
            || args.print.is_some()
            || args.prompt.is_some()
            || args.resume.is_some()
            || args.combo.is_some()
            || args.continue_last
            || args.yolo
            || args.inline
        {
            anyhow::bail!("stdio modes accept only --model before the command. Set the endpoint via OXEN_BASE_URL and pass cwd and session IDs through the protocol");
        }
        harness_runtime::connection::load();
        return harness_rpc::serve(mode, args.model).await;
    }

    // Surface a crash from the previous run — a fatal signal leaves no other
    // trace — then arm the handler for this one. Check-before-install, so the
    // old marker is read before it could be clobbered.
    if let Ok(marker) = harness_config::paths::last_crash_file() {
        if let Some(signal) = harness_crash::arm(&marker) {
            let log = harness_config::paths::errors_log().ok();
            harness_agent::errlog::record(
                log.as_deref(),
                "crashed",
                serde_json::json!({ "signal": signal }),
            );
            eprintln!(
                "note: the previous oxen-harness run crashed ({signal}) — \
                 details, if any, are in ~/.oxen-harness/errors.jsonl"
            );
        }
    }

    // A previous run that was killed rather than quit leaves its llama-server
    // behind, still holding a model's worth of memory. Reap any such orphan
    // before this run could add to it.
    let _ = harness_local::reap_stale_servers();
    // Local image models (`local/…` ids) run through this provider; nothing
    // loads until the first such generation. A broken catalog overlay only
    // costs local models, so it is reported rather than fatal.
    if let Err(e) = harness_media_local::install() {
        eprintln!("note: local image models are unavailable: {e}");
    }

    let theme = harness_theme::Store::open()
        .map(|s| s.load_active())
        .unwrap_or_default();
    let mut ui = Ui::detect(Arc::new(theme));
    // Subcommands that manage state and exit before the REPL.
    match args.command.take() {
        Some(TopCommand::Acp { .. } | TopCommand::Rpc | TopCommand::Capabilities) => {
            anyhow::bail!("protocol already selected")
        }
        Some(TopCommand::Memories { action }) => {
            let root = match args.workspace {
                Some(p) => p,
                None => std::env::current_dir()?,
            };
            return commands::memories::command(
                &open_store()?,
                Workspace::new(root)?.root(),
                action,
                None,
            )
            .await;
        }
        Some(TopCommand::Eval(eval)) => return commands::eval::run(&args, eval, &ui).await,
        Some(TopCommand::Models { action }) => return local::run_models(action, &ui).await,
        Some(TopCommand::Media { action }) => {
            return commands::media::handle_cli(action, &ui).await
        }
        Some(TopCommand::Theme { action }) => return commands::theme::run_theme(action, &ui).await,
        Some(TopCommand::Trace { action }) => {
            return commands::trace::run_trace(action, &ui, &args).await
        }
        Some(TopCommand::Oxen { action }) => return commands::oxen::run_oxen(action, &ui),
        Some(TopCommand::Project { action }) => return commands::project::run_project(action, &ui),
        Some(TopCommand::Config(args)) => return commands::config::run_config(args, &ui),
        Some(TopCommand::Update(args)) => return commands::update::run_cli(args, &ui).await,
        Some(TopCommand::Usage(usage)) => {
            return commands::usage::run_cli(&open_store()?, usage, &ui).await
        }
        Some(TopCommand::Ui {
            path,
            gallery,
            settings,
            session,
            prompt,
            local,
        }) => {
            let prompt = prompt.filter(|t| !t.trim().is_empty());
            let surface = if gallery {
                Some("gallery".to_string())
            } else if let Some(page) = settings {
                Some(format!("settings:{page}"))
            } else if prompt.is_some() || local.is_some() {
                // A chat: new (on a local model, with a first prompt) or the
                // resumed `--session`, sent the prompt.
                Some(format!(
                    "chat:{}",
                    serde_json::json!({ "local": local, "prompt": prompt, "session": session })
                ))
            } else {
                session.map(|id| format!("session:{id}"))
            };
            return commands::ui::run_ui(path, surface, &ui);
        }
        None => {}
    }

    let store = Arc::new(open_store()?);

    // A bare `--resume` (no id) asks which trail to pick up, before anything
    // else is built. Backing out of the picker sets out fresh.
    if args.resume.as_deref() == Some("") {
        let root = args
            .workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        // Sessions record the *canonical* workspace (that's what `Workspace`
        // stores), so match against the same form — otherwise `/tmp` finds
        // nothing that `/private/tmp` recorded.
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        args.resume = commands::resume::pick_at_startup(&store, &root, &ui);
    }

    // `--continue` is `--resume` pointed at the newest *native* session on
    // record. Imported transcripts (Claude Code / Cursor) share the store but
    // are review-only — they must never resume as a live agent.
    if args.continue_last {
        match store
            .list_sessions()?
            .into_iter()
            .find(|s| s.source.is_empty())
        {
            Some(latest) => args.resume = Some(latest.id),
            None => {
                eprintln!(
                    "\n{}",
                    ui.red("No previous expedition to continue — set out fresh.")
                );
                std::process::exit(1);
            }
        }
    } else if let Some(id) = &args.resume {
        // An explicitly named imported session gets a clear refusal instead of
        // silently replaying a foreign transcript with its workspace and model.
        let imported = store
            .list_sessions()?
            .into_iter()
            .find(|s| &s.id == id)
            .is_some_and(|s| !s.source.is_empty());
        if imported {
            eprintln!(
                "\n{}",
                ui.red("That session was imported for training-data review and can't be resumed.")
            );
            std::process::exit(1);
        }
    }

    // When resuming, the saved session supplies default workspace + model.
    let resume_meta = match &args.resume {
        Some(id) => match store.session_meta(id) {
            Ok(meta) => Some(meta),
            Err(e) => {
                eprintln!(
                    "\n{}",
                    ui.red("No trail journal found for that session id.")
                );
                eprintln!("  {}", ui.dim(&format!("{e}")));
                std::process::exit(1);
            }
        },
        None => None,
    };

    let workspace_root = match args.workspace.clone() {
        Some(p) => p,
        None => match resume_meta.as_ref() {
            Some(m) => PathBuf::from(&m.workspace),
            None => std::env::current_dir().context("could not determine current directory")?,
        },
    };
    let workspace = Workspace::new(&workspace_root)
        .with_context(|| format!("opening workspace {}", workspace_root.display()))?;

    // Resolve which model to run and how to reach it (cloud or a local
    // llama-server). The server guard is kept alive for the whole session —
    // dropping it shuts the background process down. A first run with nothing
    // persisted gets one model pick on the way through, but never in a
    // headless `-p` run nobody is watching.
    let interactive = args.print.is_none();
    let Endpoint {
        client,
        model,
        context_window,
        local_server,
    } = resolve_endpoint(&args, resume_meta.as_ref(), interactive, &ui).await;
    // A local session records itself as one, so a resume (here or in the
    // desktop) starts the local server instead of asking the hub.
    let session_mode = if local_server.is_some() {
        harness_store::MODE_LOCAL
    } else {
        ""
    };
    let is_local = local_server.is_some();
    if let Some(server) = local_server {
        local::hold(server);
    }

    // `-p --bare`: one model call and out, before tools, MCP servers, project
    // instructions or a session exist — none of which it uses.
    if args.bare {
        let code = commands::bare::run(client, model, is_local, &args, store.clone()).await;
        local::release();
        std::process::exit(code);
    }

    // Everything that needs the network gets kicked off here, the moment the
    // model is known, and is *never* awaited on the way to the first prompt:
    // the pricing catalog feeds the banner's spend row and the context
    // trailer's rate, and both read "not priced yet" without complaint.
    // A headless `-p` run shows neither figure, so it doesn't even ask.
    // Yesterday's rates price the banner right away; the fetch refreshes
    // them for the trailer and tomorrow's banner.
    let update_check = args
        .print
        .is_none()
        .then(commands::update::spawn_startup_check);
    if args.print.is_none() {
        pricing::seed_from_disk();
    }
    let warm_pricing = args.print.is_none().then(|| {
        tokio::spawn({
            let base_url = client.base_url().to_string();
            let model = model.clone();
            async move { pricing::warm_for(&base_url, &model).await }
        })
    });

    // Migrate any legacy plaintext keys out of connection.json into .env (the
    // shared store, already loaded into the env above) so web search and auth
    // work without re-entering keys.
    let _ = harness_runtime::connection::load();

    let base_url = client.base_url().to_string();
    let hub_base_url = endpoint::hub_base_url(&args);
    let mut mcp_problems = Vec::new();
    let mut tools = if args.coding {
        endpoint::coding_tools(&workspace, &harness_runtime::tools::load())
    } else {
        let mut tools = build_tool_registry(&workspace, &ui, &hub_base_url);
        mcp_problems = mcp::connect(&hub_base_url, &mut tools).await;
        tools
    };
    if !interactive {
        tools.remove(harness_tools::ASK_USER_TOOL);
        for problem in &mcp_problems {
            eprintln!("note: {problem}");
        }
    }
    let mut config = agent_config(&model, context_window, &tools, &workspace, &ui, args.coding);
    args.headless.apply(&mut config)?;
    config.remind_verification =
        args.coding && args.verify.is_none() && tools.get(harness_tools::RUN_SHELL_TOOL).is_some();
    let context_window = config.context_window;
    if args.yolo {
        // The gate is one shared Arc, so this reaches the resume factory, the
        // fleet spawner, and every subagent gate derived from it.
        if let Some(gate) = &config.permissions {
            gate.set_session_mode(harness_permissions::PermissionMode::Bypass);
        }
    }

    if !args.coding {
        endpoint::register_fleet_tool(&mut tools, &client, &config, &workspace, store.clone(), &ui);
    }

    // Everything a mid-session `/resume` needs to rebuild the agent on another
    // transcript. The client, tools, and config are all cheap to clone, so the
    // REPL gets a factory rather than a restart.
    let rebuild_agent = {
        let client = client.clone();
        let tools = tools.clone();
        let config = config.clone();
        let store = store.clone();
        let root = workspace.root().to_path_buf();
        move |session_id: &str| -> Result<Agent> {
            let mut agent = Agent::resume_from_store(
                client.clone(),
                tools.clone(),
                store.clone(),
                session_id.to_string(),
                config.clone(),
            )?;
            agent.set_rules(endpoint::stream_rules(&root));
            endpoint::set_fleet_session(session_id);
            endpoint::install_fork_slot(&mut agent);
            // A chat that was on a combo comes back at its stage.
            combo::restore(&mut agent);
            Ok(agent)
        }
    };

    // Resume an existing transcript, or strike out on a fresh session.
    let (mut agent, session, resumed_entries) = match &args.resume {
        Some(id) => {
            // A chat resumed onto a local server now lives there: record it,
            // so the next resume (or the desktop) starts the server too.
            if session_mode == harness_store::MODE_LOCAL {
                let recorded = store.set_session_model(
                    id,
                    &harness_store::SessionEndpoint {
                        model: &model,
                        base_url: &base_url,
                        mode: harness_store::MODE_LOCAL,
                        context_window: context_window.map(|w| w as i64),
                    },
                );
                if let Err(e) = recorded {
                    eprintln!("note: couldn't record the local model on session {id}: {e}");
                }
            }
            let mut agent =
                Agent::resume_from_store(client, tools, store.clone(), id.clone(), config)?;
            agent.set_rules(endpoint::stream_rules(workspace.root()));
            let entries = agent.messages().len();
            (agent, id.clone(), Some(entries))
        }
        None => {
            let session = store.create_session(&SessionMeta {
                workspace: workspace.root().display().to_string(),
                model: model.clone(),
                provider: "oxen".into(),
                base_url: base_url.clone(),
                mode: session_mode.into(),
                context_window: context_window.map(|w| w as i64),
                ..Default::default()
            })?;
            let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config)?;
            agent.set_rules(endpoint::stream_rules(workspace.root()));
            (agent, session, None)
        }
    };
    // The fleet tool registered before the session existed; now that lanes
    // have a session to charge, tell the spawner which — and let forked
    // lanes start from this agent's conversation.
    endpoint::set_fleet_session(&session);
    endpoint::install_fork_slot(&mut agent);
    // `--combo`, a resumed chat's own combo, or (for an interactive session
    // that named no model) the combo the user last picked.
    let adopt_default = interactive
        && args.resume.is_none()
        && args.model.is_none()
        && session_mode != harness_store::MODE_LOCAL;
    combo::startup(&mut agent, args.combo.as_deref(), adopt_default, &ui).await?;

    if interactive && args.resume.is_none() {
        if let Err(error) =
            commands::memories::run(&store, workspace.root(), Some(&ui), Some(&agent)).await
        {
            eprintln!("Memory onboarding unavailable ({error:#}). Try /memories again.");
        }
    }
    // `-p/--print`: one turn, straight to stdout, then out — before the banner,
    // the store scans, and the exit review, none of which a script wants.
    if let Some(arg) = args.print.as_deref() {
        // A headless run has no meter: memory warnings and stops go to
        // stderr as they happen (stdout stays the reply).
        let mut notices = harness_local::memory::subscribe();
        tokio::spawn(async move {
            while let Ok(n) = notices.recv().await {
                if n.level != harness_local::memory::NoticeLevel::Warn {
                    eprintln!("⚠ {}", n.message);
                }
            }
        });
        let Some(prompt) = commands::print::resolve_prompt(arg) else {
            eprintln!("--print needs a prompt: pass one as an argument or pipe it on stdin");
            std::process::exit(2);
        };
        if args.yolo {
            eprintln!("{}", commands::permissions::yolo_notice(&ui, false));
        }
        let mut trajectory = args.headless.reserve_trajectory()?;
        let run = commands::print::run(&mut agent, &ui, prompt, &args, workspace.root());
        let code = match &mut trajectory {
            Some(target) => target.capture(run, &store, &session, &model).await,
            None => run.await,
        };
        let export = trajectory.map(|target| target.export(&agent)).transpose();
        preview::shutdown().await;
        // `exit` runs no destructors: stop the local model now.
        local::release();
        export?;
        std::process::exit(code);
    }

    // A first run ever has no rates on disk: give the catalog fetch a moment
    // to land so the banner can show real spend, then move on regardless —
    // an endpoint that's slow (or down) costs a dash in one row, never the
    // first prompt. With rates on disk there is nothing to wait for.
    if let Some(warm) = warm_pricing.filter(|_| !pricing::is_warm()) {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(250), warm).await;
    }

    // The opening banner shows the all-time grand total spend across every model
    // and project (priced from the warmed cache; unpriced reads as `None` → "—").
    // Per-turn usage is priced and recorded as the session runs (see `handle_line`).
    // Same deal for the release check: a cached answer is instant, a cold
    // one gets a moment, and a slow GitHub just leaves the hint off.
    if let Some(check) = update_check {
        let _ = tokio::time::timeout(commands::update::BANNER_WAIT, check).await;
    }
    let recent = commands::resume::recent_trails(
        &store,
        workspace.root(),
        &session,
        commands::resume::BANNER_TRAILS,
    );
    let banner = theme::banner(
        &ui,
        &base_url,
        &model,
        &workspace.root().display().to_string(),
        &session,
        &theme::BannerFacts {
            tokens_used: commands::usage::total_tokens(&store),
            spend: commands::usage::total_spend(&store),
            weather: Some(almanac::weather()),
            recent: &recent,
            version: commands::update::banner_value(&ui, commands::update::known()),
        },
    );
    print!("{banner}");
    // From here on other tools can see what this session is doing.
    let _presence = presence::begin(&session, workspace.root());
    // No blank line after the banner: the idle prompt sets itself off with
    // one, and the cursor's own row is the spacer above the pinned meters.
    let mut notices = Vec::new();
    if args.yolo {
        notices.push(String::new());
        let notice = commands::permissions::yolo_notice(&ui, true);
        notices.extend(notice.lines().map(str::to_string));
    }
    if let Some(n) = resumed_entries {
        notices.push(String::new());
        let mid_turn = ends_mid_turn(agent.messages());
        notices.extend(commands::resume::restored_lines(&ui, n, mid_turn));
    }
    if !mcp_problems.is_empty() {
        notices.push(String::new());
        let problems = mcp_problems.iter();
        notices.extend(problems.map(|p| format!("  {} {}", ui.red("⚠"), ui.cream(p))));
    }
    for line in &notices {
        println!("{line}");
    }

    // Custom slash commands (Markdown templates under .oxen-harness/commands
    // and friends) are discovered once per workspace.
    custom_commands::install_for(workspace.root());

    // Shared per-run context (store, session, resume factory) for the REPL.
    let ctx = ReplContext::new(
        &store,
        &session,
        workspace.root(),
        &hub_base_url,
        &rebuild_agent,
    );

    // Interactive TTYs use the bordered, bottom-pinned box composer (multi-line,
    // history, queue) for both idle and in-turn input. Pipes, dumb terminals, and
    // an explicit `OXEN_HARNESS_CLASSIC_INPUT` fall back to the classic readline.
    let first = args.prompt.take().filter(|text| !text.trim().is_empty());
    let use_box = live_enabled(&ui) && std::env::var_os("OXEN_HARNESS_CLASSIC_INPUT").is_none();
    let result = if use_box {
        let _screen = owns_screen(&args)
            .then(|| screen::Session::open(&ui, &store, &session, &banner, notices));
        run_box_repl(&mut agent, &mut ui, &ctx, first).await
    } else {
        run_classic_repl(&mut agent, &mut ui, &ctx, first).await
    };

    // Labeling the run for the training-data export is opt-in (Ctrl-C then
    // `d` inside the REPL), so a plain exit never stops to ask.
    // Dev servers live in a process-wide manager (nothing drops it): stop them
    // explicitly so an `npm run dev` never outlives the expedition.
    preview::shutdown().await;
    local::release();
    result?;
    // `/update` installed a new binary: become it, on the same session. The
    // status file is removed first: `exec` runs no destructors, and the new
    // process has the same pid.
    presence::end();
    commands::update::relaunch_if_requested()
}

fn owns_screen(args: &Args) -> bool {
    cfg!(unix) && !args.inline && std::env::var_os("OXEN_HARNESS_INLINE").is_none()
}

#[cfg(test)]
mod tests {
    use super::Args;
    use clap::Parser;

    fn parse(argv: &[&str]) -> Args {
        Args::try_parse_from(argv).expect("valid arguments")
    }

    #[test]
    fn time_budget_is_opt_in_and_only_for_coding_runs() {
        let mut config = harness_agent::AgentConfig::default();
        assert_eq!(config.time_budget, None);
        let args = parse(&[
            "oxen-harness",
            "--coding",
            "-p",
            "fix",
            "--time-budget-secs",
            "900",
        ]);
        args.headless.apply(&mut config).unwrap();
        assert_eq!(
            config.time_budget,
            Some(std::time::Duration::from_secs(900))
        );
        assert_eq!(config.for_subagent().time_budget, None);
        assert!(
            Args::try_parse_from(["oxen-harness", "-p", "fix", "--time-budget-secs", "900"])
                .is_err()
        );
        assert!(Args::try_parse_from([
            "oxen-harness",
            "--coding",
            "-p",
            "fix",
            "--time-budget-secs",
            "0"
        ])
        .is_err());
    }

    #[test]
    fn explicit_limits_apply_to_a_fresh_headless_run_only() {
        let args = parse(&[
            "oxen-harness",
            "--context-window",
            "131072",
            "--max-output-tokens",
            "32768",
            "--reasoning-effort",
            "low",
            "--trajectory",
            "out.json",
            "-p",
            "fix",
        ]);
        let mut config = harness_agent::AgentConfig::default();
        args.headless.apply(&mut config).unwrap();
        assert_eq!(config.context_window, Some(131072));
        assert_eq!(config.effective_response_reserve(), 32768);
        assert_eq!(config.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(config.efforts.summary, config.reasoning_effort);
        let bad = parse(&[
            "oxen-harness",
            "-p",
            "fix",
            "--context-window",
            "8192",
            "--max-output-tokens",
            "9000",
        ]);
        assert!(bad.headless.apply(&mut config).is_err());
        for flags in [
            &["--context-window", "131072"][..],
            &["--max-output-tokens", "0", "-p", "fix"],
            &["--trajectory", "out.json", "-c", "-p", "fix"],
        ] {
            assert!(Args::try_parse_from(
                std::iter::once("oxen-harness").chain(flags.iter().copied())
            )
            .is_err());
        }
    }

    #[test]
    fn coding_is_explicit_and_requires_a_fresh_headless_turn() {
        assert!(Args::try_parse_from(["oxen-harness", "--coding"]).is_err());
        assert!(Args::try_parse_from(["oxen-harness", "--coding", "-p", "fix", "-c"]).is_err());
        assert!(Args::try_parse_from(["oxen-harness", "--coding", "-p", "fix"]).is_ok());
    }

    #[test]
    fn draft_and_comparison_need_a_verifier_and_a_candidate() {
        for flags in [
            &["--coding", "-p", "fix", "--draft-model", "small"][..],
            &["-p", "fix", "--verify", "auto"],
            &["trace", "analyze", "--baseline", "old.jsonl"],
            &["trace", "analyze", "--days", "0"],
            &["eval", "--draft-model", "small"],
        ] {
            assert!(
                Args::try_parse_from(std::iter::once("oxen-harness").chain(flags.iter().copied()))
                    .is_err(),
                "{flags:?}"
            );
        }
    }

    #[test]
    fn bare_runs_need_print_and_stay_clear_of_sessions() {
        let args = parse(&[
            "oxen-harness",
            "-p",
            "name this",
            "--bare",
            "--system",
            "Name things.",
            "--json-schema",
            "{}",
        ]);
        assert!(args.bare);
        assert_eq!(args.system.as_deref(), Some("Name things."));
        assert_eq!(args.json_schema.as_deref(), Some("{}"));
        for wrong in [
            &["oxen-harness", "--bare"][..],
            &["oxen-harness", "-p", "x", "--system", "s"],
            &["oxen-harness", "-p", "x", "--json-schema", "{}"],
            &["oxen-harness", "-p", "x", "--bare", "--coding"],
            &["oxen-harness", "-p", "x", "--bare", "--continue"],
            &["oxen-harness", "-p", "x", "--bare", "--combo", "fast"],
            &["oxen-harness", "-p", "x", "--bare", "--ignore-cap"],
        ] {
            assert!(Args::try_parse_from(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn print_takes_a_prompt_or_stands_alone() {
        // `-p "…"` carries the prompt; a bare `-p` is the read-stdin form
        // (empty, not absent — that's what tells the two apart).
        assert_eq!(
            parse(&["oxen-harness", "-p", "fix the flaky test"])
                .print
                .as_deref(),
            Some("fix the flaky test")
        );
        assert_eq!(
            parse(&["oxen-harness", "--print"]).print.as_deref(),
            Some("")
        );
        assert_eq!(parse(&["oxen-harness"]).print, None);
    }

    #[test]
    fn a_first_prompt_opens_the_session_and_is_not_a_print_run() {
        let args = parse(&["oxen-harness", "--prompt", "fix the flaky test"]);
        assert_eq!(args.prompt.as_deref(), Some("fix the flaky test"));
        assert_eq!(args.print, None);
        // It continues a resumed session, and a leading dash is still text.
        let args = parse(&["oxen-harness", "--resume", "8f3c", "--prompt=-v is broken"]);
        assert_eq!(args.prompt.as_deref(), Some("-v is broken"));
        assert!(Args::try_parse_from(["oxen-harness", "-p", "x", "--prompt", "y"]).is_err());
    }

    #[test]
    fn resume_takes_an_id_or_opens_the_picker() {
        assert_eq!(
            parse(&["oxen-harness", "--resume", "8f3c"])
                .resume
                .as_deref(),
            Some("8f3c")
        );
        // Bare `--resume` is the picker form.
        assert_eq!(
            parse(&["oxen-harness", "--resume"]).resume.as_deref(),
            Some("")
        );
        assert_eq!(parse(&["oxen-harness"]).resume, None);
        // `--continue` still refuses to share the wagon with `--resume`.
        assert!(Args::try_parse_from(["oxen-harness", "-c", "--resume", "8f3c"]).is_err());
    }

    #[test]
    fn yolo_is_off_unless_asked_for() {
        assert!(!parse(&["oxen-harness"]).yolo);
        assert!(parse(&["oxen-harness", "--yolo"]).yolo);
        // It composes with the headless form — the run that needs it most.
        let args = parse(&["oxen-harness", "--yolo", "-p", "fix the flaky test"]);
        assert!(args.yolo);
        assert_eq!(args.print.as_deref(), Some("fix the flaky test"));
    }
}
