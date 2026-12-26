//! Cache of catalog-reported per-model rates.
//!
//! A hosted catalog fetch takes seconds; the startup banner's all-time spend
//! is drawn in milliseconds. So every catalog fetch (see
//! `source::oxen_model_pricing_catalog_at`) records the rates it saw here,
//! and a front end can price what's on record from this file instantly, then
//! let the background fetch refresh it. Rates are merged per model, last
//! fetch wins: a self-hosted endpoint that prices a model the public hub
//! doesn't list keeps that model priced.

use std::collections::BTreeMap;

use harness_config::{paths, read_versioned, write_versioned};
use serde::{Deserialize, Serialize};

use crate::source::ModelPricing;

pub use harness_core::billing_key;

/// Schema version for `model-rates.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// The persisted cache: model id → per-token rates.
#[derive(Debug, Default, Serialize, Deserialize)]
struct RatesFile {
    #[serde(default)]
    models: BTreeMap<String, ModelPricing>,
}

fn load_file() -> RatesFile {
    paths::model_rates_file()
        .map(|p| read_versioned::<RatesFile>(&p).1)
        .unwrap_or_default()
}

/// Every rate on record, from whichever catalog fetches have landed so far.
/// Empty until the first fetch ever completes.
pub fn load() -> BTreeMap<String, ModelPricing> {
    load_file().models
}

/// Merge freshly fetched rates into the cache. Best-effort (a cache write
/// must never fail a catalog fetch) and only touches disk when something
/// actually changed.
pub fn record<I: IntoIterator<Item = (String, ModelPricing)>>(entries: I) {
    let Ok(path) = paths::model_rates_file() else {
        return;
    };
    let mut file = load_file();
    let mut changed = false;
    for (id, rate) in entries {
        if file.models.get(&id) != Some(&rate) {
            file.models.insert(id, rate);
            changed = true;
        }
    }
    if changed {
        let _ = write_versioned(&path, SCHEMA_VERSION, &file);
        if let Ok(mut book) = BOOK.write() {
            *book = Some(file.models);
        }
    }
}

/// The rates in memory: the disk cache as of first use, replaced by every
/// fetch this process makes. Asked once per model call, so it must not
/// touch the disk each time.
static BOOK: std::sync::RwLock<Option<BTreeMap<String, ModelPricing>>> =
    std::sync::RwLock::new(None);

/// The rate on record for `billing_key`, without a request or (after the
/// first call) a disk read. `None` when no catalog seen so far lists it.
pub fn lookup(billing_key: &str) -> Option<ModelPricing> {
    if let Ok(book) = BOOK.read() {
        if let Some(rates) = book.as_ref() {
            return rates.get(billing_key).copied();
        }
    }
    let rates = load();
    let found = rates.get(billing_key).copied();
    // A poisoned lock only costs the cache: the next call reads disk again.
    if let Ok(mut book) = BOOK.write() {
        book.get_or_insert(rates);
    }
    found
}

/// What a call on `billing_key` costs right now, for freezing onto its usage
/// row: the catalog's rate, zero for a model that runs on this machine, and
/// `None` (unknown, never free) for anything else.
pub fn for_ledger(billing_key: &str) -> Option<ModelPricing> {
    lookup(billing_key).or_else(|| {
        let model = billing_key.split('@').next().unwrap_or(billing_key);
        crate::limits::is_local_model(model).then_some(ModelPricing {
            input_cost_per_token: 0.0,
            output_cost_per_token: 0.0,
            cached_input_cost_per_token: None,
        })
    })
}

/// Forget the in-memory rates, so a test that swaps the harness directory
/// reads its own file.
#[cfg(test)]
fn forget() {
    if let Ok(mut book) = BOOK.write() {
        *book = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_then_read_back_and_merge() {
        let _home = crate::temp_harness_dir();
        forget();
        assert!(load().is_empty());

        let opus = ModelPricing {
            input_cost_per_token: 0.000_005,
            output_cost_per_token: 0.000_025,
            cached_input_cost_per_token: None,
        };
        record(vec![("claude-opus-4-8".to_string(), opus)]);
        assert_eq!(load().get("claude-opus-4-8"), Some(&opus));

        // A later fetch (another endpoint, a price change) merges: new models
        // join, a changed rate replaces, untouched ones stay.
        let cheaper = ModelPricing {
            input_cost_per_token: 0.000_004,
            output_cost_per_token: 0.000_020,
            cached_input_cost_per_token: None,
        };
        let local = ModelPricing {
            input_cost_per_token: 0.000_002_6,
            output_cost_per_token: 0.000_013,
            cached_input_cost_per_token: None,
        };
        record(vec![
            ("claude-opus-4-8".to_string(), cheaper),
            ("gpt-6-1-sol".to_string(), local),
        ]);
        let rates = load();
        assert_eq!(rates.get("claude-opus-4-8"), Some(&cheaper));
        assert_eq!(rates.get("gpt-6-1-sol"), Some(&local));
        assert_eq!(rates.len(), 2);
    }

    #[test]
    fn the_ledger_rate_is_the_catalogs_or_unknown_never_a_guess() {
        let _home = crate::temp_harness_dir();
        forget();
        assert_eq!(lookup("claude-opus-4-8"), None);
        assert_eq!(for_ledger("some-unlisted-cloud-model"), None);

        let fast = ModelPricing {
            input_cost_per_token: 0.000_01,
            output_cost_per_token: 0.000_05,
            cached_input_cost_per_token: None,
        };
        // A fetch that lands later is visible without a restart, and a tier
        // prices under its own key.
        record(vec![("claude-opus-4-8@ultrafast".to_string(), fast)]);
        assert_eq!(for_ledger("claude-opus-4-8@ultrafast"), Some(fast));
        assert_eq!(for_ledger("claude-opus-4-8"), None);
        forget();
    }

    #[test]
    fn a_model_that_runs_on_this_machine_is_free() {
        let _home = crate::temp_harness_dir();
        forget();
        let local = crate::catalog::catalog()
            .first()
            .map(|spec| spec.id.clone())
            .expect("the embedded catalog lists a model");
        let rate = for_ledger(&local).expect("a local model has a known price");
        assert_eq!(rate.cost_of(1_000_000, 1_000_000), 0.0);
        forget();
    }
}
