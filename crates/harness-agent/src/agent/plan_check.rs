//! The plan check: one cheap call that decides whether a prompt should go
//! through a lineup's plan stage before any code is written.
//!
//! A lineup pays for a strong planning model so that a large task starts
//! from a decided approach. Planning every prompt would waste that model on
//! one-line fixes, and asking the implementing model to notice it is out of
//! its depth relies on the judgement the lineup was built to route around.
//! So the utility model reads the prompt first and answers one word.
//!
//! The check fails open: a timeout, an error or an unreadable answer means
//! "no plan", and the turn goes ahead. The user can always turn plan mode on
//! by hand; a turn that never starts cannot be recovered that way.

use std::time::Duration;

use crate::config::Role;
use crate::Agent;

/// How long the check may hold a turn back before it is skipped.
const TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 8 });

/// Room for the one-word answer. More than a word's worth, because a model
/// that thinks before it speaks spends reply tokens on the thinking, and a
/// cap it exhausts there reads as no answer at all.
const REPLY_TOKENS: usize = 256;

/// The most of a prompt the check reads. A long paste is judged by its
/// opening, which is where the request is.
const PROMPT_CHARS: usize = 4_000;

/// How much of the previous reply rides along, so a follow-up ("yes, do
/// that") is read as one.
const CONTEXT_CHARS: usize = 600;

const INSTRUCTIONS: &str = "\
You route requests made to a coding agent. Reply with exactly one word: PLAN or DIRECT.

PLAN: the request needs design decisions or will touch several files or modules. A new \
feature, a refactor, a migration, an investigation whose cause is unknown, or anything where \
starting with the wrong approach would waste significant work.

DIRECT: a question, an explanation, a small or fully specified edit, a fix in one place, \
running a command, a follow-up or correction to work already under way, or approval to go \
ahead with something already proposed.

When unsure, reply DIRECT.";

/// What the plan check decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanVerdict {
    /// Plan first.
    Plan,
    /// Go straight to the work.
    Direct,
}

impl Agent {
    /// Ask the utility model whether `prompt` should be planned first. Its
    /// spend is ledgered as kind `plan_check`, so the cost of routing is
    /// visible on its own line. Never fails: see the module docs.
    ///
    /// `cancel` is the stop signal of the turn the check is deciding for:
    /// stopping that turn ends the check too, answering `Direct` (the turn
    /// it would have routed is not going to run). The agent's own token is
    /// not used, since before a turn starts it still belongs to the last one.
    pub async fn plan_check(
        &self,
        prompt: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> PlanVerdict {
        let model = self.config.roles.resolve(Role::Smol, self.model());
        let input = self.plan_check_input(prompt);
        let request = self.one_shot_with_model(
            model,
            INSTRUCTIONS,
            &input,
            "plan_check",
            Some(REPLY_TOKENS),
        );
        let outcome = tokio::select! {
            () = cancel.cancelled() => return PlanVerdict::Direct,
            result = tokio::time::timeout(TIMEOUT, request) => result,
        };
        let failure = match outcome {
            Ok(Ok((reply, _))) => match parse_verdict(&reply) {
                Some(verdict) => return verdict,
                None => format!("unreadable answer: {}", clip(&reply, 80)),
            },
            Ok(Err(error)) => error.to_string(),
            Err(_) => format!("no answer within {}s", TIMEOUT.as_secs()),
        };
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "plan_check_skipped",
            serde_json::json!({
                "session": self.session_id(),
                "model": model,
                "error": failure,
            }),
        );
        PlanVerdict::Direct
    }

    /// The prompt as the check sees it, with the tail of the conversation
    /// when there is one.
    fn plan_check_input(&self, prompt: &str) -> String {
        let previous = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.content.as_ref())
            .map(|content| content.as_text())
            .filter(|text| !text.trim().is_empty());
        match previous {
            Some(previous) => format!(
                "The agent's previous reply ended:\n{}\n\nThe new request:\n{}",
                tail(previous.trim(), CONTEXT_CHARS),
                clip(prompt.trim(), PROMPT_CHARS)
            ),
            None => format!(
                "This is the first request of the conversation:\n{}",
                clip(prompt.trim(), PROMPT_CHARS)
            ),
        }
    }
}

/// Read the model's one word. Tolerates case, punctuation and a short
/// preamble, but not an answer that names both or neither.
fn parse_verdict(reply: &str) -> Option<PlanVerdict> {
    let upper = reply.to_ascii_uppercase();
    let word = |needle: &str| {
        upper
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|w| w == needle)
    };
    match (word("PLAN"), word("DIRECT")) {
        (true, false) => Some(PlanVerdict::Plan),
        (false, true) => Some(PlanVerdict::Direct),
        _ => None,
    }
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let skipped: usize = text.chars().take(count - max).map(char::len_utf8).sum();
    format!("…{}", &text[skipped..])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::test_support::{sse_prose, test_session};
    use crate::AgentConfig;

    #[test]
    fn the_verdict_is_one_word_however_the_model_dresses_it() {
        assert_eq!(parse_verdict("PLAN"), Some(PlanVerdict::Plan));
        assert_eq!(parse_verdict(" direct.\n"), Some(PlanVerdict::Direct));
        assert_eq!(parse_verdict("Answer: **Plan**"), Some(PlanVerdict::Plan));
        // Neither, or both, is no answer; nor is a word that only contains one.
        assert_eq!(parse_verdict("it depends"), None);
        assert_eq!(parse_verdict("PLAN or DIRECT"), None);
        assert_eq!(parse_verdict("planning is good"), None);
        assert_eq!(parse_verdict(""), None);
    }

    #[test]
    fn long_text_is_cut_on_character_boundaries() {
        assert_eq!(clip("héllo wörld", 5), "héllo…");
        assert_eq!(clip("short", 50), "short");
        assert_eq!(tail("héllo wörld", 5), "…wörld");
        assert_eq!(tail("short", 50), "short");
    }

    async fn agent_with(
        chat: &mockito::ServerGuard,
        config: AgentConfig,
    ) -> (Agent, Arc<HistoryStore>) {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "coder");
        let agent = Agent::new(
            OxenClient::new(chat.url(), "key", "coder"),
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                system_prompt: None,
                model: "coder".into(),
                ..config
            },
        )
        .unwrap();
        (agent, store)
    }

    #[tokio::test]
    async fn the_check_runs_on_the_utility_model_and_is_ledgered_on_its_own_line() {
        let mut server = mockito::Server::new_async().await;
        let asked = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex(r#""model":"tiny""#.into()),
                mockito::Matcher::Regex("first request of the conversation".into()),
                mockito::Matcher::Regex("rewrite the auth layer".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("PLAN"))
            .expect(1)
            .create_async()
            .await;
        let mut config = AgentConfig::default();
        config.roles.smol = Some("tiny".into());
        config.usage_tags.lineup = "frugal".into();
        let (agent, store) = agent_with(&server, config).await;

        assert_eq!(
            agent
                .plan_check("rewrite the auth layer", &CancellationToken::new())
                .await,
            PlanVerdict::Plan
        );
        asked.assert_async().await;
        let calls = store
            .usage_calls(&harness_store::UsageFilter::default())
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            (
                calls[0].kind.as_str(),
                calls[0].model.as_str(),
                calls[0].lineup.as_str()
            ),
            ("plan_check", "tiny", "frugal")
        );
        // Nothing was added to the conversation.
        assert!(agent.messages().is_empty());
    }

    #[tokio::test]
    async fn stopping_the_turn_ends_its_check_without_waiting_for_an_answer() {
        // Nothing answers: only the stop signal can end this before the
        // check's own timeout.
        let server = mockito::Server::new_async().await;
        let (agent, store) = agent_with(&server, AgentConfig::default()).await;
        let stop = CancellationToken::new();
        stop.cancel();
        assert_eq!(
            agent.plan_check("anything", &stop).await,
            PlanVerdict::Direct
        );
        assert!(store
            .usage_calls(&harness_store::UsageFilter::default())
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_failed_or_unreadable_check_lets_the_turn_go_ahead_and_says_so_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let error_log = dir.path().join("errors.jsonl");
        for (status, body) in [
            (500, r#"{"error":{"title":"down"}}"#.to_string()),
            (200, sse_prose("I would need more detail")),
        ] {
            let mut server = mockito::Server::new_async().await;
            let _reply = server
                .mock("POST", "/chat/completions")
                .with_status(status)
                .with_header("content-type", "text/event-stream")
                .with_body(body)
                .create_async()
                .await;
            let (agent, _store) = agent_with(
                &server,
                AgentConfig {
                    error_log: Some(error_log.clone()),
                    ..AgentConfig::default()
                },
            )
            .await;
            assert_eq!(
                agent
                    .plan_check("do a thing", &CancellationToken::new())
                    .await,
                PlanVerdict::Direct
            );
        }
        let logged = std::fs::read_to_string(&error_log).unwrap();
        assert_eq!(
            logged
                .lines()
                .filter(|line| line.contains("plan_check_skipped"))
                .count(),
            2,
            "{logged}"
        );
    }
}
