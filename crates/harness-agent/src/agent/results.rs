//! Keep a reply's reads and command logs within the next prompt.

use super::Agent;
use crate::budget;

/// How much of a parked tool result the model still sees inline.
const PARKED_PREVIEW_CHARS: usize = 4_000;

pub(super) fn shares_result_budget(tool: &str) -> bool {
    is_command_output(tool)
        || matches!(
            tool,
            harness_tools::READ_FILE_TOOL
                | harness_tools::SEARCH_FILES_TOOL
                | harness_tools::FIND_FILES_TOOL
                | harness_tools::WEB_FETCH_TOOL
                | harness_tools::RETRIEVE_ORIGINAL_TOOL
        )
}

/// Tools whose results are already cut to size by the tool itself — a
/// retrieval the model asked for exactly, and the agent tools, whose
/// documents cap every lane (and would otherwise be parked again, leaving
/// the model a 4k head of the results it just waited for).
fn bounded_by_construction(tool: &str) -> bool {
    matches!(
        tool,
        harness_tools::RETRIEVE_ORIGINAL_TOOL
            | crate::fleet_tool::FLEET_TOOL
            | crate::map_tool::MAP_AGENTS_TOOL
            | crate::lane_tools::SEND_TO_AGENT_TOOL
            | crate::lane_tools::READ_AGENT_TOOL
            | crate::ask_tool::ASK_MODEL_TOOL
    )
}

pub(super) fn is_command_output(tool: &str) -> bool {
    matches!(
        tool,
        harness_tools::RUN_SHELL_TOOL | harness_tools::TASK_OUTPUT_TOOL
    )
}

/// Keep the status at the top and the final diagnostic at the bottom,
/// including when a progress line is longer than the entire preview.
pub(super) fn command_preview(output: &str, cap: usize) -> String {
    crate::compact::head_and_tail(output, cap / 2, cap - cap / 2)
}

/// The UI clips by character. In a prompt, a byte budget must also hold
/// when a long progress line consists entirely of multibyte characters.
fn preview_bytes(output: &str, cap: usize) -> String {
    if output.len() <= cap {
        return output.to_owned();
    }
    let head = output.floor_char_boundary(cap / 2);
    let tail = output.ceil_char_boundary(output.len() - (cap - head));
    format!(
        "{}\n[… {} bytes omitted …]\n{}",
        &output[..head],
        tail - head,
        &output[tail..]
    )
}

impl Agent {
    /// Commands run sequentially but their logs all enter the same request.
    /// Leave a fifth of the available space for message framing, path rules
    /// and estimation error. Share the minimum as well, leaving enough
    /// for each continuation hint. Source reads always show one line.
    pub(super) fn result_page_bytes(&self, calls: &[harness_llm::ToolCall]) -> Option<usize> {
        let count = calls
            .iter()
            .filter(|c| shares_result_budget(&c.function.name))
            .count();
        let cap = self.config.tool_result_cap;
        if count == 0 || cap == 0 {
            return None;
        }
        let budget = budget::prompt_budget(
            self.context_window(),
            self.config.effective_response_reserve(),
        );
        let free = budget.saturating_sub(self.context_tokens());
        let bytes = budget::chars_for_tokens((free as f64 / self.token_ratio) as usize);
        let batch = (bytes.saturating_mul(4) / 5).max(2_400).min(cap);
        Some((batch / count).max(512).min(cap))
    }

    /// File pages have already stopped at a line boundary. Preserve the
    /// once-per-session project conventions appended to them. Without a
    /// retrieval tool or store a handle would be unusable.
    pub(super) fn park_oversized(
        &self,
        tool: &str,
        result: String,
        page_bytes: Option<usize>,
    ) -> String {
        let cap = page_bytes.unwrap_or(self.config.tool_result_cap);
        if cap == 0
            || result.len() <= cap
            || bounded_by_construction(tool)
            || (tool == harness_tools::READ_FILE_TOOL && self.tools.files().is_some())
            || self
                .tools
                .get(harness_tools::RETRIEVE_ORIGINAL_TOOL)
                .is_none()
            || (page_bytes.is_none() && result.chars().count() <= cap)
        {
            return result;
        }
        let Some(store) = self.tools.overflow_store() else {
            return result;
        };
        let preview = PARKED_PREVIEW_CHARS.min(cap.saturating_sub(320));
        let ends = || {
            if page_bytes.is_some() {
                preview_bytes(&result, preview)
            } else {
                command_preview(&result, preview)
            }
        };
        let Some(hash) = store.put_if_fits(&result) else {
            return format!(
                "{}\n[Output exceeded storage capacity. The omitted text was not saved. Narrow the request.]",
                ends(),
            );
        };
        let description = harness_compress::ccr::describe(&hash, "full_output", &result);
        if is_command_output(tool) {
            return format!(
                "{}\n[Full output: {description}. Use retrieve_original with lines or grep for the omitted middle.]",
                ends(),
            );
        }

        let (chars, unit) = if page_bytes.is_some() {
            (
                result[..result.floor_char_boundary(preview)]
                    .chars()
                    .count(),
                "byte",
            )
        } else {
            (preview, "char")
        };
        let head = harness_core::text::line_head(&result, chars);
        let resume = if head.lines_shown == 0 {
            format!("continue with start_char={}", head.text.chars().count() + 1)
        } else {
            head.resume_hint()
        };
        format!(
            "{}\n… [{description} over the {cap}-{unit} cap. With retrieve_original, {resume}. \
            Filter with grep, select JSON with pointer or split with chunks.]",
            head.text,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;

    use crate::test_support::test_session;
    use crate::{Agent, AgentConfig, AgentEvent};

    #[test]
    fn agent_tool_results_are_never_parked_again() {
        // Each already caps what it returns; parking would hand the model a
        // 4k head of a document it just waited a fleet for.
        for tool in [
            harness_tools::RETRIEVE_ORIGINAL_TOOL,
            crate::fleet_tool::FLEET_TOOL,
            crate::map_tool::MAP_AGENTS_TOOL,
            crate::lane_tools::SEND_TO_AGENT_TOOL,
            crate::lane_tools::READ_AGENT_TOOL,
            crate::ask_tool::ASK_MODEL_TOOL,
        ] {
            assert!(super::bounded_by_construction(tool), "{tool}");
        }
        assert!(!super::bounded_by_construction(
            harness_tools::READ_FILE_TOOL
        ));
        assert!(!super::bounded_by_construction(
            harness_tools::RUN_SHELL_TOOL
        ));
    }

    #[test]
    fn oversized_results_keep_diagnostics_and_give_precise_continuations() {
        let dir = tempfile::tempdir().unwrap();
        let tools =
            ToolRegistry::default_for_workspace(harness_tools::Workspace::new(dir.path()).unwrap());
        let overflow = tools.overflow_store().unwrap().clone();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let agent = Agent::new(
            OxenClient::new("http://localhost", "key", "m"),
            tools,
            store,
            session,
            AgentConfig::default(),
        )
        .unwrap();
        let output = format!(
            "exit_code: 1\n{}fatal: missing manifest",
            "中".repeat(31_000)
        );
        let mut events = Vec::new();
        Agent::emit_tool_end("c", "run_shell", &output, false, &mut |e| {
            events.push(e.clone())
        });
        let AgentEvent::ToolEnd { result, .. } = &events[0] else {
            panic!("expected a preview")
        };
        let preview = agent.park_oversized("run_shell", output.clone(), None);
        for shown in [result, &preview] {
            assert!(shown.starts_with("exit_code: 1"));
            assert!(shown.contains("fatal: missing manifest"));
            assert!(shown.chars().count() < 4500);
        }
        assert_eq!(
            overflow.get(&harness_compress::ccr::hash_content(&output)),
            Some(output)
        );
        let preview = agent.park_oversized("web_fetch", "中".repeat(31_000), Some(2400));
        assert!(preview.len() <= 2400);
        let shown = preview.lines().next().unwrap();
        assert!(preview.contains(&format!("start_char={}", shown.chars().count() + 1)));
        assert!(preview.contains("pointer"));
    }
}
