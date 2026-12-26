//! Core domain types for oxen-harness.
//!
//! This crate holds the provider-agnostic message and role types that flow
//! through the agent loop, plus the defaults that pin the harness to Oxen.ai.

pub mod attach;
pub mod bounded;
pub mod fmt;
pub mod git;
pub mod json;
pub mod message;
pub mod pricing;
pub mod text;

pub use message::{Message, Role};

/// The key a model call is priced and ledgered under: the model id on its
/// default tier, `{model}@{tier}` on a named service tier (e.g.
/// `gpt-6-1-sol@ultrafast`). Tiers bill at their own rates, so the usage
/// ledger records the tier in the model column and every pricing catalog
/// carries an entry per priced tier — existing spend reports then price tier
/// calls correctly without knowing tiers exist.
pub fn billing_key(model: &str, tier: Option<&str>) -> String {
    match tier.filter(|t| !t.is_empty()) {
        Some(tier) => format!("{model}@{tier}"),
        None => model.to_string(),
    }
}

/// The tier a call is billed on, given the tier it asked for and the one the
/// endpoint reported serving. Without a report the requested tier stands.
/// With one, the request's tier stands only if it was served: the hub falls
/// back to the default tier when a model doesn't offer the one asked for,
/// and bills that. Any other reported tier (Anthropic may report `priority`
/// capacity nobody asked for) bills at the base rates, since pricing
/// catalogs list only the tiers a chat can ask for.
pub fn billed_tier(requested: Option<&str>, served: Option<&str>) -> Option<String> {
    let requested = requested.filter(|t| !t.is_empty())?;
    match served.map(str::trim) {
        Some(served) if !served.eq_ignore_ascii_case(requested) => None,
        _ => Some(requested.to_string()),
    }
}

/// Default model the harness talks to when none is configured.
pub const DEFAULT_MODEL: &str = "claude-opus-4-8";

/// Base URL for the Oxen.ai OpenAI-compatible inference API.
///
/// The chat completions endpoint is `{DEFAULT_BASE_URL}/chat/completions`.
pub const DEFAULT_BASE_URL: &str = "https://hub.oxen.ai/api/ai";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reported_tier_is_the_billed_one() {
        // Asked for ultrafast, served it: billed on it.
        assert_eq!(
            billed_tier(Some("ultrafast"), Some("ultrafast")).as_deref(),
            Some("ultrafast")
        );
        assert_eq!(
            billed_tier(Some("ultrafast"), Some("Ultrafast")).as_deref(),
            Some("ultrafast")
        );
        // Asked for it on a model that doesn't offer it: the hub served and
        // billed the default tier, so the base rates apply.
        assert_eq!(billed_tier(Some("ultrafast"), Some("default")), None);
        // A tier nobody asked for has no catalog price: base rates.
        assert_eq!(billed_tier(None, Some("priority")), None);
        assert_eq!(billed_tier(None, Some("standard")), None);
        // An endpoint that says nothing: trust the request.
        assert_eq!(
            billed_tier(Some("ultrafast"), None).as_deref(),
            Some("ultrafast")
        );
        assert_eq!(billed_tier(Some(""), None), None);
    }
}
