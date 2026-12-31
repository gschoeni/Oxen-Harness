//! Context compaction: keeping a long conversation under the model's window
//! instead of hard-stopping when it fills.
//!
//! Two tools, chosen between by [`Agent::compact_to_fit`](crate::Agent):
//!
//! 1. **Prune stale tool results** ([`prune_tool_results`]) — replace the
//!    content of older `tool` messages (big shell dumps, file reads the model
//!    has already acted on) with a short stub, and drop the reasoning that led
//!    to them ([`prune_earlier_reasoning`]). Cheap, no model call, and
//!    structure-preserving: the `tool` role and `tool_call_id` stay intact, so
//!    no assistant/tool pairing is broken.
//!
//! 2. **Summarize the oldest turns** ([`summary_cut_index`] + a model call) —
//!    when pruning can't free enough ([`prunable_tool_chars`]), collapse the
//!    oldest whole turns into a single summary message. The cut always falls
//!    on a user-turn boundary so a `tool_result` is never separated from the
//!    assistant `tool_use` that spawned it (which the API would reject).
//!
//! Either one rewrites messages the provider has cached, so the request that
//! follows is billed in full. That makes the number of compactions the cost
//! to manage, not their size: each one frees a wide margin, and one that
//! could only free a sliver is skipped.
//!
//! Compaction mutates the agent's in-memory transcript only; the history store
//! keeps the full record, so nothing is lost on disk.

use harness_llm::types::{ChatMessage, FunctionCall, MessageContent};

/// Call ids are only unique within one assistant reply. Scope lookups
/// accordingly, even if the user interjects between results.
pub(crate) fn paired_tool_results(
    messages: &[ChatMessage],
) -> impl Iterator<Item = (usize, &FunctionCall, &str)> {
    let mut calls = std::collections::HashMap::new();
    messages.iter().enumerate().filter_map(move |(i, message)| {
        if message.role == "assistant" {
            calls.clear();
            for call in message.tool_calls.iter().flatten() {
                calls.insert(call.id.as_str(), &call.function);
            }
        }
        let ("tool", Some(id), Some(MessageContent::Text(text))) = (
            message.role.as_str(),
            message.tool_call_id.as_deref(),
            &message.content,
        ) else {
            return None;
        };
        Some((i, calls.remove(id)?, text.as_str()))
    })
}

/// None of a reply's results is stale until the assistant has had a
/// chance to see them, even if a user steers first.
fn pending_start(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .rposition(|m| m.role == "assistant")
        .filter(|&i| messages[i].tool_calls.is_some())
        .map_or(messages.len(), |i| i + 1)
}

pub(crate) fn pending_results(messages: &[ChatMessage]) -> usize {
    messages[pending_start(messages)..]
        .iter()
        .filter(|m| m.role == "tool")
        .count()
}

pub(crate) const REPEATED_READ: &str =
    "[Read again. Output identical to the earlier read of this file.]";

fn line_number(line: &str) -> Option<usize> {
    line.split_once('\t')?.0.trim().parse().ok()
}

/// Compare actual rendered rows, never just requested offsets. Paging,
/// outlines and clipped lines may leave holes inside a requested window.
fn read_delta(previous: &str, text: &str) -> Option<String> {
    if text.len() < 1024 || previous.len() < 512 {
        return None;
    }
    line_number(text.lines().next()?)?;
    line_number(previous.lines().next()?)?;
    if text == previous {
        return Some(REPEATED_READ.to_owned());
    }
    let mut earlier = previous
        .split_inclusive('\n')
        .map_while(|line| Some((line_number(line)?, line)))
        .peekable();
    let mut result = String::new();
    let mut omitted = None;
    let mut copy_from = 0;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        if let Some(n) = line_number(line) {
            while earlier.peek().is_some_and(|(i, _)| *i < n) {
                earlier.next();
            }
            if earlier.peek() == Some(&(n, line))
                && !line.contains("[line truncated]")
                && omitted.is_none_or(|(_, last): (usize, usize)| last.checked_add(1) == Some(n))
            {
                if omitted.is_none() {
                    result.push_str(&text[copy_from..start]);
                }
                omitted.get_or_insert((n, n)).1 = n;
                copy_from = pos;
                earlier.next();
                continue;
            }
        }
        if let Some((first, last)) = omitted.take() {
            result.push_str(&format!(
                "[Lines {first}-{last} unchanged from the earlier read]\n"
            ));
        }
    }
    if copy_from == 0 {
        return None;
    }
    if let Some((first, last)) = omitted {
        result.push_str(&format!(
            "[Lines {first}-{last} unchanged from the earlier read]\n"
        ));
    }
    result.push_str(&text[copy_from..]);
    (result.len() + 256 < text.len()).then_some(result)
}

/// Only refer to a full copy still in this request. Pruning it or crossing
/// a user turn automatically refreshes the next copy.
pub(crate) fn repeated_reads(
    messages: &[ChatMessage],
) -> impl Iterator<Item = (usize, String)> + '_ {
    const MAX_DISTANCE: usize = 12;
    #[derive(serde::Deserialize)]
    struct PathArg<'a> {
        #[serde(borrow)]
        path: std::borrow::Cow<'a, str>,
    }
    let mut recent = std::collections::VecDeque::<(usize, std::borrow::Cow<'_, str>, &str)>::new();
    paired_tool_results(messages).filter_map(move |(i, call, text)| {
        if call.name != harness_tools::READ_FILE_TOOL {
            return None;
        }
        while recent.front().is_some_and(|(j, ..)| i - j > MAX_DISTANCE) {
            recent.pop_front();
        }
        let key = serde_json::from_str::<PathArg>(&call.arguments).ok()?.path;
        if let Some((previous, _, original)) = recent.iter().rev().find(|(_, p, _)| p == &key) {
            if !messages[*previous..i].iter().any(|m| m.role == "user") {
                if let Some(delta) = read_delta(original, text) {
                    // A partial delta can supersede rows in the full copy.
                    // Never label a subsequent revert as unchanged.
                    if *original != text {
                        recent.retain(|(_, path, _)| path != &key);
                    }
                    return Some((i, delta));
                }
            }
        }
        recent.push_back((i, key, text));
        None
    })
}

/// Replace the content of all but the most recent `keep_recent_tools` `tool`
/// messages with a short stub, returning the number of characters freed.
///
/// Recency is measured among **tool** messages, not all messages, so one big
/// stale tool result buried under later chat still gets pruned — that's the
/// common way a window fills. The latest tool output is kept verbatim (the
/// model is likely still working with it). Idempotent: an already-stubbed or
/// tiny message is left alone, so repeated calls don't churn.
pub fn prune_tool_results(messages: &mut [ChatMessage], keep_recent_tools: usize) -> usize {
    prune_tool_results_to_free(messages, keep_recent_tools, usize::MAX)
}

/// [`prune_tool_results`] that stops as soon as it has freed `target_chars`:
/// older results go first within each relevance group, so the reads the model may still be working
/// from survive when the overflow was small. Each call that frees anything
/// rewrites the cached prefix from the first stub on, so callers should ask
/// for headroom, not the bare overflow (see `PRUNE_RECOVERY_PERCENT`).
pub fn prune_tool_results_to_free(
    messages: &mut [ChatMessage],
    keep_recent_tools: usize,
    target_chars: usize,
) -> usize {
    let mut freed = 0;
    let mut candidates = prunable_tool_results(messages, keep_recent_tools);
    // Keep evidence for paths explicitly named in the current request if
    // less relevant results can cover the same deficit. No hard pins.
    if let Some(prompt) = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(ChatMessage::content_text)
    {
        let active: std::collections::HashSet<_> = paired_tool_results(messages)
            .filter_map(|(i, call, _)| {
                if call.name != harness_tools::READ_FILE_TOOL {
                    return None;
                }
                let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
                let path = args.get("path")?.as_str()?.trim_start_matches("./");
                (!path.is_empty() && prompt.contains(path)).then_some(i)
            })
            .collect();
        candidates.sort_by_key(|(i, _)| active.contains(i));
    }
    for (i, original_len) in candidates {
        if freed >= target_chars {
            break;
        }
        let stub = elided_stub(original_len);
        freed += original_len - stub.len();
        messages[i].content = Some(MessageContent::Text(stub));
    }
    freed
}

/// How many characters [`prune_tool_results`] would free, without touching
/// anything. Lets a caller decide whether a prune is worth the rewrite of
/// the cached prefix before it makes one.
pub fn prunable_tool_chars(messages: &[ChatMessage], keep_recent_tools: usize) -> usize {
    prunable_tool_results(messages, keep_recent_tools)
        .into_iter()
        .map(|(_, len)| len - elided_stub(len).len())
        .sum()
}

/// Every tool result a prune may stub, oldest first, as `(index, length)`:
/// all but the most recent `keep_recent_tools`, skipping the ones already
/// stubbed (so repeated prunes don't churn) and the ones too small to be
/// worth reclaiming.
fn prunable_tool_results(
    messages: &[ChatMessage],
    keep_recent_tools: usize,
) -> Vec<(usize, usize)> {
    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "tool")
        .map(|(i, _)| i)
        .collect();
    let keep = keep_recent_tools.max(pending_results(messages));
    let protect_from = tool_indices.len().saturating_sub(keep);
    tool_indices[..protect_from]
        .iter()
        .filter_map(|&i| {
            // Borrowed where it can be: this runs every round a long turn
            // spends over its target, and tool output is the bulk of it.
            let owned;
            let text = match messages[i].content.as_ref()? {
                MessageContent::Text(text) => text.as_str(),
                parts => {
                    owned = parts.as_text();
                    owned.as_str()
                }
            };
            let len = text.len();
            (!text.starts_with(ELIDED_PREFIX) && len > elided_stub(len).len()).then_some((i, len))
        })
        .collect()
}

/// Drop the reasoning behind every question already answered, returning the
/// characters freed. A reply that called no tools is an answer. A user message
/// marks nothing, since steering, a finished background command, and a tool's
/// image all arrive as one in the middle of a turn.
pub fn prune_answered_reasoning(messages: &mut [ChatMessage]) -> usize {
    let answered = answered_len(messages);
    drop_reasoning(&mut messages[..answered])
}

/// The messages up to and including the last answer (see
/// [`prune_answered_reasoning`]).
pub fn answered_len(messages: &[ChatMessage]) -> usize {
    let answer = |m: &ChatMessage| m.role == "assistant" && m.tool_calls.is_none();
    messages.iter().rposition(answer).map_or(0, |i| i + 1)
}

/// Drop all reasoning but the latest reply's, returning the characters freed.
pub fn prune_earlier_reasoning(messages: &mut [ChatMessage]) -> usize {
    let earlier = before_latest_reply(messages);
    drop_reasoning(&mut messages[..earlier])
}

/// The messages before the latest reply (see [`prune_earlier_reasoning`]).
pub fn before_latest_reply(messages: &[ChatMessage]) -> usize {
    let latest = messages.iter().rposition(|m| m.role == "assistant");
    latest.unwrap_or(0)
}

/// Drop every reply's reasoning, the latest included, returning the characters
/// freed. The request is still whole without it, which beats not being sent.
pub fn prune_all_reasoning(messages: &mut [ChatMessage]) -> usize {
    drop_reasoning(messages)
}

fn drop_reasoning(messages: &mut [ChatMessage]) -> usize {
    let dropped = messages.iter_mut().filter_map(|m| m.reasoning.take());
    dropped.map(|reasoning| reasoning.text.len()).sum()
}

/// Stub every `read_file` result that a later read of the same file
/// already covers, returning the characters freed.
///
/// Re-reading a file after editing it is the normal rhythm of coding work,
/// and every earlier copy is both stale and paid for again on each call. A
/// later read covers an earlier one when it asked for the same path and its
/// line window contains the earlier window. A whole-file read is compared
/// as such, never as covering a window: on a large file it returns an
/// outline with bodies elided, so it can't stand in for a window that
/// showed them. Only a read that came back whole covers anything: one that
/// failed, or that `read_file` cut short at its line or character limit,
/// may not show what the earlier read did.
///
/// Rewrites already-sent messages, so it runs only inside compaction, where
/// the cached prefix is being rewritten anyway.
pub fn prune_superseded_reads(messages: &mut [ChatMessage]) -> usize {
    let pending = pending_start(messages);
    let reads: Vec<_> = paired_tool_results(messages)
        .filter(|(_, call, _)| call.name == harness_tools::READ_FILE_TOOL)
        .filter_map(|(i, call, text)| {
            let window = ReadWindow::parse(&call.arguments)?;
            let whole = !text.starts_with("tool error")
                && !text.contains(READ_CUT_SHORT)
                && !text.contains(harness_compress::ccr::MARKER_PREFIX)
                && !text.starts_with(ELIDED_PREFIX)
                && !text.starts_with(SUPERSEDED_PREFIX);
            Some((i, window, whole))
        })
        .collect();
    let mut freed = 0;
    for (n, (i, window, _)) in reads.iter().enumerate() {
        if *i >= pending {
            break;
        }
        let Some(later) = reads[n + 1..]
            .iter()
            .find(|(_, w, whole)| *whole && w.covers(window))
        else {
            continue;
        };
        let msg = &mut messages[*i];
        let Some(MessageContent::Text(text)) = &msg.content else {
            continue;
        };
        if text.starts_with(SUPERSEDED_PREFIX) {
            continue;
        }
        let stub = format!(
            "{SUPERSEDED_PREFIX} of `{}`; see the later read]",
            later.1.path
        );
        if text.len() <= stub.len() {
            continue;
        }
        freed += text.len() - stub.len();
        msg.content = Some(MessageContent::Text(stub));
    }
    freed
}

const SUPERSEDED_PREFIX: &str = "[superseded by a later read";
/// The notice `read_file` ends a result with when it showed less than the
/// file (its line or character limit).
const READ_CUT_SHORT: &str = "[showing lines ";

/// The file and line window one `read_file` call asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadWindow {
    path: String,
    /// `None` for a whole-file read; otherwise the 1-based first line and
    /// the exclusive end (`None` for "to the end").
    lines: Option<(usize, Option<usize>)>,
}

impl ReadWindow {
    fn parse(arguments: &str) -> Option<Self> {
        // Only a known contiguous window can supersede an earlier read.
        let args: harness_tools::fs::ReadFileArgs = serde_json::from_str(arguments).ok()?;
        let args = args.normalized().ok()?;
        if args.ranges.is_some() || args.symbol.is_some() {
            return None;
        }
        let path = args
            .path
            .strip_prefix("./")
            .unwrap_or(&args.path)
            .to_string();
        let lines = match (args.offset, args.limit) {
            (None, None) => None,
            (offset, limit) => {
                let start = offset.unwrap_or(1).max(1);
                Some((start, limit.map(|l| start.saturating_add(l))))
            }
        };
        Some(Self { path, lines })
    }

    /// Whether this read shows everything `earlier` showed.
    fn covers(&self, earlier: &ReadWindow) -> bool {
        if self.path != earlier.path {
            return false;
        }
        match (self.lines, earlier.lines) {
            (None, None) => true,
            (Some((start, end)), Some((e_start, e_end))) => {
                start <= e_start
                    && match (end, e_end) {
                        (None, _) => true,
                        (Some(_), None) => false,
                        (Some(end), Some(e_end)) => end >= e_end,
                    }
            }
            _ => false,
        }
    }
}

const ELIDED_PREFIX: &str = "[earlier tool output elided";

fn elided_stub(original_len: usize) -> String {
    format!("{ELIDED_PREFIX} to free context — {original_len} chars]")
}

/// The exclusive end index of the oldest run of messages that can be summarized,
/// leaving the leading system prompt (if any) and the last `keep_recent_turns`
/// user turns untouched. Returns `None` when there aren't enough turns to be
/// worth summarizing.
///
/// A "turn" begins at a `user` message (role `"user"`); cutting on those
/// boundaries guarantees the summarized span never splits an assistant
/// `tool_use` from its `tool` result.
pub fn summary_cut_index(messages: &[ChatMessage], keep_recent_turns: usize) -> Option<usize> {
    let start = usize::from(messages.first().is_some_and(|m| m.role == "system"));
    let user_turns: Vec<usize> = messages
        .iter()
        .enumerate()
        .skip(start)
        .filter(|(_, m)| m.role == "user")
        .map(|(i, _)| i)
        .collect();
    // Need at least one turn to summarize beyond the ones we keep.
    if user_turns.len() <= keep_recent_turns {
        return None;
    }
    let cut = user_turns[user_turns.len() - keep_recent_turns];
    // Nothing summarizable before the cut (cut is at or before the prefix).
    (cut > start).then_some(cut)
}

/// Characters of one tool result the summarizer sees. Old tool output is
/// mostly read-once evidence the model has already acted on; its head says
/// what it was and its tail usually holds the error or the result line.
const SUMMARY_TOOL_HEAD: usize = 1_400;
const SUMMARY_TOOL_TAIL: usize = 600;
/// Characters of one tool call's arguments the summarizer sees: enough for
/// the path, command or pattern, not a whole file being written.
const SUMMARY_ARGS_CHARS: usize = 400;
/// Characters of any other message. User messages carry intent and are kept
/// far longer than output; this only stops a pasted log from dominating.
const SUMMARY_MESSAGE_CHARS: usize = 12_000;

/// Flatten a slice of messages to plain text for the summarizer prompt, one
/// `role: text` entry per message. Tool calls are listed by name and
/// arguments (what was done matters as much as what came back), tool output
/// is cut to its head and tail, and attachment-only messages contribute just
/// their role.
pub fn render_for_summary(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for m in messages {
        let text = m
            .content
            .as_ref()
            .map(MessageContent::as_text)
            .unwrap_or_default();
        let text = if m.role == "tool" {
            head_and_tail(&text, SUMMARY_TOOL_HEAD, SUMMARY_TOOL_TAIL)
        } else {
            head_and_tail(&text, SUMMARY_MESSAGE_CHARS, 0)
        };
        out.push_str(&m.role);
        out.push_str(": ");
        out.push_str(&text);
        out.push('\n');
        for call in m.tool_calls.iter().flatten() {
            out.push_str("  called ");
            out.push_str(&call.function.name);
            out.push(' ');
            out.push_str(&head_and_tail(
                &call.function.arguments,
                SUMMARY_ARGS_CHARS,
                0,
            ));
            out.push('\n');
        }
    }
    out
}

/// `text` cut to its first `head` and last `tail` characters, with a note of
/// how much went between them. Char-safe.
pub(crate) fn head_and_tail(text: &str, head: usize, tail: usize) -> String {
    let count = text.chars().count();
    if count <= head + tail {
        return text.to_string();
    }
    let first: String = text.chars().take(head).collect();
    let last: String = text.chars().skip(count - tail).collect();
    format!(
        "{first}\n[… {} chars omitted …]\n{last}",
        count - head - tail
    )
}

/// The instruction appended to the live conversation when the summary is
/// read off the cached prompt (see `Agent::summary_job`). The model sees the
/// whole conversation and summarizes all of it: the last
/// `keep_recent_turns` user messages and everything after them are kept
/// verbatim after the summary, so it only has to note them briefly.
pub fn live_summary_instruction(keep_recent_turns: usize) -> String {
    format!(
        "Pause the task: do not call any tools and do not continue the work. The conversation \
         is about to be compacted to free context: your summary will replace it, except the \
         last {keep_recent_turns} user messages and everything after them, which stay \
         verbatim after the summary.\n\n{SUMMARY_PROMPT}\n\nSummarize the whole conversation \
         above. Cover the part before those last {keep_recent_turns} user messages in full; \
         mention the rest only briefly, since it stays."
    )
}

/// The marker prefixed to a summary message so it's distinguishable in the
/// transcript (and in the UI) from an ordinary user turn.
pub const SUMMARY_MARKER: &str = "[Earlier conversation summarized to free context]";

/// The most paths the files block lists; past this the tail is elided.
const FILES_BLOCK_MAX: usize = 40;

/// A `<files>` block naming every path the session has read or edited
/// (workspace-relative), or an empty string when there are none. Appended
/// to a compaction summary so the model keeps its map of the codebase even
/// when the summary forgets a path.
pub fn files_block(tools: &harness_tools::ToolRegistry) -> String {
    let Some(state) = tools.files() else {
        return String::new();
    };
    let root = tools.workspace().map(|w| w.root().to_path_buf());
    let paths: Vec<String> = state
        .tracked_paths()
        .iter()
        .map(|p| {
            root.as_ref()
                .and_then(|r| p.strip_prefix(r).ok())
                .unwrap_or(p)
                .display()
                .to_string()
        })
        .collect();
    if paths.is_empty() {
        return String::new();
    }
    let shown = paths.len().min(FILES_BLOCK_MAX);
    let mut block = String::from(
        "\n\n<files>\nRead or edited so far (still on disk; re-read before editing):\n",
    );
    for path in &paths[paths.len() - shown..] {
        block.push_str(path);
        block.push('\n');
    }
    if paths.len() > shown {
        block.push_str(&format!(
            "[… {} earlier paths elided]\n",
            paths.len() - shown
        ));
    }
    block.push_str("</files>");
    block
}

/// The instruction handed to the model when summarizing the elided span.
///
/// The structure matters: successive compactions feed each summary back
/// through this prompt (the previous summary message sits inside the span
/// being summarized), so the carry-forward instruction is what keeps early
/// history from eroding one compaction at a time. The verbatim-quote "current
/// work" section is what lets the model resume mid-task instead of
/// re-orienting from scratch.
pub const SUMMARY_PROMPT: &str = "Summarize the following earlier portion of a coding \
conversation so the work can continue seamlessly without it. If the portion itself contains a \
summary of even earlier conversation, carry its still-relevant facts forward — they must not \
be lost. Structure the summary as:\n\
1. Request and intent: what the user asked for, in detail, including later refinements.\n\
2. Key technical context: technologies, architecture, and decisions in play, with the why.\n\
3. Files and code: full paths of files read or changed, what changed and why; include short \
snippets only where essential to continue the work.\n\
4. Errors and fixes: each error hit, how it was resolved, and any user feedback on the fix.\n\
5. User messages: every user message in order, verbatim where short, tightly condensed where \
long — these carry intent and feedback and outrank everything else here.\n\
6. Pending tasks: work explicitly requested but not yet done.\n\
7. Current work: precisely what was in progress at the cut, with file paths and a short \
verbatim quote of the last relevant exchange, so work resumes at the exact spot.\n\
8. Next step: the immediate next action, only if one follows directly from the work above.\n\
Be factual and specific — no preamble, no commentary.";

#[cfg(test)]
mod tests {
    use super::*;
    use harness_llm::types::ChatMessage;

    fn tool_msg(id: &str, content: &str) -> ChatMessage {
        ChatMessage::tool_result(id.to_string(), content.to_string())
    }

    #[test]
    fn the_summary_rendering_lists_tool_calls_and_cuts_tool_output_to_head_and_tail() {
        let call = harness_llm::ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: harness_llm::FunctionCall {
                name: "run_shell".into(),
                arguments: r#"{"command":"cargo test"}"#.into(),
            },
        };
        let output = format!("START{}error: the END", "x".repeat(50_000));
        let rendered = render_for_summary(&[
            ChatMessage::user("fix the tests"),
            ChatMessage::assistant_with_tools(String::new(), vec![call]),
            tool_msg("c1", &output),
        ]);
        assert!(
            rendered.contains(r#"called run_shell {"command":"cargo test"}"#),
            "{rendered}"
        );
        assert!(rendered.contains("START") && rendered.contains("error: the END"));
        assert!(rendered.contains("chars omitted"));
        assert!(rendered.len() < 3_000, "{} chars", rendered.len());
    }

    #[test]
    fn the_live_instruction_says_what_stays_verbatim() {
        let text = live_summary_instruction(3);
        assert!(text.contains("last 3 user messages"), "{text}");
        assert!(text.contains("do not call any tools"));
        assert!(text.contains(SUMMARY_PROMPT));
    }

    fn read(id: &str, args: serde_json::Value) -> ChatMessage {
        ChatMessage::assistant_with_tools(
            String::new(),
            vec![harness_llm::ToolCall {
                id: id.into(),
                kind: "function".into(),
                function: harness_llm::FunctionCall {
                    name: "read_file".into(),
                    arguments: args.to_string(),
                },
            }],
        )
    }

    #[test]
    fn overlapping_windows_keep_changed_lines_and_continuations() {
        let window = |first, end| {
            (first..=end)
                .map(|i| format!("{i:>6}\tdata on row {i}\n"))
                .collect::<String>()
        };
        let old = window(1, 160);
        let latest =
            window(11, 170).replace("row 70\n", "edited\n") + "… [continue with offset=171]\n";
        let mut messages = vec![
            read(
                "r",
                serde_json::json!({"path":"src/a","offset":1,"limit":160}),
            ),
            tool_msg("r", &old),
            read(
                "r",
                serde_json::json!({"path":"src/a","offset":11,"limit":160}),
            ),
            tool_msg("r", &latest),
        ];
        let (idx, replacement) = repeated_reads(&messages).next().unwrap();
        assert_eq!(idx, 3);
        assert!(
            replacement.contains("edited")
                && replacement.contains("row 170")
                && replacement.contains("offset=171")
        );
        assert!(!replacement.contains("row 44\n") && !replacement.contains("row 90\n"));
        messages.insert(2, ChatMessage::user("show me again"));
        assert!(repeated_reads(&messages).next().is_none());
    }

    #[test]
    fn active_file_reads_survive_before_unrelated_stale_results() {
        let mut messages = vec![
            read("a", serde_json::json!({"path":"src/invoice.rs"})),
            tool_msg("a", &"a".repeat(3000)),
            read("b", serde_json::json!({"path":"src/other.rs"})),
            tool_msg("b", &"b".repeat(3000)),
            ChatMessage::assistant("done"),
            ChatMessage::user("Update src/invoice.rs"),
        ];
        assert!(prune_tool_results_to_free(&mut messages, 0, 2000) >= 2000);
        assert_eq!(messages[1].content_text().unwrap().len(), 3000);
        assert!(messages[3].content_text().unwrap().len() < 500);
        assert!(prune_tool_results_to_free(&mut messages, 0, 2000) >= 2000);
    }

    #[test]
    fn a_reverted_line_is_visible_after_a_partial_delta() {
        let original = (1..=100)
            .map(|i| format!("{i}\tinitial value\n"))
            .collect::<String>();
        let changed = original.replacen("initial", "changed", 1);
        let mut messages = Vec::new();
        for result in [&original, &changed, &original] {
            messages.push(read("r", serde_json::json!({"path":"a"})));
            messages.push(tool_msg("r", result));
        }
        let deltas: Vec<_> = repeated_reads(&messages).collect();
        assert_eq!(deltas.len(), 1, "never call a reverted row unchanged");
        assert!(deltas[0].1.contains("changed value"));
    }

    #[test]
    fn repeated_reads_refresh_after_a_gap_or_an_intervening_failure() {
        let body = "1\ttext\n".repeat(160);
        let pair = |text: &str| {
            [
                read("r", serde_json::json!({"path":"a"})),
                tool_msg("r", text),
            ]
        };
        let mut messages: Vec<_> = (0..8).flat_map(|_| pair(&body)).collect();
        messages.extend(pair("file not found"));
        messages.extend(pair(&body));
        messages.extend(pair(&body));
        // Message 15 is too far from the first full copy. Message 19
        // is the first successful read since the failure.
        let elided: Vec<_> = repeated_reads(&messages).map(|(i, _)| i).collect();
        assert_eq!(elided, [3, 5, 7, 9, 11, 13, 21]);
    }

    #[test]
    fn supersession_waits_until_the_assistant_has_seen_both_reads() {
        let mut reply = read("a", serde_json::json!({"path":"lib.rs"}));
        let sibling = read("b", serde_json::json!({"path":"lib.rs"}));
        reply
            .tool_calls
            .as_mut()
            .unwrap()
            .extend(sibling.tool_calls.unwrap());
        let body = "1\tfn main() {}\n".repeat(30);
        let mut msgs = vec![
            reply,
            tool_msg("a", &format!("{body}<project-convention scope>")),
            tool_msg("b", &body),
            ChatMessage::user("check both"),
        ];
        assert_eq!(prune_superseded_reads(&mut msgs), 0);
        msgs.push(ChatMessage::assistant("done"));
        assert!(prune_superseded_reads(&mut msgs) > 0);
    }

    #[test]
    fn repeated_call_ids_cannot_supersede_reads_of_unrelated_paths() {
        let body = "1\tfn main() {}\n".repeat(30);
        let mut msgs = vec![
            read("r", serde_json::json!({"path":"unrelated.rs"})),
            tool_msg("r", &body),
            read("r", serde_json::json!({"path":"lib.rs"})),
            tool_msg("r", &body),
        ];
        assert_eq!(prune_superseded_reads(&mut msgs), 0);
    }

    #[test]
    fn only_unambiguous_windows_with_empty_selectors_can_cover_prior_reads() {
        let clean = ReadWindow::parse(r#"{"path":"a","offset":2,"limit":3}"#).unwrap();
        let padded =
            ReadWindow::parse(r#"{"path":"a","offset":2,"limit":3,"ranges":[],"symbol":""}"#);
        assert_eq!(padded, Some(clean));
        assert!(ReadWindow::parse(r#"{"path":"a","ranges":[],"symbol":""}"#).is_none());
        assert!(ReadWindow::parse(r#"{"path":"a","ranges":["2"],"symbol":""}"#).is_none());
        assert!(ReadWindow::parse(r#"{"path":"a","symbol":"target","ranges":[]}"#).is_none());
    }

    #[test]
    fn a_sparse_or_parked_read_cannot_replace_a_whole_file() {
        let body = "1\tfn main() {}\n".repeat(30);
        let mut msgs = vec![
            read("a", serde_json::json!({"path":"lib.rs"})),
            tool_msg("a", &body),
            read(
                "b",
                serde_json::json!({"path":"lib.rs","ranges":["1","7-9"]}),
            ),
            tool_msg("b", "     1\tfn main() {}\n"),
            read("c", serde_json::json!({"path":"lib.rs"})),
            tool_msg("c", "     1\tfn main() {}\n… [<<ccr:123 full_output>>]"),
        ];
        assert_eq!(prune_superseded_reads(&mut msgs), 0);
    }

    #[test]
    fn a_read_covered_by_a_later_read_is_stubbed_and_nothing_else() {
        let body = "1\tfn main() {}\n".repeat(200);
        let mut msgs = vec![
            ChatMessage::user("fix main"),
            read("r1", serde_json::json!({"path": "src/main.rs"})),
            tool_msg("r1", &body),
            read(
                "r2",
                serde_json::json!({"path": "src/lib.rs", "offset": 10, "limit": 50}),
            ),
            tool_msg("r2", &body),
            read("r3", serde_json::json!({"path": "src/lib.rs"})),
            tool_msg("r3", &body),
            read("r4", serde_json::json!({"path": "./src/main.rs"})),
            tool_msg("r4", &body),
            read(
                "r5",
                serde_json::json!({"path": "src/lib.rs", "offset": 1, "limit": 500}),
            ),
            tool_msg("r5", &body),
        ];
        let freed = prune_superseded_reads(&mut msgs);
        let text = |i: usize| msgs[i].content_text().unwrap();
        assert!(text(2).contains("superseded"), "main.rs, re-read whole");
        assert!(
            text(4).contains("superseded"),
            "lib.rs 10..60, inside 1..501"
        );
        assert_eq!(
            text(6),
            body,
            "a whole-file read is never covered by a window"
        );
        assert_eq!(text(8), body, "the latest read of main.rs stays");
        assert_eq!(text(10), body);
        assert!(freed > 2 * body.len() - 200);
        assert_eq!(prune_superseded_reads(&mut msgs), 0, "idempotent");
    }

    #[test]
    fn a_later_read_that_was_cut_short_or_failed_covers_nothing() {
        let body = "1\tfn main() {}\n".repeat(200);
        let mut msgs = vec![
            read(
                "r1",
                serde_json::json!({"path": "big.rs", "offset": 2500, "limit": 50}),
            ),
            tool_msg("r1", &body),
            read("r2", serde_json::json!({"path": "big.rs", "offset": 1})),
            tool_msg("r2", &format!("{body}… [showing lines 1-2000 of 9000]\n")),
            read("r3", serde_json::json!({"path": "a.rs"})),
            tool_msg("r3", &body),
            read("r4", serde_json::json!({"path": "a.rs"})),
            tool_msg("r4", "tool error: no such file"),
        ];
        assert_eq!(prune_superseded_reads(&mut msgs), 0);
    }

    #[test]
    fn prune_stubs_old_tool_results_keeps_recent() {
        let big = "x".repeat(5000);
        // An old big tool result buried under later chat, plus a recent one.
        let mut msgs = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("do it"),
            tool_msg("a", &big), // older tool result → pruned
            ChatMessage::assistant("ok"),
            ChatMessage::user("more"),
            tool_msg("b", &big), // most recent tool result → kept
        ];
        let freed = prune_tool_results(&mut msgs, 1);
        assert!(freed > 4000);
        assert!(msgs[2].content_text().unwrap().contains("elided"));
        assert_eq!(msgs[5].content_text().unwrap(), big); // recent kept verbatim
    }

    #[test]
    fn the_files_block_lists_touched_paths_relative_to_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ws = harness_tools::Workspace::new(dir.path()).unwrap();
        let tools = harness_tools::ToolRegistry::default_for_workspace(ws);
        assert_eq!(files_block(&tools), "");
        let state = tools.files().unwrap();
        state.record(&dir.path().join("src/lib.rs"), "fn main() {}");
        state.record(&dir.path().join("README.md"), "# hi");
        let block = files_block(&tools);
        assert!(block.starts_with("\n\n<files>"), "{block}");
        assert!(block.contains("src/lib.rs\n"), "{block}");
        assert!(block.contains("README.md\n"), "{block}");
        assert!(block.ends_with("</files>"), "{block}");
    }

    #[test]
    fn targeted_prune_stops_once_enough_is_freed() {
        let big = "x".repeat(5000);
        let mut msgs = vec![
            ChatMessage::user("q"),
            tool_msg("a", &big),
            tool_msg("b", &big),
            tool_msg("c", &big),
            tool_msg("d", &big),
        ];
        // Need ~one result's worth: only the oldest goes.
        let freed = prune_tool_results_to_free(&mut msgs, 1, 4000);
        assert!((4000..8000).contains(&freed), "freed {freed}");
        assert!(msgs[1].content_text().unwrap().contains("elided"));
        assert_eq!(msgs[2].content_text().unwrap(), big);
        assert_eq!(msgs[3].content_text().unwrap(), big);
        // A later, larger need continues from where it left off.
        let more = prune_tool_results_to_free(&mut msgs, 1, usize::MAX);
        assert!(more >= 8000, "freed {more}");
        assert_eq!(msgs[4].content_text().unwrap(), big); // most recent kept
    }

    #[test]
    fn the_prunable_count_matches_what_a_prune_frees_and_changes_nothing() {
        let mut msgs = vec![
            tool_msg("a", &"x".repeat(1000)),
            tool_msg("b", "ok"),
            tool_msg("c", &"y".repeat(500)),
            tool_msg("d", &"z".repeat(500)),
        ];
        let before = msgs.clone();
        let prunable = prunable_tool_chars(&msgs, 1);
        assert_eq!(msgs, before, "counting must not rewrite anything");
        assert_eq!(prunable, prune_tool_results(&mut msgs, 1));
        assert_eq!(prunable_tool_chars(&msgs, 1), 0, "nothing left to free");
    }

    #[test]
    fn prune_is_idempotent_and_skips_small_output() {
        let mut msgs = vec![
            ChatMessage::user("q"),
            tool_msg("a", &"y".repeat(5000)),
            ChatMessage::user("q2"),
            tool_msg("b", "tiny"),
        ];
        let first = prune_tool_results(&mut msgs, 1); // keep last tool only
        assert!(first > 0);
        let second = prune_tool_results(&mut msgs, 1);
        assert_eq!(second, 0); // nothing left to reclaim
    }

    #[test]
    fn prune_ignores_non_tool_messages() {
        let mut msgs = vec![
            ChatMessage::user("u".repeat(5000)),
            ChatMessage::assistant("a".repeat(5000)),
        ];
        assert_eq!(prune_tool_results(&mut msgs, 0), 0);
    }

    #[test]
    fn cut_index_falls_on_a_user_boundary_and_keeps_recent_turns() {
        // system, [turn1: user/assistant], [turn2: user/tool/assistant], [turn3: user]
        let msgs = vec![
            ChatMessage::system("sys"),   // 0
            ChatMessage::user("t1"),      // 1  turn 1
            ChatMessage::assistant("a1"), // 2
            ChatMessage::user("t2"),      // 3  turn 2
            tool_msg("x", "out"),         // 4
            ChatMessage::assistant("a2"), // 5
            ChatMessage::user("t3"),      // 6  turn 3
        ];
        // Keep the last 1 turn → summarize up to the start of turn 3 (index 6).
        assert_eq!(summary_cut_index(&msgs, 1), Some(6));
        // Keep the last 2 turns → cut at start of turn 2 (index 3).
        assert_eq!(summary_cut_index(&msgs, 2), Some(3));
    }

    #[test]
    fn cut_index_none_when_too_few_turns() {
        let msgs = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("t1"),
            ChatMessage::assistant("a1"),
        ];
        assert_eq!(summary_cut_index(&msgs, 3), None);
    }

    #[test]
    fn render_includes_roles_and_text() {
        let msgs = vec![ChatMessage::user("hello"), ChatMessage::assistant("hi")];
        let rendered = render_for_summary(&msgs);
        assert!(rendered.contains("user: hello"));
        assert!(rendered.contains("assistant: hi"));
    }
}
