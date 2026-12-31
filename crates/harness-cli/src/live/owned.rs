//! The layout when the harness has its own screen (see [`crate::screen`]):
//! the conversation fills the window above the pinned rows, and both are
//! drawn as one frame.

use std::io::Write;
use std::ops::Range;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use harness_agent::AgentEvent;

use crate::ansi::{SYNC_BEGIN, SYNC_END};
use crate::screen::{pictures, Outcome};
use crate::width::char_width;

use super::composer::expand_pastes;
use super::keys::Mode;
use super::pinned::{PinnedPlan, SectionKind};
use super::terminal::{pop_keys, push_keys};
use super::{KeyAction, Live};

/// Text arrives faster than it can be read. Drawing it this often is smooth
/// to the eye and leaves the rest of the time to the turn.
const FRAME: Duration = Duration::from_millis(33);

const DRAG_TICK: Duration = Duration::from_millis(50);

/// Its ends are places in the draft's text, which lets a copy give back what was
/// typed without the wrapping or the prompt.
pub(super) struct DraftSelection {
    /// The draft it was made on, kept because any edit ends the selection.
    draft: Vec<char>,
    from: Spot,
    to: Spot,
    dragged: bool,
}

/// Where the pointer is in the draft, as the two ends a selection stopping
/// there would take. Over a char they surround it, and past a row's text both
/// sit at the row's end.
#[derive(Clone, Copy, PartialEq)]
struct Spot {
    before: usize,
    after: usize,
}

impl Spot {
    fn on(char: usize) -> Self {
        Self {
            before: char,
            after: char + 1,
        }
    }

    fn at(boundary: usize) -> Self {
        Self {
            before: boundary,
            after: boundary,
        }
    }
}

impl Live {
    pub(super) fn owns_screen(&self) -> bool {
        self.screen.is_some()
    }

    pub(super) fn draft_is_covered(&self) -> bool {
        self.screen
            .as_ref()
            .is_some_and(|s| s.borrow().covers_draft())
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
                    | AgentEvent::ImageAttached { .. }
            )
    }

    pub(super) fn set_screen_turn(&self, running: bool) {
        if let Some(screen) = &self.screen {
            screen.borrow_mut().set_turn(running);
        }
    }

    pub(super) fn sync_screen(&mut self) -> bool {
        let Some(screen) = &self.screen else {
            return false;
        };
        screen.borrow_mut().sync();
        true
    }

    pub(super) fn screen_tick_due(&self) -> Option<Instant> {
        let screen = self.screen.as_ref()?;
        let screen = screen.borrow();
        let wait = if screen.drag_pulls() {
            DRAG_TICK
        } else if screen.needs_ticks() {
            Duration::from_millis(500)
        } else {
            return None;
        };
        Some(Instant::now() + wait)
    }

    pub(super) fn drag_on(&mut self) {
        if let Some(screen) = &self.screen {
            screen.borrow_mut().drag_on();
        }
    }

    pub(super) fn tick_screen(&mut self) -> bool {
        self.drag_on();
        self.screen_tick_due().is_some() && self.sync_screen()
    }

    pub(super) fn stepped_out(&self) -> bool {
        let screen = self.screen.as_ref();
        screen.is_some_and(|s| s.borrow().stepped_out())
    }

    fn step_out(&mut self) {
        let Some(screen) = self.screen.clone() else {
            return;
        };
        let shown = screen.borrow_mut().step_out(self.cols as usize);
        let _ = write!(self.out, "{}{shown}", pop_keys());
        let _ = self.out.flush();
    }

    pub(super) fn step_back(&mut self) {
        let Some(screen) = self.screen.clone() else {
            return;
        };
        let entered = screen.borrow_mut().step_back();
        let _ = write!(self.out, "{entered}{}", push_keys());
        self.render_forcing_region();
    }

    /// Until the agent stores the prompt, this is all there is to show of it.
    pub(super) fn show_asked(&mut self, text: &str) {
        if let Some(screen) = &self.screen {
            let text = text.trim();
            screen.borrow_mut().writing.asked = (!text.is_empty()).then(|| text.to_string());
        }
    }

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
        if self.scroll_completion(mouse) {
            self.request_paint();
            self.flush_paint();
            return;
        }
        let outcome = match self.draft_mouse(mouse) {
            Some(outcome) => {
                screen.borrow_mut().unselect();
                outcome
            }
            None => screen.borrow_mut().mouse(mouse),
        };
        self.settle(outcome);
        self.flush_paint();
    }

    /// `None` leaves the event to the conversation.
    fn draft_mouse(&mut self, mouse: MouseEvent) -> Option<Outcome> {
        let at = (mouse.row as usize, mouse.column as usize);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.draft_selection = None;
                let spot = self.draft_spot(at, false)?;
                self.draft_selection = Some(DraftSelection {
                    draft: self.composer.chars().to_vec(),
                    from: spot,
                    to: spot,
                    dragged: false,
                });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let to = self.draft_selection.as_ref()?.to;
                let to = self.draft_spot(at, true).unwrap_or(to);
                let selection = self.draft_selection.as_mut()?;
                selection.dragged |= to != selection.from;
                selection.to = to;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let selection = self.draft_selection.as_ref()?;
                if !selection.dragged {
                    let clicked = selection.from.before;
                    self.draft_selection = None;
                    if let Err(e) = self.composer.open_paste_at(clicked) {
                        let notice = format!("  the paste can't be opened: {e}");
                        self.notice = Some(self.ui.red(&notice));
                        self.request_paint();
                        return Some(Outcome::Ignored);
                    }
                }
            }
            _ => return None,
        }
        Some(Outcome::Handled)
    }

    /// Off the draft, `clamp` takes its nearer end, as a drag past it should.
    fn draft_spot(&self, (row, column): (usize, usize), clamp: bool) -> Option<Spot> {
        let cols = self.cols as usize;
        if self
            .screen
            .as_ref()
            .is_some_and(|s| s.borrow().bar(cols).is_some())
        {
            return None;
        }
        let draft = self.draft_rows();
        let top = self.draft_top();
        let Some(line) = row.checked_sub(top).and_then(|n| draft.rows.get(n)) else {
            let (first, last) = (draft.rows.first()?, draft.rows.last()?);
            return clamp.then(|| match row < top {
                true => Spot::at(first.start),
                false => Spot::at(last.start + last.chars.len()),
            });
        };
        let mut right = draft.indent();
        if column < right {
            return Some(Spot::at(line.start));
        }
        for (i, ch) in line.chars.iter().enumerate() {
            right += char_width(*ch);
            if column < right {
                return Some(Spot::on(line.start + i));
            }
        }
        Some(Spot::at(line.start + line.chars.len()))
    }

    pub(super) fn draft_span(&self) -> Option<Range<usize>> {
        let selection = self.draft_selection.as_ref().filter(|s| s.dragged)?;
        if selection.draft != self.composer.chars() {
            return None;
        }
        let start = selection.from.before.min(selection.to.before);
        let end = selection.from.after.max(selection.to.after);
        Some(start..end.min(selection.draft.len()))
    }

    /// `None` leaves the key to the composer.
    pub(super) fn screen_key(&mut self, key: KeyEvent) -> Option<KeyAction> {
        let screen = self.screen.clone()?;
        if self.stepped_out() {
            self.step_back();
            return Some(KeyAction::Redraw);
        }
        let span = self.draft_span();
        self.draft_selection = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('t') {
            self.step_out();
            return Some(KeyAction::None);
        }
        if let Some(span) = span.filter(|_| ctrl && key.code == KeyCode::Char('c')) {
            let typed: String = self.composer.chars()[span].iter().collect();
            return self.settle(Outcome::Copied(expand_pastes(&typed)));
        }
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
            Outcome::OpenUrl(url) => {
                self.notice = match crate::preview::open_in_browser(&url) {
                    Ok(()) => None,
                    Err(e) => Some(self.ui.red(&format!("  Could not open browser: {e}"))),
                };
            }
            Outcome::Copied(text) => {
                if let Some(screen) = &self.screen {
                    screen.borrow_mut().copy(&text);
                }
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

    /// A frame skipped here isn't lost, since the ticker draws what this leaves.
    pub(super) fn flush_frame(&mut self) {
        if self.owns_screen() && self.drawn_at.is_none_or(|at| at.elapsed() >= FRAME) {
            self.flush_paint();
        }
    }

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
        let mut rewritten = everything;
        for (n, row) in frame.iter().enumerate() {
            if self.drawn.get(n) != Some(row) {
                rewritten |= pictures::is_part(row);
                let row = pictures::without_mark(row);
                buf.push_str(&format!("\x1b[{};1H\x1b[0m{row}\x1b[0m\x1b[K", n + 1));
            }
        }
        buf.push_str(&screen.borrow_mut().pictures.draw(&frame, rewritten));
        self.drawn = frame;
        self.drawn_at = Some(Instant::now());
        self.region_bottom = bottom;
        buf.push_str(&format!("\x1b[{next_row};1H"));
        let _ = write!(self.out, "{SYNC_BEGIN}{buf}{SYNC_END}");
        let _ = self.out.flush();
    }
}
