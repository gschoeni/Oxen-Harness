//! Rendering the agent's streamed events into the scroll region.
//!
//! Per-event formatting lives in [`crate::event_lines`], shared with the
//! classic renderer ([`crate::render::TurnRenderer`]) so the two surfaces
//! cannot drift. These `impl Live` methods map each [`Cue`] onto the live
//! machinery: the scroll region, the tail spinner, the pinned meters, and the
//! picker screen hand-off.

use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use harness_agent::AgentEvent;

use crate::event_lines::{cue_for, Cue, NextSpinner};
use crate::markdown::MarkdownStream;
use crate::theme::LiveSpinner;
use crate::width::str_width;

use super::Live;

/// Sets thinking apart from the reply and from tool lines.
const THINKING_RULE: &str = "  ┊ ";

/// The kind of the last write into the scroll region, for block spacing.
///
/// The transcript keeps exactly one blank row between a run of streamed
/// Markdown and whatever line comes before or after it (a tool line, a
/// notice, the echoed prompt), while tool lines stack directly on each other
/// (a call and its `└─` result, parallel calls). The model's own leading and
/// trailing newlines never render (see [`crate::markdown::MarkdownStream`]),
/// so this state — not the model — decides where the breaks go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LastWrite {
    /// The cursor row sits under a blank row (turn start, or a write that
    /// ended with an empty line): the next block needs no break above it.
    Blank,
    /// Streamed Markdown text: anything else that follows gets a break first.
    Text,
    /// A tool/notice line: streamed text that follows gets a break first;
    /// another line stacks directly.
    Line,
}

impl Live {
    // --- turn lifecycle ----------------------------------------------------

    /// Reset render state, snapshot the queue, and start the thinking spinner
    /// for a fresh turn. One blank row goes under the echoed prompt (or the
    /// drain/retry notice) so the turn's first block never butts against it.
    pub(super) fn begin_turn(&mut self, items: &[String]) {
        self.sync_queue(items);
        self.md = None;
        self.thinking = Default::default();
        self.writing.clear();
        if self.owns_screen() {
            self.begin_thinking();
            self.render();
            return;
        }
        self.write_region("\n");
        self.last_write = LastWrite::Blank;
        // Carve the region before the spinner claims its rows in it.
        self.render();
        self.begin_thinking();
        self.flush_paint();
    }

    /// Flush any open Markdown and stop the spinner at the end of a turn.
    pub(super) fn finish(&mut self) {
        self.end_attempt();
        self.keep_unstored();
    }

    fn end_attempt(&mut self) {
        self.stop_spinner();
        self.flush_thinking();
        self.end_markdown();
        // A call cut off mid-write never gets a line of its own. Leave the end
        // of it behind, since it is all there is to say what happened.
        if let Some(writing) = std::mem::take(&mut self.writing).pop() {
            let lines = writing.lines(&self.ui, self.cols as usize);
            self.write_region(&format!("{}\n", lines.join("\n")));
            self.request_paint();
        }
    }

    pub(super) fn begin_thinking(&mut self) {
        self.spinner = LiveSpinner::new(&self.ui, self.ui.thinking());
        self.sync_tail();
    }

    /// Start the indicator shown *while assistant text streams in*, so a pause
    /// between tokens (or a long, not-yet-newline-terminated line like a code
    /// block) keeps animating with a running timer instead of looking frozen.
    fn begin_streaming(&mut self) {
        self.spinner = LiveSpinner::new(&self.ui, self.ui.writing());
        self.sync_tail();
    }

    fn begin_working(&mut self, tool: &str, target: Option<String>) {
        self.spinner = LiveSpinner::with_target(&self.ui, self.ui.tool_verbs(tool), target);
        self.sync_tail();
    }

    fn stop_spinner(&mut self) {
        self.spinner = None;
        self.region.set_tail(None);
    }

    fn end_markdown(&mut self) {
        if let Some(mut md) = self.md.take() {
            md.finish();
        }
    }

    // --- event rendering (cues from crate::event_lines) --------------------

    pub(super) fn on_event(&mut self, event: &AgentEvent, paused: &Arc<AtomicBool>) {
        self.track_writing(event);
        self.track_tool_card(event);
        // Nearly everything there is to show about an event is in the message
        // that was stored just before it.
        if !matches!(
            event,
            AgentEvent::Token(_)
                | AgentEvent::Reasoning(_)
                | AgentEvent::ToolDelta { .. }
                | AgentEvent::ToolProgress { .. }
        ) {
            self.sync_screen();
            if let Some(screen) = &self.screen {
                screen.borrow_mut().track_call(event);
            }
        }
        if let (AgentEvent::Retrying { .. }, Some(screen)) = (event, &self.screen) {
            screen.borrow_mut().writing.start_over();
        }
        let cue = cue_for(&self.ui, event);
        // Tokens arrive at streaming rate and change nothing in the pinned
        // chrome — their text lands instantly through the markdown writer, and
        // the paint they request is flushed by the turn loop's ~110ms ticker.
        // Flushing per token would repaint the whole pinned area (composer
        // wrap, queue box, divider, meters) hundreds of times a second.
        let defer_flush = matches!(
            cue,
            Cue::Token(_) | Cue::Thinking(_) | Cue::ToolProgress { .. }
        ) || matches!(event, AgentEvent::ToolDelta { .. });
        // Whatever goes into the transcript next belongs under the thinking
        // that led to it. Chrome (meters, savings) can arrive mid-thought.
        if !matches!(
            cue,
            Cue::Thinking(_)
                | Cue::Usage { .. }
                | Cue::Throughput(_)
                | Cue::Compression { .. }
                | Cue::Compacted { .. }
                | Cue::ToolProgress { .. }
        ) {
            self.flush_thinking();
        }
        match cue {
            Cue::Token(t) => self.on_token(&t),
            Cue::Thinking(t) => self.on_thinking(&t),
            Cue::Block { lines, then } => {
                self.stop_spinner();
                self.end_markdown();
                if !lines.is_empty() && self.is_news(event) {
                    self.write_region(&format!("{}\n", lines.join("\n")));
                }
                self.begin(then);
                self.request_paint();
            }
            // The fleet paints per-lane activity in the pinned block; the
            // between-steps thinking indicator rides alongside it.
            Cue::FleetStart { lines } => {
                self.stop_spinner();
                self.end_markdown();
                if self.is_news(event) {
                    self.write_region(&format!("{}\n", lines.join("\n")));
                }
                self.begin_thinking();
                self.request_paint();
            }
            // An interactive tool needs the screen: the ask-user picker and
            // the approval prompt use the same hand-off.
            Cue::AskUserStart | Cue::ApprovalPending => self.hand_off_screen(paused),
            Cue::AskUserEnd => {
                self.stop_spinner();
                self.reclaim_screen();
            }
            Cue::ApprovalResolved { line } => {
                self.reclaim_screen();
                self.print_line(&line);
            }
            Cue::BraveKeyMissing { line } => {
                self.stop_spinner();
                self.needs_brave_key = true;
                self.write_region(&format!("{line}\n"));
                self.begin_thinking();
                self.request_paint();
            }
            // Rebuild the pinned context trailer from the live figures so the
            // tokens-used count and running price climb *during* the turn (each
            // tool-loop iteration re-sends a larger context), not only when it
            // ends. Chrome, not conversation: update it in place, no scrollback.
            Cue::Usage {
                context_tokens,
                prompt_tokens_used,
                completion_tokens_used,
            } => self.on_usage(context_tokens, prompt_tokens_used, completion_tokens_used),
            // Chrome like the usage figures: the meter updates in place.
            Cue::Throughput(reading) => {
                self.speed.record(&reading);
                if self.refresh_meters() {
                    self.request_paint();
                }
            }
            // The savings are chrome, not conversation: they ride the spend
            // meter in place — never a line scrolled into the transcript
            // between tool output and the spinner.
            Cue::Compression { savings, .. } => {
                self.update_savings(savings);
                self.request_paint();
            }
            Cue::Compacted { total } => {
                self.update_compactions(total);
                self.request_paint();
            }
            Cue::ToolProgress { call_id, chunk } => self.on_tool_progress(&call_id, &chunk),
            Cue::Image { line, path } => {
                self.stop_spinner();
                self.end_markdown();
                self.write_region(&format!("{line}\n"));
                let placed = crate::graphics::place(
                    std::path::Path::new(&path),
                    crate::graphics::Protocol::detect(),
                    crate::graphics::MAX_COLS.min(self.cols.saturating_sub(4) as usize),
                    crate::graphics::MAX_ROWS,
                );
                if let Some(placed) = placed {
                    self.print_image(&placed);
                }
                self.begin_thinking();
                self.request_paint();
            }
            Cue::Ignore => {}
        }
        // The one paint per (non-token) event: handlers above only mark the
        // pinned area dirty. (Events arrive many-per-poll through the turn
        // future's synchronous callback, so the flush lives here, not in the
        // select loop.)
        if defer_flush {
            self.flush_frame();
        } else {
            self.flush_paint();
        }
    }

    /// Show a tool call while the model writes it. Any other news about the
    /// conversation means it finished or was given up on.
    fn track_writing(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::ToolPending { index, name } => {
                self.writing.retain(|w| w.index != *index);
                self.writing
                    .push(super::card::WritingCall::new(*index, name));
            }
            // Parallel calls can arrive interleaved, so each keeps its own text.
            AgentEvent::ToolDelta { index, name, delta } => {
                let known = self.writing.iter().position(|w| w.index == *index);
                let mut writing = match known {
                    Some(at) => self.writing.remove(at),
                    None => super::card::WritingCall::new(*index, name),
                };
                let plan_write = self.plan_mode
                    && matches!(
                        name.as_str(),
                        harness_tools::WRITE_FILE_TOOL | harness_tools::EDIT_FILE_TOOL
                    );
                if !plan_write && name != harness_tools::PLAN_TOOL {
                    writing.push(delta, self.cols as usize);
                }
                self.writing.push(writing);
            }
            // The next attempt writes the call again from the start, which ends
            // this one as surely as an interrupt would.
            AgentEvent::Retrying { .. } => return self.end_attempt(),
            AgentEvent::Throughput(_) | AgentEvent::Usage { .. } => return,
            _ => {
                if self.writing.is_empty() {
                    return;
                }
                self.writing.clear();
            }
        }
        self.request_paint();
    }

    /// Open the output card when a shell command starts, seal it when the
    /// call ends, and keep the sealed result for Ctrl+O.
    fn track_tool_card(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::ToolStart { call_id, name, .. }
                if name == harness_tools::RUN_SHELL_TOOL =>
            {
                self.tool_card = Some(super::card::ToolCard::new(call_id.clone()));
            }
            AgentEvent::ToolEnd {
                call_id,
                name,
                result,
                ..
            } => {
                if self
                    .tool_card
                    .as_ref()
                    .is_some_and(|card| &card.call_id == call_id)
                {
                    self.tool_card = None;
                }
                if name != harness_tools::ASK_USER_TOOL && name != harness_tools::PLAN_TOOL {
                    super::card::keep_result(super::card::KeptResult {
                        name: name.clone(),
                        result: result.clone(),
                    });
                }
            }
            _ => {}
        }
    }

    /// A chunk of the running command's output: grows the pinned card. The
    /// repaint rides the turn ticker like tokens do.
    fn on_tool_progress(&mut self, call_id: &str, chunk: &str) {
        if let Some(card) = self.tool_card.as_mut() {
            if card.call_id == call_id {
                card.push(chunk);
                self.request_paint();
            }
        }
    }

    fn begin(&mut self, next: NextSpinner) {
        match next {
            NextSpinner::Thinking => self.begin_thinking(),
            NextSpinner::Working { tool, target } => self.begin_working(&tool, target),
        }
    }

    fn on_token(&mut self, t: &str) {
        if let Some(screen) = self.screen.clone() {
            if screen.borrow_mut().writing.say(&self.ui, t) {
                self.begin_streaming();
            }
            self.request_paint();
            return;
        }
        if self.md.is_none() {
            self.stop_spinner();
            // Set the text off from the line above it — unless the row above
            // is already blank (turn start, a notice that ended with one).
            // The stream emits that break itself, ahead of its first real
            // content, so whitespace-only text (a model that sends newlines
            // before a tool call) costs no row at all.
            let lead = self.last_write != LastWrite::Blank;
            self.md = Some(
                MarkdownStream::new(self.ui.clone(), self.region.crlf())
                    .with_leading_break(lead)
                    .with_width(self.cols as usize),
            );
            // Keep a live indicator going *below* the streamed text so a pause
            // mid-response (or a long, not-yet-complete line such as a code block)
            // never looks frozen.
            self.begin_streaming();
        }
        // Newly completed markdown lines land where the spinner sits; the tail
        // is lifted for the write and redrawn on the fresh line below. (The
        // markdown stream owns its writer, so the push happens inside the
        // lift/redraw dance instead of going through `Live::region_write`.)
        self.with_tail_lifted(|live| {
            if let Some(md) = live.md.as_mut() {
                md.push(t);
                if md.emitted() {
                    live.last_write = LastWrite::Text;
                }
            }
        });
        self.request_paint();
    }

    /// Thinking goes into the transcript dimmed behind a rule, a line at a
    /// time, with the spinner still running under it.
    fn on_thinking(&mut self, t: &str) {
        if let Some(screen) = &self.screen {
            screen.borrow_mut().writing.think(t);
            self.request_paint();
            return;
        }
        if self.md.is_some() {
            self.stop_spinner();
            self.end_markdown();
            self.begin_thinking();
        }
        let max = (self.cols as usize).saturating_sub(str_width(THINKING_RULE) + 1);
        for line in self.thinking.push(t, max) {
            self.write_thinking(&line);
        }
        self.request_paint();
    }

    fn flush_thinking(&mut self) {
        if let Some(line) = self.thinking.finish() {
            self.write_thinking(&line);
        }
    }

    fn write_thinking(&mut self, line: &str) {
        let line = self.ui.dim(&format!("{THINKING_RULE}{line}"));
        self.write_region(&format!("{line}\n"));
    }

    /// A mid-turn usage update: rebuild the pinned context trailer from the live
    /// figures so tokens-used and the running price climb in real time. Only
    /// touches the pinned meter (no scrollback), then repaints the bottom area.
    fn on_usage(
        &mut self,
        context_tokens: usize,
        prompt_tokens_used: usize,
        completion_tokens_used: usize,
    ) {
        self.update_meters(context_tokens, prompt_tokens_used, completion_tokens_used);
        self.request_paint();
    }

    // --- spinner -----------------------------------------------------------

    pub(super) fn tick_spinner(&mut self) {
        if self.suspended() {
            return;
        }
        if let Some(sp) = self.spinner.as_mut() {
            sp.tick();
        }
        self.sync_tail();
    }

    /// Push the spinner's current frame to the region tail (and repaint the
    /// composer). The tail is the single owner of the spinner's on-screen
    /// line — nothing else writes raw erase sequences for it. While the
    /// pinned area follows the conversation the region is grown first, so a
    /// freshly started spinner has its rows without scrolling the output.
    pub(super) fn sync_tail(&mut self) {
        if self.owns_screen() {
            self.request_paint();
            return;
        }
        if self.spinner.is_some() {
            if !self.region.has_tail() {
                self.follow_conversation();
                // A fresh tail: decide its footprint from the region it will
                // be drawn in (the carved bottom, or the anchor before the
                // first paint has carved anything).
                let anchor = self.pinned_plan().region_bottom(self.rows);
                self.region.set_padded(self.region_bottom.min(anchor) >= 3);
            }
            // Fitted to the width: a wrapped spinner would take two rows
            // where the tail budgets one.
            let max = self.cols.saturating_sub(1) as usize;
            let line = self.spinner.as_ref().map(|sp| sp.line_fitted(max));
            self.region.set_tail(line);
            self.request_paint();
        }
    }

    // --- writing into the scroll region ------------------------------------

    /// Write text into the scroll region (newlines become `\r\n`), where the
    /// output cursor lives. The region tail (the spinner) is lifted for the
    /// write and redrawn below, so mid-turn announcements (steering, retry
    /// notices) can never land on the spinner's line.
    fn write_region(&mut self, text: &str) {
        if let Some(screen) = &self.screen {
            let lines: Vec<String> = text.trim_end().lines().map(str::to_string).collect();
            if !lines.is_empty() {
                screen.borrow_mut().note(lines);
            }
            return;
        }
        // A line landing right under streamed text gets one blank row first.
        if self.last_write == LastWrite::Text && text != "\n" {
            self.region_write("\n");
        }
        self.region_write(text);
        self.last_write = if text.ends_with("\n\n") || text == "\n" {
            LastWrite::Blank
        } else {
            LastWrite::Line
        };
    }

    /// Draw an inline picture into the region, indented like a tool line, and
    /// leave the cursor under it.
    ///
    /// The picture is painted downward from the cursor without moving it
    /// (`C=1` / `doNotMoveCursor`), and terminals don't clip it at the scroll
    /// region's margin. So its rows are made first. They are counted before
    /// they are fed, so a region following a short conversation grows under
    /// them (pushing the pinned area down) instead of scrolling the
    /// conversation away. Then the cursor climbs back and draws into the
    /// blank rows. Drawn before the rows exist, it spills over the meter and
    /// composer.
    pub(super) fn print_image(&mut self, placed: &crate::graphics::Placed) {
        // The harness's own screen rewrites its rows one by one as it scrolls,
        // and a picture spanning several of them wouldn't survive that.
        if self.owns_screen() {
            return;
        }
        if self.last_write == LastWrite::Text {
            self.region_write("\n");
        }
        let rows = placed.rows.max(1);
        self.with_tail_lifted(|live| {
            let feed = "\r\n".repeat(rows);
            live.advance.note(feed.as_bytes());
            live.follow_conversation();
            let _ = write!(
                live.out,
                "{feed}\x1b[{rows}A\r  {}\x1b[{rows}B\r",
                placed.sequence
            );
        });
        self.last_write = LastWrite::Line;
        self.request_paint();
    }

    /// Print a complete status line into the region, then redraw the composer.
    /// Used for the post-turn context-usage trailer and drain announcements.
    pub(super) fn print_line(&mut self, line: &str) {
        self.write_region(&format!("{line}\n"));
        self.request_paint();
    }
}
