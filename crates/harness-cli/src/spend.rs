//! What a session has spent so far — its own model calls plus every subagent
//! lane beneath it — priced per model from the rate cache, plus what the tree
//! spent generating images and videos (each project's media manifest).
//!
//! The context trailer's second line reads from here. The figures come from
//! the usage ledger (`usage_events`) rather than the root agent's in-memory
//! counters, because lanes run as sessions of their own, often on another
//! model: the ledger is the one place their spend and the root's meet, and it
//! is the same source the desktop meter prices, so the two front ends agree
//! on what a chat cost.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use harness_agent::Agent;
use harness_local::source::ModelPricing;
use harness_store::{HistoryError, HistoryStore, ModelUsage};

use crate::pricing;

/// Where a session's tree spend is read from: the history store, rooted at
/// the session whose lanes (at every depth) count toward the bill.
#[derive(Clone)]
pub(crate) struct Ledger {
    store: Arc<HistoryStore>,
    session: String,
    /// Whether a read failure has been written to the developer log. The
    /// meter re-reads the ledger on every usage event and lane spend, so a
    /// ledger that stays broken is reported once, not once per repaint.
    reported: Arc<AtomicBool>,
}

impl Ledger {
    pub(crate) fn new(store: Arc<HistoryStore>, session: impl Into<String>) -> Self {
        Self {
            store,
            session: session.into(),
            reported: Arc::default(),
        }
    }

    /// The ledger `agent`'s usage rows land in, or `None` for an agent whose
    /// usage is attributed to no session (nothing to read back).
    pub(crate) fn for_agent(agent: &Agent) -> Option<Self> {
        let session = agent.usage_session();
        (!session.is_empty()).then(|| Self::new(agent.usage_store().clone(), session))
    }

    /// The root session's own recorded spend, lanes excluded.
    pub(crate) fn root_usage(&self) -> Result<Tokens, HistoryError> {
        let usage = self.store.usage_for_session(&self.session)?;
        Ok(Tokens {
            prompt: usage.prompt_tokens.max(0) as usize,
            completion: usage.completion_tokens.max(0) as usize,
        })
    }

    /// The session tree's spend, priced with whatever rates are cached, plus
    /// the tokens of `in_flight`: the root's call in progress, which the
    /// ledger only sees once it settles. Those count toward the tokens but
    /// not the dollars. Most of a prompt is re-sent history the provider
    /// bills at its cache-hit rate, and only the reply says how much, so
    /// pricing the call at send time at the full input rate overshoots (20×
    /// on Gemini) and the figure would fall back once it settled.
    pub(crate) fn spend(&self, in_flight: Tokens) -> Result<Spend, HistoryError> {
        let rows = self.store.usage_for_tree_by_model(&self.session)?;
        let tree = self.store.session_tree(&self.session)?;
        let media = harness_runtime::media::tree_spend(
            tree.iter()
                .map(|m| (m.id.as_str(), std::path::Path::new(&m.workspace))),
        );
        let mut spend = price_rows(&rows).with_media(media.iter().map(|m| m.cost_usd).sum());
        spend.prompt_tokens += in_flight.prompt;
        spend.completion_tokens += in_flight.completion;
        Ok(spend)
    }

    /// Leave a read failure where a developer will find it — once.
    pub(crate) fn report_failure(&self, error: &HistoryError) {
        if self.reported.swap(true, Ordering::Relaxed) {
            return;
        }
        harness_agent::errlog::record(
            harness_config::paths::errors_log().ok().as_deref(),
            "spend_ledger_read_failed",
            serde_json::json!({ "session": self.session, "error": error.to_string() }),
        );
    }
}

/// A prompt/completion token pair.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub(crate) prompt: usize,
    pub(crate) completion: usize,
}

impl Tokens {
    pub(crate) fn new(prompt: usize, completion: usize) -> Self {
        Self { prompt, completion }
    }

    pub(crate) fn plus(self, other: Tokens) -> Tokens {
        Tokens::new(
            self.prompt + other.prompt,
            self.completion + other.completion,
        )
    }

    /// `self - other`, floored at zero per component.
    pub(crate) fn minus(self, other: Tokens) -> Tokens {
        Tokens::new(
            self.prompt.saturating_sub(other.prompt),
            self.completion.saturating_sub(other.completion),
        )
    }

    /// These tokens as one usage row on `model`, so they price like any other.
    fn as_row(self, model: &str) -> ModelUsage {
        ModelUsage {
            model: model.to_string(),
            source: String::new(),
            prompt_tokens: self.prompt as i64,
            completion_tokens: self.completion as i64,
            cached_prompt_tokens: 0,
            cache_write_tokens: 0,
        }
    }
}

/// A session tree's spend: the token totals and what they cost.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Spend {
    pub(crate) prompt_tokens: usize,
    pub(crate) completion_tokens: usize,
    pub(crate) price: Price,
    /// What the priced models' prompts cost, cache hits and writes
    /// included, over how many prompt tokens: the session's real input rate.
    prompt_usd: f64,
    priced_prompt_tokens: usize,
}

impl Spend {
    pub(crate) fn total_tokens(&self) -> usize {
        self.prompt_tokens + self.completion_tokens
    }

    /// What a prompt token has cost this session on average, cache hits and
    /// writes included, or `None` before any priced prompt. Prompts that are
    /// mostly re-sent history bill mostly at the cached rate, so this, not the
    /// list input rate, is what one more (or one fewer) prompt token costs.
    pub(crate) fn prompt_rate(&self) -> Option<f64> {
        let priced = matches!(self.price, Price::Priced(_) | Price::Partial { .. });
        (priced && self.priced_prompt_tokens > 0)
            .then(|| self.prompt_usd / self.priced_prompt_tokens as f64)
    }

    /// The root agent's own counters priced at its model's rate — the figure
    /// to show when there is no ledger to read.
    pub(crate) fn live(model: &str, tokens: Tokens) -> Self {
        price_rows(&[tokens.as_row(model)])
    }

    /// Add what the tree spent generating images and videos. Those prices
    /// come with each output, so they stand even where no token rate does.
    fn with_media(mut self, usd: f64) -> Self {
        if usd <= 0.0 {
            return self;
        }
        self.price = match self.price {
            Price::Pending => Price::Pending,
            Price::Priced(cost) => Price::Priced(cost + usd),
            Price::Partial {
                usd: cost,
                unpriced,
            } => Price::Partial {
                usd: cost + usd,
                unpriced,
            },
            Price::Unpriced(unpriced) => Price::Partial { usd, unpriced },
        };
        self
    }
}

/// The dollar figure for a spend, or why there isn't one.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Price {
    /// No catalog has been fetched yet (the warm-up is in flight, or the
    /// endpoint couldn't be reached): nothing to show rather than "$0.00".
    Pending,
    /// Every model in the tree has a published rate.
    Priced(f64),
    /// Some of the tree is priced; `unpriced` names the models whose tokens
    /// are *not* in `usd`, so the figure reads as a floor, not a total.
    Partial { usd: f64, unpriced: Vec<String> },
    /// Tokens were spent, but no model in the tree has a published rate.
    Unpriced(Vec<String>),
}

impl Price {
    /// Whether every token in the spend is in the dollar figure.
    pub(crate) fn is_complete(&self) -> bool {
        matches!(self, Price::Priced(_))
    }

    /// The trailer's price segment: `$1.23`, or `$1.23+` when some calls ran
    /// on a model the catalog has no rate for (a local model, an unlisted
    /// one), so the figure reads as a floor. `None` when there is nothing to
    /// show — no catalog yet, nothing priced (all-local is free), or a spend
    /// that rounds to nothing.
    pub(crate) fn label(&self) -> Option<String> {
        // A figure that formats as all zeros ("$0.0000") would read as free.
        let usd = |usd: f64| {
            Some(crate::theme::format_usd(usd))
                .filter(|s| s.chars().any(|c| ('1'..='9').contains(&c)))
        };
        match self {
            Price::Pending => None,
            Price::Priced(cost) => usd(*cost),
            Price::Partial { usd: cost, .. } => usd(*cost).map(|c| format!("{c}+")),
            Price::Unpriced(_) => None,
        }
    }
}

/// Price usage rows with the process-wide rate cache (see [`crate::pricing`]).
pub(crate) fn price_rows(rows: &[ModelUsage]) -> Spend {
    price_rows_with(rows, pricing::is_warm(), pricing::session_rate)
}

/// [`price_rows`] with the cache state passed in, so the pricing rules can
/// be tested without a shared, order-dependent cache: `warm` is whether any
/// catalog has landed, `rate` the per-model lookup.
pub(crate) fn price_rows_with(
    rows: &[ModelUsage],
    warm: bool,
    rate: impl Fn(&str) -> Option<ModelPricing>,
) -> Spend {
    let mut prompt_tokens = 0usize;
    let mut completion_tokens = 0usize;
    let mut usd = 0.0;
    let mut prompt_usd = 0.0;
    let mut priced_prompt_tokens = 0usize;
    let mut priced_any = false;
    let mut unpriced: Vec<String> = Vec::new();
    for row in rows {
        let (prompt, completion) = (
            row.prompt_tokens.max(0) as usize,
            row.completion_tokens.max(0) as usize,
        );
        prompt_tokens += prompt;
        completion_tokens += completion;
        if prompt + completion == 0 {
            continue;
        }
        match rate(&row.model) {
            Some(rate) => {
                priced_any = true;
                let cached = row.cached_prompt_tokens.max(0) as usize;
                let written = row.cache_write_tokens.max(0) as usize;
                usd += rate.cost_of_call(prompt, cached, written, completion);
                prompt_usd += rate.cost_of_call(prompt, cached, written, 0);
                priced_prompt_tokens += prompt;
            }
            None if unpriced.contains(&row.model) => {}
            None => unpriced.push(row.model.clone()),
        }
    }
    let price = if !warm {
        Price::Pending
    } else if unpriced.is_empty() {
        Price::Priced(usd)
    } else if priced_any {
        Price::Partial { usd, unpriced }
    } else {
        Price::Unpriced(unpriced)
    };
    Spend {
        prompt_tokens,
        completion_tokens,
        price,
        prompt_usd,
        priced_prompt_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_store::{SessionMeta, UsageDetail};

    fn row(model: &str, prompt: i64, completion: i64) -> ModelUsage {
        ModelUsage {
            model: model.to_string(),
            source: "oxen_cloud".to_string(),
            prompt_tokens: prompt,
            completion_tokens: completion,
            cached_prompt_tokens: 0,
            cache_write_tokens: 0,
        }
    }

    /// $3/M in, $15/M out for `big`; $1/M in, $2/M out for `small`; nothing
    /// for anything else.
    fn rates(model: &str) -> Option<ModelPricing> {
        match model {
            "big" => Some(ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: None,
            }),
            "small" => Some(ModelPricing {
                input_cost_per_token: 0.000_001,
                output_cost_per_token: 0.000_002,
                cached_input_cost_per_token: None,
            }),
            _ => None,
        }
    }

    #[test]
    fn a_fully_priced_tree_sums_every_model_at_its_own_rate() {
        // The root on the big model, a lane on the small one: tokens add up
        // across the tree and each model is priced at its own rate.
        let spend = price_rows_with(
            &[row("big", 40_000, 10_000), row("small", 100_000, 5_000)],
            true,
            rates,
        );
        assert_eq!(spend.prompt_tokens, 140_000);
        assert_eq!(spend.completion_tokens, 15_000);
        assert_eq!(spend.total_tokens(), 155_000);
        // big: 0.12 + 0.15 = 0.27; small: 0.10 + 0.01 = 0.11
        let Price::Priced(usd) = spend.price else {
            panic!("priced: {:?}", spend.price);
        };
        assert!((usd - 0.38).abs() < 1e-9, "{usd}");
        assert_eq!(spend.price.label().as_deref(), Some("$0.38"));
    }

    #[test]
    fn an_unlisted_model_shows_no_price_rather_than_a_phantom_one() {
        // Every token on a model the catalog doesn't list (any local model):
        // no dollar figure at all, never one that would read as a real cost.
        let spend = price_rows_with(&[row("gpt-6-1-sol", 773_600, 2_900)], true, rates);
        assert_eq!(
            spend.price,
            Price::Unpriced(vec!["gpt-6-1-sol".to_string()])
        );
        assert_eq!(spend.price.label(), None);
    }

    #[test]
    fn a_partly_priced_tree_shows_the_floor() {
        // A priced lane under an unpriced root (or the reverse): the dollars
        // that are known, plus which model is missing from them. Two rows on
        // the same unlisted model name it once.
        let spend = price_rows_with(
            &[
                row("mystery", 1_000, 100),
                row("small", 100_000, 5_000),
                row("mystery", 500, 50),
            ],
            true,
            rates,
        );
        let Price::Partial { usd, unpriced } = &spend.price else {
            panic!("partial: {:?}", spend.price);
        };
        assert!((usd - 0.11).abs() < 1e-9, "{usd}");
        assert_eq!(unpriced, &["mystery".to_string()]);
        assert_eq!(spend.price.label().as_deref(), Some("$0.11+"));
    }

    #[test]
    fn cache_writes_bill_a_quarter_over_the_input_rate() {
        // 100k on `small` ($1/M in), 80k of them written to the cache:
        // $0.10 plus 80k × $0.25/M = $0.12.
        let mut writes = row("small", 100_000, 0);
        writes.cache_write_tokens = 80_000;
        let Price::Priced(usd) = price_rows_with(&[writes], true, rates).price else {
            panic!("priced");
        };
        assert!((usd - 0.12).abs() < 1e-9, "{usd}");
    }

    #[test]
    fn the_prompt_rate_averages_cache_hits_writes_and_models() {
        // `big` ($3/M in): 100k prompt, 50k of them written → $0.30 + $0.0375.
        // `small` ($1/M in): 100k prompt → $0.10. Output never counts, and the
        // unpriced model's prompt stays out of the average.
        let mut writes = row("big", 100_000, 1_000_000);
        writes.cache_write_tokens = 50_000;
        let spend = price_rows_with(
            &[writes, row("small", 100_000, 0), row("mystery", 500_000, 0)],
            true,
            rates,
        );
        let rate = spend.prompt_rate().expect("priced prompts");
        assert!((rate - 0.4375 / 200_000.0).abs() < 1e-15, "{rate}");

        // No catalog yet, or nothing priced: no rate to quote.
        let cold = price_rows_with(&[row("big", 100, 0)], false, rates);
        assert_eq!(cold.prompt_rate(), None);
        let unpriced = price_rows_with(&[row("mystery", 100, 0)], true, rates);
        assert_eq!(unpriced.prompt_rate(), None);
    }

    #[test]
    fn cache_hits_bill_at_the_published_cached_rate_or_else_full_price() {
        let mut hits = row("small", 100_000, 0);
        hits.cached_prompt_tokens = 90_000;
        // `small` publishes no discount: same as an uncached prompt ($0.10).
        let Price::Priced(usd) = price_rows_with(std::slice::from_ref(&hits), true, rates).price
        else {
            panic!("priced");
        };
        assert!((usd - 0.1).abs() < 1e-9, "{usd}");

        // With one: 10k × $1/M + 90k × $0.10/M = $0.019.
        let discounted = |model: &str| {
            rates(model).map(|r| ModelPricing {
                cached_input_cost_per_token: Some(0.000_000_1),
                ..r
            })
        };
        let Price::Priced(usd) = price_rows_with(&[hits], true, discounted).price else {
            panic!("priced");
        };
        assert!((usd - 0.019).abs() < 1e-9, "{usd}");
    }

    #[test]
    fn media_generations_add_to_the_tree_spend() {
        let priced = price_rows_with(&[row("small", 100_000, 5_000)], true, rates);
        assert_eq!(
            priced.clone().with_media(3.0).price.label().as_deref(),
            Some("$3.11")
        );

        // Generations carry their own price, so an otherwise unpriced tree
        // shows them as its floor.
        let unpriced = price_rows_with(&[row("mystery", 1_000, 100)], true, rates);
        assert_eq!(
            unpriced.with_media(0.5).price.label().as_deref(),
            Some("$0.50+")
        );

        let pending = price_rows_with(&[row("small", 1, 1)], false, rates);
        assert_eq!(pending.with_media(1.0).price, Price::Pending);
        assert_eq!(priced.clone().with_media(0.0), priced);
    }

    #[test]
    fn a_cold_cache_is_pending_not_unpriced() {
        // Before any catalog lands nothing can be said about rates, so the
        // trailer shows no price at all rather than blaming the model.
        let spend = price_rows_with(&[row("big", 40_000, 10_000)], false, rates);
        assert_eq!(spend.price, Price::Pending);
        assert_eq!(spend.price.label(), None);
    }

    #[test]
    fn a_spend_that_rounds_to_nothing_shows_no_price() {
        // A handful of cheap tokens: "$0.00" would read as free, so the
        // segment is omitted until it rounds to something visible.
        let spend = price_rows_with(&[row("small", 10, 2)], true, rates);
        assert_eq!(spend.price.label(), None);
        // …and no usage at all is simply nothing to price.
        assert_eq!(price_rows_with(&[], true, rates).price, Price::Priced(0.0));
    }

    #[test]
    fn the_ledger_prices_the_root_and_every_lane_beneath_it() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let root = store.create_session(&SessionMeta::default()).unwrap();
        let lane = store
            .create_session(&SessionMeta {
                parent_session: root.clone(),
                ..Default::default()
            })
            .unwrap();
        let leaf = store
            .create_session(&SessionMeta {
                parent_session: lane.clone(),
                ..Default::default()
            })
            .unwrap();
        let record = |session: &str, model: &str, prompt: usize, completion: usize| {
            store
                .record_model_usage_detailed(
                    model,
                    "oxen_cloud",
                    prompt,
                    completion,
                    &UsageDetail {
                        session_id: session,
                        kind: "turn",
                        ..Default::default()
                    },
                )
                .unwrap();
        };
        // The root on a priced model, its lanes on a cheaper priced one.
        record(&root, "ledger-root-model", 40_000, 10_000);
        record(&lane, "ledger-lane-model", 100_000, 5_000);
        record(&leaf, "ledger-lane-model", 100_000, 5_000);
        crate::pricing::seed_for_test("ledger-root-model", rates("big"));
        crate::pricing::seed_for_test("ledger-lane-model", rates("small"));

        let ledger = Ledger::new(store.clone(), root.clone());
        let spend = ledger.spend(Tokens::default()).unwrap();
        // Tokens: root + both lanes; dollars: 0.27 + 0.11 + 0.11.
        assert_eq!(spend.prompt_tokens, 240_000);
        assert_eq!(spend.completion_tokens, 20_000);
        assert_eq!(spend.price.label().as_deref(), Some("$0.49"));
        // The root's own rows are readable apart from the lanes'.
        assert_eq!(ledger.root_usage().unwrap(), Tokens::new(40_000, 10_000));

        // A call of the root's in flight (sent, not yet settled in the ledger)
        // counts toward the tokens, but not the dollars: what it costs
        // depends on the cache hits only the provider's reply reports.
        let climbing = ledger.spend(Tokens::new(20_000, 0)).unwrap();
        assert_eq!(climbing.prompt_tokens, 260_000);
        assert_eq!(climbing.price.label().as_deref(), Some("$0.49"));

        // A lane's own ledger sees only its subtree, so a watched lane can be
        // priced on its own too.
        let lane_spend = Ledger::new(store, lane).spend(Tokens::default()).unwrap();
        assert_eq!(lane_spend.prompt_tokens, 200_000);
    }

    #[test]
    fn settling_a_cached_call_never_lowers_the_price() {
        // Gemini-shaped rates: cache hits bill at 5% of the input rate.
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let root = store.create_session(&SessionMeta::default()).unwrap();
        crate::pricing::seed_for_test(
            "ledger-cached-model",
            Some(ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: Some(0.000_000_15),
            }),
        );
        let ledger = Ledger::new(store.clone(), root.clone());
        let usd = |spend: Spend| match spend.price {
            Price::Priced(usd) => usd,
            other => panic!("expected a full price, got {other:?}"),
        };
        let settled = usd(ledger.spend(Tokens::default()).unwrap());

        // Sent: a 199k-token prompt, almost all of it re-sent history.
        let sent = ledger.spend(Tokens::new(199_546, 0)).unwrap();
        assert_eq!(sent.prompt_tokens, 199_546);
        let sent = usd(sent);

        // Settled: the reply reports 197k of those tokens read from cache.
        store
            .record_model_usage_detailed(
                "ledger-cached-model",
                "oxen_cloud",
                199_546,
                1_445,
                &UsageDetail {
                    session_id: &root,
                    kind: "turn",
                    cached_prompt_tokens: 197_100,
                    ..Default::default()
                },
            )
            .unwrap();
        let after = usd(ledger.spend(Tokens::default()).unwrap());

        assert!(
            settled <= sent && sent <= after,
            "{settled} → {sent} → {after}"
        );
        // ~$0.0073 uncached + ~$0.0296 cached + ~$0.0217 out.
        assert!((after - 0.058_578).abs() < 1e-6, "{after}");
    }
}
