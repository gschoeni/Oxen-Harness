//! Forking a session: carry on from an earlier point without rewriting
//! what happened after it.
//!
//! A rewind ("go back to before that message and try again") is a fork of
//! the transcript up to the cut, resumed as a new session. The original
//! keeps every message, so nothing the user said is lost. The fork copies
//! only the messages it keeps, not the source's session state: that state
//! describes the source *now* and would show work the fork never did. In
//! particular its rule history starts fresh, so once-per-session reminders
//! may fire again.

use crate::error::AgentError;

use super::Agent;

impl Agent {
    /// A new agent on a fork of this session that keeps every message with
    /// `seq <= through_seq` (`None` keeps everything — a plain copy). The
    /// fork shares the client, tools, and config; this agent is untouched.
    pub fn fork_through(&self, through_seq: Option<i64>) -> Result<Agent, AgentError> {
        let session = self.store.fork_session(&self.session_id, through_seq)?;
        let mut forked = Agent::resume_from_store(
            self.client.clone(),
            self.tools.clone(),
            self.store.clone(),
            session,
            self.config.clone(),
        )?;
        forked.set_rules(self.rules.clone());
        Ok(forked)
    }

    /// A new agent on a fork that ends just before the user message at
    /// `turn_seq` (one of [`Self::user_turns`]). The cut backs up over an
    /// unfinished tool round so the fork never resumes mid-round (see
    /// `HistoryStore::rewind_cut`).
    pub fn rewind_before(&self, turn_seq: i64) -> Result<Agent, AgentError> {
        let cut = self.store.rewind_cut(&self.session_id, turn_seq)?;
        self.fork_through(Some(cut))
    }

    /// What rewinding to just before `turn_seq` would do to the workspace's
    /// files, for showing before doing. `None` when the session takes no
    /// checkpoints or no turn from there on changed a file.
    pub async fn rewind_files_plan(
        &self,
        turn_seq: i64,
    ) -> Result<Option<harness_checkpoint::RestorePlan>, AgentError> {
        match &self.config.checkpoints {
            Some(checkpoints) => Ok(checkpoints
                .store()
                .plan_rewind(&self.session_id, turn_seq)
                .await?),
            None => Ok(None),
        }
    }

    /// [`Self::rewind_before`], optionally putting the workspace's files back
    /// as they were before that turn. The fork inherits the checkpoints of
    /// the turns it keeps, so it can be rewound further; the restore's
    /// `undo_commit` brings back the files it replaced.
    ///
    /// The files go first: if restoring them fails, nothing has forked and
    /// the user is still on the session they were looking at.
    pub async fn rewind_with_files(
        &self,
        turn_seq: i64,
        restore_files: bool,
    ) -> Result<(Agent, Option<harness_checkpoint::Restored>), AgentError> {
        let Some(checkpoints) = &self.config.checkpoints else {
            return Ok((self.rewind_before(turn_seq)?, None));
        };
        let store = checkpoints.store();
        let restored = if restore_files {
            store.rewind(&self.session_id, turn_seq).await?
        } else {
            None
        };
        let cut = self.store.rewind_cut(&self.session_id, turn_seq)?;
        let forked = self.fork_through(Some(cut))?;
        store
            .copy_session(&self.session_id, forked.session_id(), Some(cut))
            .await?;
        Ok((forked, restored))
    }

    /// Put the workspace's files back as they were at `commit` — the
    /// `undo_commit` of an earlier [`Self::rewind_with_files`].
    pub async fn restore_files(
        &self,
        commit: &str,
    ) -> Result<harness_checkpoint::Restored, AgentError> {
        let checkpoints = self.config.checkpoints.as_ref().ok_or_else(|| {
            harness_checkpoint::CheckpointError::UnknownCommit(commit.to_string())
        })?;
        Ok(checkpoints.store().restore_commit(commit).await?)
    }

    /// The points a rewind can return to: every message the user sent so far
    /// as `(seq, preview)`, oldest first. Messages the harness composed in
    /// the user's voice (delivered task output, tool-image stubs) are not
    /// offered. A rewind to a turn is [`Self::rewind_before`].
    pub fn user_turns(&self) -> Result<Vec<(i64, String)>, AgentError> {
        Ok(self.store.user_turns(&self.session_id)?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::types::{ChatMessage, FunctionCall, ToolCall};
    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;

    use crate::test_support::test_session;
    use crate::{Agent, AgentConfig};

    #[test]
    fn a_fork_resumes_from_the_cut_and_leaves_the_original_alone() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.inject_exchange("first", "a1").unwrap();
        agent.inject_exchange("second", "a2").unwrap();
        let turns = agent.user_turns().unwrap();
        assert_eq!(turns.len(), 2);
        let (second_seq, _) = turns[1];

        let fork = agent.fork_through(Some(second_seq - 1)).unwrap();
        assert_ne!(fork.session_id(), agent.session_id());
        let texts: Vec<String> = fork
            .messages()
            .iter()
            .filter_map(ChatMessage::content_text)
            .collect();
        assert_eq!(texts, vec!["first", "a1"]);
        assert_eq!(agent.messages().len(), 4, "the original keeps everything");
        assert_eq!(
            store
                .forked_from(fork.session_id())
                .unwrap()
                .map(|(f, _)| f),
            Some(session)
        );
    }

    fn plan_call(id: &str, status: &str) -> ChatMessage {
        let args = serde_json::json!({
            "plan": [{ "content": "Research", "active_form": "Researching", "status": status }]
        });
        ChatMessage::assistant_with_tools(
            String::new(),
            vec![ToolCall {
                id: id.into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: harness_tools::PLAN_TOOL.into(),
                    arguments: args.to_string(),
                },
            }],
        )
    }

    #[tokio::test]
    async fn a_rewind_skips_synthetic_turns_and_cuts_before_the_chosen_one() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        // Turn 1: the model opens a plan, a tool hands back an image (its
        // stub is a user-role message nobody typed), then it answers.
        agent.push(ChatMessage::user("start")).unwrap();
        agent.push(plan_call("c1", "in_progress")).unwrap();
        agent
            .push(ChatMessage::tool_result("c1", "plan recorded"))
            .unwrap();
        agent
            .push_synthetic(ChatMessage::user(
                "The image(s) produced by the tool call above:",
            ))
            .unwrap();
        agent.push(ChatMessage::assistant("working on it")).unwrap();
        // Turn 2: the plan is finished.
        agent.push(ChatMessage::user("finish up")).unwrap();
        agent.push(plan_call("c2", "completed")).unwrap();
        agent
            .push(ChatMessage::tool_result("c2", "plan recorded"))
            .unwrap();
        agent.push(ChatMessage::assistant("done")).unwrap();

        // Only the two typed messages are offered.
        let turns = agent.user_turns().unwrap();
        let previews: Vec<&str> = turns.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(previews, vec!["start", "finish up"]);

        // Rewinding to before "finish up" keeps turn 1 whole, and the
        // source is untouched.
        let source_len = store.messages(&session).unwrap().len();
        let fork = agent.rewind_before(turns[1].0).unwrap();
        assert_eq!(fork.messages().len(), 5);
        assert_eq!(fork.messages().last().unwrap().role, "assistant");
        assert_eq!(store.messages(&session).unwrap().len(), source_len);
    }
}
