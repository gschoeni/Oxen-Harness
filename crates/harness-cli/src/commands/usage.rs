//! `/usage` and `oxen-harness usage`: what the ledger says was spent, cut
//! by model, stage, combo, session, day or call kind, and the call-by-call
//! listing behind any figure (`usage explain`).
//!
//! Every view reads the same `usage_events` rows and prices them through
//! [`harness_store::spend`], so the views always sum to the same total.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use harness_core::fmt::human_tokens;
use harness_core::pricing::nanos_to_usd;
use harness_llm::ChatMessage;
use harness_store::spend::{price_report, Report};
use harness_store::{HistoryStore, UsageCall, UsageFilter, UsageGroup};

use crate::spend::Price;
use crate::theme::{format_usd, Ui};

/// `oxen-harness usage`: spend reports from the usage ledger.
#[derive(Debug, clap::Args)]
pub(crate) struct UsageArgs {
    #[command(subcommand)]
    action: Option<UsageAction>,
    #[command(flatten)]
    report: ReportArgs,
}

#[derive(Debug, clap::Subcommand)]
enum UsageAction {
    /// List every model call of a session and its subagents: stage, model,
    /// tokens, the rates applied, cost, and the request-log id.
    Explain {
        /// The session to explain (an id from `--by session` or /resume).
        session: String,
        #[command(flatten)]
        format: FormatArgs,
    },
}

#[derive(Debug, Default, clap::Args)]
struct ReportArgs {
    /// Group by: model, stage, combo, session, day or kind.
    #[arg(long, default_value = "model", value_name = "GROUP")]
    by: String,
    /// Only this session and its subagents.
    #[arg(long, value_name = "ID")]
    session: Option<String>,
    /// Only calls newer than this: `7d`, `12h`, `30m`.
    #[arg(long, value_name = "AGE")]
    since: Option<String>,
    #[command(flatten)]
    format: FormatArgs,
}

#[derive(Debug, Default, Clone, Copy, clap::Args)]
struct FormatArgs {
    /// Print JSON instead of a table.
    #[arg(long, conflicts_with = "csv")]
    json: bool,
    /// Print CSV instead of a table.
    #[arg(long)]
    csv: bool,
}

/// `7d`, `12h`, `30m` as a number of seconds.
fn parse_age(age: &str) -> Result<i64> {
    let age = age.trim();
    let mut digits = age.chars();
    let per = match digits.next_back() {
        Some('d') => 86_400,
        Some('h') => 3_600,
        Some('m') => 60,
        _ => bail!("--since takes an age like 7d, 12h or 30m, not `{age}`"),
    };
    let digits = digits.as_str();
    let n: i64 = digits
        .parse()
        .map_err(|_| anyhow::anyhow!("--since takes an age like 7d, 12h or 30m, not `{age}`"))?;
    Ok(n.saturating_mul(per))
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn parse_group(name: &str) -> Result<UsageGroup> {
    UsageGroup::parse(name).ok_or_else(|| {
        let names: Vec<&str> = UsageGroup::ALL.iter().map(|g| g.name()).collect();
        anyhow::anyhow!(
            "can't group by `{name}`; choose one of: {}",
            names.join(", ")
        )
    })
}

/// Make sure rates are on hand for calls that carry no frozen cost: the disk
/// cache first, then one catalog fetch from the saved connection.
async fn warm_rates() {
    crate::pricing::seed_from_disk();
    let connection = harness_runtime::connection::load();
    let base_url = harness_runtime::connection::effective_base_url(&connection);
    crate::pricing::warm_for(&base_url, harness_core::DEFAULT_MODEL).await;
}

/// The ledger rows `filter` selects, grouped and priced.
pub(crate) fn report(
    store: &HistoryStore,
    filter: &UsageFilter<'_>,
    by: UsageGroup,
) -> Result<Report> {
    let slices = store.usage_report(filter, by)?;
    Ok(price_report(
        &slices,
        crate::pricing::is_warm(),
        crate::pricing::session_rate,
    ))
}

pub(crate) async fn run_cli(store: &HistoryStore, args: UsageArgs, ui: &Ui) -> Result<()> {
    warm_rates().await;
    match args.action {
        Some(UsageAction::Explain { session, format }) => {
            let calls = store.usage_calls(&UsageFilter {
                tree: Some(&session),
                ..Default::default()
            })?;
            print!("{}", render_calls(&calls, format, ui)?);
        }
        None => {
            let by = parse_group(&args.report.by)?;
            let since = match args.report.since.as_deref() {
                Some(age) => Some(now() - parse_age(age)?),
                None => None,
            };
            let filter = UsageFilter {
                tree: args.report.session.as_deref(),
                since,
                until: None,
            };
            let report = report(store, &filter, by)?;
            print!("{}", render_report(&report, by, args.report.format, ui)?);
        }
    }
    Ok(())
}

/// What an empty group key means for each grouping.
fn key_label(by: UsageGroup, key: &str) -> String {
    if !key.is_empty() {
        return key.to_string();
    }
    match by {
        UsageGroup::Stage | UsageGroup::Combo => "(no combo)".into(),
        UsageGroup::Session => "(no session)".into(),
        UsageGroup::Kind => "(unknown)".into(),
        UsageGroup::Model | UsageGroup::Day => "—".into(),
    }
}

/// A price for a table cell: the figure, a floor (`$1.20+`), or a dash.
fn price_cell(price: &Price) -> String {
    match price {
        Price::Priced(usd) => format_usd(*usd),
        Price::Partial { usd, .. } => format!("{}+", format_usd(*usd)),
        Price::Pending | Price::Unpriced(_) => "—".into(),
    }
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.0)
}

/// Clip `text` to `width` characters, marking a cut with `…`.
fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let kept: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{kept}…")
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// A report as a table, JSON, or CSV. The JSON and CSV carry the same rows
/// as the table plus the exact dollar figure.
pub(crate) fn render_report(
    report: &Report,
    by: UsageGroup,
    format: impl Into<Format>,
    ui: &Ui,
) -> Result<String> {
    let format = format.into();
    let line_json = |key: &str, models: &[String], spend: &harness_store::spend::Spend| {
        serde_json::json!({
            by.name(): key,
            "models": models,
            "calls": spend.calls,
            "prompt_tokens": spend.prompt_tokens,
            "cached_prompt_tokens": spend.cached_prompt_tokens,
            "completion_tokens": spend.completion_tokens,
            "usd": spend.price.usd(),
            "complete": spend.price.is_complete(),
            "unpriced_models": spend.price.unpriced(),
        })
    };
    match format {
        Format::Json => {
            let lines: Vec<_> = report
                .lines
                .iter()
                .map(|l| line_json(&l.key, &l.models, &l.spend))
                .collect();
            let mut total = line_json("", &[], &report.total);
            if let Some(map) = total.as_object_mut() {
                map.remove(by.name());
                map.remove("models");
            }
            Ok(format!(
                "{}\n",
                serde_json::to_string_pretty(&serde_json::json!({
                    "by": by.name(),
                    "rows": lines,
                    "total": total,
                }))?
            ))
        }
        Format::Csv => {
            let mut out = format!(
                "{},models,calls,prompt_tokens,cached_prompt_tokens,completion_tokens,usd,complete\n",
                by.name()
            );
            for line in &report.lines {
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{}\n",
                    csv_field(&line.key),
                    csv_field(&line.models.join(" ")),
                    line.spend.calls,
                    line.spend.prompt_tokens,
                    line.spend.cached_prompt_tokens,
                    line.spend.completion_tokens,
                    line.spend
                        .price
                        .usd()
                        .map(|u| format!("{u:.6}"))
                        .unwrap_or_default(),
                    line.spend.price.is_complete(),
                ));
            }
            Ok(out)
        }
        Format::Table => {
            if report.lines.is_empty() {
                return Ok(format!("  {}\n", ui.dim("No model usage recorded yet.")));
            }
            let mut out = format!(
                "  {}\n",
                ui.brown(&format!("USAGE BY {}", by.name().to_uppercase()))
            );
            // Keep the stage report within 79 cells, including the model
            // names. The transcript reserves the last column for its cursor.
            let key_width = match by {
                UsageGroup::Stage => 10,
                UsageGroup::Model => 30,
                _ => 22,
            };
            let cell = |text: &str, width| {
                let text = crate::width::fit(text, width);
                let padding = width.saturating_sub(crate::width::str_width(&text));
                format!("{text}{}", " ".repeat(padding))
            };
            let labels = |key: &str, models: &str| {
                let mut labels = ui.cream(&cell(key, key_width));
                if by != UsageGroup::Model {
                    labels.push(' ');
                    labels.push_str(&ui.dim(&cell(models, 26)));
                }
                labels
            };
            let header = format!(
                "{:>5} {:>7} {:>6} {:>7} {:>10}",
                "calls", "input", "cached", "output", "cost"
            );
            out.push_str(&format!(
                "  {} {}\n",
                labels(by.name(), "models"),
                ui.dim(&header)
            ));
            let row = |key: &str, models: &str, spend: &harness_store::spend::Spend| {
                format!(
                    "  {} {:>5} {:>7} {:>6} {:>7} {}\n",
                    labels(key, models),
                    spend.calls,
                    human_tokens(spend.prompt_tokens),
                    percent(spend.cached_share()),
                    human_tokens(spend.completion_tokens),
                    ui.green(&format!("{:>10}", price_cell(&spend.price))),
                )
            };
            for line in &report.lines {
                out.push_str(&row(
                    &key_label(by, &line.key),
                    &line.models.join(", "),
                    &line.spend,
                ));
            }
            out.push_str(&row("total", "", &report.total));
            let unpriced = report.total.price.unpriced();
            if !unpriced.is_empty() {
                out.push_str(&format!(
                    "  {}\n",
                    ui.dim(&format!(
                        "+ = a floor: no rate on record for {}",
                        unpriced.join(", ")
                    ))
                ));
            }
            if matches!(report.total.price, Price::Pending) {
                out.push_str(&format!(
                    "  {}\n",
                    ui.dim("— = rates not fetched yet (offline?); tokens are exact")
                ));
            }
            Ok(out)
        }
    }
}

/// How a report is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Table,
    Json,
    Csv,
}

impl From<FormatArgs> for Format {
    fn from(args: FormatArgs) -> Self {
        if args.json {
            Format::Json
        } else if args.csv {
            Format::Csv
        } else {
            Format::Table
        }
    }
}

/// A rate per token as dollars per million tokens, the unit price lists use.
fn per_million(rate: Option<f64>) -> String {
    rate.map_or_else(|| "—".into(), |r| format!("{:.2}", r * 1e6))
}

/// The call-by-call listing behind a session's spend.
fn render_calls(calls: &[UsageCall], format: impl Into<Format>, ui: &Ui) -> Result<String> {
    let rate = crate::pricing::session_rate;
    let warm = crate::pricing::is_warm();
    // A call with no frozen cost is priced from today's rates, and says so.
    let cost = |call: &UsageCall| -> (Option<f64>, bool) {
        match call.cost_nanos {
            Some(nanos) => (Some(nanos_to_usd(nanos)), true),
            None => (
                harness_store::spend::price_rows(&[call.as_usage()], warm, rate)
                    .price
                    .usd(),
                false,
            ),
        }
    };
    match format.into() {
        Format::Json => {
            let rows: Vec<_> = calls
                .iter()
                .map(|call| {
                    let (usd, frozen) = cost(call);
                    let mut row = serde_json::to_value(call)?;
                    if let Some(map) = row.as_object_mut() {
                        map.insert("usd".into(), serde_json::json!(usd));
                        map.insert("cost_frozen".into(), serde_json::json!(frozen));
                    }
                    Ok(row)
                })
                .collect::<Result<_>>()?;
            Ok(format!("{}\n", serde_json::to_string_pretty(&rows)?))
        }
        Format::Csv => {
            let mut out = String::from(
                "id,created_at,session,turn_seq,combo,stage,kind,model,requested_model,\
                 prompt_tokens,cached_prompt_tokens,cache_write_tokens,completion_tokens,\
                 input_rate,cached_rate,output_rate,usd,cost_frozen,latency_ms,retries,request_id\n",
            );
            for call in calls {
                let (usd, frozen) = cost(call);
                let opt = |v: Option<f64>| v.map(|v| v.to_string()).unwrap_or_default();
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                    call.id,
                    call.created_at,
                    csv_field(&call.session_id),
                    call.turn_seq.map(|s| s.to_string()).unwrap_or_default(),
                    csv_field(&call.combo),
                    csv_field(&call.stage),
                    csv_field(&call.kind),
                    csv_field(&call.model),
                    csv_field(&call.requested_model),
                    call.prompt_tokens,
                    call.cached_prompt_tokens,
                    call.cache_write_tokens,
                    call.completion_tokens,
                    opt(call.input_rate),
                    opt(call.cached_rate),
                    opt(call.output_rate),
                    usd.map(|u| format!("{u:.9}")).unwrap_or_default(),
                    frozen,
                    call.latency_ms.map(|l| l.to_string()).unwrap_or_default(),
                    call.retries,
                    csv_field(&call.request_id),
                ));
            }
            Ok(out)
        }
        Format::Table => {
            if calls.is_empty() {
                return Ok(format!(
                    "  {}\n",
                    ui.dim("No model calls recorded for that session.")
                ));
            }
            let mut out = format!("  {}\n", ui.brown("MODEL CALLS"));
            out.push_str(&format!(
                "  {}\n",
                ui.dim(&format!(
                    "{:>5} {:<10} {:<10} {:<26} {:>8} {:>7} {:>8} {:>13} {:>10}  {}",
                    "#",
                    "stage",
                    "kind",
                    "model",
                    "input",
                    "cached",
                    "output",
                    "$/M in·out",
                    "cost",
                    "request"
                ))
            ));
            let mut total = 0.0;
            let mut unfrozen = 0usize;
            let mut unpriced = 0usize;
            for call in calls {
                let (usd, frozen) = cost(call);
                match usd {
                    Some(usd) => total += usd,
                    None => unpriced += 1,
                }
                if !frozen && usd.is_some() {
                    unfrozen += 1;
                }
                // A fallback answered: show who was asked.
                let bare = call.model.split('@').next().unwrap_or(&call.model);
                let model = if call.requested_model.is_empty() || call.requested_model == bare {
                    call.model.clone()
                } else {
                    format!("{}←{}", call.model, call.requested_model)
                };
                let prompt = call.prompt_tokens.max(0) as usize;
                let cached = call.cached_prompt_tokens.max(0) as usize;
                let share = if prompt > 0 {
                    cached as f64 / prompt as f64
                } else {
                    0.0
                };
                let cell = match usd {
                    Some(usd) if frozen => format_usd(usd),
                    Some(usd) => format!("~{}", format_usd(usd)),
                    None => "—".into(),
                };
                out.push_str(&format!(
                    "  {:>5} {} {:<10} {} {:>8} {:>7} {:>8} {:>13} {}  {}\n",
                    call.id,
                    ui.cream(&format!(
                        "{:<10}",
                        clip(&key_label(UsageGroup::Stage, &call.stage), 10)
                    )),
                    clip(&call.kind, 10),
                    format_args!("{:<26}", clip(&model, 26)),
                    human_tokens(prompt),
                    percent(share),
                    human_tokens(call.completion_tokens.max(0) as usize),
                    format!(
                        "{}·{}",
                        per_million(call.input_rate),
                        per_million(call.output_rate)
                    ),
                    ui.green(&format!("{cell:>10}")),
                    ui.dim(&call.request_id),
                ));
            }
            out.push_str(&format!(
                "  {}\n",
                ui.dim(&format!(
                    "{} calls · {}{}",
                    calls.len(),
                    format_usd(total),
                    if unpriced > 0 { "+" } else { "" }
                ))
            ));
            if unfrozen > 0 {
                out.push_str(&format!(
                    "  {}\n",
                    ui.dim(&format!(
                        "~ = {unfrozen} call(s) recorded with no rate on hand, priced at today's rates"
                    ))
                ));
            }
            if unpriced > 0 {
                out.push_str(&format!(
                    "  {}\n",
                    ui.dim(&format!(
                        "— = {unpriced} call(s) on a model with no rate on record"
                    ))
                ));
            }
            Ok(out)
        }
    }
}

/// All-time spend across every recorded model and project, priced from the
/// process-wide rate cache rather than a catalog request — the banner asks
/// for this while the first prompt is being drawn, so it must never touch
/// the network. Models the cache can't price are named, not dropped, so the
/// figure never reads as the whole bill when it isn't.
///
/// `None` when there is nothing to price with yet (a first run ever, before
/// any catalog has been seen) or the ledger can't be read: the banner then
/// shows "—".
pub(crate) fn total_spend(store: &HistoryStore) -> Option<Price> {
    if !crate::pricing::is_warm() {
        return None;
    }
    let usage = store.model_usage_breakdown().ok()?;
    Some(crate::spend::price_rows(&usage).price)
}

/// All-time token throughput. Existing transcripts are estimated once as a
/// migration baseline; model calls then maintain the persisted counter with
/// provider-reported counts.
pub(crate) fn total_tokens(store: &HistoryStore) -> usize {
    const KEY: &str = "total_tokens_used";
    if let Ok(Some(total)) = store.meta_get_i64(KEY) {
        return total.max(0) as usize;
    }
    let estimated = store
        .list_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|session| store.messages(&session.id).ok())
        .map(|raw| {
            let messages: Vec<ChatMessage> = raw
                .into_iter()
                .filter_map(|value| serde_json::from_value(value).ok())
                .collect();
            harness_agent::budget::estimate_prompt_tokens(&messages, &[])
        })
        .sum::<usize>();
    let _ = store.meta_set_i64(KEY, estimated as i64);
    estimated
}

/// `/usage` defaults to all-time spend by model. `/usage session` defaults
/// to this session and its subagents by stage. Keep `here` as an alias.
pub(crate) async fn handle_repl(
    rest: Option<String>,
    store: &Arc<HistoryStore>,
    session: &str,
    ui: &Ui,
) {
    warm_rates().await;
    let rendered = render_repl(rest.as_deref().unwrap_or_default(), store, session, ui);
    match rendered {
        Ok(text) => print!("{text}"),
        Err(error) => println!("  {}", ui.red(&error.to_string())),
    }
}

fn render_repl(rest: &str, store: &HistoryStore, session: &str, ui: &Ui) -> Result<String> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let current = UsageFilter {
        tree: Some(session),
        ..Default::default()
    };
    let all = UsageFilter::default();
    let (filter, by) = match words.as_slice() {
        ["explain"] => return render_calls(&store.usage_calls(&current)?, Format::Table, ui),
        ["session" | "here"] => (current, UsageGroup::Stage),
        ["session" | "here", group] => (current, parse_group(group)?),
        ["sessions"] => (all, UsageGroup::Session),
        [] => (all, UsageGroup::Model),
        [group] => (all, parse_group(group)?),
        _ => bail!("Use /usage session [group], /usage sessions, /usage [group] or /usage explain"),
    };
    render_report(&report(store, &filter, by)?, by, Format::Table, ui)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::pricing::ModelPricing;
    use harness_store::{SessionMeta, UsageDetail};

    const RATE: ModelPricing = ModelPricing {
        input_cost_per_token: 0.000_002,
        output_cost_per_token: 0.000_010,
        cached_input_cost_per_token: None,
    };

    fn ledger() -> (HistoryStore, String) {
        let store = HistoryStore::open_in_memory().unwrap();
        let session = store.create_session(&SessionMeta::default()).unwrap();
        for (model, stage, prompt, rate) in [
            ("planner-x", "plan", 50_000, Some(RATE)),
            ("worker-y", "implement", 400_000, Some(RATE)),
            ("worker-y", "implement", 100_000, Some(RATE)),
            ("mystery-z", "review", 9_000, None),
        ] {
            store
                .record_model_usage_detailed(
                    model,
                    "oxen_cloud",
                    prompt,
                    1_000,
                    &UsageDetail {
                        session_id: &session,
                        kind: "turn",
                        combo: "frugal",
                        stage,
                        requested_model: model,
                        request_id: "req-test",
                        rate,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        (store, session)
    }

    fn stage_report(store: &HistoryStore, session: &str) -> Report {
        let slices = store
            .usage_report(
                &UsageFilter {
                    tree: Some(session),
                    ..Default::default()
                },
                UsageGroup::Stage,
            )
            .unwrap();
        // Warm, with no current rates: only frozen costs count.
        price_report(&slices, true, |_| None)
    }

    #[test]
    fn session_is_this_chat_and_sessions_compares_all_chats() {
        let (store, session) = ledger();
        let other = store.create_session(&SessionMeta::default()).unwrap();
        let render = |args, id: &str| render_repl(args, &store, id, &Ui::plain()).unwrap();
        let current = render("session", &session);
        assert!(
            current.contains("USAGE BY STAGE") && current.contains("planner-x"),
            "{current}"
        );
        assert_eq!(current, render("here", &session));
        assert!(render("session", &other).contains("No model usage"));
        let sessions = render("sessions", &other);
        assert!(sessions.contains("USAGE BY SESSION") && sessions.contains("planner-x"));
        let models = render("session model", &session);
        assert!(models.contains("USAGE BY MODEL"));
        assert_eq!(models, render("here model", &session));
        assert_eq!(models, render("", &other));
    }

    #[test]
    fn session_rows_fit_an_eighty_column_transcript_with_a_cursor_margin() {
        let (store, session) = ledger();
        for args in ["session", "session model"] {
            let table = render_repl(args, &store, &session, &Ui::plain()).unwrap();
            for row in table.lines() {
                assert!(crate::width::display_width(row) < 80, "{row}");
            }
        }
    }

    #[test]
    fn the_stage_table_lists_each_stage_its_models_and_a_floor_total() {
        let (store, session) = ledger();
        let report = stage_report(&store, &session);
        let table = render_report(&report, UsageGroup::Stage, Format::Table, &Ui::plain()).unwrap();
        let lines: Vec<&str> = table.lines().collect();
        assert!(lines[0].contains("USAGE BY STAGE"), "{table}");
        // Costliest first: implement ($1.02), then plan ($0.11), then the
        // stage nothing can price.
        assert!(
            lines[2].contains("implement") && lines[2].contains("worker-y"),
            "{table}"
        );
        assert!(lines[2].contains("$1.02"), "{table}");
        assert!(
            lines[3].contains("plan") && lines[3].contains("$0.11"),
            "{table}"
        );
        assert!(
            lines[4].contains("review") && lines[4].contains("—"),
            "{table}"
        );
        assert!(
            lines[5].contains("total") && lines[5].contains("$1.13+"),
            "{table}"
        );
        assert!(table.contains("no rate on record for mystery-z"), "{table}");
    }

    #[test]
    fn json_and_csv_carry_the_same_rows_as_the_table() {
        let (store, session) = ledger();
        let report = stage_report(&store, &session);
        let json: serde_json::Value = serde_json::from_str(
            &render_report(&report, UsageGroup::Stage, Format::Json, &Ui::plain()).unwrap(),
        )
        .unwrap();
        assert_eq!(json["by"], "stage");
        assert_eq!(json["rows"][0]["stage"], "implement");
        assert_eq!(json["rows"][0]["calls"], 2);
        assert_eq!(json["rows"][2]["usd"], serde_json::Value::Null);
        assert_eq!(json["total"]["complete"], false);
        let sum: f64 = json["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["usd"].as_f64())
            .sum();
        assert!((sum - json["total"]["usd"].as_f64().unwrap()).abs() < 1e-9);

        let csv = render_report(&report, UsageGroup::Stage, Format::Csv, &Ui::plain()).unwrap();
        let rows: Vec<&str> = csv.lines().collect();
        assert_eq!(rows.len(), 4);
        assert!(rows[0].starts_with("stage,models,calls,"));
        assert!(rows[1].starts_with("implement,worker-y,2,500000,"), "{csv}");
    }

    #[test]
    fn explain_lists_every_call_with_its_rates_cost_and_request_id() {
        let (store, session) = ledger();
        let calls = store
            .usage_calls(&UsageFilter {
                tree: Some(&session),
                ..Default::default()
            })
            .unwrap();
        let table = render_calls(&calls, Format::Table, &Ui::plain()).unwrap();
        assert_eq!(table.lines().count(), 2 + 4 + 2, "{table}");
        assert!(table.contains("2.00·10.00"), "the rates applied: {table}");
        assert!(table.contains("req-test"), "{table}");
        assert!(table.contains("4 calls"), "{table}");
        assert!(
            table.contains("1 call(s) on a model with no rate"),
            "{table}"
        );

        let csv = render_calls(&calls, Format::Csv, &Ui::plain()).unwrap();
        assert_eq!(csv.lines().count(), 5);
        assert!(csv
            .lines()
            .nth(1)
            .unwrap()
            .contains(",frugal,plan,turn,planner-x,"));
    }

    #[test]
    fn ages_parse_and_a_bad_group_names_the_choices() {
        assert_eq!(parse_age("7d").unwrap(), 7 * 86_400);
        assert_eq!(parse_age("12h").unwrap(), 12 * 3_600);
        assert_eq!(parse_age("30m").unwrap(), 1_800);
        assert!(parse_age("soon").is_err());
        // A multibyte last character is an error, not a panic.
        assert!(parse_age("7д").is_err());
        assert!(parse_age("").is_err());
        let error = parse_group("colour").unwrap_err().to_string();
        assert!(
            error.contains("stage") && error.contains("combo"),
            "{error}"
        );
    }
}
