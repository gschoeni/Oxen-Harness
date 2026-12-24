//! The layout when the harness has its own screen (see [`crate::screen`]):
//! the conversation fills the window above the pinned rows, and both are
//! drawn as one frame.

use std::io::Write;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use harness_agent::AgentEvent;

use crate::ansi::{SYNC_BEGIN, SYNC_END};
use crate::screen::Outcome;

use super::keys::Mode;
use super::pinned::{PinnedPlan, SectionKind};
use super::{KeyAction, Live};

/// Text arrives faster than it can be read. Drawing it this often is smooth
/// to the eye and leaves the rest of the time to the turn.
const FRAME: Duration = Duration::from_millis(33);

impl Live {
    pub(super) fn owns_screen(&self) -> bool {
        self.screen.is_some()
    }

    /// Whether an event says something the stored conversation won't.
    pub(super) fn is_news(&self, event: &AgentEvent) -> bool {
        !self.owns_screen()
            || !matches!(
                event,
                AgentEvent::ToolStart { .. }
                    | AgentEvent::ToolEnd { .. }
                    | AgentEvent::ToolPending { .. }
                    | AgentEvent::Interjected { .. }
            )
    }

    /// Catch up with the store. Returns whether there is a screen to do it for.
    pub(super) fn sync_screen(&mut self) -> bool {
        let Some(screen) = &self.screen else {
            return false;
        };
        screen.borrow_mut().sync();
        true
    }

    /// When the idle prompt should look for news from agents.
    pub(super) fn screen_tick_due(&self) -> Option<Instant> {
        let screen = self.screen.as_ref()?;
        let due = screen.borrow().needs_ticks();
        due.then(|| Instant::now() + Duration::from_millis(500))
    }

    pub(super) fn tick_screen(&mut self) -> bool {
        self.screen_tick_due().is_some() && self.sync_screen()
    }

    /// Show what was just sent until the agent has stored it.
    pub(super) fn show_asked(&mut self, text: &str) {
        if let Some(screen) = &self.screen {
            let text = text.trim();
            screen.borrow_mut().writing.asked = (!text.is_empty()).then(|| text.to_string());
        }
    }

    /// Keep a reply that was cut off before it could be stored.
    pub(super) fn keep_unstored(&mut self) {
        let Some(screen) = &self.screen else { return };
        let mut screen = screen.borrow_mut();
        screen.sync();
        if let Some(text) = screen.writing.take_unstored() {
            let lines = text.lines().map(|l| format!("  {}", self.ui.cream(l)));
            let lines = lines.collect();
            screen.note(lines);
        }
    }

    pub(super) fn screen_mouse(&mut self, mouse: MouseEvent) {
        let Some(screen) = self.screen.clone() else {
            return;
        };
        let outcome = screen.borrow_mut().mouse(mouse);
        self.settle(outcome);
        self.flush_paint();
    }

    /// Offer a key to the conversation. `None` leaves it to the composer.
    pub(super) fn screen_key(&mut self, key: KeyEvent) -> Option<KeyAction> {
        let screen = self.screen.clone()?;
        // Tab completes while there is something to complete, and the arrows
        // and Esc belong to whatever list is open above the composer.
        let busy = !self.composer.is_empty() || self.mode() != Mode::Compose;
        if self.mode() == Mode::Edit && key.code != KeyCode::PageUp && key.code != KeyCode::PageDown
        {
            return None;
        }
        let outcome = screen.borrow_mut().key(key, busy);
        self.settle(outcome)
    }

    fn settle(&mut self, outcome: Outcome) -> Option<KeyAction> {
        match outcome {
            Outcome::Ignored => return None,
            Outcome::Handled => self.notice = None,
            Outcome::Copied(text) => {
                crate::screen::copy(&text);
                let lines = text.lines().count();
                let amount = match lines {
                    0 | 1 => format!("{} characters", text.chars().count()),
                    n => format!("{n} lines"),
                };
                self.notice = Some(self.ui.dim(&format!("  copied {amount}")));
            }
        }
        self.request_paint();
        Some(KeyAction::Redraw)
    }

    /// Draw now if the last frame was long enough ago. The ticker picks up
    /// whatever this leaves.
    pub(super) fn flush_frame(&mut self) {
        if self.owns_screen() && self.drawn_at.is_none_or(|at| at.elapsed() >= FRAME) {
            self.flush_paint();
        }
    }

    /// Rows under the text being written, like a running command or the spinner.
    fn activity(&self) -> Vec<String> {
        let mut rows = Vec::new();
        let card = self.tool_card_lines();
        if !card.is_empty() {
            rows.push(String::new());
            rows.extend(card);
        }
        if let Some(spinner) = &self.spinner {
            rows.push(String::new());
            rows.push(spinner.line_fitted(self.cols.saturating_sub(1) as usize));
        }
        rows
    }

    /// Draw the frame, rewriting only the rows that changed.
    pub(super) fn paint_screen(&mut self, plan: &PinnedPlan, everything: bool) {
        let Some(screen) = self.screen.clone() else {
            return;
        };
        let bottom = plan.region_bottom(self.rows);
        let activity = self.activity();
        let window = screen
            .borrow_mut()
            .frame(self.cols as usize, bottom as usize, activity);
        // Where something else would print if it were handed the terminal.
        let filled = window.iter().rposition(|r| !r.trim().is_empty());
        let next_row = filled.map_or(1, |n| n + 2);
        let mut frame = window;
        for section in &plan.sections {
            // The rule counts what is out of view, which is known only now.
            if section.kind == SectionKind::Divider {
                let rule = screen.borrow().rule(self.cols as usize, frame.len());
                frame.extend(section.lines.iter().map(|_| rule.clone()));
            } else {
                frame.extend(section.lines.iter().cloned());
            }
        }
        frame.resize(self.rows as usize, String::new());

        let mut buf = String::new();
        if everything {
            self.drawn.clear();
            buf.push_str("\x1b[r\x1b[0m");
        }
        for (n, row) in frame.iter().enumerate() {
            if self.drawn.get(n) != Some(row) {
                buf.push_str(&format!("\x1b[{};1H\x1b[0m{row}\x1b[0m\x1b[K", n + 1));
            }
        }
        self.drawn = frame;
        self.drawn_at = Some(Instant::now());
        self.region_bottom = bottom;
        buf.push_str(&format!("\x1b[{next_row};1H"));
        let _ = write!(self.out, "{SYNC_BEGIN}{buf}{SYNC_END}");
        let _ = self.out.flush();
    }
}
