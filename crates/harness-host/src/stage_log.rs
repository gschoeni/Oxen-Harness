//! Which combo stage and model did each stretch of a chat, read back from
//! the usage ledger. The ledger records what answered every call, so a
//! reopened chat shows what ran rather than what its combo says should have.

use harness_protocol::StageRun;
use harness_store::{HistoryStore, StoredMessage, UsageCall, UsageFilter};

/// A stored transcript's stage changes, oldest first.
pub(crate) struct StageLog {
    pub(crate) runs: Vec<StageRun>,
    /// How many messages the runs index into.
    messages: usize,
}

pub(crate) fn read(store: &HistoryStore, session: &str) -> Result<StageLog, String> {
    let calls: Vec<UsageCall> = store
        .usage_calls(&UsageFilter {
            tree: Some(session),
            ..Default::default()
        })
        .map_err(|e| format!("reading which models ran in this chat: {e}"))?
        .into_iter()
        .filter(|call| call.session_id == session && call.kind == "turn")
        .collect();
    // Most chats never touch a combo: don't read their transcript twice.
    if calls.iter().all(|call| call.stage.is_empty()) {
        return Ok(StageLog {
            runs: Vec::new(),
            messages: 0,
        });
    }
    let messages = store
        .stored_messages_after(session, -1)
        .map_err(|e| format!("reading this chat's messages: {e}"))?;
    Ok(StageLog {
        runs: stage_runs(&calls, &messages),
        messages: messages.len(),
    })
}

/// Fold calls (oldest first) into one run per change of stage or model.
fn stage_runs(calls: &[UsageCall], messages: &[StoredMessage]) -> Vec<StageRun> {
    let mut runs: Vec<StageRun> = Vec::new();
    let mut last_turn = -1;
    for call in calls {
        let at = match call.turn_seq {
            Some(seq) => {
                last_turn = last_turn.max(seq);
                messages.iter().position(|m| m.seq == seq)
            }
            None if matches!(call.stage.as_str(), "review" | "verify") => {
                review_request(messages, last_turn, call.created_at)
            }
            // A detached helper's call (a lane, a side question) is not the
            // chat's own work.
            None => None,
        };
        let Some(message) = at else { continue };
        // The billed name carries a service tier (`model@fast`).
        let model = call.model.split('@').next().unwrap_or(&call.model);
        let repeats = |run: &StageRun| run.stage == call.stage && run.model == model;
        let known = match runs.last() {
            // A single-model chat has nothing to attribute until a combo runs.
            None => call.stage.is_empty(),
            Some(last) => {
                repeats(last)
                    || runs
                        .iter()
                        .rev()
                        .take_while(|run| run.message == message)
                        .any(repeats)
            }
        };
        if !known {
            runs.push(StageRun {
                message,
                combo: call.combo.clone(),
                stage: call.stage.clone(),
                model: model.to_string(),
            });
        }
    }
    runs
}

/// The request a finished review left in the transcript, for a reviewer call
/// made after turn `last_turn`. A review that was stopped left none, and the
/// next thing the user said is not its place.
fn review_request(messages: &[StoredMessage], last_turn: i64, called_at: i64) -> Option<usize> {
    let next = messages.iter().position(|m| {
        m.seq > last_turn
            && m.created_at >= called_at
            && !m.synthetic
            && m.message["role"] == "user"
    })?;
    messages[next].message["content"]
        .as_str()
        .is_some_and(harness_review::is_review_request)
        .then_some(next)
}

/// Re-index a log onto the `shown` messages an agent holds. Compaction folds
/// the front of the transcript into the system prompt and a summary, so the
/// two line up from the end; of the runs folded away only the latest is kept,
/// since it is the one still in force where the shown messages pick up.
pub(crate) fn in_view(log: StageLog, shown: usize) -> Vec<StageRun> {
    const SUMMARY: usize = 1;
    let folded = log.messages.saturating_sub(shown);
    if folded == 0 {
        return log.runs;
    }
    let (gone, mut kept): (Vec<_>, Vec<_>) = log
        .runs
        .into_iter()
        .partition(|run| run.message <= folded + SUMMARY);
    for run in &mut kept {
        run.message -= folded;
    }
    if let Some(mut last) = gone.into_iter().next_back() {
        last.message = SUMMARY.min(shown.saturating_sub(1));
        kept.insert(0, last);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(turn_seq: Option<i64>, stage: &str, model: &str, at: i64) -> UsageCall {
        UsageCall {
            id: 0,
            created_at: at,
            session_id: "s".into(),
            turn_seq,
            combo: if stage.is_empty() { "" } else { "frugal" }.into(),
            stage: stage.into(),
            kind: "turn".into(),
            model: model.into(),
            requested_model: String::new(),
            source: String::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_prompt_tokens: 0,
            cache_write_tokens: 0,
            cost_nanos: None,
            input_rate: None,
            cached_rate: None,
            output_rate: None,
            latency_ms: None,
            retries: 0,
            request_id: String::new(),
        }
    }

    /// A transcript of `(role, text, created_at)`, with seqs that leave gaps
    /// so an index is never mistaken for a seq.
    fn transcript(rows: &[(&str, &str, i64)]) -> Vec<StoredMessage> {
        rows.iter()
            .enumerate()
            .map(|(i, (role, text, at))| StoredMessage {
                seq: i as i64 * 10,
                created_at: *at,
                synthetic: false,
                message: serde_json::json!({ "role": role, "content": text }),
            })
            .collect()
    }

    fn shape(runs: &[StageRun]) -> Vec<(usize, &str, &str)> {
        runs.iter()
            .map(|r| (r.message, r.stage.as_str(), r.model.as_str()))
            .collect()
    }

    const REVIEW: &str = "Run a code review of the uncommitted changes in this workspace.";

    #[test]
    fn each_change_of_stage_or_model_is_one_run() {
        let messages = transcript(&[
            ("system", "s", 0),
            ("user", "plan it", 1),
            ("assistant", "planned", 2),
            ("user", "go", 3),
            ("assistant", "done", 4),
            ("user", "more", 5),
            ("assistant", "done", 6),
            ("user", REVIEW, 9),
            ("assistant", "one finding", 9),
            ("user", "fix it", 10),
        ]);
        let runs = stage_runs(
            &[
                call(Some(10), "plan", "planner", 2),
                call(Some(10), "plan", "planner", 2),
                call(Some(30), "implement", "coder@fast", 4),
                call(None, "implement", "helper", 4),
                call(Some(50), "implement", "coder", 6),
                call(None, "review", "finder", 7),
                call(None, "verify", "checker", 8),
                call(None, "review", "finder", 9),
                call(Some(90), "fix", "coder", 11),
            ],
            &messages,
        );
        assert_eq!(
            shape(&runs),
            [
                (1, "plan", "planner"),
                (3, "implement", "coder"),
                (7, "review", "finder"),
                (7, "verify", "checker"),
                (9, "fix", "coder"),
            ]
        );
    }

    #[test]
    fn leaving_a_combo_ends_its_last_stage() {
        let messages = transcript(&[("user", "a", 1), ("user", "b", 2), ("user", "c", 3)]);
        let runs = stage_runs(
            &[
                call(Some(0), "", "solo", 1),
                call(Some(10), "implement", "coder", 2),
                call(Some(20), "", "solo", 3),
            ],
            &messages,
        );
        assert_eq!(shape(&runs), [(1, "implement", "coder"), (2, "", "solo")]);
    }

    #[test]
    fn a_stopped_review_is_not_pinned_on_the_next_message() {
        let messages = transcript(&[("user", "go", 1), ("user", "never mind", 5)]);
        let runs = stage_runs(
            &[
                call(Some(0), "implement", "coder", 1),
                call(None, "review", "finder", 3),
            ],
            &messages,
        );
        assert_eq!(shape(&runs), [(0, "implement", "coder")]);
    }

    #[test]
    fn a_compacted_view_lines_up_from_the_end() {
        let run = |message, stage: &str| StageRun {
            message,
            combo: "frugal".into(),
            stage: stage.into(),
            model: "m".into(),
        };
        let log = || StageLog {
            runs: vec![run(1, "plan"), run(3, "implement"), run(8, "fix")],
            messages: 10,
        };
        assert_eq!(in_view(log(), 10).len(), 3);
        // Ten stored messages shown as system, summary, and the last three.
        let shown = in_view(log(), 5);
        assert_eq!(shape(&shown), [(1, "implement", "m"), (3, "fix", "m")]);
    }
}
