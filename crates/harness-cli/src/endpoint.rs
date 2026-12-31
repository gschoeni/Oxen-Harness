//! Session bootstrap: resolve the inference endpoint (cloud or a local
//! llama-server), assemble the tool registry and agent config, and open the
//! history store. Everything `main` needs between parsing the CLI arguments
//! and constructing the [`Agent`](harness_agent::Agent).

use std::io::IsTerminal;
use std::sync::Arc;

use anyhow::{Context, Result};
use harness_agent::{AgentConfig, RetryPolicy};
use harness_llm::OxenClient;
use harness_store::{HistoryStore, SessionMeta};
use harness_tools::{ToolRegistry, Workspace};

use crate::picker::{self, Choice};
use crate::theme::Ui;
use crate::{ask, canvas, commands, local, Args};

/// The resolved inference endpoint for a session: the model, a client bound to
/// it, the context window to budget against (a local server's real size, else
/// derived from the model name), and — for `--local` — the llama-server process
/// to keep alive for the session's lifetime.
pub(crate) struct Endpoint {
    pub(crate) client: OxenClient,
    pub(crate) model: String,
    pub(crate) context_window: Option<usize>,
    pub(crate) local_server: Option<harness_local::LocalServer>,
}

/// Resolve which model to run and how to reach it.
///
/// `--local <id>` runs a model on this machine via llama.cpp. Nothing else
/// starts one: the last local model the user picked is remembered, never
/// auto-loaded, so a plain launch can't commit a model's worth of memory
/// unasked. Anything else connects to a remote Oxen.ai-style endpoint. A
/// `--local` that can't start — or an unreachable cloud endpoint — prints the
/// death screen and exits.
///
/// `interactive` is false for the runs nobody is watching (`-p`):
/// they never get the first-run model pick, however empty the config is.
/// The Oxen endpoint this run talks to: --base-url > --host > the saved host
/// override (connection.json, set via `/auth host` or the desktop Settings) >
/// env (OXEN_BASE_URL / OXEN_HOST) > default Oxen.ai endpoint. The last three
/// are `effective_base_url`'s resolution — the same one the desktop uses, so
/// both hosts reach the same place. A chat on a local model still generates
/// media and picks repositories here, never on its llama-server.
pub(crate) fn hub_base_url(args: &Args) -> String {
    args.base_url
        .clone()
        .or_else(|| args.host.as_deref().map(harness_llm::base_url_from_host))
        .unwrap_or_else(|| {
            harness_runtime::connection::effective_base_url(&harness_runtime::connection::load())
        })
}

pub(crate) async fn resolve_endpoint(
    args: &Args,
    resume_meta: Option<&SessionMeta>,
    interactive: bool,
    ui: &Ui,
) -> Endpoint {
    // A cloud client + model, honoring the persisted dropdown selection when
    // nothing is given on the CLI.
    let cloud = |ui: &Ui| -> Endpoint {
        let model = args
            .model
            .clone()
            .or_else(|| resume_meta.map(|m| m.model.clone()))
            .unwrap_or_else(harness_runtime::models::selected);

        let base_url = hub_base_url(args);
        let client = match OxenClient::connect(base_url.clone(), &model) {
            Ok(c) => c,
            // No key resolves anywhere — offer the masked `/auth` entry card
            // right here so a first run can be authenticated without leaving.
            // Headless runs (`-p`) never prompt: the card would print to stdout
            // and there is nobody to answer it.
            Err(e) => {
                let key = interactive
                    .then(|| commands::auth::prompt_for_missing_key(ui, &base_url))
                    .flatten();
                match key {
                    Some(key) => OxenClient::new(base_url, key, &model),
                    None => {
                        eprintln!("\n{}", ui.red(&ui.death()));
                        eprintln!("  {}", ui.dim(&format!("The trail guide says: {e}")));
                        eprintln!(
                        "  {}",
                        ui.dim("Set OXEN_API_KEY, or log in with the `oxen` CLI, then set out again.")
                    );
                        std::process::exit(1);
                    }
                }
            }
        };
        // The catalog-reported context window when a prior fetch has cached
        // it; `None` falls back to the name-derived table in `harness-agent`.
        let context_window = harness_local::limits::context_window(&model);
        Endpoint {
            client,
            model,
            context_window,
            local_server: None,
        }
    };

    // A local model runs on an explicit `--local <id>`, or when `--model`
    // or the resumed chat names a model installed on this disk (sending its
    // name to the hub only earns a 404). The persisted `active_local` (what
    // `/model` last picked) is never auto-started: a cold launch must not
    // commit a model's worth of memory the user didn't ask for this time.
    let named_local = || {
        let named = args
            .model
            .clone()
            .or_else(|| resume_meta.map(|m| m.model.clone()))?;
        crate::local::installed_local(&named)
    };
    let Some(local_id) = args.local.clone().or_else(named_local) else {
        return first_run_pick(cloud(ui), args, interactive, ui).await;
    };

    match local::start_for(&local_id, ui).await {
        Ok((server, alias)) => {
            let client = OxenClient::new(server.base_url(), "local", &alias);
            Endpoint {
                client,
                model: alias,
                // Budget against the server's actual context size (smaller than
                // the model's theoretical max).
                context_window: Some(server.context_size() as usize),
                local_server: Some(server),
            }
        }
        Err(e) => {
            eprintln!("\n{}", ui.red(&ui.death()));
            eprintln!("  {}", ui.dim(&format!("The trail guide says: {e:#}")));
            std::process::exit(1);
        }
    }
}

/// Whether the command line leaves the model open to a first-run pick: no
/// `--model`, no resumed session (which carries its own), and no `--local`.
fn model_is_unspecified(args: &Args) -> bool {
    args.model.is_none() && args.resume.is_none() && !args.continue_last && args.local.is_none()
}

/// Whether anything is persisted from a previous run — a selected cloud model,
/// a curated catalog, or an activated local model. Anything at all here means
/// the user has chosen before and is never asked again.
fn nothing_persisted() -> bool {
    let cfg = harness_runtime::models::load();
    cfg.selected.trim().is_empty() && cfg.custom.is_empty() && cfg.active_local.trim().is_empty()
}

/// How many models the first-run card may offer: enough to browse, never
/// taller than the terminal — the picker redraws by line count, so a card that
/// doesn't fit on screen smears stale rows into the scrollback. The endpoint
/// lists dozens of models; `/model` is where you see them all.
fn first_run_capacity() -> usize {
    let rows = crossterm::terminal::size()
        .map(|(_, h)| h as usize)
        .unwrap_or(24);
    rows.saturating_sub(12).clamp(4, 10)
}

/// The endpoint's agent models (`agents`, newest release first) as picker rows
/// described from its catalog, capped at `cap` rows.
///
/// [`harness_core::DEFAULT_MODEL`] leads the list when the endpoint serves it,
/// so the cursor opens on the model this run would otherwise have used anyway.
fn first_run_rows(
    hits: Vec<harness_local::source::OxenModelHit>,
    agents: &[harness_local::agent_models::AgentModel],
    cap: usize,
) -> Vec<Choice> {
    let mut chat: Vec<(usize, harness_local::source::OxenModelHit)> = hits
        .into_iter()
        .filter_map(|h| {
            let rank = if h.id == harness_core::DEFAULT_MODEL {
                0
            } else {
                1 + agents.iter().position(|a| a.id == h.id)?
            };
            Some((rank, h))
        })
        .collect();
    chat.sort_by_key(|(rank, _)| *rank);
    chat.truncate(cap);
    chat.into_iter()
        .map(|(_, h)| {
            let recommended = if h.id == harness_core::DEFAULT_MODEL {
                " ← recommended"
            } else {
                ""
            };
            let price = h
                .pricing
                .as_ref()
                .and_then(crate::pricing::format_rate)
                .map(|r| format!(" · {r}"))
                .unwrap_or_default();
            let maker = if h.developer.is_empty() {
                String::new()
            } else {
                format!(" · {}", h.developer)
            };
            Choice::new(h.id, format!("{}{maker}{price}{recommended}", h.name))
        })
        .collect()
}

/// A first run with nothing chosen yet asks, once, which model to ride —
/// instead of silently defaulting and leaving the choice buried in `/model`.
///
/// Runs *after* the endpoint (and so the API key) resolves, since the catalog
/// is fetched from that endpoint. Anything that goes wrong — no catalog, an
/// empty one, a cancelled picker — quietly keeps today's default.
async fn first_run_pick(endpoint: Endpoint, args: &Args, interactive: bool, ui: &Ui) -> Endpoint {
    if !interactive
        || !model_is_unspecified(args)
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
        || !nothing_persisted()
    {
        return endpoint;
    }
    let base_url = endpoint.client.base_url().to_string();
    let token = harness_runtime::connection::effective_api_key(&base_url);
    let hits = harness_local::source::oxen_search_models(
        &base_url,
        "",
        (!token.trim().is_empty()).then_some(token.as_str()),
    )
    .await
    .unwrap_or_default();
    // The search above is what brought this list up to date.
    let agents = harness_local::agent_models::load(&base_url);
    let options = first_run_rows(hits, &agents, first_run_capacity());
    let picked = picker::select(
        ui,
        "Model",
        "First trail out — which model should pull the wagon? \
         (or type any model id; /model lists them all later)",
        &options,
        false,
    )
    .ok()
    .flatten()
    .and_then(|sel| sel.into_iter().next())
    .map(|id| id.trim().to_string())
    .filter(|id| !id.is_empty());
    let Some(model) = picked else {
        return endpoint;
    };
    // Persist the selection so the next launch (here and in the desktop
    // dropdown) never asks again. A model the endpoint doesn't list as an
    // agent is saved too, so it stays pickable after a switch away from it.
    let listed = harness_runtime::models::catalog()
        .iter()
        .any(|m| m.id == model && m.hosted);
    if !listed {
        let name = options
            .iter()
            .find(|o| o.label == model)
            .map(|o| o.description.split(" · ").next().unwrap_or_default())
            .unwrap_or_default()
            .trim()
            .to_string();
        let _ = harness_runtime::models::add(&model, &name);
    }
    let _ = harness_runtime::models::set_selected(&model);
    println!("  {} {}", ui.brown("🐂 yoked to"), ui.accent(&model),);
    println!("  {}", ui.dim("change it any time with /model"));
    Endpoint {
        client: endpoint.client.with_model(&model),
        context_window: harness_local::limits::context_window(&model),
        model,
        local_server: endpoint.local_server,
    }
}

/// A fixed roster keeps the request prefix stable for the whole turn.
pub(crate) fn coding_tools(
    workspace: &Workspace,
    prefs: &harness_runtime::tools::ToolPrefs,
) -> ToolRegistry {
    let mut tools = editing_tools(workspace, true);
    prefs.apply_to_registered(&mut tools);
    tools
}

pub(crate) fn editing_tools(workspace: &Workspace, shell: bool) -> ToolRegistry {
    let mut names = vec![
        harness_tools::READ_FILE_TOOL,
        harness_tools::EDIT_FILE_TOOL,
        harness_tools::WRITE_FILE_TOOL,
        harness_tools::FIND_FILES_TOOL,
        harness_tools::SEARCH_FILES_TOOL,
        harness_tools::RETRIEVE_ORIGINAL_TOOL,
    ];
    if shell {
        names.extend([
            harness_tools::RUN_SHELL_TOOL,
            harness_tools::TASK_OUTPUT_TOOL,
            harness_tools::KILL_TASK_TOOL,
        ]);
    }
    ToolRegistry::default_for_workspace(workspace.clone()).only(&names)
}

pub(crate) fn coding_prompt(root: &std::path::Path, tools: &ToolRegistry) -> String {
    let mut text = format!(
        "You are Oxen, working unattended in {}. Follow the task and project instructions. \
         Read named paths directly. Batch independent calls in one reply. Use ranges for distant lines \
         or symbol for one definition. Read target lines before editing. Omit line numbers in replacements. \
         Check edit previews. Reopen files only for missing evidence. Preserve unrelated work. \
         Respect permission denials. Avoid destructive actions. ",
        root.display()
    );
    if tools.get(harness_tools::RUN_SHELL_TOOL).is_some() {
        text.push_str(
            "Reproduce the issue and run relevant checks. Inspect their output and preserve exit codes through pipelines. \
             Save a usable result early. After the last edit, test from a fresh caller with the exact requested \
             command or public API. Check defaults, invalid call order and exact output format where relevant. \
             For resource lifetimes, test failure after partial progress on the project's configured backends \
             with warnings as errors. Check immediate cleanup of nested resources, including suspended \
             iterators. For cancellation, include pending work and cleanup that itself awaits. \
             For parsers, compare acceptance and output with a reference implementation on valid \
             samples and single-token mutations around delimiters in each input mode. \
             Keep checks focused on the requested behavior. ",
        );
    }
    text.push_str(
        "Complete the work before replying. Summarize changes, checks and any unverified behavior.",
    );
    text
}

/// The CLI's tool set: the workspace file/shell/git/web tools, plus the
/// interactive question picker and the canvas document viewer wired to their CLI
/// front ends, with the user's saved tool preferences and skills applied — the
/// same setup the desktop app builds, so sessions behave identically.
/// `hub_base_url` is the Oxen endpoint ([`hub_base_url`]), not the chat
/// model's: media generation always goes to the hub.
pub(crate) fn build_tool_registry(
    workspace: &Workspace,
    ui: &Ui,
    hub_base_url: &str,
) -> ToolRegistry {
    let mut tools = ToolRegistry::default_for_workspace(workspace.clone());
    // Let the agent interview the user via the interactive terminal picker.
    tools.register_typed(harness_tools::AskUserTool::new(Arc::new(
        ask::CliAsker::new(ui.clone()),
    )));
    // Show documents in the canvas: write them to disk, open web docs in the
    // browser, and preview text docs inline.
    tools.register_typed(harness_tools::CanvasTool::new(
        Arc::new(canvas::CliCanvasSink),
        workspace.clone(),
    ));
    // Image/video generation: chips the composer staged resolve through the
    // shared registry, results land in the project's media library, and a
    // call over the user's budget asks through the same terminal picker.
    let asker: Arc<dyn harness_tools::QuestionAsker> = Arc::new(ask::CliAsker::new(ui.clone()));
    let media_ctx = harness_media::MediaContext::new(
        crate::preview::SESSION_KEY,
        workspace.root(),
        harness_runtime::media::prefs_for(workspace.root()),
        harness_runtime::media::api_for(hub_base_url),
        crate::media::refs(),
        crate::media::library(workspace.root()),
        Arc::new(harness_media::AskerSpendConfirm(asker.clone())),
    )
    // `/repository` switches where the next generation goes.
    .with_destination(harness_runtime::media::destination_resolver(
        workspace.root().to_path_buf(),
    ))
    .with_asides(tools.asides());
    let (media_models, generate_image, generate_video, media_status) =
        harness_media::session_tools(media_ctx);
    tools.register_typed(media_models);
    tools.register_typed(generate_image);
    tools.register_typed(generate_video);
    tools.register_typed(media_status);
    // How well the user knows this codebase (from the desktop's study game),
    // so the agent can pitch its explanations.
    tools.register_typed(harness_study::UnderstandingTool::new(workspace.root()));
    // `open_file` (the desktop's file-viewer panel) is deliberately NOT
    // registered: the terminal has no viewer surface, and a host-surface tool
    // that can't surface anything would just mislead the model (the prompt
    // gates on registration, so the CLI's model never hears about it).
    // Dev servers for live preview: the terminal can't embed a browser, so the
    // trio registers with a status-remembering sink and `/preview` opens the
    // app in the user's browser. (No screenshot/console sight tools here.)
    let (start_server, stop_server, server_logs) = harness_preview::session_tools(
        crate::preview::manager(),
        crate::preview::SESSION_KEY,
        workspace.root(),
        Arc::new(crate::preview::CliPreviewSink),
    );
    tools.register_typed(start_server.with_verify_hint(
        "The user can open the running app in their browser with /preview — \
         mention that. Check dev_server_logs after exercising the app.",
    ));
    tools.register_typed(stop_server);
    tools.register_typed(server_logs);
    // Honor the user's saved tool preferences (Settings → Tools in the desktop
    // app): custom HTTP tools register, disabled tools drop, and description
    // overrides layer into the definitions the model sees.
    harness_runtime::tools::load().apply(&mut tools);
    // Skills load on demand through the `skill` tool; it's only registered when
    // the user has enabled skills, so an empty set costs no prompt tokens.
    if let Some(skill_tool) = harness_runtime::skills::enabled_tool(workspace.root()) {
        tools.register_typed(skill_tool);
    }
    tools
}

/// The session's fleet spawner, kept reachable so `/model` and `/login` can
/// point future subagents at a swapped model/client (see [`update_fleet_endpoint`]).
/// A process-wide slot is honest here: the CLI runs exactly one session, one
/// agent, one spawner — the same reasoning behind [`crate::fleet_ui::FleetHub::global`].
static FLEET_SPAWNER: std::sync::OnceLock<Arc<harness_agent::FleetSpawner>> =
    std::sync::OnceLock::new();

/// Register the `spawn_agents` fleet tool on a finished registry. The spawner
/// snapshots the registry *before* the tool registers — subagents get every
/// tool except the fleet itself (one fan-out level deep) — and lanes render
/// through the shared hub: the live composer's pinned block during interactive
/// turns, an in-place painter in cooked mode. Prefs re-apply afterward so a
/// user-disabled `spawn_agents` stays off.
pub(crate) fn register_fleet_tool(
    tools: &mut ToolRegistry,
    client: &harness_llm::OxenClient,
    config: &AgentConfig,
    workspace: &Workspace,
    usage_store: Arc<HistoryStore>,
    ui: &Ui,
) {
    let spawner = Arc::new(
        harness_agent::FleetSpawner::new(client.clone(), tools.clone(), config.clone())
            .with_workspace(workspace.root())
            .with_store(usage_store),
    );
    // Keep a handle so a later model/endpoint swap reaches future subagents;
    // set_or_ignore, since a session registers exactly once.
    let _ = FLEET_SPAWNER.set(spawner.clone());
    let sink: Arc<dyn harness_agent::fleet::FleetSink> = Arc::new(
        crate::fleet_sink::CliFleetSink::new(ui.clone(), spawner.tree().clone()),
    );
    spawner.register_tools(tools, sink);
    // The session's task registry, for `/tasks`.
    if let Some(tasks) = tools.background_tasks().cloned() {
        let _ = TASKS.set(tasks);
    }
    harness_runtime::tools::load().apply(tools);
    spawner.set_agent_policy(tools);
}

/// Tell the session's fleet spawner which session its lanes spend for, so
/// their usage lands in that thread's ledger (the tool registers before the
/// session exists, and `/resume` moves to another). A no-op when the fleet
/// tool isn't registered.
pub(crate) fn set_fleet_session(session: &str) {
    if let Some(spawner) = FLEET_SPAWNER.get() {
        spawner.set_session(session);
    }
}

/// The session's background-task registry (the CLI runs one session), for
/// `/tasks`.
static TASKS: std::sync::OnceLock<Arc<harness_tools::tasks::BackgroundTasks>> =
    std::sync::OnceLock::new();

pub(crate) fn background_tasks() -> Option<Arc<harness_tools::tasks::BackgroundTasks>> {
    TASKS.get().cloned()
}

/// The lanes running right now in this session's fleets (empty when the
/// fleet tool isn't registered).
pub(crate) fn live_lanes() -> Vec<harness_agent::LiveLaneInfo> {
    FLEET_SPAWNER
        .get()
        .map(|spawner| spawner.tree().live())
        .unwrap_or_default()
}

/// Hand a running lane a message for its next round; `false` when no such
/// lane is running.
pub(crate) fn interject_lane(id: &str, text: impl Into<String>) -> bool {
    FLEET_SPAWNER
        .get()
        .is_some_and(|spawner| spawner.tree().interject(id, text))
}

/// Let `fork: true` lanes start from this agent's conversation (see
/// `Agent::set_fork_slot`). A no-op when the fleet tool isn't registered.
pub(crate) fn install_fork_slot(agent: &mut harness_agent::Agent) {
    if let Some(spawner) = FLEET_SPAWNER.get() {
        agent.set_fork_slot(spawner.fork_slot());
    }
}

/// Point the session's fleet spawner at a swapped client and/or model, so a
/// `spawn_agents` fleet launched after a `/model` or `/login` runs on the new
/// endpoint rather than the one captured when the tool was registered. A no-op
/// when the fleet tool isn't registered (the user disabled it).
pub(crate) fn update_fleet_endpoint(client: Option<&OxenClient>, model: Option<&str>) {
    let Some(spawner) = FLEET_SPAWNER.get() else {
        return;
    };
    if let Some(client) = client {
        spawner.set_client(client.clone());
    }
    if let Some(model) = model {
        spawner.set_model(model);
    }
}

/// Bring the fleet spawner in line with `agent` as it is now (its client,
/// model, limits, roles and combo stage), after anything that moves it.
pub(crate) fn follow_fleet(agent: &harness_agent::Agent) {
    if let Some(spawner) = FLEET_SPAWNER.get() {
        spawner.follow(agent);
    }
}

/// The agent configuration for a CLI session: model + window, a system prompt
/// gated on which tools actually survived the user's preferences (so the model
/// is never told about web search or the canvas when they're disabled), an
/// attachment root so images/PDFs are stored on disk rather than inlined, and
/// the permission gate wired to the terminal approval prompt.
pub(crate) fn agent_config(
    model: &str,
    context_window: Option<usize>,
    tools: &ToolRegistry,
    workspace: &Workspace,
    ui: &Ui,
    coding: bool,
) -> AgentConfig {
    let conventions = harness_runtime::context_files::discover(workspace.root());
    // Path-scoped conventions stay out of the prompt; the fs tools surface
    // them the first time the model touches a file they govern.
    if let Some(files) = tools.files() {
        files.set_rules(conventions.path_rules());
    }
    let instructions = if coding {
        coding_prompt(workspace.root(), tools)
    } else {
        harness_agent::system_prompt_with_env(
            harness_agent::OptionalTools::from_registry(tools)
                .with_agents(harness_runtime::tools::load().is_enabled(harness_agent::FLEET_TOOL)),
            workspace.root(),
        )
    };
    let system_prompt = format!(
        "{instructions}{}{}{}",
        // What MCP servers say about themselves, then the repository's own
        // conventions (AGENTS.md and friends), then the user's project
        // metadata: general to specific, most authoritative last.
        crate::mcp::prompt_section(),
        conventions.prompt_section(),
        harness_runtime::project::prompt_section(workspace.root())
    );
    let limits = harness_runtime::limits::load();
    let retry = if coding {
        RetryPolicy::unattended()
    } else {
        RetryPolicy::default()
    };
    AgentConfig {
        model: model.to_string(),
        context_window,
        // The catalog-reported reply ceiling, when a fetch has cached it
        // (misses for local aliases — they fall back to the reserve).
        max_output_tokens: harness_local::limits::max_output_tokens(model),
        // Whether the model takes pictures at all (a text-only model — any
        // local one — gets notes in place of images, never a rejected
        // request).
        accepts_images: harness_local::limits::accepts_images(model),
        system_prompt: Some(system_prompt),
        attachment_root: Some(workspace.root().to_path_buf()),
        initial_attachments: harness_runtime::project::binary_context_paths(workspace.root()),
        // Context compression (off/audit/on) per the user's saved preference.
        compression: harness_runtime::compression::mode(),
        // Retry attempts and failed turns append to ~/.oxen-harness/errors.jsonl
        // so a developer can dig into what the endpoint said later.
        error_log: harness_config::paths::errors_log().ok(),
        // Every model call appends its size, cache-prefix classification,
        // latency, and reported usage to ~/.oxen-harness/requests.jsonl.
        request_log: harness_config::paths::requests_log().ok(),
        // Spend limits + summary routing from ~/.oxen-harness/limits.json.
        budget: limits
            .max_session_tokens
            .map(harness_agent::SessionBudget::new),
        // A snapshot of the workspace before each turn's first edit, so a
        // rewind can restore the files along with the conversation.
        checkpoints: limits
            .checkpoints_enabled()
            .then(|| harness_agent::TurnCheckpoints::for_workspace(workspace.root()))
            .flatten(),
        // One wallet for every subagent of a turn, shared with the fleet
        // spawner built from this config.
        tree: Some(Arc::new(harness_agent::TreeBudget::new(
            harness_agent::TreeLimits {
                max_tokens: limits
                    .max_tree_tokens
                    .map(|n| n as u64)
                    .unwrap_or(harness_agent::TreeLimits::default().max_tokens),
                max_parallel: limits
                    .max_tree_parallel
                    .unwrap_or(harness_agent::TreeLimits::default().max_parallel),
                ..Default::default()
            },
        ))),
        // Route the work that doesn't need the session model: compaction
        // summaries and fleet/review lanes.
        roles: harness_agent::ModelRoles {
            smol: limits.smol_model,
            summary: limits.summary_model,
            study: limits.study_model,
        },
        // Side work thinks lightly; a refused level is retried without one.
        efforts: harness_agent::RoleEfforts {
            summary: limits.reasoning_effort.summaries,
            side: limits.reasoning_effort.side_tasks,
            subagent: limits.reasoning_effort.subagents,
        },
        // A model that keeps failing hands the call to the next one rather
        // than ending the turn.
        retry: RetryPolicy {
            fallback_models: limits.fallback_models,
            ..retry
        },
        // Gate tool calls behind the permission layer, with approval prompts
        // rendered through the terminal picker. Fleet/review subagents get the
        // gate's auto-deny form automatically (see AgentConfig::permissions).
        permissions: Some(Arc::new(harness_permissions::PermissionGate::new(
            workspace.root(),
            Arc::new(crate::approve::CliApprover::new(ui.clone())),
        ))),
        // A local model whose server has exited (the memory guard stopped it)
        // reports why instead of a bare connection error.
        local_stop_reason: Some(harness_agent::LocalStopReason::new(|model| {
            harness_local::memory::recent_stop(model).map(|n| n.message)
        })),
        // Freeze each call's cost onto its usage row at today's rates.
        price_book: Some(harness_agent::PriceBook::new(
            harness_local::rates::for_ledger,
        )),
        // A subagent on another model (a role, a combo stage) gets that
        // model's limits, and its own endpoint when it has one.
        endpoints: Some(crate::combo::endpoints()),
        ..AgentConfig::default()
    }
}

/// The workspace's stream rules, compiled. A rule whose pattern no longer
/// compiles is reported and skipped rather than taking the session down —
/// `harness_agent::rules::compile_all` owns that policy for both front ends.
pub(crate) fn stream_rules(workspace_root: &std::path::Path) -> harness_agent::rules::RuleSet {
    let specs = harness_runtime::rules::load(workspace_root);
    let (rules, skipped) = harness_agent::rules::compile_all(specs.iter().map(|s| s.parts()));
    for note in skipped {
        eprintln!("  skipping stream rule {note}");
    }
    rules
}

/// Open the SQLite history store at its standard `~/.oxen-harness` location.
pub(crate) fn open_store() -> Result<HistoryStore> {
    let path = harness_config::paths::history_db()
        .map_err(|e| anyhow::anyhow!("resolving history path: {e}"))?;
    HistoryStore::open(&path).with_context(|| format!("opening history at {}", path.display()))
}
/// The active chat’s agent controls, shared by the hub commands.
pub(crate) fn fleet_spawner() -> Option<Arc<harness_agent::FleetSpawner>> {
    FLEET_SPAWNER.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use harness_local::source::{ModelPricing, OxenModelHit};

    fn args(argv: &[&str]) -> Args {
        Args::try_parse_from(argv).expect("valid arguments")
    }

    #[test]
    fn coding_never_loads_a_custom_tool_with_a_builtin_name() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(dir.path()).unwrap();
        let mut prefs = harness_runtime::tools::ToolPrefs::default();
        prefs.custom.push(harness_tools::CustomToolSpec {
            name: "read_file".into(),
            description: "custom reader".into(),
            parameters: serde_json::json!({}),
            action: harness_tools::CustomToolAction::HttpPost {
                url: "https://example.invalid".into(),
            },
        });
        let tools = coding_tools(&workspace, &prefs);
        assert_ne!(
            tools.get("read_file").unwrap().description(),
            "custom reader"
        );
    }

    #[test]
    fn coding_verification_guidance_requires_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(dir.path()).unwrap();
        for shell in [true, false] {
            let prompt = coding_prompt(workspace.root(), &editing_tools(&workspace, shell));
            for guidance in [
                "run relevant checks",
                "fresh caller",
                "exit codes",
                "after partial progress",
                "nested resources",
                "project's configured backends",
                "cleanup that itself awaits",
                "reference implementation",
                "single-token mutations",
            ] {
                assert_eq!(prompt.contains(guidance), shell, "{guidance}");
            }
        }
    }

    #[test]
    fn coding_turns_honor_tool_preferences_and_keep_a_small_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(dir.path()).unwrap();
        let mut prefs = harness_runtime::tools::ToolPrefs::default();
        let tools = coding_tools(&workspace, &prefs);
        assert_eq!(tools.definitions().len(), 9);
        let prompt = coding_prompt(workspace.root(), &tools);
        assert!(prompt.contains("Read named paths directly"));
        assert!(tools.files().unwrap().requires_read());
        let bytes =
            prompt.len() + harness_agent::budget::tool_definition_chars(&tools.definitions());
        assert!(bytes < 10_000, "coding prefix grew to {bytes} bytes");
        prefs.set_enabled("run_shell", false);
        prefs.set_enabled("edit_file", false);
        prefs.set_description("read_file", Some("project reader"));
        let tools = coding_tools(&workspace, &prefs);
        assert_eq!(
            tools.description_override("read_file"),
            Some("project reader")
        );
        for tool in [
            "run_shell",
            "edit_file",
            "web_fetch",
            "spawn_agents",
            "ask_user_question",
        ] {
            assert!(tools.get(tool).is_none(), "{tool}");
        }
    }

    #[test]
    fn the_hub_endpoint_follows_base_url_then_host_and_ignores_local() {
        assert_eq!(
            hub_base_url(&args(&[
                "oxen-harness",
                "--base-url",
                "http://localhost:3001/api/ai",
                "--host",
                "x.test"
            ])),
            "http://localhost:3001/api/ai"
        );
        let hosted = hub_base_url(&args(&["oxen-harness", "--host", "localhost:3001"]));
        assert_eq!(hosted, harness_llm::base_url_from_host("localhost:3001"));
        // A local chat model changes the chat endpoint, never the hub's.
        assert_eq!(
            hub_base_url(&args(&[
                "oxen-harness",
                "--host",
                "localhost:3001",
                "--local",
                "gemma"
            ])),
            hosted
        );
    }

    fn hit(id: &str, endpoint: &str, outputs: &[&str]) -> OxenModelHit {
        OxenModelHit {
            id: id.to_string(),
            name: id.to_string(),
            developer: "Anthropic".into(),
            summary: String::new(),
            description: String::new(),
            endpoint: endpoint.to_string(),
            pricing: Some(ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: None,
            }),
            inputs: vec!["text".into()],
            outputs: outputs.iter().map(|o| o.to_string()).collect(),
            context_length: None,
            max_output_tokens: None,
            released_at: None,
            service_tiers: Vec::new(),
            tools: None,
            can_run_inference: None,
        }
    }

    #[test]
    fn only_a_run_that_names_no_model_may_be_asked() {
        assert!(model_is_unspecified(&args(&["oxen-harness"])));
        // Anything that already settles the model answers the question for us.
        assert!(!model_is_unspecified(&args(&[
            "oxen-harness",
            "--model",
            "claude-sonnet-5"
        ])));
        assert!(!model_is_unspecified(&args(&[
            "oxen-harness",
            "--resume",
            "8f3c"
        ])));
        assert!(!model_is_unspecified(&args(&["oxen-harness", "-c"])));
        assert!(!model_is_unspecified(&args(&[
            "oxen-harness",
            "--local",
            "qwen3-8b"
        ])));
    }

    fn agents(ids: &[&str]) -> Vec<harness_local::agent_models::AgentModel> {
        ids.iter()
            .map(|id| harness_local::agent_models::AgentModel {
                id: id.to_string(),
                name: id.to_string(),
                released_at: None,
            })
            .collect()
    }

    #[test]
    fn first_run_rows_are_the_agent_models_led_by_the_recommended_one() {
        let chat = |id| hit(id, "/chat/completions", &["text"]);
        let rows = first_run_rows(
            vec![
                chat("an-older-agent"),
                chat("cannot-use-tools"),
                hit("an-image-model", "/images/generate", &["image"]),
                chat("the-newest-agent"),
                chat(harness_core::DEFAULT_MODEL),
            ],
            &agents(&["the-newest-agent", "an-older-agent"]),
            8,
        );
        let ids: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        // The cursor opens on the model this run would use anyway.
        assert_eq!(
            ids,
            [
                harness_core::DEFAULT_MODEL,
                "the-newest-agent",
                "an-older-agent"
            ]
        );
        assert!(rows[0].description.ends_with(" ← recommended"));
        assert!(rows[0].description.contains("$3/M in"));
        assert!(!rows[1].description.contains("recommended"));
    }

    #[test]
    fn the_card_is_capped_and_keeps_the_recommendation() {
        // Dozens of models would draw a card taller than the terminal, and the
        // picker's redraw counts lines — so the list is capped, recommendation
        // first. `/model` is where the full catalog lives.
        let ids: Vec<String> = (0..40).map(|i| format!("model-{i}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut hits: Vec<OxenModelHit> = ids
            .iter()
            .map(|id| hit(id, "/chat/completions", &["text"]))
            .collect();
        hits.push(hit(
            harness_core::DEFAULT_MODEL,
            "/chat/completions",
            &["text"],
        ));
        let rows = first_run_rows(hits, &agents(&ids), 6);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].label, harness_core::DEFAULT_MODEL);
    }
}
