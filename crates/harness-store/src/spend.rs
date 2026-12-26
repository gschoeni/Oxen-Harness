//! What ledger rows cost: the one place usage is turned into dollars.
//!
//! Every front end (the CLI trailer and `/usage`, the desktop meter, the
//! HTTP server, a headless run's summary) prices through here, so they agree
//! on what a chat cost. A call recorded with a rate on hand carries its cost
//! frozen (see [`ModelUsage::cost_nanos`]); the rest are priced from the
//! rates the caller passes in. A call nothing can price is named, never
//! counted as free.

use crate::store::ModelUsage;
use crate::usage::UsageSlice;
use harness_core::pricing::{nanos_to_usd, ModelPricing};

/// The dollar figure for a spend, or why there isn't one.
#[derive(Debug, Clone, PartialEq)]
pub enum Price {
    /// Some calls have no frozen cost and no catalog has been fetched yet
    /// (the warm-up is in flight, or the endpoint couldn't be reached):
    /// nothing to show rather than "$0.00".
    Pending,
    /// Every call is in the figure.
    Priced(f64),
    /// Some calls are priced; `unpriced` names the models whose tokens are
    /// *not* in `usd`, so the figure reads as a floor, not a total.
    Partial { usd: f64, unpriced: Vec<String> },
    /// Tokens were spent, but nothing could price any of them.
    Unpriced(Vec<String>),
}

impl Price {
    /// Whether every token in the spend is in the dollar figure.
    pub fn is_complete(&self) -> bool {
        matches!(self, Price::Priced(_))
    }

    /// The dollars known so far: the whole bill when [`Self::is_complete`],
    /// a floor otherwise, `None` when nothing is priced.
    pub fn usd(&self) -> Option<f64> {
        match self {
            Price::Priced(usd) | Price::Partial { usd, .. } => Some(*usd),
            Price::Pending | Price::Unpriced(_) => None,
        }
    }

    /// This figure as a floor: the same dollars, no longer the whole bill.
    /// For a spend known to be missing calls (a usage row that could not be
    /// written) even though every recorded call is priced.
    pub fn as_floor(self) -> Price {
        match self {
            Price::Priced(usd) => Price::Partial {
                usd,
                unpriced: Vec::new(),
            },
            other => other,
        }
    }

    /// Whether more may be spent under a cap of `cap` dollars. Only a
    /// complete figure below the cap says yes. A cap is a promise not to
    /// pass a number, so a figure that is a floor, or missing, stops the
    /// spending rather than being read as "under".
    pub fn under_cap(&self, cap: f64) -> Result<(), CapStop> {
        match self {
            Price::Priced(spent) if *spent < cap => Ok(()),
            Price::Priced(spent) => Err(CapStop::Reached { spent: *spent }),
            Price::Partial { usd, .. } if *usd >= cap => Err(CapStop::Reached { spent: *usd }),
            Price::Partial { unpriced, .. } | Price::Unpriced(unpriced) => Err(CapStop::Unknown {
                unpriced: unpriced.clone(),
            }),
            Price::Pending => Err(CapStop::Unknown {
                unpriced: Vec::new(),
            }),
        }
    }

    /// The models whose tokens the figure leaves out.
    pub fn unpriced(&self) -> &[String] {
        match self {
            Price::Partial { unpriced, .. } | Price::Unpriced(unpriced) => unpriced,
            Price::Pending | Price::Priced(_) => &[],
        }
    }
}

/// Why a spending cap says stop (see [`Price::under_cap`]).
#[derive(Debug, Clone, PartialEq)]
pub enum CapStop {
    /// The known spend has reached the cap.
    Reached { spent: f64 },
    /// The spend is not fully known: nothing is priced yet, or `unpriced`
    /// models' calls are missing from the figure. A floor under the cap is
    /// not a total under the cap.
    Unknown { unpriced: Vec<String> },
}

impl CapStop {
    /// The stop in words, given the cap it was checked against.
    pub fn explain(&self, cap: f64) -> String {
        match self {
            CapStop::Reached { spent } => {
                format!("${spent:.2} has been spent and the cap is ${cap:.2}")
            }
            CapStop::Unknown { unpriced } if unpriced.is_empty() => format!(
                "the cap is ${cap:.2} and what has been spent can't be priced yet \
                 (no rates on hand, or usage that could not be recorded)"
            ),
            CapStop::Unknown { unpriced } => format!(
                "the cap is ${cap:.2} and what has been spent isn't fully known: no rate is \
                 on record for {}",
                unpriced.join(", ")
            ),
        }
    }
}

/// A set of ledger rows priced: the token totals and what they cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Spend {
    pub calls: usize,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    /// The part of `prompt_tokens` served from the provider's cache.
    pub cached_prompt_tokens: usize,
    pub price: Price,
    /// What the priced models' prompts cost, cache hits and writes
    /// included, over how many prompt tokens: the real input rate.
    prompt_usd: f64,
    priced_prompt_tokens: usize,
}

impl Spend {
    pub fn total_tokens(&self) -> usize {
        self.prompt_tokens + self.completion_tokens
    }

    /// The share of the prompt the provider served from cache, 0 to 1.
    pub fn cached_share(&self) -> f64 {
        if self.prompt_tokens == 0 {
            return 0.0;
        }
        self.cached_prompt_tokens as f64 / self.prompt_tokens as f64
    }

    /// What a prompt token has cost on average, cache hits and writes
    /// included, or `None` before any priced prompt. Prompts that are mostly
    /// re-sent history bill mostly at the cached rate, so this, not the list
    /// input rate, is what one more (or one fewer) prompt token costs.
    pub fn prompt_rate(&self) -> Option<f64> {
        (self.price.usd().is_some() && self.priced_prompt_tokens > 0)
            .then(|| self.prompt_usd / self.priced_prompt_tokens as f64)
    }

    /// Add dollars that come already priced (a generated image or video),
    /// so they stand even where no token rate does.
    pub fn with_extra_usd(mut self, extra: f64) -> Self {
        if extra <= 0.0 {
            return self;
        }
        self.price = match self.price {
            Price::Pending => Price::Pending,
            Price::Priced(usd) => Price::Priced(usd + extra),
            Price::Partial { usd, unpriced } => Price::Partial {
                usd: usd + extra,
                unpriced,
            },
            Price::Unpriced(unpriced) => Price::Partial {
                usd: extra,
                unpriced,
            },
        };
        self
    }
}

/// Price `rows`. `rate` looks up a model's current rates, for calls with no
/// frozen cost; `warm` says whether any catalog has landed, which is what
/// tells "no rate for this model" from "rates not fetched yet".
pub fn price_rows(
    rows: &[ModelUsage],
    warm: bool,
    rate: impl Fn(&str) -> Option<ModelPricing>,
) -> Spend {
    let mut spend = Spend {
        calls: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        cached_prompt_tokens: 0,
        price: Price::Pending,
        prompt_usd: 0.0,
        priced_prompt_tokens: 0,
    };
    let mut usd = 0.0;
    let mut priced_any = false;
    let mut waiting_on_rates = false;
    let mut unpriced: Vec<String> = Vec::new();
    for row in rows {
        let (prompt, completion) = (
            row.prompt_tokens.max(0) as usize,
            row.completion_tokens.max(0) as usize,
        );
        let cached = row.cached_prompt_tokens.max(0) as usize;
        let written = row.cache_write_tokens.max(0) as usize;
        spend.calls += row.calls.max(0) as usize;
        spend.prompt_tokens += prompt;
        spend.completion_tokens += completion;
        spend.cached_prompt_tokens += cached.min(prompt);
        if prompt + completion == 0 {
            continue;
        }
        let current = rate(&row.model);
        waiting_on_rates |= row.cost_nanos.is_none();
        let cost = match (row.cost_nanos, current) {
            (Some(nanos), _) => Some(nanos_to_usd(nanos)),
            (None, Some(rate)) => Some(rate.cost_of_call(prompt, cached, written, completion)),
            (None, None) => None,
        };
        match cost {
            Some(cost) => {
                priced_any = true;
                usd += cost;
                // A frozen row keeps one total, not its prompt share; the
                // current rate splits it closely enough for an average.
                if let Some(rate) = current {
                    spend.prompt_usd += rate.cost_of_call(prompt, cached, written, 0);
                    spend.priced_prompt_tokens += prompt;
                }
            }
            None => {
                if !unpriced.contains(&row.model) {
                    unpriced.push(row.model.clone());
                }
            }
        }
    }
    spend.price = if waiting_on_rates && !warm {
        Price::Pending
    } else if unpriced.is_empty() {
        Price::Priced(usd)
    } else if priced_any {
        Price::Partial { usd, unpriced }
    } else {
        Price::Unpriced(unpriced)
    };
    spend
}

/// One group of a usage report, priced.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportLine {
    /// The group: a stage, a model, a day. Empty for calls the grouping
    /// doesn't apply to.
    pub key: String,
    /// The models that made the group's calls, busiest first.
    pub models: Vec<String>,
    pub spend: Spend,
}

/// A usage report priced: one line per group, and the same rows priced as
/// one set. The lines always sum to the total.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub lines: Vec<ReportLine>,
    pub total: Spend,
}

/// Price a report's slices (see [`crate::HistoryStore::usage_report`]),
/// costliest group first; groups nothing can price sort last, by tokens.
pub fn price_report(
    slices: &[UsageSlice],
    warm: bool,
    rate: impl Fn(&str) -> Option<ModelPricing>,
) -> Report {
    let mut groups: Vec<(String, Vec<ModelUsage>)> = Vec::new();
    for slice in slices {
        match groups.iter_mut().find(|(key, _)| *key == slice.key) {
            Some((_, rows)) => rows.push(slice.usage.clone()),
            None => groups.push((slice.key.clone(), vec![slice.usage.clone()])),
        }
    }
    let mut lines: Vec<ReportLine> = groups
        .into_iter()
        .map(|(key, rows)| {
            let mut models: Vec<String> = Vec::new();
            for row in &rows {
                if !models.contains(&row.model) {
                    models.push(row.model.clone());
                }
            }
            ReportLine {
                key,
                models,
                spend: price_rows(&rows, warm, &rate),
            }
        })
        .collect();
    lines.sort_by(|a, b| {
        let usd = |line: &ReportLine| line.spend.price.usd().unwrap_or(-1.0);
        usd(b)
            .total_cmp(&usd(a))
            .then_with(|| b.spend.total_tokens().cmp(&a.spend.total_tokens()))
            .then_with(|| a.key.cmp(&b.key))
    });
    let all: Vec<ModelUsage> = slices.iter().map(|s| s.usage.clone()).collect();
    Report {
        lines,
        total: price_rows(&all, warm, &rate),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(model: &str, prompt: i64, completion: i64) -> ModelUsage {
        ModelUsage {
            model: model.to_string(),
            source: String::new(),
            prompt_tokens: prompt,
            completion_tokens: completion,
            cached_prompt_tokens: 0,
            cache_write_tokens: 0,
            calls: 1,
            cost_nanos: None,
        }
    }

    fn frozen(model: &str, prompt: i64, completion: i64, usd: f64) -> ModelUsage {
        ModelUsage {
            cost_nanos: Some(harness_core::pricing::usd_to_nanos(usd)),
            ..row(model, prompt, completion)
        }
    }

    fn rates(model: &str) -> Option<ModelPricing> {
        let per_million = |input: f64, output: f64| ModelPricing {
            input_cost_per_token: input / 1e6,
            output_cost_per_token: output / 1e6,
            cached_input_cost_per_token: None,
        };
        match model {
            "big" => Some(per_million(10.0, 50.0)),
            "small" => Some(per_million(1.0, 5.0)),
            _ => None,
        }
    }

    fn slice(key: &str, usage: ModelUsage) -> UsageSlice {
        UsageSlice {
            key: key.to_string(),
            usage,
        }
    }

    #[test]
    fn a_frozen_cost_stands_whatever_the_rate_is_now() {
        // Recorded at $2; today's rate would make it $10.
        let spend = price_rows(&[frozen("big", 1_000_000, 0, 2.0)], true, rates);
        assert_eq!(spend.price, Price::Priced(2.0));
        // And it needs no catalog at all: an offline start still shows it.
        let offline = price_rows(&[frozen("big", 1_000_000, 0, 2.0)], false, |_| None);
        assert_eq!(offline.price, Price::Priced(2.0));
    }

    #[test]
    fn a_call_with_no_frozen_cost_prices_from_the_current_rate() {
        let spend = price_rows(&[row("small", 1_000_000, 200_000)], true, rates);
        assert_eq!(spend.price, Price::Priced(2.0));
        assert_eq!((spend.calls, spend.total_tokens()), (1, 1_200_000));
    }

    #[test]
    fn unknown_is_a_floor_and_never_zero() {
        let rows = [frozen("big", 1000, 0, 0.5), row("mystery", 1000, 0)];
        let spend = price_rows(&rows, true, rates);
        assert_eq!(
            spend.price,
            Price::Partial {
                usd: 0.5,
                unpriced: vec!["mystery".to_string()]
            }
        );
        assert!(!spend.price.is_complete());
        let nothing = price_rows(&[row("mystery", 1000, 0)], true, rates);
        assert_eq!(nothing.price.usd(), None);
        assert_eq!(nothing.price.unpriced(), ["mystery".to_string()]);
    }

    #[test]
    fn rates_not_fetched_yet_is_pending_not_unpriced() {
        let spend = price_rows(&[row("small", 1000, 0)], false, |_| None);
        assert_eq!(spend.price, Price::Pending);
    }

    #[test]
    fn cache_hits_show_in_the_cached_share_and_the_prompt_rate() {
        let mut hit = row("big", 1_000_000, 0);
        hit.cached_prompt_tokens = 750_000;
        let cached_rate = |_: &str| {
            Some(ModelPricing {
                input_cost_per_token: 10.0 / 1e6,
                output_cost_per_token: 50.0 / 1e6,
                cached_input_cost_per_token: Some(1.0 / 1e6),
            })
        };
        let spend = price_rows(&[hit], true, cached_rate);
        assert_eq!(spend.cached_share(), 0.75);
        // 250K fresh at $10/M + 750K cached at $1/M = $3.25 over 1M tokens.
        let rate = spend.prompt_rate().unwrap();
        assert!((rate - 3.25 / 1e6).abs() < 1e-12, "{rate}");
    }

    #[test]
    fn already_priced_extras_add_to_any_figure() {
        let priced = price_rows(&[frozen("big", 10, 0, 1.0)], true, rates).with_extra_usd(0.5);
        assert_eq!(priced.price, Price::Priced(1.5));
        let unpriced = price_rows(&[row("mystery", 10, 0)], true, rates).with_extra_usd(0.5);
        assert_eq!(unpriced.price.usd(), Some(0.5));
        assert!(!unpriced.price.is_complete());
    }

    #[test]
    fn only_a_complete_figure_below_the_cap_allows_more_spending() {
        assert_eq!(Price::Priced(0.5).under_cap(1.0), Ok(()));
        assert_eq!(
            Price::Priced(1.0).under_cap(1.0),
            Err(CapStop::Reached { spent: 1.0 })
        );
        // A floor below the cap is not a total below the cap.
        let floor = Price::Partial {
            usd: 0.2,
            unpriced: vec!["mystery".into()],
        };
        assert_eq!(
            floor.under_cap(1.0),
            Err(CapStop::Unknown {
                unpriced: vec!["mystery".into()]
            })
        );
        // A floor already past the cap is simply past it.
        assert_eq!(floor.under_cap(0.1), Err(CapStop::Reached { spent: 0.2 }));
        for unknown in [Price::Pending, Price::Unpriced(vec!["m".into()])] {
            assert!(matches!(
                unknown.under_cap(1.0),
                Err(CapStop::Unknown { .. })
            ));
        }
        // A row that was lost makes even a fully priced figure a floor.
        assert!(matches!(
            Price::Priced(0.5).as_floor().under_cap(1.0),
            Err(CapStop::Unknown { .. })
        ));
        let why = floor.under_cap(1.0).unwrap_err().explain(1.0);
        assert!(why.contains("mystery") && why.contains("$1.00"), "{why}");
    }

    #[test]
    fn report_lines_sum_to_the_total_and_sort_by_cost() {
        let slices = [
            slice("implement", frozen("small", 5000, 500, 0.02)),
            slice("implement", row("small", 1_000_000, 0)),
            slice("plan", frozen("big", 2000, 300, 0.40)),
            slice("review", row("mystery", 900, 90)),
        ];
        let report = price_report(&slices, true, rates);
        let keys: Vec<&str> = report.lines.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, ["implement", "plan", "review"]);
        assert_eq!(report.lines[0].spend.price, Price::Priced(1.02));
        assert_eq!(report.lines[0].models, ["small".to_string()]);

        let line_usd: f64 = report
            .lines
            .iter()
            .filter_map(|l| l.spend.price.usd())
            .sum();
        assert!((line_usd - report.total.price.usd().unwrap()).abs() < 1e-9);
        let line_tokens: usize = report.lines.iter().map(|l| l.spend.total_tokens()).sum();
        assert_eq!(line_tokens, report.total.total_tokens());
        let line_calls: usize = report.lines.iter().map(|l| l.spend.calls).sum();
        assert_eq!(line_calls, report.total.calls);
        // The unpriced stage keeps the total a floor.
        assert_eq!(report.total.price.unpriced(), ["mystery".to_string()]);
    }
}
