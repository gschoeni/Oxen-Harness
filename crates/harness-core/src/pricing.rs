//! What a model call costs.
//!
//! The rates live here, below every crate that touches spend, so the usage
//! ledger can freeze a call's cost in the same write that records its tokens
//! and every front end prices a row with the same arithmetic.

use serde::{Deserialize, Serialize};

/// What writing a prompt token into the provider's cache costs on top of the
/// input rate, as a fraction of it: Anthropic's five-minute cache writes bill
/// at 1.25× input, and the hub passes that through. (One-hour writes cost
/// 2×, but the harness never asks for that lifetime.)
pub const CACHE_WRITE_PREMIUM: f64 = 0.25;

/// Per-token US-dollar pricing for a cloud model (input and output priced
/// separately, matching the Oxen models API's `input_cost_per_token` /
/// `output_cost_per_token`). Costs are per single token.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input_cost_per_token: f64,
    pub output_cost_per_token: f64,
    /// What a prompt token served from the provider's cache bills at, when
    /// the catalog publishes a discount. Without one, cached tokens bill at
    /// the full input rate — the hub's rule, so the meter matches the bill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_cost_per_token: Option<f64>,
}

impl ModelPricing {
    /// The dollar cost of `input_tokens` prompt tokens plus `output_tokens`
    /// completion tokens at these rates, with no cache hits.
    pub fn cost_of(&self, input_tokens: usize, output_tokens: usize) -> f64 {
        self.cost_with_cache(input_tokens, 0, output_tokens)
    }

    /// [`Self::cost_of`] where `cached_tokens` of the prompt were cache hits.
    /// Clamped to the prompt, as the hub does, so an over-report can't make
    /// the uncached share negative.
    pub fn cost_with_cache(
        &self,
        input_tokens: usize,
        cached_tokens: usize,
        output_tokens: usize,
    ) -> f64 {
        self.cost_of_call(input_tokens, cached_tokens, 0, output_tokens)
    }

    /// [`Self::cost_with_cache`] where `cache_write_tokens` of the prompt were
    /// also written into the provider's cache. Written tokens are among the
    /// uncached ones and bill at the input rate like them, plus the
    /// [`CACHE_WRITE_PREMIUM`] — the hub's rule, clamped the same way so an
    /// over-report can't bill more writes than uncached tokens.
    pub fn cost_of_call(
        &self,
        input_tokens: usize,
        cached_tokens: usize,
        cache_write_tokens: usize,
        output_tokens: usize,
    ) -> f64 {
        let cached = cached_tokens.min(input_tokens);
        let written = cache_write_tokens.min(input_tokens - cached);
        let cached_rate = self
            .cached_input_cost_per_token
            .unwrap_or(self.input_cost_per_token);
        (input_tokens - cached) as f64 * self.input_cost_per_token
            + written as f64 * self.input_cost_per_token * CACHE_WRITE_PREMIUM
            + cached as f64 * cached_rate
            + output_tokens as f64 * self.output_cost_per_token
    }
}

/// Nano-dollars in a dollar. The ledger stores cost as whole nano-dollars so
/// sums are exact: a ten-token call on a cheap model is a fraction of a
/// micro-dollar, and thousands of those must not round away.
pub const NANOS_PER_USD: f64 = 1_000_000_000.0;

/// `usd` as whole nano-dollars, rounded to nearest.
pub fn usd_to_nanos(usd: f64) -> i64 {
    (usd * NANOS_PER_USD).round() as i64
}

/// Whole nano-dollars as dollars.
pub fn nanos_to_usd(nanos: i64) -> f64 {
    nanos as f64 / NANOS_PER_USD
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nano_dollars_keep_a_tiny_call_and_sum_exactly() {
        let rate = ModelPricing {
            input_cost_per_token: 0.000_000_1,
            output_cost_per_token: 0.000_000_4,
            cached_input_cost_per_token: None,
        };
        // Ten prompt tokens at $0.10/M is a micro-dollar: it survives.
        let one = usd_to_nanos(rate.cost_of(10, 0));
        assert_eq!(one, 1_000);
        assert_eq!(nanos_to_usd(one * 1_000_000), 1.0);
    }
}
