//! The live, bottom-pinned input box for the interactive REPL.
//!
//! On an interactive terminal this replaces `rustyline`: the input is a
//! frameless prompt area pinned to the bottom (no border characters, so
//! terminal selections copy clean), with the themed prompt, **multi-line**
//! editing (Alt/Shift+Enter or Ctrl-J adds a line), **history** recall (Up/Down past
//! the first or last row), and the stacked [`MessageQueue`] above it. The same box is used
//! whether idle ([`read_idle`]) or mid-turn ([`run_prompt`]) — while the agent
//! streams you can keep typing, and Enter stacks a follow-up onto the queue that
//! drains when the turn finishes.
//!
//! How it stays out of the output's way: we put the terminal in raw mode, pin the
//! box to the bottom rows, keep a blank spacer + a faint divider just above it
//! (so output never butts against the input — see [`DIVIDER_ROWS`]; the output
//! cursor's own blank row is the spacer, see [`SPACER_ROWS`]),
//! and set a DECSTBM scroll region over the rows *above* that. All turn output
//! (streamed Markdown, tool lines, the spinner) is written into that region —
//! where it scrolls naturally — through a small adapter that turns `\n` into
//! `\r\n` (mandatory in raw mode). The box is repainted after every output event
//! and keystroke, bracketed by save/restore-cursor so the output is never
//! disturbed; the box grows/shrinks with the lines typed, re-carving the region.
//!
//! Entered only for an interactive TTY (the caller gates on it and on
//! `OXEN_HARNESS_CLASSIC_INPUT`). Everything here is best-effort and always
//! restored on drop.
//!
//! The module is split by concern, leaving this file with the [`Live`] state,
//! its key handling, and the resize / interactive-tool hand-off:
//!
//! - [`turn`] — turn orchestration: own the terminal, race the agent's future
//!   against the input stream, drain the queue ([`run_prompt`], [`read_idle`]).
//! - [`events`] — render the agent's streamed events (tokens, tool lines,
//!   retries, compaction) into the scroll region, plus the spinner.
//! - [`paint`] — paint the pinned bottom area: queue table, meters, divider,
//!   and the frameless composer box.
//! - [`completion`] — slash-command + argument completion (the model picker).
//! - [`composer`] — the pure line editor and recallable history.
//! - [`keys`] — keystroke classification (key → intent) and the shared line-edit op.
//! - [`layout`] — queue focus navigation and overflow-window planning.
//! - [`text`] — line rendering (windowing, word-wrap, the themed prompt).
//! - [`terminal`] — the raw-mode RAII guard and the input-forwarding thread.
//! - [`region`] — region writes with the tracked spinner tail.
//! - [`advance`] — the row estimate that lets the pinned area follow the
//!   conversation after a picker left a void under it.
//!
//! [`MessageQueue`]: crate::queue::MessageQueue

mod advance;
mod card;
mod completion;
mod composer;
mod dispatch;
mod events;
mod keys;
mod layout;
mod lease;
mod owned;
mod paint;
mod pinned;
mod region;
mod sink;
mod task_board;
mod terminal;
mod text;
mod thinking;
mod turn;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod vt_tests;

pub(crate) use card::{forget_results, summarize_result};
pub(crate) use composer::LineInput;
pub(crate) use turn::{echo_submission, read_idle, run_prompt, tool_target, Idle};

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossterm::event::{KeyEvent, KeyEventKind};

use crate::fleet_ui::FleetHub;
use crate::markdown::MarkdownStream;
use crate::render::truncate;
use crate::theme::{LiveSpinner, Ui};

use advance::Advance;
use completion::CompletionItem;
use composer::{Composer, History};
use keys::{apply_buf, classify_key, KeyAction, KeyIntent, Mode};
use layout::Focus;
use lease::ScreenSuspension;
use region::RegionWriter;
use sink::Sink;
use terminal::{region_bottom, title_sequence, CrlfWriter, TitleState, BELL};

/// Blank rows kept between the agent's scrolling output and the pinned input
/// area. Zero: every region write ends in a newline, so the output cursor's
/// own row is always a blank line directly above the pinned area — that row
/// is the breathing room. A spacer on top of it showed as two empty rows
/// under every reply. (During a turn the spinner rides below that row with
/// a blank row of its own under it — see [`region`].)
const SPACER_ROWS: usize = 0;

/// The pinned area following the conversation instead of sitting on the
/// terminal's bottom rows.
///
/// Rows the conversation scrolled off the top are gone for good — the
/// terminal can't scroll them back — so whenever something that made room
/// for itself disappears, re-anchoring the pinned area at the bottom would
/// leave a void of blank rows between the last line of output and the
/// meters. Two things do that: a picker (approval, ask-user), whose tall
/// card draws in cooked mode below the conversation and is erased once
/// answered; and the spinner itself, which breathes two rows under the
/// output while a turn runs and vanishes when it ends. Instead the region is
/// carved right under the output (its row comes from a cursor-position
/// probe, at reclaim or when a layout starts), and it grows a row for every
/// row the output advances (see [`advance`]) until it reaches the anchor at
/// the bottom, where the layout is back to normal and this is dropped.
///
/// `bottom` only ever grows: the spinner needs two rows under the cursor
/// row while a turn runs and none between turns, and shrinking the region
/// back on every tool call would make the pinned area jitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Follow {
    /// Where the output cursor is (1-based row): the probed row plus every
    /// row written since.
    row: u16,
    /// The region bottom carved so far while following.
    bottom: u16,
}

/// Whether a conversation is under way — set by the first turn. From then
/// on every layout starts by probing the cursor and following the
/// conversation (see [`Follow`]); before it, the idle landing keeps the
/// composer on the bottom rows under the banner.
static CONVERSATION_STARTED: AtomicBool = AtomicBool::new(false);

/// Rows for the faint divider rule drawn just above the input area (matching the
/// idle prompt's separator).
const DIVIDER_ROWS: usize = 1;
/// The most rows the rendering-generations block takes (header + jobs).
pub(super) const MEDIA_BLOCK_ROWS: usize = 10;

/// Most input lines shown inside the box at once; beyond this it windows around
/// the caret so a long paste can't push the conversation off-screen.
const MAX_INPUT_ROWS: usize = 8;

/// Display previews are capped to this many characters when snapshotting the
/// queue, then windowed to the terminal width at paint time.
const PREVIEW_CAP: usize = 256;

/// How long after the last inserted character a key-event-burst file drop is
/// considered settled — the deferred media-path check runs then. Burst chars
/// arrive back-to-back (they're already buffered), so anything past this gap
/// is the user typing, not a drop mid-delivery.
const MEDIA_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

/// The braille spinner shown on the meter line (and in the terminal title)
/// while a turn runs — one frame per [`SPIN_MS`].
const BRAILLE: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// How long each [`BRAILLE`] frame is held.
const SPIN_MS: u128 = 110;

/// The braille frame for an elapsed duration — a pure function of the clock, so
/// the spinner animates without any per-tick state to keep in sync.
fn braille_frame(elapsed: std::time::Duration) -> char {
    BRAILLE[(elapsed.as_millis() / SPIN_MS) as usize % BRAILLE.len()]
}

/// All mutable state shared between the turn callback and the event loop: the
/// streamed-output renderer, the spinner, the composer, and the navigable queue
/// list.
///
/// The [`MessageQueue`](crate::queue::MessageQueue) itself stays owned by the
/// event loop (the single source of truth); `previews` is only a render
/// snapshot of it, refreshed on every change so the streaming callback can
/// repaint the list without borrowing the queue. Inline editing always reloads
/// the full item text from the queue, so the truncated previews are never
/// edited.
struct Live {
    ui: Ui,
    cols: u16,
    rows: u16,
    out: Sink,
    /// Region writes with the tracked tail line (the spinner) — see [`region`].
    region: RegionWriter,
    /// Rows the output cursor has advanced, fed by every region writer.
    advance: Advance,
    /// `Some` while the pinned area follows the conversation (see [`Follow`]).
    follow: Option<Follow>,
    /// Set while [`Live::with_tail_lifted`] holds a synchronized-output frame
    /// open, so a paint it triggers doesn't open a nested one (the inner
    /// frame's end would present the half-finished outer one).
    in_frame: bool,
    md: Option<MarkdownStream<CrlfWriter>>,
    /// The line of thinking still coming in, which isn't on screen yet.
    thinking: thinking::ThinkingLines,
    /// The spinner's animation state; its on-screen line is the region tail,
    /// pushed via [`Live::sync_tail`].
    spinner: Option<LiveSpinner>,
    /// `Some` while an interactive tool (the picker) owns the screen: input
    /// forwarding is paused and drawing stops. One owned value — the flags it
    /// bundles can't desync, and its Drop restores the terminal if the turn
    /// dies mid-hand-off. See [`lease`].
    suspension: Option<ScreenSuspension>,
    /// The bottom composer's edit buffer.
    composer: Composer,
    /// Recallable input history (Up/Down past the first or last row walk it).
    history: History,
    /// Where keyboard focus currently sits.
    focus: Focus,
    /// `Some` while inline-editing the focused item (loaded with its full text).
    edit: Option<Composer>,
    /// One-line, width-capped previews of the queued messages (a render cache).
    previews: Vec<String>,
    /// The last row carved for scrolling output; tracked so we only re-issue the
    /// DECSTBM region when the reserved bottom height actually changes.
    region_bottom: u16,
    /// The pending repaint level — handlers request, the loops flush (see
    /// [`paint::Repaint`]).
    repaint: paint::Repaint,
    /// Set when a `web_search` call failed for a missing Brave API key, so the
    /// caller can prompt for one once the composer hands back to cooked mode.
    needs_brave_key: bool,
    /// The context-usage trailer (`🧭 context …` + `📊 … used`), pinned just
    /// above the divider rather than printed into the scrollback — so it always
    /// sits right above the input area with the blank spacer separating it from
    /// the last message. Two lines: the context-window fill, then the session's
    /// cumulative token/cost totals. Empty when there's nothing to show.
    status_lines: Vec<String>,
    /// What [`Live::status_lines`] is built from, so the pinned meter can be
    /// rebuilt without the agent: mid-turn `Usage` events update the fill and
    /// the root's counters, and lane spend landing in the ledger re-prices
    /// the total. `None` until a turn (or the idle prompt) arms the meters.
    meters: Option<crate::turn::MeterFacts>,
    /// Lines pinned beneath the meters that aren't the meters' own (the
    /// background-task readout), kept across meter refreshes.
    status_extra: Vec<String>,
    /// The meters' own lines as last built, so an animation frame of
    /// `status_extra` re-joins them without re-pricing the session.
    meter_lines: Vec<String>,
    /// The `⚡ tok/s` readout's state; outlives a turn's meter snapshot.
    speed: crate::speed::SpeedGauge,
    /// The fleet hub's spend epoch as of the last meter refresh; a lane's
    /// call landing bumps the hub's, and the next fleet tick re-prices the
    /// meter.
    spend_epoch: u64,
    /// Slash-command / argument completion for the current composer text,
    /// shown as a picker above the box. Refreshed on every compose edit;
    /// `None` when there's nothing to suggest. One value bundles the
    /// candidates with the highlight/cycle flags so they can't drift apart
    /// (see [`completion::CompletionState`]).
    completion: Option<completion::CompletionState>,
    /// Lazily-loaded model candidates (cloud catalog + installed local) for
    /// `/model` argument completion, cached so we don't rescan on every keystroke.
    model_items: Option<Vec<CompletionItem>>,
    /// Saved names and stage previews, shared by /model and /combo.
    combo_items: Option<Vec<crate::picker::Choice>>,
    /// Whether the last completion pass was a `/model <arg>` picker; leaving
    /// it drops `model_items` so the next one reads fresh rows.
    was_picking_models: bool,
    /// The shared fleet hub: while a `spawn_agents` fleet runs mid-turn, its
    /// lanes paint as a pinned block above the meters, and ↑/↓ (empty
    /// composer) or alt+digits switch which lane's output is being watched.
    fleet: Arc<FleetHub>,
    /// Advances the fleet block's spinner glyphs on the turn ticker.
    fleet_frame: usize,
    composer_target: String,
    /// Whether the last tick found a fleet on the hub: the tick after the
    /// last fleet leaves repaints once more, so the pinned block clears.
    fleet_shown: bool,
    /// Advances the rendering-generations block's spinner.
    media_frame: usize,
    /// Whether the last tick found generations in flight — same clearing
    /// rule as `fleet_shown`.
    media_shown: bool,
    /// When a deferred media-path check is due (see
    /// [`Live::tick_media_check`]): set on every non-delimiter insert so a
    /// key-event-burst drop only collapses to a chip once input settles —
    /// collapsing per keystroke would chip a strict prefix of the dropped path
    /// (e.g. `photo.png` inside `photo.png\ copy.png`) and attach the wrong
    /// file.
    media_check: Option<std::time::Instant>,
    /// When the running turn started, or `None` at idle. Drives the meter
    /// line's braille spinner + whole-second timer (see
    /// `Live::meter_lines` in `paint.rs`) and the `🐂 ⠋ …` terminal title.
    turn_started: Option<std::time::Instant>,
    /// The last terminal title written, so the ~110ms ticker only emits an OSC
    /// sequence when the title actually changes (once a second, not nine times).
    title: Option<String>,
    /// The running command whose output streams into the pinned card (see
    /// [`card`]); `None` between commands.
    tool_card: Option<card::ToolCard>,
    /// The calls the model is writing, the one it wrote to last at the end,
    /// which is the one on screen.
    writing: Vec<card::WritingCall>,
    /// Plan contents can arrive before the filename in a streamed write.
    plan_mode: bool,
    /// What the region's last write was, so the renderer can keep exactly one
    /// blank row between a run of streamed text and the tool/notice lines
    /// around it (see [`events::LastWrite`]).
    last_write: events::LastWrite,
    /// A one-line acknowledgement pinned under the composer — the staged
    /// Ctrl-C's "again leaves · d labels" options. Cleared on any other key so
    /// it never lingers past the moment it applies to.
    notice: Option<String>,
    screen: Option<Rc<RefCell<crate::screen::Screen>>>,
    drawn: Vec<String>,
    drawn_at: Option<std::time::Instant>,
    draft_selection: Option<owned::DraftSelection>,
}

impl Live {
    /// A layout on the real terminal. Once a conversation is under way (see
    /// [`CONVERSATION_STARTED`]) the cursor is probed now — before the input
    /// thread starts reading — so the pinned area starts right under the
    /// output instead of re-opening a void under it.
    fn new(ui: Ui, cols: u16, rows: u16) -> Self {
        let mut live = Self::with_sink(ui, cols, rows, Sink::stdout());
        if let Some(screen) = crate::screen::current() {
            live.use_screen(screen);
            return live;
        }
        if CONVERSATION_STARTED.load(Ordering::Relaxed) {
            if let Some(row) = live.out.probe_cursor_row() {
                live.follow_from(row);
            }
        }
        live
    }

    /// The scroll region stays silent from here on. Anything written into it
    /// would land on top of the frame.
    fn use_screen(&mut self, screen: Rc<RefCell<crate::screen::Screen>>) {
        screen.borrow_mut().set_ui(&self.ui);
        self.region.set_muted(true);
        self.screen = Some(screen);
    }

    /// Mark the conversation as begun: every layout from here on follows it
    /// (the landing before the first prompt stays anchored under the banner).
    pub(super) fn conversation_started() {
        CONVERSATION_STARTED.store(true, Ordering::Relaxed);
    }

    fn with_sink(ui: Ui, cols: u16, rows: u16, out: Sink) -> Self {
        let advance = Advance::new(cols);
        let fleet = FleetHub::global();
        let composer_target = fleet.lock().composer_target();
        let mut composer = Composer::new();
        composer.set_text(&fleet.draft(&composer_target));
        Self {
            ui,
            cols,
            rows,
            region: RegionWriter::new(out.clone(), advance.clone()),
            advance,
            follow: None,
            in_frame: false,
            out,
            md: None,
            thinking: thinking::ThinkingLines::default(),
            spinner: None,
            suspension: None,
            composer,
            history: History::default(),
            focus: Focus::Composer,
            edit: None,
            previews: Vec::new(),
            region_bottom: region_bottom(rows),
            repaint: paint::Repaint::default(),
            needs_brave_key: false,
            status_lines: Vec::new(),
            meters: None,
            status_extra: Vec::new(),
            meter_lines: Vec::new(),
            speed: crate::speed::SpeedGauge::default(),
            spend_epoch: fleet.spend_epoch(),
            completion: None,
            model_items: None,
            combo_items: None,
            was_picking_models: false,
            composer_target,
            fleet,
            fleet_frame: 0,
            fleet_shown: false,
            media_frame: 0,
            media_shown: false,
            media_check: None,
            turn_started: None,
            title: None,
            tool_card: None,
            writing: Vec::new(),
            plan_mode: false,
            last_write: events::LastWrite::Blank,
            notice: None,
            screen: None,
            drawn: Vec::new(),
            drawn_at: None,
            draft_selection: None,
        }
    }

    /// Start following the conversation from `row`, the output cursor's
    /// current row. The region bottom is settled by the next paint or
    /// [`Live::follow_conversation`].
    pub(super) fn follow_from(&mut self, row: u16) {
        let _ = self.advance.take_rows();
        self.follow = Some(Follow { row, bottom: row });
    }

    /// Back to the anchored layout (pinned area on the bottom rows).
    pub(super) fn unfollow(&mut self) {
        self.follow = None;
    }

    /// Write content into the scroll region (newlines become `\r\n`) where
    /// the output cursor lives: the tail (the spinner) is lifted first, the
    /// region grown if the pinned area is following the conversation, and
    /// the tail redrawn below — one synchronized frame (mode 2026), so the
    /// spinner never visibly blinks out between its lift and its redraw.
    pub(super) fn region_write(&mut self, text: &str) {
        self.with_tail_lifted(|live| live.region.write_content(text));
    }

    /// Run `write` with the tail out of the way, then settle the layout under
    /// what it wrote and put the tail back — the one place the lift → write →
    /// grow → redraw order lives.
    pub(super) fn with_tail_lifted(&mut self, write: impl FnOnce(&mut Self)) {
        if self.owns_screen() {
            return;
        }
        let synced = !self.suspended() && self.region.has_tail() && !self.in_frame;
        if synced {
            let _ = write!(self.out, "{}", crate::ansi::SYNC_BEGIN);
            self.in_frame = true;
        }
        self.region.lift_tail();
        write(self);
        self.follow_conversation();
        self.region.redraw_tail();
        if synced {
            let _ = write!(self.out, "{}", crate::ansi::SYNC_END);
            self.in_frame = false;
        }
        let _ = self.out.flush();
    }

    /// Pin (or clear) the one-line notice under the composer, repainting only
    /// when it actually changed.
    fn set_notice(&mut self, notice: Option<String>) {
        if self.notice != notice {
            self.notice = notice;
            self.request_paint();
        }
    }

    // --- terminal title + bell ---------------------------------------------

    /// Write the terminal title (OSC 0) for `state`, unless the terminal can't
    /// take it (not a TTY, `NO_COLOR`, `TERM=dumb`) or it already says this.
    /// The title is how a backgrounded session announces itself in the tab
    /// bar: `🐂 > repo` idle, `🐂 ⠋ repo` working, `🐂 ! repo` waiting on you.
    pub(super) fn set_title(&mut self, state: TitleState) {
        if !self.ui.decorates() {
            return;
        }
        let text = terminal::window_title(state, &terminal::workspace_name());
        if self.title.as_deref() == Some(text.as_str()) {
            return;
        }
        let _ = write!(self.out, "{}", title_sequence(&text));
        let _ = self.out.flush();
        self.title = Some(text);
    }

    /// Re-title for the turn's current phase: working (with the live spinner
    /// glyph) while a turn runs, idle otherwise. Cheap to call on the ticker.
    pub(super) fn refresh_title(&mut self) {
        match self.turn_started {
            Some(started) => self.set_title(TitleState::Working(braille_frame(started.elapsed()))),
            None => self.set_title(TitleState::Idle),
        }
    }

    /// Ring the terminal bell — for a turn that just finished, or a prompt that
    /// just started waiting on the user. Never for an interrupted turn: the
    /// user is already looking at the screen they just interrupted.
    pub(super) fn bell(&mut self) {
        if !self.ui.decorates() {
            return;
        }
        let _ = write!(self.out, "{BELL}");
        let _ = self.out.flush();
    }

    // --- turn clock ---------------------------------------------------------

    /// Start the meter line's elapsed clock (and the working title).
    pub(super) fn begin_elapsed(&mut self) {
        self.turn_started = Some(std::time::Instant::now());
        self.set_screen_turn(true);
        self.refresh_title();
    }

    /// Stop the clock — the meter line drops its spinner/timer and the title
    /// goes back to idle.
    pub(super) fn end_elapsed(&mut self) {
        self.turn_started = None;
        self.set_screen_turn(false);
        self.refresh_title();
    }

    /// The fleet block for the pinned area (empty when no fleet is running).
    /// The pinned rows of the running command's output card.
    fn tool_card_lines(&self) -> Vec<String> {
        let cols = self.cols as usize;
        match (&self.tool_card, self.writing.last()) {
            (Some(card), _) => card.lines(&self.ui, cols),
            (None, Some(writing)) => writing.lines(&self.ui, cols),
            (None, None) => Vec::new(),
        }
    }

    /// Ctrl+O: print the newest sealed tool result in full into the
    /// conversation, under the summary line that stood in for it.
    pub(super) fn expand_last_result(&mut self) {
        let block = card::newest_block(&self.ui, self.cols as usize)
            .unwrap_or_else(|| vec![format!("  {}", self.ui.dim("nothing to expand yet"))]);
        self.region_write(&format!("{}\n", block.join("\n")));
        self.request_paint();
    }

    fn fleet_lines(&self) -> Vec<String> {
        let board = self.fleet.lock();
        match board.primary() {
            Some(state) => crate::fleet_ui::pinned_lines(
                &self.ui,
                state,
                self.cols as usize,
                self.rows as usize,
                self.fleet_frame,
            ),
            None => Vec::new(),
        }
    }

    /// Advance the fleet block's animation and report whether the pinned area
    /// needs a repaint this tick — only while a lane is actually running (its
    /// spinner/clock is moving). A fleet whose lanes have all settled leaves
    /// the block static, so the composer stops rewriting it 9×/second for a
    /// picture that no longer changes; a fresh lane event repaints on its own.
    pub(super) fn tick_fleet(&mut self) -> bool {
        let target_changed = self.sync_fleet_target();
        // A lane's call landed in the ledger since the meter was last built:
        // re-price it, so the running total counts the whole tree as it
        // spends — not only when the root's own next call reports usage.
        let repriced = self.fleet.spend_epoch() != self.spend_epoch && self.refresh_meters();
        let (present, animating) = {
            let board = self.fleet.lock();
            let primary = board.primary();
            (
                primary.is_some(),
                primary.is_some_and(|s| s.has_running_lane()),
            )
        };
        let changed = std::mem::replace(&mut self.fleet_shown, present) != present;
        if animating {
            self.fleet_frame = self.fleet_frame.wrapping_add(1);
        }
        // A fleet that finished while the composer owned the terminal left
        // its wrap-up line on the hub; print it where the block was.
        let notices = self.fleet.take_notices();
        let announced = !notices.is_empty();
        for line in notices {
            self.print_line(&line);
        }
        animating || changed || announced || target_changed || repriced
    }

    /// Arm the pinned meters with a fresh snapshot and paint it.
    pub(super) fn set_meters(&mut self, facts: crate::turn::MeterFacts) {
        self.meters = Some(facts);
        self.refresh_meters();
    }

    /// Pin the background-task readout under the meters; reports whether the
    /// pinned lines changed (so an unchanged frame skips the repaint).
    pub(super) fn set_task_lines(&mut self, lines: Vec<String>) -> bool {
        if lines == self.status_extra {
            return false;
        }
        self.status_extra = lines;
        self.compose_status()
    }

    /// Join the cached meter lines and the extras into the pinned trailer;
    /// reports whether it changed. Nothing pins until the meters are armed.
    fn compose_status(&mut self) -> bool {
        if self.meters.is_none() {
            return false;
        }
        let mut lines = self.meter_lines.clone();
        // A blank row sets the task readout apart from the meters. It belongs
        // to the readout, so it comes and goes with it and never strands an
        // empty row under the meters when nothing is running.
        if !self.status_extra.is_empty() {
            lines.push(String::new());
            lines.extend(self.status_extra.iter().cloned());
        }
        if lines == self.status_lines {
            return false;
        }
        self.status_lines = lines;
        true
    }

    /// Rebuild [`Live::status_lines`] from the armed meters, and report
    /// whether the lines actually changed (a lane's budget update before its
    /// call lands re-reads an unchanged ledger).
    fn refresh_meters(&mut self) -> bool {
        self.spend_epoch = self.fleet.spend_epoch();
        let Some(facts) = &self.meters else {
            return false;
        };
        self.meter_lines = facts.lines_with(&self.ui, &self.speed);
        self.compose_status()
    }

    /// A mid-turn usage update: move the armed meters to the live figures
    /// and rebuild the pinned trailer so the fill, tokens-used and running
    /// price climb in real time.
    pub(super) fn update_meters(
        &mut self,
        context_tokens: usize,
        prompt_tokens: usize,
        completion_tokens: usize,
    ) {
        if let Some(facts) = self.meters.as_mut() {
            facts.context_tokens = context_tokens;
            facts.prompt_tokens = prompt_tokens;
            facts.completion_tokens = completion_tokens;
        }
        self.refresh_meters();
    }

    /// A compression event: carry the running savings onto the spend line.
    pub(super) fn update_savings(&mut self, savings: crate::turn::Savings) {
        if let Some(facts) = self.meters.as_mut() {
            facts.savings = Some(savings);
        }
        self.refresh_meters();
    }

    /// A compaction event: carry the running count onto the context line.
    pub(super) fn update_compactions(&mut self, total: usize) {
        if let Some(facts) = self.meters.as_mut() {
            facts.compactions = total;
        }
        self.refresh_meters();
    }

    fn media_lines(&self) -> Vec<String> {
        crate::media::pinned_lines(&self.ui, self.cols as usize, self.media_frame)
    }

    /// Advance the rendering-generations block and report whether the pinned
    /// area needs a repaint: while any generation is in flight (its clock
    /// and spinner move), and once more after the last one settles so the
    /// block clears.
    pub(super) fn tick_media_jobs(&mut self) -> bool {
        let present = crate::media::library_opt().is_some_and(|l| {
            !l.in_flight(None).is_empty() || !l.uploads_in_flight(None).is_empty()
        });
        let changed = std::mem::replace(&mut self.media_shown, present) != present;
        if present {
            self.media_frame = self.media_frame.wrapping_add(1);
        }
        present || changed
    }

    /// When the idle composer should wake to refresh the `🧠` memory
    /// readout: every couple of seconds while a local model runs.
    pub(super) fn memory_tick_due(&self) -> Option<std::time::Instant> {
        crate::memory_gauge::active()
            .then(|| std::time::Instant::now() + std::time::Duration::from_secs(2))
    }

    /// Rebuild the meters so the memory readout moves; whether it changed.
    pub(super) fn tick_memory(&mut self) -> bool {
        self.refresh_meters()
    }

    /// When the idle composer should wake to advance the generations block:
    /// twice a second while something renders, once more after it settles.
    pub(super) fn media_tick_due(&self) -> Option<std::time::Instant> {
        let present = crate::media::library_opt().is_some_and(|l| {
            !l.in_flight(None).is_empty() || !l.uploads_in_flight(None).is_empty()
        });
        (present || self.media_shown)
            .then(|| std::time::Instant::now() + std::time::Duration::from_millis(500))
    }

    /// When the idle composer (which has no ticker) should wake to advance
    /// the fleet block: while a fleet is on the hub, and once more after the
    /// last one leaves so the block clears. `None` when there's nothing to
    /// animate, so a quiet prompt stays fully event-driven.
    pub(super) fn fleet_tick_due(&self) -> Option<std::time::Instant> {
        let present = self.fleet.lock().primary().is_some();
        (present || self.fleet_shown)
            .then(|| std::time::Instant::now() + std::time::Duration::from_millis(110))
    }

    /// Fleet lane switching through the shared reducer ([`crate::fleet_ui::
    /// apply_fleet_key`], with the `Shared` vocabulary), shaped like Claude
    /// Code's agent view: ↑/↓ on an empty, idle composer walk the agent rows,
    /// Esc returns to the main chat while a lane is watched (from the main
    /// chat it still cancels the turn), and alt+digits / alt+arrows work at
    /// any time — bare digits keep typing into the composer. While a fleet is
    /// on screen the arrows outrank history recall and queue browsing from an
    /// empty box; a draft, once typed, gets the arrows back. Only consumes the
    /// key while a fleet is actually running.
    fn handle_fleet_key(&mut self, key: &KeyEvent) -> bool {
        let mode = self.mode();
        let plain = crate::fleet_ui::PlainKeys {
            arrows: mode == Mode::Compose && self.composer.is_empty(),
            esc: mode != Mode::Edit,
        };
        let handled = {
            let mut board = self.fleet.lock();
            if board.navigate(key.code, key.modifiers) {
                true
            } else if let Some(state) = board.primary_mut() {
                crate::fleet_ui::apply_fleet_key(
                    state,
                    key.code,
                    key.modifiers,
                    crate::fleet_ui::FleetKeys::Shared,
                    plain,
                )
            } else {
                false
            }
        };
        if handled {
            self.sync_fleet_target();
        }
        handled
    }

    fn sync_fleet_target(&mut self) -> bool {
        let target = self.fleet.lock().composer_target();
        if target == self.composer_target {
            return false;
        }
        let old = std::mem::replace(&mut self.composer_target, target.clone());
        let draft = self.history.end_walk(&old, self.composer.text());
        self.fleet.keep_draft(&old, &draft);
        let kept = self.fleet.draft(&target);
        self.composer
            .set_text(&self.history.resume_walk(&target, kept));
        if old != "main" && target == "main" && !draft.is_empty() {
            self.print_line(&format!(
                "  {}",
                self.ui
                    .dim("Agent draft kept · /agents drafts lists unsent directions")
            ));
        }
        true
    }

    // --- queue snapshot + focus -------------------------------------------

    /// The unsent text currently in the bottom composer. Carried back to the
    /// idle prompt when the composer hands off, so a half-typed next message
    /// survives the turn ending instead of being wiped.
    fn composer_draft(&self) -> String {
        self.composer.text()
    }

    /// Refresh the preview snapshot from the authoritative queue, then re-clamp
    /// focus (and drop any inline edit that lost its item).
    fn sync_queue(&mut self, items: &[String]) {
        self.previews = items.iter().map(|m| truncate(m, PREVIEW_CAP)).collect();
        self.focus = self.focus.clamp(self.previews.len());
        if self.focus.item().is_none() {
            self.edit = None;
        }
    }

    fn focused_item(&self) -> Option<usize> {
        self.focus.item()
    }

    fn mode(&self) -> Mode {
        if self.edit.is_some() {
            Mode::Edit
        } else if self.focus.item().is_some() {
            Mode::Browse
        } else {
            Mode::Compose
        }
    }

    /// Load the focused item's full `text` into the inline editor.
    fn begin_edit(&mut self, text: &str) {
        if self.focus.item().is_some() {
            self.edit = Some(Composer::seeded(text));
        }
    }

    /// Finish an inline edit, returning the focused item index and its new text.
    fn take_edit(&mut self) -> Option<(usize, String)> {
        let idx = self.focus.item()?;
        let mut e = self.edit.take()?;
        Some((idx, e.take()))
    }

    fn cancel_edit(&mut self) {
        self.edit = None;
    }

    // --- key handling -------------------------------------------------------

    /// The notice answered the key before this one. Clearing it first lets this
    /// key's own result, like a copy, show.
    pub(super) fn idle_key(&mut self, key: KeyEvent, queue_len: usize) -> KeyAction {
        self.set_notice(None);
        let action = self.handle_key(key, queue_len);
        // With nothing to interrupt, Ctrl+C clears the draft, which shouldn't
        // happen to one that is out of sight.
        if matches!(action, KeyAction::Interrupt) && self.draft_is_covered() {
            if let Some(screen) = self.screen.as_ref().filter(|_| !self.composer.is_empty()) {
                screen.borrow_mut().uncover_draft();
                self.request_paint();
                return KeyAction::Redraw;
            }
        }
        action
    }

    /// Translate a keystroke into a [`KeyAction`], mutating the composer / focus
    /// / inline-edit buffer in place. Queue mutations are deferred to the loop.
    fn handle_key(&mut self, key: KeyEvent, queue_len: usize) -> KeyAction {
        // Windows reports key releases too; act only on presses.
        if key.kind != KeyEventKind::Press {
            return KeyAction::None;
        }
        if self.page_completion(key) {
            return KeyAction::Redraw;
        }
        if let Some(action) = self.screen_key(key) {
            return action;
        }
        // Fleet lane switching (↑/↓ from an empty box, Esc while watching,
        // alt+digits) outranks composing — but only while a fleet is actually
        // on screen.
        if self.handle_fleet_key(&key) {
            return KeyAction::Redraw;
        }
        match classify_key(
            key.code,
            key.modifiers,
            self.mode(),
            self.composer.is_empty(),
        ) {
            KeyIntent::Ignore => KeyAction::None,
            KeyIntent::Interrupt => KeyAction::Interrupt,
            KeyIntent::CancelTurn => KeyAction::CancelTurn,
            KeyIntent::Exit => KeyAction::Exit,
            KeyIntent::QueueFollowUp => {
                self.accept_completion_on_submit();
                let text = self.composer.take();
                self.history.push(&text);
                self.completion = None;
                KeyAction::QueueFollowUp(text)
            }
            // Only from an empty composer: pulling an item back while a draft
            // is open would silently discard what's typed.
            KeyIntent::PullQueued if self.composer.is_empty() => KeyAction::PullQueued,
            KeyIntent::PullQueued => KeyAction::None,
            KeyIntent::ExpandLast => KeyAction::ExpandLast,
            KeyIntent::ExternalEditor => KeyAction::ExternalEditor,
            KeyIntent::Compose(op) => {
                let inserted = match op {
                    keys::BufOp::Insert(c) => Some(c),
                    _ => None,
                };
                apply_buf(&mut self.composer, op);
                // Some terminals deliver drag-and-drop as a burst of ordinary
                // key events instead of one bracketed-paste event. A delimiter
                // proves the path before it is complete — collapse it to a chip
                // now. A non-delimiter char may still be mid-path (`photo.png`
                // is a strict prefix of `photo.png\ copy.png`), so defer that
                // check until the burst settles (see [`Live::tick_media_check`]).
                match inserted {
                    Some(c) if c.is_whitespace() => {
                        self.media_check = None;
                        self.rewrite_composer_media();
                    }
                    Some(_) => {
                        self.media_check = Some(std::time::Instant::now() + MEDIA_SETTLE);
                    }
                    None => {}
                }
                self.refresh_completion();
                KeyAction::Redraw
            }
            KeyIntent::ComposeNewline => {
                self.composer.insert_newline();
                self.refresh_completion();
                KeyAction::Redraw
            }
            KeyIntent::PasteClipboard => self.paste_clipboard(),
            KeyIntent::Complete => {
                if self.complete() {
                    KeyAction::Redraw
                } else {
                    KeyAction::None
                }
            }
            KeyIntent::ComposerSubmit => {
                self.accept_completion_on_submit();
                let text = self.composer.take();
                self.history.push(&text);
                self.completion = None;
                KeyAction::Submit(text)
            }
            KeyIntent::ComposeUp => {
                if self.move_completion(-1) {
                    return KeyAction::Redraw;
                }
                // Move up a row if there is one; on the first row, either focus
                // the queue (empty box) or recall the previous history entry.
                if !self.composer.move_row(true, self.draft_width()) {
                    if self.composer.is_empty() && queue_len > 0 {
                        self.focus = self.focus.up(queue_len);
                    } else {
                        let draft = self.composer.text();
                        if let Some(prev) = self.history.prev(&draft) {
                            self.composer.set_text(&prev);
                        }
                    }
                }
                self.refresh_completion();
                KeyAction::Redraw
            }
            KeyIntent::ComposeDown => {
                if self.move_completion(1) {
                    return KeyAction::Redraw;
                }
                // Move down a row if there is one; on the last row, recall the
                // next history entry (eventually restoring the stashed draft).
                if !self.composer.move_row(false, self.draft_width()) {
                    if let Some(next) = self.history.next(&self.composer.text()) {
                        self.composer.set_text(&next);
                    }
                }
                self.refresh_completion();
                KeyAction::Redraw
            }
            KeyIntent::FocusUp => {
                self.focus = self.focus.up(queue_len);
                // Leaving the composer for the queue drops the suggestion hint.
                self.completion = None;
                KeyAction::Redraw
            }
            KeyIntent::FocusDown => {
                self.focus = self.focus.down(queue_len);
                KeyAction::Redraw
            }
            KeyIntent::BeginEdit => KeyAction::BeginEdit,
            KeyIntent::DeleteItem => KeyAction::DeleteFocused,
            KeyIntent::Edit(op) => {
                if let Some(edit) = self.edit.as_mut() {
                    apply_buf(edit, op);
                }
                KeyAction::Redraw
            }
            KeyIntent::EditCommit => KeyAction::SaveEdit,
            KeyIntent::EditCancel => KeyAction::CancelEdit,
        }
    }

    /// Replace any complete media path (image/PDF/video) currently in the
    /// composer with a staged chip. This is the fallback for terminals that
    /// type a drop as ordinary key events instead of reporting one
    /// bracketed-paste event. Returns whether the composer was rewritten.
    fn rewrite_composer_media(&mut self) -> bool {
        let current = self.composer.text();
        if let Some(rewritten) = crate::media::rewrite_paste(&current) {
            // The delimiter that proved the path was complete is useful while
            // the user keeps typing, so retain one trailing space.
            let trailing_space = current.chars().last().is_some_and(char::is_whitespace);
            self.composer.set_text(&rewritten);
            if trailing_space {
                self.composer.insert_char(' ');
            }
            return true;
        }
        false
    }

    /// When the deferred media-path check should run, if one is pending — the
    /// event loops use this to wake up once burst input has settled.
    fn media_check_due(&self) -> Option<std::time::Instant> {
        self.media_check
    }

    /// Run the deferred media check once its settle window has elapsed: a
    /// key-event-burst drop with no trailing delimiter collapses to a chip
    /// here, ~[`MEDIA_SETTLE`] after its last character. Returns whether the
    /// composer changed (the caller repaints).
    fn tick_media_check(&mut self) -> bool {
        match self.media_check {
            Some(due) if std::time::Instant::now() >= due => {
                self.media_check = None;
                if self.rewrite_composer_media() {
                    self.refresh_completion();
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Insert pasted / drag-dropped text at the caret. Bracketed paste delivers
    /// a drop as one block, so a path with escaped spaces lands intact.
    ///
    /// Three shapes, in order: a pasted media path (image/PDF/video) stages the
    /// file and shows up as its `[Image #N]` / `[PDF #N]` / `[Video #N]` chip;
    /// a **bulky** paste (a stack trace, a whole file) collapses to a
    /// `[Paste #N, +240 lines]` chip that expands back at submit; anything else
    /// goes in verbatim — **newlines included**, since the composer is
    /// multi-line and a pasted snippet should keep its shape.
    ///
    /// The one exception is the inline queue-item editor, which is a single
    /// line: pasting there still flattens newlines to spaces.
    fn insert_paste(&mut self, text: &str) {
        if self.draft_is_covered() {
            if let Some(screen) = &self.screen {
                screen.borrow_mut().paste(text);
            }
            return;
        }
        let rewritten = crate::media::rewrite_paste(text);
        let text = rewritten.as_deref().unwrap_or(text);
        if let Some(edit) = self.edit.as_mut() {
            for ch in text.chars() {
                edit.insert_char(if ch == '\n' || ch == '\r' { ' ' } else { ch });
            }
            return;
        }
        // A terminal appends a newline when a file is dropped; that one is a
        // delimiter, not a line — keep it as the space it always was, so the
        // next word doesn't run into the path. Newlines *inside* the paste are
        // the paste's own shape and stay.
        let dropped = text.ends_with('\n');
        let body = text.trim_end_matches(['\n', '\r']);
        let staged;
        let body = if composer::is_bulky(body) {
            staged = composer::stage_paste(body);
            staged.as_str()
        } else {
            body
        };
        for ch in body.chars() {
            // A lone `\r` (an old-Mac line ending, or the CR of a CRLF pair
            // whose `\n` already made the line) would move the caret, not add
            // a line.
            if ch == '\r' {
                continue;
            }
            self.composer.insert_char(ch);
        }
        if dropped {
            self.composer.insert_char(' ');
        }
        self.refresh_completion();
    }

    /// Ctrl+V: read the system clipboard ourselves. A copied image (e.g. a
    /// screenshot) can't arrive through bracketed paste, so it's staged to a
    /// temp PNG and inserted as an `[Image #N]` chip; clipboard text falls back
    /// to an ordinary paste for terminals that pass Ctrl+V through.
    fn paste_clipboard(&mut self) -> KeyAction {
        match crate::media::paste_from_clipboard() {
            crate::media::ClipboardPaste::Image(_) if self.draft_is_covered() => KeyAction::None,
            crate::media::ClipboardPaste::Image(label) => {
                self.insert_paste(&format!("{label} "));
                KeyAction::Redraw
            }
            crate::media::ClipboardPaste::Text(text) => {
                self.insert_paste(&text);
                KeyAction::Redraw
            }
            crate::media::ClipboardPaste::None => KeyAction::None,
        }
    }

    // --- resize + interactive-tool hand-off --------------------------------

    fn handle_resize(&mut self, cols: u16, rows: u16, items: &[String]) {
        self.cols = cols;
        self.rows = rows;
        // A reflow moves every row; the cursor estimate is worthless now.
        self.advance.set_cols(cols);
        self.unfollow();
        self.sync_queue(items);
        self.render_forcing_region();
        self.sync_tail();
        self.flush_paint(); // the tail redraw marked the composer dirty
    }

    /// Whether an interactive tool currently owns the screen.
    fn suspended(&self) -> bool {
        self.suspension.is_some()
    }

    /// Hand the terminal to an interactive tool (the picker): end any open
    /// stream state, then let the [`ScreenSuspension`] drop the scroll region,
    /// show the cursor, leave raw mode, and pause input forwarding — one call,
    /// no flags to keep in sync.
    ///
    /// Crucially the cursor is left right after the last line of conversation
    /// before handing off. Resetting the scroll region (`\x1b[r`) homes the
    /// cursor to the top of the screen, so without restoring it the picker
    /// would draw its first frame at the top — out of view from where the user
    /// is looking — and only become visible once a keypress forced a redraw.
    pub(super) fn hand_off_screen(&mut self, paused: &Arc<AtomicBool>) {
        if self.suspension.is_some() {
            return;
        }
        if self.stepped_out() {
            self.step_back();
        }
        self.finish(); // stop the spinner, flush any open Markdown
                       // The turn has stopped to ask something: say so in the title and ring
                       // once, so an unattended session gets noticed instead of stalling.
        self.set_title(TitleState::Waiting);
        self.bell();
        self.region.set_muted(true);
        let behind = self.screen.clone().map(|screen| {
            // The picker belongs right under the newest message.
            screen.borrow_mut().show_end();
            self.render();
            let clear = screen.borrow_mut().pictures.clear();
            let _ = write!(self.out, "{clear}");
            screen.borrow_mut().lend_to_picker(self.cols as usize)
        });
        self.suspension = Some(ScreenSuspension::begin(
            self.out.clone(),
            paused,
            self.region_bottom,
            self.rows,
            behind,
        ));
    }

    /// Reclaim the terminal after the interactive tool finishes: restore raw
    /// mode + input forwarding, restart the thinking spinner, and force a full
    /// repaint (the picker drew over the screen; the forced re-carve reserves
    /// the pinned rows under wherever it left the cursor).
    pub(super) fn reclaim_screen(&mut self) {
        let Some(lease) = self.suspension.take() else {
            return;
        };
        let out = self.out.clone();
        if self.owns_screen() {
            lease.reclaim(|| None);
            self.refresh_title();
            self.begin_thinking();
            self.render_forcing_region();
            return;
        }
        let row = lease.reclaim(|| out.probe_cursor_row());
        self.region.set_muted(false);
        self.refresh_title();
        // The picker reset the scroll region; start from the full-height
        // bottom so the forced repaint below clears every row it reserves.
        self.region_bottom = region_bottom(self.rows);
        // The card's rows are blank now and the conversation above them
        // can't be scrolled back: carve the region right under the tool's
        // last line (the decision echo) and let it walk down from there —
        // see [`Follow`]. Without a probe answer the layout anchors at the
        // bottom as it always did.
        match row {
            Some(row) => self.follow_from(row),
            None => self.unfollow(),
        }
        self.begin_thinking();
        self.render_forcing_region();
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.fleet
            .keep_draft(&self.composer_target, &self.composer.text());
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_key_that_copies_keeps_its_notice() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut l = super::test_support::plain_live(80, 24);
        let store = std::sync::Arc::new(harness_store::HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&harness_store::SessionMeta::default())
            .unwrap();
        let said = serde_json::json!({"role": "user", "content": "hello world"});
        store.append_message(&session, &said).unwrap();
        let screen = crate::screen::Screen::new(crate::theme::Ui::plain(), store, &session, "");
        l.use_screen(std::rc::Rc::new(std::cell::RefCell::new(screen)));
        l.screen
            .as_ref()
            .unwrap()
            .borrow_mut()
            .frame(80, 20, Vec::new());
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        l.idle_key(key(KeyCode::Tab), 0);
        l.idle_key(key(KeyCode::Char('y')), 0);
        let notice = l.notice.clone().unwrap_or_default();
        assert!(notice.contains("copied 11 characters"), "{notice:?}");
        assert_eq!(crate::screen::copied().as_deref(), Some("hello world"));
    }

    fn drafting(draft: &str) -> super::Live {
        let (mut l, _) = super::test_support::capture_live(40, 16);
        let store = std::sync::Arc::new(harness_store::HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&harness_store::SessionMeta::default())
            .unwrap();
        let screen = crate::screen::Screen::new(crate::theme::Ui::plain(), store, &session, "");
        l.use_screen(std::rc::Rc::new(std::cell::RefCell::new(screen)));
        l.composer.set_text(draft);
        let plan = l.pinned_plan();
        l.paint_screen(&plan, true);
        l
    }

    fn cell(l: &super::Live, word: &str) -> (u16, u16) {
        let rows = l.drawn.iter().map(|r| crate::screen::doc::plain(r));
        let found = rows.enumerate().find_map(|(n, row)| {
            let byte = row.find(word)?;
            Some((n as u16, crate::width::str_width(&row[..byte]) as u16))
        });
        found.unwrap_or_else(|| panic!("{word:?} is not drawn: {:?}", l.drawn))
    }

    #[test]
    fn a_short_screen_keeps_the_paged_model_selection_visible_and_submits_it() {
        use super::test_support::key;
        use crossterm::event::KeyCode;
        let mut l = drafting("/model ");
        l.rows = 9;
        l.combo_items = Some(
            (0..25)
                .map(|n| crate::picker::Choice::new(format!("team-{n}"), "plan · code"))
                .collect(),
        );
        l.refresh_completion();
        assert!(l.completion_showing());
        l.idle_key(key(KeyCode::PageDown), 0);
        let index = l.comp_index().unwrap();
        assert!(index > 1);
        for _ in 0..6 {
            l.idle_key(key(KeyCode::Down), 0);
        }
        let plan = l.pinned_plan();
        l.paint_screen(&plan, true);
        let (row, column) = cell(&l, &format!("❯ team-{}", index + 6));
        assert!(cell(&l, "Combos").0 < row);
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let wheel = |row, kind| MouseEvent {
            row,
            column,
            kind,
            modifiers: KeyModifiers::NONE,
        };
        l.screen_mouse(wheel(0, MouseEventKind::ScrollDown));
        assert_eq!(l.comp_index(), Some(index + 6));
        l.screen_mouse(wheel(row, MouseEventKind::ScrollDown));
        assert_eq!(l.comp_index(), Some(index + 7));
        l.screen_mouse(wheel(row, MouseEventKind::ScrollUp));
        l.idle_key(key(KeyCode::PageUp), 0);
        assert_eq!(l.comp_index(), Some(6));
        assert!(
            matches!(l.idle_key(key(KeyCode::Enter), 0), super::KeyAction::Submit(line) if line == "/combo use team-6")
        );
    }

    fn drag(l: &mut super::Live, from: (u16, u16), to: (u16, u16)) {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let left = MouseButton::Left;
        let kinds = [
            (MouseEventKind::Down(left), from),
            (MouseEventKind::Drag(left), to),
            (MouseEventKind::Up(left), to),
        ];
        for (kind, (row, column)) in kinds {
            let modifiers = KeyModifiers::NONE;
            l.screen_mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            });
        }
    }

    fn ctrl_c() -> crossterm::event::KeyEvent {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    }

    #[test]
    fn a_streaming_reply_can_be_dragged_and_pasted_without_a_copy_key() {
        let mut l = drafting("");
        l.screen
            .as_ref()
            .unwrap()
            .borrow_mut()
            .writing
            .say(&l.ui, "Try **hello world** now");
        l.paint_screen(&l.pinned_plan(), true);
        let from = cell(&l, "hello");
        drag(&mut l, from, (from.0, from.1 + 10));
        let copied = crate::screen::copied().unwrap();
        assert_eq!(copied, "hello world");
        l.insert_paste(&copied);
        assert_eq!(l.composer.text(), "hello world");
    }

    #[test]
    fn a_drag_across_the_draft_copies_what_was_typed() {
        let mut l = drafting("the quick brown fox jumps over the lazy dog, then naps");
        let from = cell(&l, "brown");
        let (row, column) = cell(&l, "naps");
        assert!(row > from.0, "the draft should wrap: {:?}", l.drawn);
        drag(&mut l, from, (row, column + 3));
        assert!(
            l.drawn.iter().any(|r| r.contains("\x1b[7mbrown")),
            "{:?}",
            l.drawn
        );

        assert!(l.screen_key(ctrl_c()).is_some());
        let copied = crate::screen::copied();
        let typed = "brown fox jumps over the lazy dog, then naps";
        assert_eq!(copied.as_deref(), Some(typed));
        assert!(
            l.screen_key(ctrl_c()).is_none(),
            "the next Ctrl+C is the composer's"
        );
    }

    #[test]
    fn a_draft_out_of_sight_stays_as_it_is() {
        let mut l = drafting("a long draft");
        let found = |l: &super::Live| {
            let bar = l.screen.as_ref().unwrap().borrow().bar(80).unwrap();
            crate::screen::doc::plain(&bar[0]).trim().to_string()
        };
        l.idle_key(ctrl(KeyCode::Char('f')), 0);
        l.insert_paste("needle in hay\nand more\n");
        assert_eq!(found(&l), "find needle in hay   nothing found");
        l.idle_key(ctrl(KeyCode::Char('w')), 0);
        assert_eq!(found(&l), "find needle in    nothing found");
        l.idle_key(ctrl(KeyCode::Char('u')), 0);
        assert_eq!(found(&l), "find");
        l.insert_paste("if\tx\u{1b}[2J");
        let bar = l.screen.as_ref().unwrap().borrow().bar(80).unwrap();
        assert!(bar[0].contains("if    x[2J"), "{bar:?}");
        l.idle_key(ctrl(KeyCode::Char('u')), 0);
        for chord in ['k', 'j', 'g', 'q'] {
            let action = l.idle_key(ctrl(KeyCode::Char(chord)), 0);
            assert!(matches!(action, KeyAction::Redraw), "{chord} {action:?}");
        }
        assert_eq!(l.composer.text(), "a long draft");
        l.idle_key(ctrl_c(), 0);
        assert!(!l.draft_is_covered());
        assert_eq!(l.composer.text(), "a long draft");
        assert!(matches!(l.idle_key(ctrl_c(), 0), KeyAction::Interrupt));

        l.composer.set_text("");
        l.idle_key(key(KeyCode::Tab), 0);
        assert!(l.draft_is_covered());
        l.composer.set_text("a long draft");
        l.insert_paste("pasted");
        l.idle_key(ctrl(KeyCode::Char('u')), 0);
        assert_eq!(l.composer.text(), "a long draft");
        // This is the path a key takes during a turn, where Ctrl+C has to stop it.
        assert!(matches!(l.handle_key(ctrl_c(), 0), KeyAction::Interrupt));
    }

    #[test]
    fn copying_a_paste_chip_gives_back_the_paste() {
        let chip = super::composer::stage_paste("one\ntwo\nthree");
        let mut l = drafting(&format!("see {chip}"));
        let end = cell(&l, "lines]");
        let see = cell(&l, "see");
        drag(&mut l, see, (end.0, end.1 + 5));
        l.screen_key(ctrl_c());
        let copied = crate::screen::copied();
        assert_eq!(copied.as_deref(), Some("see one\ntwo\nthree"));
    }

    #[test]
    fn clicking_a_paste_chip_opens_it_as_text() {
        let chip = super::composer::stage_paste("one\ntwo\nthree");
        let mut l = drafting(&format!("see {chip} here"));
        let see = cell(&l, "see");
        drag(&mut l, see, see);
        assert_eq!(l.composer.text(), format!("see {chip} here"));
        let paste = cell(&l, "Paste");
        drag(&mut l, paste, paste);
        assert_eq!(l.composer.text(), "see one\ntwo\nthree here");
    }
    #[test]
    fn a_click_or_a_key_leaves_nothing_selected_in_the_draft() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut l = drafting("hello there");
        let there = cell(&l, "there");
        drag(&mut l, there, there);
        assert_eq!(l.draft_span(), None);
        let hello = cell(&l, "hello");
        drag(&mut l, hello, there);
        assert!(l.draft_span().is_some());
        l.handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE), 0);
        assert_eq!(l.draft_span(), None);
    }

    #[test]
    fn the_task_readout_stays_pinned_through_meter_refreshes() {
        let mut l = super::test_support::plain_live(120, 24);
        let facts = || crate::turn::MeterFacts {
            model: "pinned-task-model".to_string(),
            stage: None,
            window: 200_000,
            context_tokens: 1_000,
            prompt_tokens: 1_000,
            completion_tokens: 0,
            ledger: None,
            prior: crate::spend::Tokens::default(),
            last_speed: None,
            savings: None,
            compactions: 0,
        };
        // Nothing pins before the meters are armed.
        assert!(!l.set_task_lines(vec!["  ⚙ sweep".into()]));
        l.set_meters(facts());
        assert_eq!(l.status_lines.last().map(String::as_str), Some("  ⚙ sweep"));
        // One blank row sets the readout apart from the meters.
        let n = l.status_lines.len();
        assert_eq!(l.status_lines[n - 2], "", "{:?}", l.status_lines);
        assert!(!l.status_lines[n - 3].is_empty(), "{:?}", l.status_lines);
        // An animation frame re-joins without re-pricing, and an unchanged
        // frame asks for no repaint.
        assert!(l.set_task_lines(vec!["  ⚙ sweep · 2s".into()]));
        assert!(!l.set_task_lines(vec!["  ⚙ sweep · 2s".into()]));
        // A mid-turn usage update rebuilds the meters; the readout survives.
        l.update_meters(5_000, 5_000, 10);
        l.update_compactions(2);
        assert!(
            l.status_lines[0].contains("compacted 2×"),
            "{:?}",
            l.status_lines
        );
        assert_eq!(
            l.status_lines.last().map(String::as_str),
            Some("  ⚙ sweep · 2s")
        );
        assert!(l.status_lines[0].contains("5.0k"), "{:?}", l.status_lines);
        assert_eq!(l.status_lines[l.status_lines.len() - 2], "");
        // When the tasks finish, the spacer goes with them.
        assert!(l.set_task_lines(Vec::new()));
        assert!(
            l.status_lines.iter().all(|line| !line.is_empty()),
            "{:?}",
            l.status_lines
        );
    }

    #[test]
    fn audit_savings_stay_out_of_the_pinned_meter_while_on_savings_show() {
        let mut l = super::test_support::plain_live(120, 24);
        l.set_meters(crate::turn::MeterFacts {
            model: "live-savings-model".to_string(),
            stage: None,
            window: 200_000,
            context_tokens: 50_000,
            prompt_tokens: 40_000,
            completion_tokens: 10_000,
            ledger: None,
            prior: crate::spend::Tokens::default(),
            last_speed: None,
            savings: None,
            compactions: 0,
        });
        l.update_savings(crate::turn::Savings {
            audit: true,
            tokens: 900,
        });
        assert!(
            !l.status_lines.concat().contains('⊙'),
            "audit is not pinned: {:?}",
            l.status_lines
        );
        l.update_savings(crate::turn::Savings {
            audit: false,
            tokens: 12_300,
        });
        assert!(
            l.status_lines[1].contains("⊙ saved ~12.3k tokens"),
            "on savings ride the spend line: {:?}",
            l.status_lines
        );
        assert_eq!(
            l.status_lines.len(),
            2,
            "no extra row: {:?}",
            l.status_lines
        );
    }

    use crossterm::event::KeyCode;

    use super::test_support::{alt, ctrl, key, live};
    use super::*;

    // --- Fleet lane switching (fleet keys act only while a fleet runs) -----

    /// A lane's call landing in the ledger re-prices the pinned meter on the
    /// next fleet tick, so the running total counts the whole tree as it
    /// spends — the root's own `Usage` events never mention a lane.
    #[test]
    fn lane_spend_landing_in_the_ledger_reprices_the_pinned_meter() {
        use crate::fleet_ui::{apply_fleet_event, FleetHub, FleetState};
        use harness_agent::fleet::FleetEvent;
        use harness_store::{HistoryStore, SessionMeta, UsageDetail};

        crate::pricing::seed_for_test(
            "live-tree-model",
            Some(harness_local::source::ModelPricing {
                input_cost_per_token: 0.000_001,
                output_cost_per_token: 0.000_002,
                cached_input_cost_per_token: None,
            }),
        );
        let store = std::sync::Arc::new(HistoryStore::open_in_memory().unwrap());
        let root = store.create_session(&SessionMeta::default()).unwrap();
        let lane = store
            .create_session(&SessionMeta {
                parent_session: root.clone(),
                ..Default::default()
            })
            .unwrap();
        let record = |session: &str, prompt: usize| {
            store
                .record_model_usage_detailed(
                    "live-tree-model",
                    "oxen_cloud",
                    prompt,
                    0,
                    &UsageDetail {
                        session_id: session,
                        kind: "turn",
                        ..Default::default()
                    },
                )
                .unwrap();
        };
        record(&root, 100_000);

        let mut l = super::test_support::plain_live(120, 24);
        let hub = std::sync::Arc::new(FleetHub::default());
        l.fleet = hub.clone();
        hub.install("t", FleetState::new(&["scan".into()], None));
        l.set_meters(crate::turn::MeterFacts {
            model: "live-tree-model".to_string(),
            stage: None,
            window: 200_000,
            context_tokens: 50_000,
            prompt_tokens: 100_000,
            completion_tokens: 0,
            ledger: Some(crate::spend::Ledger::new(store.clone(), root.clone())),
            prior: crate::spend::Tokens::default(),
            last_speed: None,
            savings: None,
            compactions: 0,
        });
        assert!(
            l.status_lines[1].contains("100.0k tokens used"),
            "{:?}",
            l.status_lines
        );
        assert!(l.status_lines[1].contains("$0.10"), "{:?}", l.status_lines);
        // The first tick paints the new fleet block; after that a quiet
        // fleet leaves the meter alone.
        assert!(l.tick_fleet(), "the block is new");
        assert!(!l.tick_fleet(), "nothing spent, nothing repainted");

        // A lane spends (its call lands in the ledger; the spawner reports the
        // tree budget): the next tick repaints with the tree's figures.
        record(&lane, 400_000);
        apply_fleet_event(
            &hub,
            &l.ui.clone(),
            false,
            "t",
            &FleetEvent::Budget {
                usage: harness_agent::TreeUsage {
                    tokens: 400_000,
                    requests: 1,
                    spawns: 1,
                },
                limits: harness_agent::TreeLimits::default(),
            },
        );
        assert!(l.tick_fleet(), "lane spend repaints the meter");
        assert!(
            l.status_lines[1].contains("500.0k tokens used"),
            "{:?}",
            l.status_lines
        );
        assert!(l.status_lines[1].contains("$0.50"), "{:?}", l.status_lines);
        assert!(!l.tick_fleet(), "and settles again");
    }

    /// The idle composer has no ticker: it wakes for the fleet block only
    /// while a fleet is on the hub, plus one tick after the last one leaves
    /// (to clear the block), and the wrap-up line the sink left on the hub
    /// is printed on that same tick.
    #[test]
    fn the_fleet_tick_covers_the_block_clearing_and_the_wrap_up_line() {
        use crate::fleet_ui::{FleetHub, FleetState};

        let mut l = live(80, 24);
        let hub = std::sync::Arc::new(FleetHub::default());
        l.fleet = hub.clone();
        // Nothing on the hub, nothing shown: a quiet prompt stays event-driven.
        assert!(l.fleet_tick_due().is_none());
        assert!(!l.tick_fleet());

        hub.install("t", FleetState::new(&["scan".into()], None));
        assert!(l.fleet_tick_due().is_some());
        // The first tick after a fleet appears repaints (the block is new)
        // even though its lane is still queued (no spinner to advance).
        assert!(l.tick_fleet());
        assert!(!l.tick_fleet(), "a static block isn't repainted every tick");
        hub.lock().primary_mut().unwrap().lane_started(0, "lane-1");
        assert!(l.tick_fleet(), "a running lane animates");

        // The fleet finishes: the sink posts its wrap-up and removes it. The
        // very next tick still fires (to clear the block) and prints the line.
        hub.post_notice("  🐂 agents finished: scan ✓ 3s".into());
        hub.remove("t");
        assert!(
            l.fleet_tick_due().is_some(),
            "one more tick clears the block"
        );
        assert!(l.tick_fleet());
        assert!(hub.take_notices().is_empty(), "the tick drained the notice");
        assert!(l.fleet_tick_due().is_none());
        assert!(!l.tick_fleet());
    }

    #[test]
    fn switching_agents_keeps_each_composer_draft() {
        use crate::fleet_ui::{FleetHub, FleetState};
        let mut l = live(80, 24);
        let hub = Arc::new(FleetHub::default());
        hub.install(
            "drafts",
            FleetState::new(&["scan".into(), "trace".into()], None),
        );
        l.fleet = hub;
        l.history.push("newer");
        l.composer.set_text("main message");
        l.handle_key(key(KeyCode::Up), 0);
        l.handle_fleet_key(&alt(KeyCode::Char('1')));
        assert_eq!(l.composer.text(), "");
        l.composer.set_text("focus on tests");
        l.handle_key(key(KeyCode::Down), 0);
        let sent = l.handle_key(key(KeyCode::Enter), 0);
        assert!(matches!(sent, KeyAction::Submit(text) if text == "focus on tests"));
        l.composer.set_text("scan direction");
        l.handle_fleet_key(&alt(KeyCode::Right));
        assert_eq!(l.composer.text(), "");
        l.composer.set_text("trace direction");
        l.handle_fleet_key(&alt(KeyCode::Left));
        assert_eq!(l.composer.text(), "scan direction");
        l.handle_fleet_key(&alt(KeyCode::Char('0')));
        assert_eq!(l.composer.text(), "main message");
        l.handle_key(key(KeyCode::Up), 0);
        l.handle_key(key(KeyCode::Down), 0);
        l.composer.set_text("main message, edited");
        l.handle_fleet_key(&alt(KeyCode::Char('1')));
        l.handle_fleet_key(&alt(KeyCode::Char('0')));
        assert_eq!(l.composer.text(), "main message, edited");
        let recalled = l.history.prev("").expect("a sent prompt");
        l.composer.set_text(&recalled);
        l.handle_fleet_key(&alt(KeyCode::Char('1')));
        l.handle_fleet_key(&alt(KeyCode::Char('0')));
        assert_eq!(l.composer.text(), recalled);
        let hub = l.fleet.clone();
        drop(l);
        assert_eq!(hub.draft("drafts:0"), "scan direction");
        assert_eq!(hub.draft("drafts:1"), "trace direction");
    }

    #[test]
    fn alt_digits_switch_fleet_lanes_only_while_a_fleet_runs() {
        use crate::fleet_ui::{FleetHub, FleetState};

        let mut l = live(80, 24);
        // No fleet: alt+1 falls through to normal key handling (not consumed),
        // and plain typing is never hijacked.
        assert!(!l.handle_fleet_key(&alt(KeyCode::Char('1'))));

        // With a fleet on the hub, alt+digits focus lanes and alt+0 clears —
        // while an unmodified digit stays ordinary composer input.
        let hub = FleetHub::global();
        hub.install("t", FleetState::new(&["scan".into(), "trace".into()], None));
        assert!(l.handle_fleet_key(&alt(KeyCode::Char('2'))));
        assert_eq!(hub.lock().primary().unwrap().focused, Some(1));
        assert!(l.handle_fleet_key(&alt(KeyCode::Char('9')))); // out of range clears
        assert_eq!(hub.lock().primary().unwrap().focused, None);
        assert!(l.handle_fleet_key(&alt(KeyCode::Char('1'))));
        assert!(l.handle_fleet_key(&alt(KeyCode::Char('0'))));
        assert_eq!(hub.lock().primary().unwrap().focused, None);
        assert!(!l.handle_fleet_key(&key(KeyCode::Char('1'))));
        hub.clear();

        // Cleared hub: back to pass-through.
        assert!(!l.handle_fleet_key(&alt(KeyCode::Char('1'))));
    }

    /// The Claude Code shape: with agents on screen, ↑/↓ from an empty
    /// composer pick an agent, and the box then addresses that agent. A draft
    /// keeps the arrows for itself (caret line / history), so typing is never
    /// hijacked mid-thought; alt+arrows still switch then.
    #[test]
    fn arrows_walk_the_agents_only_from_an_empty_composer() {
        use crate::fleet_ui::{FleetHub, FleetState};

        let mut l = live(80, 24);
        let hub = Arc::new(FleetHub::default());
        hub.install("t", FleetState::new(&["scan".into(), "trace".into()], None));
        l.fleet = hub.clone();

        assert!(matches!(
            l.handle_key(key(KeyCode::Down), 0),
            KeyAction::Redraw
        ));
        assert_eq!(hub.lock().primary().unwrap().focused, Some(0));
        assert_eq!(l.composer_target, "t:0");
        assert!(matches!(
            l.handle_key(key(KeyCode::Down), 0),
            KeyAction::Redraw
        ));
        assert_eq!(hub.lock().primary().unwrap().focused, Some(1));
        assert!(matches!(
            l.handle_key(key(KeyCode::Down), 0),
            KeyAction::Redraw
        ));
        assert_eq!(
            hub.lock().primary().unwrap().focused,
            None,
            "↓ past the last agent returns to the main chat"
        );
        assert_eq!(l.composer_target, "main");
        assert!(matches!(
            l.handle_key(key(KeyCode::Up), 0),
            KeyAction::Redraw
        ));
        assert_eq!(hub.lock().primary().unwrap().focused, Some(1));

        // A draft gets the arrows back: ↑ recalls history / moves the caret,
        // never the watch.
        l.history.push("earlier");
        for ch in "half".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(hub.lock().primary().unwrap().focused, Some(1));
        assert_eq!(l.composer.text(), "earlier", "↑ recalled history instead");
        // …while the alt chord still switches mid-draft.
        assert!(l.handle_fleet_key(&alt(KeyCode::Left)));
        assert_eq!(hub.lock().primary().unwrap().focused, Some(0));

        // No fleet: the arrows are ordinary composer keys again.
        hub.clear();
        l.composer.set_text("");
        assert!(!l.handle_fleet_key(&key(KeyCode::Down)));
    }

    #[test]
    fn down_returns_to_the_draft_after_moving_through_a_recalled_prompt() {
        let mut l = live(80, 24);
        l.history.push("older");
        l.history.push("first line\nsecond line");
        for ch in "half".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.composer.text(), "first line\nsecond line");
        l.handle_key(key(KeyCode::Up), 0);
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.composer.text(), "older");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), "first line\nsecond line");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), "half");
    }

    #[test]
    fn typing_into_a_recalled_prompt_keeps_the_draft_and_the_edit() {
        let mut l = live(80, 24);
        l.history.push("older");
        l.history.push("newer");
        for ch in "half".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        l.handle_key(key(KeyCode::Up), 0);
        l.handle_key(key(KeyCode::Char('!')), 0);
        assert_eq!(l.composer.text(), "newer!");
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.composer.text(), "older");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), "newer!");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), "half");
    }

    #[test]
    fn an_edited_recall_survives_a_visit_to_another_agent() {
        use crate::fleet_ui::{FleetHub, FleetState};

        let mut l = live(80, 24);
        let hub = Arc::new(FleetHub::default());
        hub.install("t", FleetState::new(&["scan".into()], None));
        l.fleet = hub.clone();
        l.history.push("older");
        for ch in "half".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        l.handle_key(key(KeyCode::Up), 0);
        l.handle_key(key(KeyCode::Char('!')), 0);
        assert_eq!(l.composer.text(), "older!");

        assert!(l.handle_fleet_key(&alt(KeyCode::Right)));
        assert_eq!(l.composer.text(), "", "the agent's box is its own");
        assert_eq!(hub.draft("main"), "half");
        // A send from the other box moves the history on under the walk.
        l.history.push("to scan");
        assert!(l.handle_fleet_key(&alt(KeyCode::Left)));
        assert_eq!(l.composer_target, "main");
        assert_eq!(l.composer.text(), "older!");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), "to scan");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), "half");
    }

    #[test]
    fn up_and_down_move_through_the_rows_a_long_line_wraps_into() {
        let mut l = live(40, 24);
        l.history.push("an older prompt");
        let draft = format!("short {}", "x".repeat(20));
        l.composer.set_text(&draft);
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.composer.text(), draft);
        assert_eq!(l.composer.cursor(), 5, "the end of the shorter row above");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.cursor(), 11);

        // From the top row Up recalls, and Down brings the draft back.
        l.handle_key(key(KeyCode::Home), 0);
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.composer.text(), "an older prompt");
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.text(), draft);

        // The column holds between lines, up to the shorter one's end.
        l.composer.set_text("hello\nhi");
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.composer.line_col(), (0, 2));
        l.handle_key(key(KeyCode::End), 0);
        l.handle_key(key(KeyCode::Down), 0);
        assert_eq!(l.composer.line_col(), (1, 2));
    }

    /// Esc is staged like Claude Code's: watching an agent, it steps back to
    /// the main chat (keeping the draft for that agent); from the main chat
    /// it cancels the turn as always. An inline queue edit keeps Esc for
    /// itself.
    #[test]
    fn escape_returns_to_main_chat_before_it_cancels_the_turn() {
        use crate::fleet_ui::{FleetHub, FleetState};

        let mut l = live(80, 24);
        let hub = Arc::new(FleetHub::default());
        hub.install("t", FleetState::new(&["scan".into()], None));
        l.fleet = hub.clone();

        assert!(l.handle_fleet_key(&key(KeyCode::Down)));
        assert_eq!(l.composer_target, "t:0");
        for ch in "for scan".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        assert!(matches!(
            l.handle_key(key(KeyCode::Esc), 0),
            KeyAction::Redraw
        ));
        assert_eq!(hub.lock().primary().unwrap().focused, None);
        assert_eq!(l.composer_target, "main");
        assert_eq!(
            l.composer.text(),
            "",
            "the main chat has its own (empty) draft"
        );
        assert_eq!(hub.draft("t:0"), "for scan", "the agent's draft is kept");
        // From the main chat, Esc reaches the composer and cancels the turn.
        assert!(matches!(
            l.handle_key(key(KeyCode::Esc), 0),
            KeyAction::CancelTurn
        ));
        assert_eq!(hub.lock().primary().unwrap().focused, None);

        // An open inline edit owns Esc even while a lane is watched.
        assert!(l.handle_fleet_key(&key(KeyCode::Down)));
        l.sync_queue(&["queued".into()]);
        l.focus = l.focus.up(1);
        l.begin_edit("queued");
        assert!(matches!(
            l.handle_key(key(KeyCode::Esc), 1),
            KeyAction::CancelEdit
        ));
        assert_eq!(hub.lock().primary().unwrap().focused, Some(0));
    }

    // --- Live wiring (no TTY: handle_key + buffer state, never paint) ------

    #[test]
    fn handle_key_navigates_between_composer_and_list() {
        let mut l = live(80, 24);
        l.sync_queue(&["a".into(), "b".into(), "c".into()]);
        assert_eq!(l.focus, Focus::Composer);
        assert!(matches!(
            l.handle_key(key(KeyCode::Up), 3),
            KeyAction::Redraw
        ));
        assert_eq!(l.focus, Focus::Item(2)); // nearest item
        l.handle_key(key(KeyCode::Up), 3);
        l.handle_key(key(KeyCode::Up), 3);
        assert_eq!(l.focus, Focus::Item(0));
        l.handle_key(key(KeyCode::Up), 3); // clamps at the top
        assert_eq!(l.focus, Focus::Item(0));
        l.focus = Focus::Item(2);
        l.handle_key(key(KeyCode::Down), 3); // past the last item
        assert_eq!(l.focus, Focus::Composer);
    }

    #[test]
    fn inline_edit_saves_the_full_text() {
        let mut l = live(80, 24);
        l.sync_queue(&["fix bug".into()]);
        l.focus = Focus::Item(0);
        assert!(matches!(
            l.handle_key(key(KeyCode::Enter), 1),
            KeyAction::BeginEdit
        ));
        l.begin_edit("fix bug"); // the loop seeds from the full queue text
        assert_eq!(l.mode(), Mode::Edit);
        for ch in " now".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 1);
        }
        assert!(matches!(
            l.handle_key(key(KeyCode::Enter), 1),
            KeyAction::SaveEdit
        ));
        assert_eq!(l.take_edit(), Some((0, "fix bug now".to_string())));
    }

    #[test]
    fn inline_edit_cancel_discards_changes() {
        let mut l = live(80, 24);
        l.sync_queue(&["original".into()]);
        l.focus = Focus::Item(0);
        l.begin_edit("original");
        l.handle_key(key(KeyCode::Char('X')), 1);
        assert!(matches!(
            l.handle_key(key(KeyCode::Esc), 1),
            KeyAction::CancelEdit
        ));
        l.cancel_edit();
        assert!(l.edit.is_none());
        // The queue snapshot is untouched (the queue itself never changed).
        assert_eq!(l.previews, vec!["original".to_string()]);
    }

    #[test]
    fn delete_signals_the_loop_and_sync_reclamps_focus() {
        let mut l = live(80, 24);
        l.sync_queue(&["a".into(), "b".into()]);
        l.focus = Focus::Item(1);
        assert!(matches!(
            l.handle_key(key(KeyCode::Char('d')), 2),
            KeyAction::DeleteFocused
        ));
        // The loop removes item 2; emulate the resulting re-sync.
        l.sync_queue(&["a".into()]);
        assert_eq!(l.focus, Focus::Item(0));
        // Removing the last item drops focus back to the composer.
        l.sync_queue(&[]);
        assert_eq!(l.focus, Focus::Composer);
    }

    #[test]
    fn ctrl_d_exits_only_on_an_empty_composer() {
        let mut l = live(80, 24);
        assert!(matches!(
            l.handle_key(ctrl(KeyCode::Char('d')), 0),
            KeyAction::Exit
        ));
        // On a non-empty composer Ctrl-D forward-deletes instead of exiting.
        l.handle_key(key(KeyCode::Char('x')), 0);
        l.handle_key(ctrl(KeyCode::Char('a')), 0); // caret to line start
        assert!(matches!(
            l.handle_key(ctrl(KeyCode::Char('d')), 0),
            KeyAction::Redraw
        ));
        assert!(l.composer.is_empty());
    }

    // --- cancel / queue chords ---------------------------------------------

    #[test]
    fn escape_cancels_the_turn_and_leaves_the_draft_alone() {
        let mut l = live(80, 24);
        for ch in "half a thought".chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        assert!(matches!(
            l.handle_key(key(KeyCode::Esc), 0),
            KeyAction::CancelTurn
        ));
        // The whole point: Esc costs you nothing you typed.
        assert_eq!(l.composer.text(), "half a thought");
    }

    #[test]
    fn ctrl_enter_and_ctrl_q_hand_the_line_to_the_queue() {
        for chord in [ctrl(KeyCode::Enter), ctrl(KeyCode::Char('q'))] {
            let mut l = live(80, 24);
            for ch in "run the tests".chars() {
                l.handle_key(key(KeyCode::Char(ch)), 0);
            }
            match l.handle_key(chord, 0) {
                KeyAction::QueueFollowUp(text) => assert_eq!(text, "run the tests"),
                other => panic!("expected a queued follow-up, got {other:?}"),
            }
            // The composer is handed over empty, like a submit.
            assert!(l.composer.is_empty());
            // …and the line is recallable with Up, like any other submission.
            assert_eq!(l.history.prev(""), Some("run the tests".to_string()));
        }
    }

    #[test]
    fn alt_up_pulls_a_queued_item_back_only_when_nothing_is_typed() {
        let mut l = live(80, 24);
        assert!(matches!(
            l.handle_key(alt(KeyCode::Up), 1),
            KeyAction::PullQueued
        ));
        // With a draft open, pulling would silently overwrite it — so it doesn't.
        l.handle_key(key(KeyCode::Char('x')), 1);
        assert!(matches!(l.handle_key(alt(KeyCode::Up), 1), KeyAction::None));
        assert_eq!(l.composer.text(), "x");
    }

    // --- paste --------------------------------------------------------------

    #[test]
    fn a_dropped_paths_trailing_newline_stays_a_separator() {
        let mut l = live(80, 24);
        // A drag-dropped path (with a trailing newline the terminal appends):
        // that newline is the drop's delimiter, not a line the user wants.
        l.insert_paste("/tmp/My\\ Shot.png\n");
        assert_eq!(l.composer.take(), "/tmp/My\\ Shot.png ");
    }

    #[test]
    fn a_multi_line_paste_keeps_its_lines() {
        let mut l = live(80, 24);
        l.insert_paste("fn main() {\r\n    println!(\"hi\");\n}");
        // The composer is multi-line: a pasted snippet keeps its shape (and a
        // CRLF paste doesn't leave stray carriage returns behind).
        assert_eq!(l.composer.text(), "fn main() {\n    println!(\"hi\");\n}");
        assert_eq!(l.composer.lines().len(), 3);
    }

    #[test]
    fn a_bulky_paste_collapses_to_a_chip_that_expands_at_submit() {
        let mut l = live(80, 24);
        let dump = (0..40)
            .map(|i| format!("stack frame {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        l.insert_paste(&format!("why?\n{dump}"));
        let text = l.composer.text();
        // One tidy line in the composer, not 41 rows of stack trace…
        assert!(text.contains("[Paste #"), "no chip: {text}");
        assert!(text.contains("+41 lines"), "size missing: {text}");
        assert!(!text.contains("stack frame 7"), "raw paste leaked: {text}");
        // …and the model still gets every line of it at submit.
        let expanded = composer::expand_pastes(&text);
        assert!(expanded.contains("stack frame 39"), "lost text: {expanded}");
        assert!(expanded.starts_with("why?\n"), "lost context: {expanded}");
    }

    #[test]
    fn pasted_image_path_becomes_a_chip_that_resolves_back() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("screen.png");
        std::fs::write(&img, [7, 7, 7]).unwrap();

        let mut l = live(80, 24);
        l.insert_paste(&format!("look at {}\n", img.display()));
        let text = l.composer.take();
        // The raw path is hidden behind an `[Image #N]` chip…
        assert!(!text.contains("screen.png"), "path leaked: {text}");
        assert!(text.starts_with("look at [Image #"), "no chip: {text}");
        // …and the chip resolves back to the file at submit time.
        let (attachments, _) = crate::media::resolve_labels(&text);
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].filename, "screen.png");
    }

    #[test]
    fn media_drop_delivered_as_key_events_becomes_a_chip_once_settled() {
        let dir = tempfile::tempdir().unwrap();
        for (name, chip) in [
            ("screen shot.png", "[Image #"),
            ("the paper.pdf", "[PDF #"),
            ("demo clip.mov", "[Video #"),
            // macOS screenshot naming: U+202F before "PM", which the terminal
            // leaves unescaped in the drop.
            ("Screenshot 2026-07-17 at 9.55.10\u{202f}PM.png", "[Image #"),
        ] {
            let file = dir.path().join(name);
            std::fs::write(&file, [7, 7, 7]).unwrap();
            let dropped = file.display().to_string().replace(' ', "\\ ");

            let mut l = live(80, 24);
            for ch in dropped.chars() {
                l.handle_key(key(KeyCode::Char(ch)), 0);
            }
            // Mid-burst nothing collapses (a prefix of the path may itself
            // name a file); the deferred check runs once input settles.
            assert!(l.media_check_due().is_some(), "no deferred check pending");
            l.media_check = Some(std::time::Instant::now()); // settle now
            assert!(l.tick_media_check(), "settled check should rewrite");
            let text = l.composer.take();

            assert!(!text.contains("shot"), "path leaked: {text}");
            assert!(text.starts_with(chip), "no {chip} chip: {text}");
            let (attachments, _) = crate::media::resolve_labels(&text);
            assert_eq!(attachments.len(), 1);
            assert_eq!(attachments[0].filename, name);
        }
    }

    #[test]
    fn burst_drop_never_chips_a_strict_prefix_of_the_dropped_path() {
        // `photo.png` exists AND is a strict prefix of the dropped
        // `photo.png\ copy.png` — collapsing per keystroke would chip the
        // prefix mid-burst and attach the wrong file.
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("photo.png");
        std::fs::write(&prefix, [7]).unwrap();
        let full = dir.path().join("photo.png copy.png");
        std::fs::write(&full, [7, 7]).unwrap();
        let dropped = full.display().to_string().replace(' ', "\\ ");

        let mut l = live(80, 24);
        for ch in dropped.chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
            assert!(
                !l.composer.text().contains("[Image #"),
                "chipped mid-burst at {:?}",
                l.composer.text()
            );
        }
        l.media_check = Some(std::time::Instant::now()); // settle now
        assert!(l.tick_media_check());
        let text = l.composer.take();
        let (attachments, _) = crate::media::resolve_labels(&text);
        assert_eq!(attachments.len(), 1);
        assert_eq!(
            attachments[0].filename, "photo.png copy.png",
            "must attach the full dropped file, not its prefix: {text}"
        );
    }

    #[test]
    fn typing_a_space_after_a_media_path_chips_it_immediately() {
        // A delimiter proves the path is complete — no settle wait needed.
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("shot.png");
        std::fs::write(&img, [7]).unwrap();

        let mut l = live(80, 24);
        for ch in img.display().to_string().chars() {
            l.handle_key(key(KeyCode::Char(ch)), 0);
        }
        l.handle_key(key(KeyCode::Char(' ')), 0);
        let text = l.composer.take();
        assert!(text.starts_with("[Image #"), "no immediate chip: {text}");
        assert!(
            l.media_check_due().is_none(),
            "delimiter should clear the deferral"
        );
    }

    #[test]
    fn paste_targets_the_inline_editor_while_editing() {
        let mut l = live(80, 24);
        l.sync_queue(&["x".into()]);
        l.focus = Focus::Item(0);
        l.begin_edit("x");
        l.insert_paste("yz");
        assert_eq!(l.take_edit(), Some((0, "xyz".to_string())));
    }

    #[test]
    fn empty_queue_keeps_focus_on_composer() {
        let mut l = live(80, 24);
        l.sync_queue(&[]);
        l.handle_key(key(KeyCode::Up), 0);
        assert_eq!(l.focus, Focus::Composer);
        assert_eq!(l.mode(), Mode::Compose);
    }
}
