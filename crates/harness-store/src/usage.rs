//! Reports over the usage ledger: the same rows cut by stage, model, lineup,
//! session, day, or call kind, and the call-by-call listing behind them.
//!
//! Every report is a `GROUP BY` over one filtered set of `usage_events`
//! rows, so two cuts of the same filter always sum to the same total. Pricing
//! the result is [`crate::spend`]'s job.

use serde::Serialize;

use crate::store::{HistoryError, HistoryStore, ModelUsage};

/// What a usage report groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageGroup {
    Stage,
    Model,
    Lineup,
    Session,
    Day,
    Kind,
}

impl UsageGroup {
    /// Every grouping, in the order a help line lists them.
    pub const ALL: [UsageGroup; 6] = [
        UsageGroup::Stage,
        UsageGroup::Model,
        UsageGroup::Lineup,
        UsageGroup::Session,
        UsageGroup::Day,
        UsageGroup::Kind,
    ];

    pub fn name(self) -> &'static str {
        match self {
            UsageGroup::Stage => "stage",
            UsageGroup::Model => "model",
            UsageGroup::Lineup => "lineup",
            UsageGroup::Session => "session",
            UsageGroup::Day => "day",
            UsageGroup::Kind => "kind",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.name() == name)
    }

    /// The SQL expression a row's group key is read from. Fixed text only:
    /// nothing a caller passes reaches the statement.
    fn key_sql(self) -> &'static str {
        match self {
            UsageGroup::Stage => "stage",
            UsageGroup::Model => "model",
            UsageGroup::Lineup => "lineup",
            UsageGroup::Session => "session_id",
            UsageGroup::Day => "date(created_at, 'unixepoch', 'localtime')",
            UsageGroup::Kind => "kind",
        }
    }
}

/// Which ledger rows a report covers. The default covers all of them.
#[derive(Debug, Clone, Copy, Default)]
pub struct UsageFilter<'a> {
    /// Only this session and every lane beneath it.
    pub tree: Option<&'a str>,
    /// Only calls at or after this Unix time (seconds).
    pub since: Option<i64>,
    /// Only calls before this Unix time (seconds).
    pub until: Option<i64>,
}

impl UsageFilter<'_> {
    /// The filter as a statement prelude, a `WHERE` body, and its three
    /// parameters. Absent bounds bind as NULL and match every row.
    fn sql(&self) -> (&'static str, &'static str, [rusqlite::types::Value; 3]) {
        use rusqlite::types::Value;
        let prelude = "WITH RECURSIVE tree(id) AS (
                 SELECT ?1 WHERE ?1 IS NOT NULL
                 UNION ALL
                 SELECT s.id FROM sessions s JOIN tree ON s.parent_session = tree.id
             )";
        let filter = "(?1 IS NULL OR session_id IN (SELECT id FROM tree))
               AND (?2 IS NULL OR created_at >= ?2)
               AND (?3 IS NULL OR created_at < ?3)";
        let params = [
            self.tree
                .map_or(Value::Null, |t| Value::Text(t.to_string())),
            self.since.map_or(Value::Null, Value::Integer),
            self.until.map_or(Value::Null, Value::Integer),
        ];
        (prelude, filter, params)
    }
}

/// One group's calls on one model, frozen and unfrozen calls apart (see
/// [`ModelUsage::cost_nanos`]). A group spans as many slices as it has models.
#[derive(Debug, Clone, Serialize)]
pub struct UsageSlice {
    /// The group this slice belongs to: a stage name, a day, a session id.
    /// Empty for rows the grouping doesn't apply to (a call outside any
    /// lineup has no stage).
    pub key: String,
    pub usage: ModelUsage,
}

/// One model call as the ledger recorded it: everything needed to check a
/// figure by hand.
#[derive(Debug, Clone, Serialize)]
pub struct UsageCall {
    pub id: i64,
    /// Unix time (seconds) the call settled.
    pub created_at: i64,
    pub session_id: String,
    pub turn_seq: Option<i64>,
    pub lineup: String,
    pub stage: String,
    pub kind: String,
    /// The model (and service tier) that answered and was billed.
    pub model: String,
    /// The model the call asked for; empty when it wasn't recorded.
    pub requested_model: String,
    pub source: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_prompt_tokens: i64,
    pub cache_write_tokens: i64,
    /// Frozen cost in nano-dollars, or `None` when no rate was on hand.
    pub cost_nanos: Option<i64>,
    /// Per-token rates the frozen cost was computed with.
    pub input_rate: Option<f64>,
    pub cached_rate: Option<f64>,
    pub output_rate: Option<f64>,
    pub latency_ms: Option<i64>,
    pub retries: i64,
    /// Joins the call to its line in `requests.jsonl`.
    pub request_id: String,
}

impl UsageCall {
    /// This call as a one-call aggregate, so it prices like any other row.
    pub fn as_usage(&self) -> ModelUsage {
        ModelUsage {
            model: self.model.clone(),
            source: self.source.clone(),
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            cached_prompt_tokens: self.cached_prompt_tokens,
            cache_write_tokens: self.cache_write_tokens,
            calls: 1,
            cost_nanos: self.cost_nanos,
        }
    }
}

impl HistoryStore {
    /// The rows `filter` selects, summed per (`by` key, model), most tokens
    /// first within a key. Keys come back in ascending order.
    pub fn usage_report(
        &self,
        filter: &UsageFilter<'_>,
        by: UsageGroup,
    ) -> Result<Vec<UsageSlice>, HistoryError> {
        let (prelude, body, params) = filter.sql();
        let key = by.key_sql();
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{prelude}
             SELECT {key} AS k, model, source, SUM(prompt_tokens), SUM(completion_tokens),
                    SUM(cached_prompt_tokens), SUM(cache_write_tokens),
                    COUNT(*), SUM(cost_nanos)
             FROM usage_events WHERE {body}
             GROUP BY k, model, source, cost_nanos IS NULL
             ORDER BY k ASC, SUM(prompt_tokens + completion_tokens) DESC, model ASC"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |row| {
            Ok(UsageSlice {
                key: row.get(0)?,
                usage: ModelUsage {
                    model: row.get(1)?,
                    source: row.get(2)?,
                    prompt_tokens: row.get(3)?,
                    completion_tokens: row.get(4)?,
                    cached_prompt_tokens: row.get(5)?,
                    cache_write_tokens: row.get(6)?,
                    calls: row.get(7)?,
                    cost_nanos: row.get(8)?,
                },
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(HistoryError::from)
    }

    /// Every call `filter` selects, oldest first.
    pub fn usage_calls(&self, filter: &UsageFilter<'_>) -> Result<Vec<UsageCall>, HistoryError> {
        let (prelude, body, params) = filter.sql();
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{prelude}
             SELECT id, created_at, session_id, turn_seq, lineup, stage, kind, model,
                    requested_model, source, prompt_tokens, completion_tokens,
                    cached_prompt_tokens, cache_write_tokens, cost_nanos, input_rate,
                    cached_rate, output_rate, latency_ms, retries, request_id
             FROM usage_events WHERE {body}
             ORDER BY id ASC"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |row| {
            Ok(UsageCall {
                id: row.get(0)?,
                created_at: row.get(1)?,
                session_id: row.get(2)?,
                turn_seq: row.get(3)?,
                lineup: row.get(4)?,
                stage: row.get(5)?,
                kind: row.get(6)?,
                model: row.get(7)?,
                requested_model: row.get(8)?,
                source: row.get(9)?,
                prompt_tokens: row.get(10)?,
                completion_tokens: row.get(11)?,
                cached_prompt_tokens: row.get(12)?,
                cache_write_tokens: row.get(13)?,
                cost_nanos: row.get(14)?,
                input_rate: row.get(15)?,
                cached_rate: row.get(16)?,
                output_rate: row.get(17)?,
                latency_ms: row.get(18)?,
                retries: row.get(19)?,
                request_id: row.get(20)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(HistoryError::from)
    }

    /// Note that a usage row could not be written, so every reader knows
    /// this process's totals are short (see [`Self::usage_write_failures`]).
    pub fn note_usage_write_failure(&self) {
        self.usage_write_failures
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Make every later usage write fail, so a caller's handling of a lost
    /// row can be tested without a broken disk.
    #[doc(hidden)]
    pub fn break_usage_ledger(&self) -> Result<(), HistoryError> {
        self.lock()?
            .execute("ALTER TABLE usage_events RENAME TO usage_events_gone", [])?;
        Ok(())
    }

    /// How many usage rows this process failed to write. Above zero, a spend
    /// read from the ledger is a floor, not a total.
    pub fn usage_write_failures(&self) -> u64 {
        self.usage_write_failures
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::UsageDetail;
    use harness_core::pricing::ModelPricing;

    const RATE: ModelPricing = ModelPricing {
        input_cost_per_token: 0.000_003,
        output_cost_per_token: 0.000_015,
        cached_input_cost_per_token: Some(0.000_000_3),
    };

    /// A chat that planned on one model, implemented on another, and ran a
    /// lane, plus one unrelated chat.
    fn ledger() -> (HistoryStore, String) {
        use crate::store::SessionMeta;
        let store = HistoryStore::open_in_memory().unwrap();
        let root = store.create_session(&SessionMeta::default()).unwrap();
        let lane = store
            .create_session(&SessionMeta {
                parent_session: root.clone(),
                ..Default::default()
            })
            .unwrap();
        let other = store.create_session(&SessionMeta::default()).unwrap();
        let call = |session: &str, model: &str, stage: &str, kind: &str, rate, at| {
            store
                .record_model_usage_at(
                    model,
                    "oxen_cloud",
                    1000,
                    100,
                    &UsageDetail {
                        session_id: session,
                        kind,
                        cached_prompt_tokens: 400,
                        lineup: if stage.is_empty() { "" } else { "frugal" },
                        stage,
                        requested_model: model,
                        request_id: "r1",
                        turn_seq: Some(2),
                        rate,
                        ..Default::default()
                    },
                    at,
                )
                .unwrap();
        };
        call(&root, "big", "plan", "turn", Some(RATE), 100);
        call(&root, "small", "implement", "turn", Some(RATE), 200);
        call(&root, "small", "implement", "turn", None, 300);
        call(&lane, "small", "review", "turn", Some(RATE), 400);
        call(&other, "big", "", "turn", Some(RATE), 500);
        (store, root)
    }

    #[test]
    fn a_call_freezes_its_cost_and_the_rates_it_was_priced_at() {
        let (store, root) = ledger();
        let calls = store
            .usage_calls(&UsageFilter {
                tree: Some(&root),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(calls.len(), 4, "the root's three calls and its lane's one");
        let plan = &calls[0];
        // 600 fresh prompt tokens, 400 cache hits, 100 completion tokens.
        let expected = 600.0 * 0.000_003 + 400.0 * 0.000_000_3 + 100.0 * 0.000_015;
        assert_eq!(
            plan.cost_nanos,
            Some(harness_core::pricing::usd_to_nanos(expected))
        );
        assert_eq!(plan.input_rate, Some(0.000_003));
        assert_eq!(plan.cached_rate, Some(0.000_000_3));
        assert_eq!(plan.output_rate, Some(0.000_015));
        assert_eq!(
            (plan.stage.as_str(), plan.lineup.as_str(), plan.turn_seq),
            ("plan", "frugal", Some(2))
        );
        assert_eq!(plan.request_id, "r1");
        // No rate on hand: the cost stays unknown rather than becoming $0.
        assert_eq!(calls[2].cost_nanos, None);
        assert_eq!(calls[2].input_rate, None);
    }

    #[test]
    fn every_cut_of_the_same_rows_sums_to_the_same_totals() {
        let (store, root) = ledger();
        let filter = UsageFilter {
            tree: Some(&root),
            ..Default::default()
        };
        let totals = |by| {
            let slices = store.usage_report(&filter, by).unwrap();
            slices.iter().fold((0, 0, 0, 0), |acc, s| {
                (
                    acc.0 + s.usage.calls,
                    acc.1 + s.usage.prompt_tokens,
                    acc.2 + s.usage.completion_tokens,
                    acc.3 + s.usage.cost_nanos.unwrap_or(0),
                )
            })
        };
        let by_stage = totals(UsageGroup::Stage);
        assert_eq!(by_stage.0, 4);
        for by in UsageGroup::ALL {
            assert_eq!(totals(by), by_stage, "grouping by {}", by.name());
        }
    }

    #[test]
    fn a_report_keeps_frozen_and_unfrozen_calls_apart_within_a_group() {
        let (store, root) = ledger();
        let slices = store
            .usage_report(
                &UsageFilter {
                    tree: Some(&root),
                    ..Default::default()
                },
                UsageGroup::Stage,
            )
            .unwrap();
        let implement: Vec<_> = slices.iter().filter(|s| s.key == "implement").collect();
        assert_eq!(implement.len(), 2);
        assert_eq!(
            implement
                .iter()
                .filter(|s| s.usage.cost_nanos.is_some())
                .count(),
            1
        );
        assert!(implement.iter().all(|s| s.usage.calls == 1));
    }

    #[test]
    fn the_filter_bounds_by_time_and_by_tree() {
        let (store, root) = ledger();
        let all = store.usage_calls(&UsageFilter::default()).unwrap();
        assert_eq!(all.len(), 5);
        let window = store
            .usage_calls(&UsageFilter {
                tree: None,
                since: Some(200),
                until: Some(500),
            })
            .unwrap();
        assert_eq!(window.len(), 3, "since is inclusive, until is exclusive");
        let rooted = store
            .usage_calls(&UsageFilter {
                tree: Some(&root),
                since: Some(400),
                until: None,
            })
            .unwrap();
        assert_eq!(rooted.len(), 1);
        assert_eq!(rooted[0].stage, "review");
    }

    #[test]
    fn a_failed_write_is_counted_for_every_reader() {
        let store = HistoryStore::open_in_memory().unwrap();
        assert_eq!(store.usage_write_failures(), 0);
        store.note_usage_write_failure();
        assert_eq!(store.usage_write_failures(), 1);
    }
}
