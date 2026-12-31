//! The `/model` command: show, switch, or add a model — plus the shared
//! model-row catalog the interactive picker and the composer's completion
//! list both render from, so the two surfaces can't drift.
//!
//! `/model roles` is the same catalog pointed at the *other* models a session
//! uses: the summary model compaction runs on, the smol model fleet and review
//! lanes ride, and the fallback chain a failing provider hands off to. They
//! live in `~/.oxen-harness/limits.json` (see [`harness_runtime::limits`]) and
//! were hand-edited JSON until now.

use anyhow::Result;
use harness_agent::Agent;
use harness_local::source::ModelPricing;

use crate::picker::{self, Choice};
use crate::theme::Ui;

/// One model the user can pick: a cloud model or an installed local model,
/// described the same way everywhere it's shown.
pub(crate) struct ModelRow {
    /// The id to switch to (what `/model <id>` takes).
    pub(crate) id: String,
    /// Human-friendly display name (may be empty for bare cloud ids).
    pub(crate) title: String,
    /// Where it runs: `oxen · 2026-11-09`, `cloud` (the user's own addition), or `local · 8B · Q4`.
    pub(crate) source: String,
    /// Whether this is an installed local (llama.cpp) model.
    pub(crate) local: bool,
}

impl ModelRow {
    /// The `title · source` description, skipping an empty title so a bare id
    /// never renders a dangling separator.
    pub(crate) fn describe(&self) -> String {
        if self.title.is_empty() {
            self.source.clone()
        } else {
            format!("{} · {}", self.title, self.source)
        }
    }
}

/// Every model the user can pick: the shared cloud catalog in its own order
/// (what the endpoint hosts, newest release first, then the user's additions;
/// see [`harness_runtime::models::catalog`]), then installed local models by
/// id. The cloud half is whatever the last catalog fetch cached; callers that
/// can await refresh it first. The single source of the rows behind the
/// interactive `/model` picker and the live composer's `/model <arg>`
/// completion.
pub(crate) fn model_rows() -> Vec<ModelRow> {
    let local = harness_local::ModelStore::open()
        .map(|store| store.installed())
        .unwrap_or_default();
    merge_rows(harness_runtime::models::catalog(), local)
}

fn merge_rows(
    cloud: Vec<harness_runtime::models::CloudModel>,
    mut local: Vec<harness_local::ModelRef>,
) -> Vec<ModelRow> {
    local.sort_by_key(|m| m.id.to_lowercase());
    let mut rows: Vec<ModelRow> = cloud
        .into_iter()
        .map(|m| ModelRow {
            source: match (m.hosted, m.released_at) {
                (true, Some(date)) => format!("oxen · {date}"),
                (true, None) => "oxen".to_string(),
                (false, _) => "cloud".to_string(),
            },
            title: m.name,
            local: false,
            id: m.id,
        })
        .collect();
    let cloud_ids: std::collections::HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
    rows.extend(
        local
            .into_iter()
            .filter(|m| !cloud_ids.contains(&m.id))
            .map(|m| {
                let meta = [m.params.as_str(), m.quant.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                ModelRow {
                    title: m.display,
                    source: if meta.is_empty() {
                        "local".to_string()
                    } else {
                        format!("local · {meta}")
                    },
                    local: true,
                    id: m.id,
                }
            }),
    );
    rows
}

/// A short price tag for a model, shown in the picker so the cost is visible
/// at a glance: `free` for local (llama.cpp) models — they run on your own
/// hardware — and a per-million-token rate like `$3/M in · $15/M out` for a
/// cloud model the endpoint catalog prices. A cloud model the catalog doesn't
/// list yields `None` (no tag) rather than implying it's free.
fn price_tag(
    row: &ModelRow,
    pricing: Option<&std::collections::HashMap<String, ModelPricing>>,
) -> Option<String> {
    if row.local {
        return Some("free".to_string());
    }
    let rate = pricing?.get(&row.id)?;
    crate::pricing::format_rate(rate)
}

/// Fetch the active endpoint's pricing catalog for the picker. Best-effort: a
/// failed request just means no price tags, and local models are free
/// regardless.
async fn pricing_catalog() -> Option<std::collections::HashMap<String, ModelPricing>> {
    let connection = harness_runtime::connection::load();
    let base_url = harness_runtime::connection::effective_base_url(&connection);
    let token = harness_runtime::connection::effective_api_key(&base_url);
    harness_local::source::oxen_model_pricing_catalog_at(
        &base_url,
        (!token.trim().is_empty()).then_some(token.as_str()),
    )
    .await
    .ok()
}

/// Refresh the endpoint catalog in the background, at most once a minute, so
/// the hosted models the next `/model` completion lists are current.
/// Called when that completion opens: it renders synchronously from the cache,
/// so a model the hub started hosting mid-session shows on the next open
/// rather than this one. Needs a tokio runtime; without one it's a no-op.
pub(crate) fn refresh_catalog_in_background() {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    {
        let Ok(mut last) = LAST.lock() else {
            return;
        };
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        *last = Some(Instant::now());
    }
    handle.spawn(async {
        // Best-effort: a failed fetch leaves the last list cached.
        let _ = pricing_catalog().await;
    });
}

/// `/model [id]` — switch models. With no argument, opens the interactive
/// picker over saved combos, cloud and installed local models (current one
/// marked, each with its price — free for local, per-million-token rates for
/// cloud); its "type my own answer" row takes a brand-new id. An id we've
/// never seen is saved as a custom catalog entry so it shows up in the picker
/// from then on — here and in the desktop. The choice is persisted as the
/// default for future sessions.
pub(crate) async fn handle_repl(rest: Option<String>, agent: &mut Agent, ui: &Ui) -> Result<()> {
    // `/model roles …` routes here rather than to a command of its own: the
    // registry already sends every `/model <anything>` this way, and roles are
    // picked from the same catalog as the session model.
    if let Some(cmd) = rest.as_deref().and_then(parse_roles) {
        return handle_roles(cmd, agent, ui);
    }
    // The current-model readout, with its cached per-million rate when known
    // (warmed at startup/turn boundaries) — price stays visible even when the
    // user just asks what they're riding.
    let yoked = |model: &str| {
        let rate = crate::pricing::session_rate(model)
            .and_then(|r| crate::pricing::format_rate(&r))
            .map(|r| format!(" · {r}"))
            .unwrap_or_default();
        println!(
            "  {} {}{}",
            ui.brown("oxen yoked:"),
            ui.cream(model),
            ui.dim(&rate)
        );
    };
    // Opening the picker fetches the catalog first: one request prices every
    // row and refreshes the endpoint's hosted agent models the rows list.
    let pricing = match rest {
        Some(_) => None,
        None => pricing_catalog().await,
    };
    let rows = model_rows();
    let chosen = match rest {
        Some(id) => id,
        None => {
            let current = crate::combo::chat(agent);
            let mark = |id: &str| {
                if current.is_none() && id == agent.model() {
                    " ← current"
                } else {
                    ""
                }
            };
            let mut options = crate::combo::menu(agent, current.as_ref());
            let initial = if current.is_some() {
                0
            } else {
                options.len() + rows.iter().position(|r| r.id == agent.model()).unwrap_or(0)
            };
            options.extend(rows.iter().map(|r| {
                let price = price_tag(r, pricing.as_ref())
                    .map(|p| format!(" · {p}"))
                    .unwrap_or_default();
                Choice::new(
                    r.id.clone(),
                    format!("{}{price}{}", r.describe(), mark(&r.id)),
                )
            }));
            let question = match &current {
                Some(c) => format!(
                    "Current combo: {} · {} on {}. Picking one model turns the combo off.",
                    c.combo.name,
                    c.stage.name(),
                    agent.model()
                ),
                None => format!(
                    "Current model: {}. Choose a model or combo for this chat and new chats.",
                    agent.model()
                ),
            };
            match picker::select_model(ui, "Model or combo", &question, &options, initial)? {
                Some(label) => {
                    if let Some(arg) = crate::combo::menu_argument(&label, &options) {
                        return crate::combo::handle_repl(Some(arg), agent, ui).await;
                    }
                    label
                }
                None => {
                    // Keep piped input useful and let Esc dismiss the card quietly.
                    use std::io::IsTerminal;
                    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                        yoked(agent.model());
                    }
                    return Ok(());
                }
            }
        }
    };

    let id = chosen.trim();
    if id.is_empty() {
        yoked(agent.model());
        return Ok(());
    }

    // A local model (named by its store or catalog id) switches the chat in
    // place: stop the running local model, start this one, and point the
    // agent at its server. Sending a local model's name to the hub instead
    // only earns a 404.
    // Picking one model is choosing to leave the combo.
    if crate::combo::chat(agent).is_some() {
        crate::combo::forget(agent)?;
        println!("  {}", ui.dim("combo off: this chat is on one model now"));
    }
    // A model pick is the latest choice for new chats too, whether or not
    // this chat was the one on a combo.
    crate::combo::forget_default(ui);
    if let Some(local_id) = crate::local::installed_local(id) {
        return switch_to_local(agent, &local_id, ui).await;
    }
    // Leaving a local model: its server's client reaches no cloud model.
    if crate::local::is_local(agent.model()) {
        match harness_runtime::connection::build_client(id) {
            Ok(client) => {
                agent.set_client(client);
                crate::local::release();
            }
            Err(e) => {
                println!("  {} {e}", ui.red("couldn't reach the cloud endpoint:"));
                println!("  {}", ui.dim("this chat's model is unchanged"));
                return Ok(());
            }
        }
    }
    agent.set_model(id);
    // The new model's catalog-reported limits, when cached; `None` falls back
    // to the name-derived window and the configured reply reserve.
    agent.set_context_window(harness_local::limits::context_window(id));
    agent.set_max_output_tokens(harness_local::limits::max_output_tokens(id));
    // A text-only model is sent notes in place of images, never a request
    // it would reject.
    agent.set_accepts_images(harness_local::limits::accepts_images(id));
    // Follow the swap through to the fleet spawner so a later spawn_agents
    // fleet runs on the new model and its limits, not the ones captured at
    // startup.
    crate::endpoint::follow_fleet(agent);
    // The session remembers the swap too: `--resume` picks its model from
    // the session row, and would otherwise come back on the old one.
    if let Err(e) = record_session_model(
        agent.usage_store(),
        agent.session_id(),
        id,
        agent.base_url(),
    ) {
        println!(
            "  {} {e}",
            ui.dim("couldn't record the model on this session (a resume will use the old one):")
        );
    }
    // An id we've never seen (not in the cloud catalog, not an installed local
    // model) is saved as a custom catalog entry so it shows up in the picker
    // from now on — here and in the desktop. Only a *cataloged* id is
    // persisted as the default: if the save fails, the live session still
    // switches, but the default stays a model the user can see they chose.
    let cataloged = rows.iter().any(|r| r.id == id)
        || match harness_runtime::models::add(id, "") {
            Ok(_) => {
                println!(
                    "  {} {}",
                    ui.dim("new model saved to your models:"),
                    ui.cream(id)
                );
                true
            }
            Err(e) => {
                println!("  {} {e}", ui.dim("couldn't save to the catalog:"));
                false
            }
        };
    // Persist the choice (clearing any local selection) so it's the default
    // next launch — here and in the desktop dropdown.
    if cataloged {
        let _ = harness_runtime::models::set_selected(id);
    }
    // Price transparency on every switch: warm the shared rate cache for the
    // new model (also feeds the context trailer + completion picker) and show
    // what it costs right in the confirmation.
    crate::pricing::warm_for(agent.base_url(), id).await;
    let rate = crate::pricing::session_rate(id)
        .and_then(|r| crate::pricing::format_rate(&r))
        .map(|r| format!(" · {r}"))
        .unwrap_or_default();
    println!(
        "  {} {}{}",
        ui.brown("fresh oxen yoked:"),
        ui.accent(id),
        ui.dim(&rate)
    );
    Ok(())
}

/// Record a mid-session model switch on the session row. The swap keeps the
/// client it already has, so how the session is reached (`mode`) is unchanged.
fn record_session_model(
    store: &harness_store::HistoryStore,
    session: &str,
    model: &str,
    base_url: &str,
) -> Result<(), harness_store::HistoryError> {
    let meta = store.session_meta(session)?;
    store.set_session_model(
        session,
        &harness_store::SessionEndpoint {
            model,
            base_url,
            mode: &meta.mode,
            context_window: harness_local::limits::context_window(model).map(|w| w as i64),
        },
    )
}

// ===========================================================================
// `/model roles` — the models a session routes work to (limits.json)
// ===========================================================================

/// The row label that clears a role back to the session model.
const SESSION_ROW: &str = "session model (default)";

/// Words that clear a role rather than name a model.
const CLEAR_WORDS: &[&str] = &["clear", "none", "default", "off"];

/// A routed model role, as persisted in `limits.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Summary,
    Smol,
    Study,
    Fallback,
}

impl Role {
    fn parse(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "summary" | "summaries" => Some(Self::Summary),
            "smol" | "small" => Some(Self::Smol),
            "study" | "quiz" => Some(Self::Study),
            "fallback" | "fallbacks" => Some(Self::Fallback),
            _ => None,
        }
    }

    /// The role's name in the table and in confirmations.
    fn label(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Smol => "smol",
            Self::Study => "study",
            Self::Fallback => "fallbacks",
        }
    }

    /// What the role is for, one line, shown beside its assignment.
    fn blurb(self) -> &'static str {
        match self {
            Self::Summary => "compaction summaries",
            Self::Smol => "fleet lanes and review passes",
            Self::Study => "study-game questions and grading (falls back to smol)",
            Self::Fallback => "tried in order when the session model keeps failing",
        }
    }

    /// How a confirmation names the role's assignment.
    fn assignment(self) -> &'static str {
        match self {
            Self::Summary => "summary model",
            Self::Smol => "smol model",
            Self::Study => "study model",
            Self::Fallback => "fallback chain",
        }
    }

    /// The question the picker asks for this role.
    fn question(self) -> &'static str {
        match self {
            Self::Summary => "Which model should write compaction summaries?",
            Self::Smol => "Which model should run fleet lanes and review passes?",
            Self::Study => "Which model should write and grade the study game's questions?",
            Self::Fallback => {
                "Pick the fallback models, in the order they should be tried \
                 (space checks, enter confirms)."
            }
        }
    }
}

/// The parsed form of `/model roles …`.
#[derive(Debug, PartialEq, Eq)]
enum RolesCmd {
    /// `/model roles` — print the current assignments.
    Show,
    /// `/model roles <role>` — choose from the picker.
    Pick(Role),
    /// `/model roles <role> <model-id>…` — assign directly. `fallback` takes
    /// the whole list, in the order given; the single-model roles take one.
    Set(Role, Vec<String>),
    /// `/model roles <role> clear` — drop the assignment.
    Clear(Role),
    /// `/model roles <word>` — not a role we know.
    Unknown(String),
}

/// Parse `/model`'s argument as a roles command, or `None` when it's an
/// ordinary `/model <id>` switch.
fn parse_roles(rest: &str) -> Option<RolesCmd> {
    let mut parts = rest.split_whitespace();
    let head = parts.next()?;
    if !head.eq_ignore_ascii_case("roles") && !head.eq_ignore_ascii_case("role") {
        return None;
    }
    let Some(word) = parts.next() else {
        return Some(RolesCmd::Show);
    };
    let Some(role) = Role::parse(word) else {
        return Some(RolesCmd::Unknown(word.to_string()));
    };
    let ids: Vec<String> = parts.map(str::to_string).collect();
    Some(match ids.first() {
        None => RolesCmd::Pick(role),
        Some(v) if CLEAR_WORDS.contains(&v.to_ascii_lowercase().as_str()) => RolesCmd::Clear(role),
        _ => RolesCmd::Set(role, ids),
    })
}

/// What a typed model id resolved to against the candidate list.
#[derive(Debug, PartialEq, Eq)]
enum Resolved {
    /// Exactly one candidate matched.
    Id(String),
    /// A prefix that several candidates share.
    Ambiguous(Vec<String>),
    /// Nothing in the catalog matches.
    Unknown,
}

/// Resolve a typed model id against the pickable candidates: an exact id
/// (case-insensitive) wins outright, otherwise a *unique* prefix does, so
/// `/model roles smol qwen3` lands without typing the quantization suffix.
fn resolve_model_id(ids: &[&str], input: &str) -> Resolved {
    let needle = input.trim().to_lowercase();
    if needle.is_empty() {
        return Resolved::Unknown;
    }
    if let Some(hit) = ids.iter().find(|id| id.to_lowercase() == needle) {
        return Resolved::Id((*hit).to_string());
    }
    let hits: Vec<String> = ids
        .iter()
        .filter(|id| id.to_lowercase().starts_with(&needle))
        .map(|id| (*id).to_string())
        .collect();
    match hits.len() {
        0 => Resolved::Unknown,
        1 => Resolved::Id(hits.into_iter().next().unwrap_or_default()),
        _ => Resolved::Ambiguous(hits),
    }
}

/// `/model roles [summary|smol|study|fallback [model-id|clear]]` — show or change
/// the models a session routes work to. Roles are persisted, not live: like
/// the desktop's settings pages, they apply to new and resumed chats.
fn handle_roles(cmd: RolesCmd, agent: &Agent, ui: &Ui) -> Result<()> {
    match cmd {
        RolesCmd::Show => {
            print_roles(agent, ui);
            Ok(())
        }
        RolesCmd::Unknown(word) => {
            println!(
                "  {} {}",
                ui.red("✗"),
                ui.dim(&format!(
                    "unknown role `{word}` — expected summary, smol, study, or fallback"
                )),
            );
            Ok(())
        }
        RolesCmd::Clear(role) => assign(role, Vec::new(), ui),
        RolesCmd::Set(role, wanted) => {
            if role != Role::Fallback && wanted.len() > 1 {
                println!(
                    "  {} {}",
                    ui.red("✗"),
                    ui.dim(&format!(
                        "the {} role takes one model — only `fallback` is a list",
                        role.label()
                    )),
                );
                return Ok(());
            }
            let rows = model_rows();
            let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
            let mut chosen = Vec::with_capacity(wanted.len());
            for want in &wanted {
                match resolve_model_id(&ids, want) {
                    Resolved::Id(id) => chosen.push(id),
                    // Half-applying a chain would be worse than not applying
                    // it: say what went wrong and leave the config alone.
                    Resolved::Ambiguous(hits) => {
                        println!(
                            "  {} {}",
                            ui.red("✗"),
                            ui.dim(&format!(
                                "`{want}` matches {} — be more specific",
                                hits.join(", ")
                            )),
                        );
                        return Ok(());
                    }
                    Resolved::Unknown => {
                        println!(
                            "  {} {}",
                            ui.red("✗"),
                            ui.dim(&format!(
                                "no model matches `{want}` — `/model {want}` adds it to the \
                                 catalog first"
                            )),
                        );
                        return Ok(());
                    }
                }
            }
            assign(role, chosen, ui)
        }
        RolesCmd::Pick(role) => pick_role(role, ui),
    }
}

/// The current assignments as a small aligned table, with the spend ceiling
/// (the other thing `limits.json` holds) so one command reads the whole file.
fn print_roles(agent: &Agent, ui: &Ui) {
    let limits = harness_runtime::limits::load();
    let dash = "—".to_string();
    let fallbacks = if limits.fallback_models.is_empty() {
        dash.clone()
    } else {
        limits.fallback_models.join(" → ")
    };
    let ceiling = limits
        .max_session_tokens
        .map(|t| format!("{} tokens", crate::turn::human_tokens(t)))
        .unwrap_or_else(|| dash.clone());
    let rows = [
        ("session", agent.model().to_string(), "this chat's model"),
        (
            Role::Summary.label(),
            limits.summary_model.clone().unwrap_or_else(|| dash.clone()),
            Role::Summary.blurb(),
        ),
        (
            Role::Smol.label(),
            limits.smol_model.clone().unwrap_or_else(|| dash.clone()),
            Role::Smol.blurb(),
        ),
        (
            Role::Study.label(),
            limits.study_model.clone().unwrap_or_else(|| dash.clone()),
            Role::Study.blurb(),
        ),
        (Role::Fallback.label(), fallbacks, Role::Fallback.blurb()),
        ("spend cap", ceiling, "per-session token ceiling"),
    ];
    let value_width = rows
        .iter()
        .map(|(_, value, _)| crate::width::str_width(value))
        .max()
        .unwrap_or(0);
    println!("  {}", ui.brown("🐂 model roles"));
    for (name, value, blurb) in rows {
        // Pad the raw text, then color: a colored string carries escape bytes
        // that a `{:<10}` fill would count as visible columns.
        let pad = " ".repeat(value_width.saturating_sub(crate::width::str_width(&value)));
        println!(
            "    {} {}{pad}  {}",
            ui.dim(&format!("{name:<10}")),
            ui.cream(&value),
            ui.dim(blurb),
        );
    }
    println!(
        "  {}",
        ui.dim(
            "/model roles summary|smol|study|fallback [model-id] to change \
             · fallback clear to empty it · applies to new and resumed chats"
        )
    );
}

/// Open the picker for a role over the same candidates as `/model` — plus, for
/// the single-model roles, a row that clears the override. `fallback` is
/// multi-select and keeps the order the rows were checked in.
fn pick_role(role: Role, ui: &Ui) -> Result<()> {
    let rows = model_rows();
    if rows.is_empty() {
        println!(
            "  {}",
            ui.dim("no models in the catalog yet — `/model <id>` adds one, then set a role")
        );
        return Ok(());
    }
    let limits = harness_runtime::limits::load();
    let assigned: Vec<String> = match role {
        Role::Summary => limits.summary_model.clone().into_iter().collect(),
        Role::Smol => limits.smol_model.clone().into_iter().collect(),
        Role::Study => limits.study_model.clone().into_iter().collect(),
        Role::Fallback => limits.fallback_models.clone(),
    };
    let mark = |id: &str| match assigned.iter().position(|a| a == id) {
        Some(_) if role != Role::Fallback => " ← current".to_string(),
        Some(i) => format!(" ← #{}", i + 1),
        None => String::new(),
    };
    let mut options: Vec<Choice> = Vec::new();
    if role != Role::Fallback {
        let mark = if assigned.is_empty() {
            " ← current"
        } else {
            ""
        };
        options.push(Choice::new(
            SESSION_ROW,
            format!("run this work on the session model{mark}"),
        ));
    }
    options.extend(
        rows.iter()
            .map(|r| Choice::new(r.id.clone(), format!("{}{}", r.describe(), mark(&r.id)))),
    );
    let picked = picker::select(
        ui,
        "Model roles",
        role.question(),
        &options,
        role == Role::Fallback,
    )?;
    let Some(picked) = picked else {
        // Cancelled, or no interactive terminal (piped input) — show what's
        // set rather than changing anything.
        println!("  {}", ui.dim("nothing changed."));
        return Ok(());
    };
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let mut chosen: Vec<String> = Vec::new();
    for label in picked {
        if label == SESSION_ROW {
            continue;
        }
        match resolve_model_id(&ids, &label) {
            Resolved::Id(id) => chosen.push(id),
            // A typed answer that names nothing we know: refuse the whole
            // change rather than silently routing to a model that isn't there.
            _ => {
                println!(
                    "  {} {}",
                    ui.red("✗"),
                    ui.dim(&format!("no model matches `{label}` — nothing changed")),
                );
                return Ok(());
            }
        }
    }
    assign(role, chosen, ui)
}

/// Persist a role's new assignment and say what it means. An empty `chosen`
/// clears the role.
fn assign(role: Role, chosen: Vec<String>, ui: &Ui) -> Result<()> {
    let mut limits = harness_runtime::limits::load();
    match role {
        Role::Summary => limits.summary_model = chosen.first().cloned(),
        Role::Smol => limits.smol_model = chosen.first().cloned(),
        Role::Study => limits.study_model = chosen.first().cloned(),
        Role::Fallback => limits.fallback_models = chosen.clone(),
    }
    if let Err(e) = harness_runtime::limits::save(&limits) {
        println!("  {} {e}", ui.dim("couldn't save the role:"));
        return Ok(());
    }
    let value = match (chosen.is_empty(), role) {
        (false, _) => chosen.join(" → "),
        (true, Role::Fallback) => "none — a failing model ends the turn".to_string(),
        (true, _) => "the session model".to_string(),
    };
    println!(
        "  {} {}",
        ui.brown(&format!("🐂 {}:", role.assignment())),
        ui.accent(&value),
    );
    println!(
        "  {}",
        ui.dim(&format!(
            "{} · applies to new and resumed chats",
            role.blurb()
        ))
    );
    Ok(())
}

/// Move the live chat onto the installed local model `id`: one local model
/// at a time (the old one stops first, so two never share memory), the
/// memory check and load progress from [`crate::local::start_for`], then
/// the agent, the fleet spawner, and the session row all follow.
async fn switch_to_local(agent: &mut Agent, id: &str, ui: &Ui) -> Result<()> {
    let Some((alias, context)) = move_to_local(agent, id, ui).await? else {
        return Ok(());
    };
    let _ = harness_runtime::models::set_active_local(&alias);
    println!(
        "  {} {}",
        ui.brown("local oxen yoked:"),
        ui.accent(&format!(
            "{alias} · {}K context · runs offline",
            context / 1024
        ))
    );
    Ok(())
}

/// Move the chat onto local model `id` in place: stop the running local
/// model, start this one, point the agent at its server, and record the move
/// on the session row. Returns the model's alias and context size, or `None`
/// (having said why) when it couldn't be started. Remembers nothing as a
/// default: a `/model` pick does that, a combo's stage change must not.
pub(crate) async fn move_to_local(
    agent: &mut Agent,
    id: &str,
    ui: &Ui,
) -> Result<Option<(String, usize)>> {
    crate::local::release();
    let (server, alias) = match crate::local::start_for(id, ui).await {
        Ok(started) => started,
        Err(e) => {
            println!("  {} {e:#}", ui.red("couldn't start it:"));
            println!(
                "  {}",
                ui.dim("this chat's model is unchanged; /model to pick another")
            );
            return Ok(None);
        }
    };
    let client = harness_llm::OxenClient::new(server.base_url(), "local", &alias);
    let context = server.context_size() as usize;
    agent.set_client(client.clone());
    agent.set_model(&alias);
    agent.set_context_window(Some(context));
    agent.set_max_output_tokens(None);
    // llama-server runs without a vision projector.
    agent.set_accepts_images(Some(false));
    crate::endpoint::follow_fleet(agent);
    let base_url = server.base_url().to_string();
    crate::local::hold(server);
    let recorded = agent
        .usage_store()
        .session_meta(agent.session_id())
        .and_then(|_| {
            agent.usage_store().set_session_model(
                agent.session_id(),
                &harness_store::SessionEndpoint {
                    model: &alias,
                    base_url: &base_url,
                    mode: harness_store::MODE_LOCAL,
                    context_window: Some(context as i64),
                },
            )
        });
    if let Err(e) = recorded {
        println!(
            "  {} {e}",
            ui.dim("couldn't record the model on this session (a resume will use the old one):")
        );
    }
    Ok(Some((alias, context)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn row(id: &str, local: bool) -> ModelRow {
        ModelRow {
            id: id.to_string(),
            title: id.to_string(),
            source: if local {
                "local".into()
            } else {
                "cloud".into()
            },
            local,
        }
    }

    #[test]
    fn typing_a_saved_name_on_the_model_card_does_not_create_a_model() {
        let options = [
            Choice::new("Combo · Team", "plan planner"),
            Choice::new("Combo · fast", "implement coder"),
            Choice::new("fast", "cloud"),
        ];
        let arg = |label| crate::combo::menu_argument(label, &options);
        assert_eq!(arg("team").as_deref(), Some("use Team"));
        assert_eq!(arg("Combo · fast").as_deref(), Some("use fast"));
        assert_eq!(arg("fast"), None);
        assert_eq!(arg("custom-id"), None);
    }

    #[test]
    fn cloud_rows_keep_the_catalogs_order_and_say_where_they_come_from() {
        let model = |id: &str, hosted, date: Option<&str>| harness_runtime::models::CloudModel {
            id: id.into(),
            name: format!("{id} name"),
            hosted,
            released_at: date.map(str::to_string),
            ..Default::default()
        };
        let rows = merge_rows(
            vec![
                model("newest", true, Some("2026-11-09")),
                model("alpha", true, None),
                model("mine", false, None),
            ],
            Vec::new(),
        );
        let shown: Vec<String> = rows
            .iter()
            .map(|r| format!("{}: {}", r.id, r.describe()))
            .collect();
        assert_eq!(
            shown,
            [
                "newest: newest name · oxen · 2026-11-09",
                "alpha: alpha name · oxen",
                "mine: mine name · cloud",
            ]
        );
    }

    #[test]
    fn a_model_switch_is_recorded_so_resume_comes_back_on_it() {
        let store = harness_store::HistoryStore::open_in_memory().unwrap();
        let session = store
            .create_session(&harness_store::SessionMeta {
                workspace: "/tmp/proj".into(),
                model: "claude-opus-4-8".into(),
                base_url: "https://hub.oxen.ai/api/ai".into(),
                mode: harness_store::MODE_CLOUD.into(),
                ..Default::default()
            })
            .unwrap();

        record_session_model(&store, &session, "gpt-5", "https://hub.oxen.ai/api/ai").unwrap();

        // `--resume` reads exactly this row for its model.
        let meta = store.session_meta(&session).unwrap();
        assert_eq!(meta.model, "gpt-5");
        assert_eq!(meta.mode, harness_store::MODE_CLOUD);

        let err = record_session_model(&store, "no-such-session", "gpt-5", "").unwrap_err();
        assert!(matches!(
            err,
            harness_store::HistoryError::SessionNotFound(_)
        ));
    }

    #[test]
    fn local_models_are_free() {
        // Local models run on your own hardware — always free, no catalog lookup.
        let tag = price_tag(&row("qwen3-8b", true), None);
        assert_eq!(tag.as_deref(), Some("free"));
    }

    #[test]
    fn cloud_model_shows_its_catalog_rate() {
        let mut catalog = HashMap::new();
        catalog.insert(
            "muse-spark-1".to_string(),
            ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: None,
            },
        );
        let tag = price_tag(&row("muse-spark-1", false), Some(&catalog));
        assert_eq!(tag.as_deref(), Some("$3/M in · $15/M out"));
    }

    #[test]
    fn roles_argument_parses_into_show_pick_set_and_clear() {
        // Anything that isn't the `roles` keyword stays an ordinary switch.
        assert_eq!(parse_roles("claude-opus-4-8"), None);
        assert_eq!(parse_roles(""), None);

        assert_eq!(parse_roles("roles"), Some(RolesCmd::Show));
        assert_eq!(parse_roles("  ROLES  "), Some(RolesCmd::Show));
        assert_eq!(
            parse_roles("roles summary"),
            Some(RolesCmd::Pick(Role::Summary))
        );
        assert_eq!(parse_roles("role smol"), Some(RolesCmd::Pick(Role::Smol)));
        assert_eq!(
            parse_roles("roles study"),
            Some(RolesCmd::Pick(Role::Study))
        );
        assert_eq!(
            parse_roles("roles fallbacks"),
            Some(RolesCmd::Pick(Role::Fallback))
        );
        assert_eq!(
            parse_roles("roles summary gemini-2-5-flash"),
            Some(RolesCmd::Set(
                Role::Summary,
                vec!["gemini-2-5-flash".into()]
            ))
        );
        // A fallback chain can be given in one line, in order.
        assert_eq!(
            parse_roles("roles fallback claude-sonnet-5 gemini-2-5-flash"),
            Some(RolesCmd::Set(
                Role::Fallback,
                vec!["claude-sonnet-5".into(), "gemini-2-5-flash".into()]
            ))
        );
        assert_eq!(
            parse_roles("roles fallback clear"),
            Some(RolesCmd::Clear(Role::Fallback))
        );
        // `none`/`default` clear a single-model role the same way.
        assert_eq!(
            parse_roles("roles smol none"),
            Some(RolesCmd::Clear(Role::Smol))
        );
        assert_eq!(
            parse_roles("roles wagon"),
            Some(RolesCmd::Unknown("wagon".into()))
        );
    }

    #[test]
    fn model_ids_resolve_by_exact_match_or_unique_prefix() {
        let ids = ["claude-opus-4-8", "claude-sonnet-5", "qwen3-8b-q4-k-m"];
        assert_eq!(
            resolve_model_id(&ids, "claude-sonnet-5"),
            Resolved::Id("claude-sonnet-5".into())
        );
        // Case-insensitive, and whitespace-tolerant.
        assert_eq!(
            resolve_model_id(&ids, "  CLAUDE-SONNET-5 "),
            Resolved::Id("claude-sonnet-5".into())
        );
        // A unique prefix is enough.
        assert_eq!(
            resolve_model_id(&ids, "qwen3"),
            Resolved::Id("qwen3-8b-q4-k-m".into())
        );
        // A shared prefix names both rather than guessing.
        assert_eq!(
            resolve_model_id(&ids, "claude-"),
            Resolved::Ambiguous(vec!["claude-opus-4-8".into(), "claude-sonnet-5".into()])
        );
        assert_eq!(resolve_model_id(&ids, "gpt"), Resolved::Unknown);
        assert_eq!(resolve_model_id(&ids, "   "), Resolved::Unknown);
    }

    #[test]
    fn an_exact_id_beats_a_longer_id_it_prefixes() {
        // `claude-opus-4-8` is also a prefix of the dated alias — the exact
        // match must still win instead of reading as ambiguous.
        let ids = ["claude-opus-4-8", "claude-opus-4-8-20260101"];
        assert_eq!(
            resolve_model_id(&ids, "claude-opus-4-8"),
            Resolved::Id("claude-opus-4-8".into())
        );
    }

    #[test]
    fn cloud_model_absent_from_catalog_has_no_tag() {
        // Unlisted (or no catalog at all) → no tag, rather than implying free.
        let catalog = HashMap::new();
        assert!(price_tag(&row("mystery-model", false), Some(&catalog)).is_none());
        assert!(price_tag(&row("mystery-model", false), None).is_none());
    }
}
