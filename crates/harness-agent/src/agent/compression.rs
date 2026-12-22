//! Outbound context compression (see [`harness_compress`]).
//!
//! Compression only ever shapes the *request*: stale tool output in the
//! outbound copy of the transcript is replaced with a compact digest and a
//! `retrieve_original` marker, while the in-memory transcript and the history
//! store keep every original byte. `Audit` runs the identical pipeline to
//! measure would-be savings without changing what's sent.

use std::sync::Arc;

use harness_compress::{CcrStore, CompressionMode};
use harness_llm::types::{ChatMessage, MessageContent};
use harness_tools::ToolRegistry;

use crate::config::AgentConfig;

use super::Agent;

/// Stale tool output is compressed in batches of at least this many
/// characters. Compressing a result rewrites a message the provider already
/// cached, and everything after it is billed at full price again. Compressing
/// one result per round as each one aged past the protected tail paid that
/// every round. Batching pays it once per ~4K tokens of savings, and the
/// uncompressed output waiting for the next batch costs only cache reads.
const COMPRESS_BATCH_CHARS: usize = 16_000;

/// Which tool results to send compressed, given each one's size in order
/// (`None` for a result that is never compressed).
///
/// Replayed from the oldest result: once `keep_recent` newer results exist,
/// a result is stale, and when the stale results not yet compressed reach
/// `batch` characters, all of them are compressed together. A result's fate
/// therefore depends only on the results before it and the next batch, so the
/// same transcript always gets the same plan, round after round and across a
/// resume, and a compressed result stays compressed.
fn compression_plan(sizes: &[Option<usize>], keep_recent: usize, batch: usize) -> Vec<bool> {
    let mut plan = vec![false; sizes.len()];
    let mut first_pending = 0;
    let mut pending = 0usize;
    for newest in 0..sizes.len() {
        let stale_end = (newest + 1).saturating_sub(keep_recent);
        if stale_end == 0 {
            continue;
        }
        pending += sizes[stale_end - 1].unwrap_or(0);
        if pending >= batch {
            for (i, size) in sizes.iter().enumerate().take(stale_end).skip(first_pending) {
                plan[i] = size.is_some();
            }
            first_pending = stale_end;
            pending = 0;
        }
    }
    plan
}

impl Agent {
    /// The compression mode this agent was built with (a UI showing "armed"
    /// state needs the agent's actual mode, not the current global preference —
    /// they differ for agents built before the preference changed).
    pub fn compression_mode(&self) -> CompressionMode {
        self.config.compression
    }

    /// Switch compression for subsequent model calls on this live conversation
    /// (e.g. from a meter toggle), registering or removing the
    /// `retrieve_original` tool to match. Turning `On` off is always safe: the
    /// transcript keeps every original, compression only ever shapes what's
    /// sent. A registry's own overflow store and retrieval tool survive
    /// mode switches because large results use them even with compression off.
    pub fn set_compression_mode(&mut self, mode: CompressionMode) {
        if mode == self.config.compression {
            return;
        }
        self.config.compression = mode;
        self.compression_cache.clear();
        match mode {
            CompressionMode::On => {
                self.ccr = setup_compression(&self.config, &mut self.base_tools);
            }
            CompressionMode::Audit | CompressionMode::Off => {
                if self.base_tools.overflow_store().is_none() {
                    self.base_tools
                        .remove(harness_tools::RETRIEVE_ORIGINAL_TOOL);
                }
                self.ccr = None;
            }
        }
        self.tools = self.lane_profile.filter(self.base_tools.clone());
        // The tool set just changed; the context meter's cached tool weight
        // must be recomputed from the new definitions.
        self.invalidate_tool_cache();
    }

    /// Cumulative estimated tokens compression saved (`on`) or would have
    /// saved (`audit`) this run. Always 0 with compression off.
    pub fn tokens_saved(&self) -> usize {
        self.tokens_saved
    }

    /// Build the transcript to send, applying context compression per the
    /// configured mode (see [`harness_compress`]).
    ///
    /// Only stale `tool` messages are candidates — never the most recent few
    /// (the model is still working with them), never `retrieve_original`
    /// results (re-compressing them would loop), and the compressor itself
    /// protects errors, small output, and anything already compressed.
    /// Candidates are compressed in batches (see `compression_plan`), so a
    /// message already sent stays as it was sent until the next batch. In
    /// `Audit` mode the report is computed without applying compression.
    pub(super) fn prepare_outbound(&mut self) -> (Vec<ChatMessage>, CompressionReport) {
        let (mut messages, report) = self.compress_stale_results();
        // Match against what the model can actually see. If a prior copy
        // was compressed away, a fresh read must still return the text.
        let repeats: Vec<_> = crate::compact::repeated_reads(&messages).collect();
        for (i, _) in repeats {
            messages[i].content = Some(crate::compact::REPEATED_READ.into());
        }
        (messages, report)
    }

    fn compress_stale_results(&mut self) -> (Vec<ChatMessage>, CompressionReport) {
        let mut messages = self.outbound_messages();
        let mut report = CompressionReport::default();
        if self.config.compression == CompressionMode::Off {
            return (messages, report);
        }

        // Results of `retrieve_original` calls are exempt: they exist because
        // the model asked for the full data back.
        let retrievals: std::collections::HashSet<usize> =
            crate::compact::paired_tool_results(&messages)
                .filter(|(_, call, _)| call.name == harness_tools::RETRIEVE_ORIGINAL_TOOL)
                .map(|(i, _, _)| i)
                .collect();

        let tool_indices: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "tool")
            .map(|(i, _)| i)
            .collect();
        let sizes: Vec<Option<usize>> = tool_indices
            .iter()
            .map(|&i| match &messages[i].content {
                Some(MessageContent::Text(text)) if !retrievals.contains(&i) => Some(text.len()),
                _ => None,
            })
            .collect();
        // Only defer the new results. Changing keep_recent for the entire
        // replay could undo a batch that was already sent compressed.
        let keep = self.compress_cfg.keep_recent_tools;
        let extra = crate::compact::pending_results(&messages).saturating_sub(keep);
        let plan = compression_plan(&sizes[..sizes.len() - extra], keep, COMPRESS_BATCH_CHARS);

        let apply = self.config.compression == CompressionMode::On;
        // Audit passes no store: the identical pipeline runs, nothing is kept.
        let store = if apply { self.ccr.as_deref() } else { None };

        for (&i, _) in tool_indices.iter().zip(&plan).filter(|(_, &due)| due) {
            let Some(MessageContent::Text(text)) = &messages[i].content else {
                continue;
            };
            let key = harness_compress::ccr::hash_content(text);
            let cached = self.compression_cache.get(&key).cloned();
            let compressed = match cached {
                Some(value) => value,
                None => {
                    let value =
                        harness_compress::compress_tool_result(text, &self.compress_cfg, store)
                            .map(|compressed| compressed.text);
                    if self.compression_cache.len() >= 256 {
                        self.compression_cache.clear();
                    }
                    self.compression_cache.insert(key, value.clone());
                    value
                }
            };
            if let Some(compressed) = compressed {
                report.saved_chars += text.len().saturating_sub(compressed.len());
                report.results_compressed += 1;
                if apply {
                    messages[i].content = Some(MessageContent::Text(compressed));
                }
            }
        }
        (messages, report)
    }
}

/// What one [`Agent::prepare_outbound`] pass did (or, in audit, would do).
///
/// [`Agent::prepare_outbound`]: Agent#method.prepare_outbound
#[derive(Debug, Default)]
pub(super) struct CompressionReport {
    pub(super) saved_chars: usize,
    pub(super) results_compressed: usize,
}

/// Set up compression for a new agent: `On` gets a CCR store and the
/// `retrieve_original` tool registered; `Audit`/`Off` need neither (audit
/// sends unmodified requests, so there are no markers to resolve).
pub(super) fn setup_compression(
    config: &AgentConfig,
    tools: &mut ToolRegistry,
) -> Option<Arc<CcrStore>> {
    match config.compression {
        CompressionMode::On => {
            // Prefer the registry's own store, which already holds whatever
            // tool output caps dropped: one store means one kind of marker,
            // and `retrieve_original` is already registered alongside it.
            let store = match tools.overflow_store() {
                Some(store) => store.clone(),
                None => {
                    let store = Arc::new(match &config.attachment_root {
                        Some(root) => CcrStore::disk_backed(root.join(".oxen-harness/ccr")),
                        None => CcrStore::default(),
                    });
                    tools.register_typed(harness_tools::RetrieveOriginalTool::new(store.clone()));
                    store
                }
            };
            Some(store)
        }
        CompressionMode::Audit | CompressionMode::Off => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::{HistoryStore, SessionMeta};
    use harness_tools::ToolRegistry;

    use crate::test_support::{sse_prose, test_session};
    use crate::{Agent, AgentConfig, AgentEvent};

    use super::*;

    /// A big, repetitive JSON tool result the crusher provably shrinks.
    fn repetitive_json_rows(n: usize) -> String {
        let rows: Vec<serde_json::Value> = (0..n)
            .map(|i| serde_json::json!({"id": i, "level": "info", "message": "heartbeat ok"}))
            .collect();
        serde_json::Value::Array(rows).to_string()
    }

    /// Seed a session with three big JSON tool results (the oldest is fair
    /// game for compression; the last two are protected as "recent").
    fn seed_big_tool_results(store: &HistoryStore) -> String {
        let session = store
            .create_session(&SessionMeta {
                workspace: "/tmp/proj".into(),
                model: "claude-opus-4-8".into(),
                ..Default::default()
            })
            .unwrap();
        for i in 0..3 {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), repetitive_json_rows(400)),
                )
                .unwrap();
        }
        session
    }

    #[test]
    fn stale_results_are_compressed_in_batches_and_stay_compressed() {
        let big = Some(10_000);
        // Two results: nothing is stale yet.
        assert_eq!(compression_plan(&[big, big], 2, 16_000), [false, false]);
        // One stale result, under the batch: still sent as it was.
        assert_eq!(
            compression_plan(&[big, big, big], 2, 16_000),
            [false, false, false]
        );
        // A second stale result crosses the batch: both go at once.
        let four = compression_plan(&[big, big, big, big], 2, 16_000);
        assert_eq!(four, [true, true, false, false]);
        // Later rounds never undo or extend the batch until the next one.
        let five = compression_plan(&[big; 5], 2, 16_000);
        assert_eq!(five[..4], four[..]);
        assert_eq!(five, [true, true, false, false, false]);
        // Exempt results neither count toward a batch nor get compressed.
        assert_eq!(
            compression_plan(&[None, big, big, big], 2, 16_000),
            [false, false, false, false]
        );
        assert_eq!(
            compression_plan(&[None, big, big, big, big, big], 2, 16_000),
            [false, true, true, false, false, false]
        );
    }

    #[test]
    fn context_tokens_follows_the_tool_set_across_compression_toggles() {
        // `context_tokens` caches the tool definitions' weight; a compression
        // switch registers/removes `retrieve_original`, so the cache must be
        // dropped or the meter keeps counting the old tool set.
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new("http://127.0.0.1:1", "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: Some("be helpful".into()),
            compression: CompressionMode::Off,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();
        let fresh = |agent: &Agent| {
            crate::budget::estimate_prompt_tokens(&agent.messages, &agent.tool_definitions())
        };

        assert!(agent.tool_definitions().is_empty());
        let without_tool = agent.context_tokens();
        assert_eq!(without_tool, fresh(&agent));
        // A second read comes from the cache and must agree.
        assert_eq!(agent.context_tokens(), without_tool);

        agent.set_compression_mode(CompressionMode::On);
        assert_eq!(agent.tool_definitions().len(), 1);
        let with_tool = agent.context_tokens();
        assert_eq!(with_tool, fresh(&agent));
        assert!(with_tool > without_tool, "the new tool's schema must count");

        agent.set_compression_mode(CompressionMode::Off);
        assert!(agent.tool_definitions().is_empty());
        assert_eq!(agent.context_tokens(), without_tool);
        assert_eq!(agent.context_tokens(), fresh(&agent));
    }

    #[tokio::test]
    async fn compression_on_shrinks_the_request_but_never_the_transcript() {
        let mut server = mockito::Server::new_async().await;
        // The mock only matches a request whose body carries a CCR sentinel —
        // an uncompressed request gets no response and the turn errors.
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("_ccr_dropped".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("all done"))
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = seed_big_tool_results(&store);
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            compression: CompressionMode::On,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();

        // The retrieve tool rides along whenever compression is on.
        let defs = agent.tool_definitions();
        assert!(
            defs.iter()
                .any(|d| d["function"]["name"] == "retrieve_original"),
            "retrieve_original should be registered with compression on"
        );

        let mut compression_events = Vec::new();
        let out = agent
            .run_turn("continue", |e| {
                if let AgentEvent::Compression { .. } = e {
                    compression_events.push(e.clone());
                }
            })
            .await
            .expect("turn should succeed with a compressed request");
        assert_eq!(out, "all done");

        let AgentEvent::Compression {
            mode,
            saved_tokens,
            results_compressed,
            ..
        } = &compression_events[0]
        else {
            panic!("expected a compression event");
        };
        assert_eq!(mode, "on");
        assert!(*saved_tokens > 0);
        // Only the stale tool result is compressed; the recent two are protected.
        assert_eq!(*results_compressed, 1);
        assert_eq!(agent.tokens_saved(), *saved_tokens);

        // The transcript (memory + store) still holds every original byte.
        let originals = agent
            .messages()
            .iter()
            .filter(|m| m.role == "tool")
            .filter(|m| m.content_text().is_some_and(|t| t.contains("heartbeat ok")))
            .count();
        assert_eq!(originals, 3, "in-memory transcript must stay uncompressed");
    }

    #[test]
    fn every_result_in_a_parallel_reply_gets_one_turn_in_full() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut agent = Agent::new(
            OxenClient::new("http://localhost", "k", "m"),
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                compression: CompressionMode::On,
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        let calls = (0..4)
            .map(|i| harness_llm::ToolCall {
                id: format!("r{i}"),
                kind: "function".into(),
                function: harness_llm::FunctionCall {
                    name: "search_files".into(),
                    arguments: "{}".into(),
                },
            })
            .collect();
        agent
            .messages
            .push(ChatMessage::assistant_with_tools(String::new(), calls));
        for i in 0..4 {
            agent.messages.push(ChatMessage::tool_result(
                format!("r{i}"),
                repetitive_json_rows(200),
            ));
        }
        // Steering between rounds must not age the just-produced results.
        agent
            .messages
            .push(ChatMessage::user("also check the first one"));
        let (_, report) = agent.prepare_outbound();
        assert_eq!(report.results_compressed, 0);
        assert_eq!(crate::compact::prunable_tool_chars(&agent.messages, 2), 0);
        agent.messages.push(ChatMessage::assistant("done"));
        let (_, report) = agent.prepare_outbound();
        assert_eq!(report.results_compressed, 2);
        assert!(crate::compact::prunable_tool_chars(&agent.messages, 2) > 0);
    }

    #[test]
    fn repeated_reads_keep_the_prefix_and_history_and_recover_when_the_first_is_gone() {
        use harness_llm::{FunctionCall, ToolCall};
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let client = OxenClient::new("http://localhost", "k", "m");
        let config = AgentConfig {
            system_prompt: None,
            ..Default::default()
        };
        let mut agent = Agent::new(
            client.clone(),
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            config.clone(),
        )
        .unwrap();
        let body = "     1\tconfig = 'value'\n".repeat(150);
        let read = |agent: &mut Agent, path: &str, output: &str| {
            let call = ToolCall {
                id: "r".into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path":path}).to_string(),
                },
            };
            agent
                .push(ChatMessage::assistant_with_tools(String::new(), vec![call]))
                .unwrap();
            agent.push(ChatMessage::tool_result("r", output)).unwrap();
        };
        read(&mut agent, "a", &body);
        let prefix = agent.prepare_outbound().0;
        read(&mut agent, "b", &body);
        read(&mut agent, "a", &body);
        let sent = agent.prepare_outbound().0;
        assert_eq!(&sent[..2], &prefix);
        assert_eq!(sent[3].content_text().unwrap(), body);
        assert!(sent[5].content_text().unwrap().len() < 150);
        assert_eq!(sent[5].tool_call_id.as_deref(), Some("r"));
        assert_eq!(agent.messages()[5].content_text().unwrap(), body);
        assert!(
            agent
                .context_tokens()
                .abs_diff(crate::budget::estimate_prompt_tokens(&sent, &[]))
                <= 1
        );

        let mut resumed =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        assert_eq!(resumed.messages()[5].content_text().unwrap(), body);
        assert_eq!(resumed.prepare_outbound().0, sent);
        crate::compact::prune_tool_results(&mut resumed.messages, 2);
        assert_eq!(
            resumed.prepare_outbound().0[5].content_text().unwrap(),
            body
        );

        let changed = body.replacen("value", "other", 1);
        read(&mut agent, "a", &changed);
        assert_eq!(
            agent.prepare_outbound().0[7].content_text().unwrap(),
            changed
        );
        agent.push(ChatMessage::user("check again")).unwrap();
        read(&mut agent, "a", &changed);
        assert_eq!(
            agent.prepare_outbound().0[10].content_text().unwrap(),
            changed
        );
    }

    #[test]
    fn toggling_compression_preserves_the_registrys_own_retrieval_tool() {
        let dir = tempfile::tempdir().unwrap();
        let tools =
            ToolRegistry::default_for_workspace(harness_tools::Workspace::new(dir.path()).unwrap());
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut agent = Agent::new(
            OxenClient::new("http://localhost", "k", "m"),
            tools,
            store,
            session,
            AgentConfig::default(),
        )
        .unwrap();
        agent.set_compression_mode(CompressionMode::On);
        agent.set_compression_mode(CompressionMode::Off);
        assert!(agent
            .tools
            .get(harness_tools::RETRIEVE_ORIGINAL_TOOL)
            .is_some());
    }

    #[test]
    fn live_mode_switch_registers_and_removes_the_retrieve_tool() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig::default(),
        )
        .unwrap();
        let has_retrieve = |agent: &Agent| {
            agent
                .tool_definitions()
                .iter()
                .any(|d| d["function"]["name"] == "retrieve_original")
        };

        assert_eq!(agent.compression_mode(), CompressionMode::Off);
        assert!(!has_retrieve(&agent));

        agent.set_compression_mode(CompressionMode::On);
        assert_eq!(agent.compression_mode(), CompressionMode::On);
        assert!(has_retrieve(&agent), "On registers the retrieve tool");

        agent.set_compression_mode(CompressionMode::Audit);
        assert_eq!(agent.compression_mode(), CompressionMode::Audit);
        assert!(!has_retrieve(&agent), "leaving On removes it");
    }

    #[tokio::test]
    async fn audit_mode_measures_savings_but_sends_the_original_request() {
        let mut server = mockito::Server::new_async().await;
        // Match only an *uncompressed* request: the oldest tool result's rows
        // all present (row 150 only survives if nothing was sampled away) and
        // no CCR sentinel anywhere.
        server
            .mock("POST", "/chat/completions")
            .match_request(|req| {
                let body = String::from_utf8_lossy(req.body().unwrap()).to_string();
                body.contains("\\\"id\\\":150") && !body.contains("_ccr_dropped")
            })
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("all done"))
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = seed_big_tool_results(&store);
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            compression: CompressionMode::Audit,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();

        // No markers are sent in audit mode, so no retrieve tool either.
        assert!(agent.tool_definitions().is_empty());

        let mut audit_saved = 0usize;
        let out = agent
            .run_turn("continue", |e| {
                if let AgentEvent::Compression {
                    mode, saved_tokens, ..
                } = e
                {
                    assert_eq!(mode, "audit");
                    audit_saved += saved_tokens;
                }
            })
            .await
            .expect("audit turn must send the untouched request");
        assert_eq!(out, "all done");
        assert!(audit_saved > 0, "audit should report would-be savings");
    }
}
