//! In-place animated status spinners (no-op when color is disabled).
//!
//! Two shapes share one rendering: [`Spinner`] owns a background thread that
//! updates a line in place (for cooked-mode commands), while [`LiveSpinner`] is
//! driven one frame at a time from the async composer loop (where a background
//! thread would fight the composer for the cursor).

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use harness_theme::spinner::{Rhythm, FRAME_MS};

use crate::almanac::seed;
use crate::width::{fit, str_width};

use super::{paint, Rgb, Ui};

/// An animated status spinner running on a background thread.
///
/// Mirrors Claude Code's approach: it updates a single line in place with ANSI
/// escapes (`\r` + clear-to-end-of-line) and hides the cursor while spinning,
/// so there is no flicker and no scrollback spam.
pub struct Spinner {
    inner: Option<Inner>,
}

struct Inner {
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<()>,
}

/// The colors + glyphs the spinner needs, captured so the background thread is
/// self-contained (doesn't borrow the `Ui`).
struct SpinnerStyle {
    glyphs: Vec<String>,
    glyph_rgb: Rgb,
    text_rgb: Rgb,
    dim_rgb: Rgb,
}

impl SpinnerStyle {
    /// Capture the colors + glyphs for a UI, or `None` when color/animation is
    /// disabled (piped output, `NO_COLOR`, `TERM=dumb`).
    fn for_ui(ui: &Ui) -> Option<SpinnerStyle> {
        if !ui.animates() {
            return None;
        }
        let pal = &ui.theme().palette;
        let mut glyphs = ui.theme().voice.spinner_glyphs.clone();
        if glyphs.is_empty() {
            glyphs.push("✶".to_string());
        }
        // A theme can mix one- and two-cell frames. Reserve the same
        // icon column throughout so the phrase stays still.
        let widest = glyphs.iter().map(|g| str_width(g)).max().unwrap_or(0);
        for glyph in &mut glyphs {
            glyph.push_str(&" ".repeat(widest - str_width(glyph)));
        }
        Some(SpinnerStyle {
            glyphs,
            glyph_rgb: pal.title.rgb(),
            text_rgb: pal.text.rgb(),
            dim_rgb: pal.muted.rgb(),
        })
    }
}

impl Spinner {
    /// Start spinning, cycling through `verbs`. Returns a no-op spinner when
    /// color/animation is disabled (e.g. piped output) or there's nothing to show.
    pub fn start(ui: &Ui, verbs: Vec<String>) -> Self {
        Self::start_with_target(ui, verbs, None)
    }

    /// Like [`Spinner::start`] but pins a `target` (file/command/query) after the
    /// verb, so a running tool shows *what* it's working on alongside the timer.
    pub fn start_with_target(ui: &Ui, verbs: Vec<String>, target: Option<String>) -> Self {
        let Some(style) = SpinnerStyle::for_ui(ui).filter(|_| !verbs.is_empty()) else {
            return Spinner { inner: None };
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle =
            thread::spawn(move || run_spinner(&stop_thread, &verbs, target.as_deref(), &style));
        Spinner {
            inner: Some(Inner { stop, handle }),
        }
    }

    /// Stop the spinner, clear its line, and restore the cursor.
    pub fn stop(self) {
        if let Some(inner) = self.inner {
            inner.stop.store(true, Ordering::Relaxed);
            let _ = inner.handle.join();
        }
    }
}

/// Build one rendered spinner frame: `glyph  verb… target  (elapsed)`, fully
/// painted. The `target` (a file/command/query) is shown dimmed after the verb
/// when present, so a running tool says *what* it's acting on.
/// One frame of the status line. With `max_cols` the verb (and target) is
/// ellipsized so the whole line fits — a line that soft-wraps would take two
/// rows where the live layout has budgeted one and corrupt every erase that
/// follows.
fn spinner_frame(
    style: &SpinnerStyle,
    verbs: &[String],
    target: Option<&str>,
    start: Instant,
    rhythm: &Rhythm,
    max_cols: Option<usize>,
) -> String {
    let glyph = &style.glyphs[rhythm.glyph_index(style.glyphs.len())];
    let verb = &verbs[rhythm.phrase_index()];
    let verb = match target {
        Some(t) if !t.is_empty() => format!("{verb}… {t}"),
        _ => format!("{verb}…"),
    };
    let time = format!("({})", elapsed(start));
    let max = max_cols.unwrap_or(usize::MAX);
    let margin = "  ";
    let icon = margin.len() + str_width(glyph);
    if max < icon {
        return String::new();
    }
    let mut line = format!("{margin}{}", paint(glyph, style.glyph_rgb));
    let room = max.saturating_sub(icon + 1);
    if room == 0 {
        return line;
    }
    let timer = 2 + str_width(&time);
    let show_time = room >= timer + 4;
    let width = if show_time { room - timer } else { room };
    line.push(' ');
    line.push_str(&paint(&fit(&verb, width), style.text_rgb));
    if show_time {
        line.push_str("  ");
        line.push_str(&paint(&time, style.dim_rgb));
    }
    line
}

fn run_spinner(stop: &AtomicBool, verbs: &[String], target: Option<&str>, style: &SpinnerStyle) {
    let mut out = io::stdout();
    let start = Instant::now();
    let mut rhythm = Rhythm::new(verbs.len(), seed());

    let _ = write!(out, "\x1b[?25l"); // hide cursor
    let _ = out.flush();

    while !stop.load(Ordering::Relaxed) {
        let line = spinner_frame(style, verbs, target, start, &rhythm, None);
        let _ = write!(out, "\r{line}\x1b[K");
        let _ = out.flush();
        rhythm.tick();
        thread::sleep(Duration::from_millis(FRAME_MS));
    }

    let _ = write!(out, "\r\x1b[K\x1b[?25h"); // clear line, show cursor
    let _ = out.flush();
}

/// A spinner driven a single frame at a time from an async loop, for the live
/// composer (where a background thread writing to stdout would fight the
/// composer for the cursor). It produces a status line on demand instead of
/// owning a thread; the caller decides when to draw and advance it.
pub(crate) struct LiveSpinner {
    style: SpinnerStyle,
    verbs: Vec<String>,
    /// An optional target (a file path, command, query…) shown after the verb so
    /// the indicator reads e.g. `Reading the trail guide… src/lib.rs (3s)`.
    target: Option<String>,
    start: Instant,
    rhythm: Rhythm,
}

impl LiveSpinner {
    /// A spinner cycling `verbs`, or `None` when there's nothing to animate.
    pub(crate) fn new(ui: &Ui, verbs: Vec<String>) -> Option<Self> {
        Self::with_target(ui, verbs, None)
    }

    /// Like [`LiveSpinner::new`] but pins a `target` (file/command/etc.) after the
    /// verb, so a running tool shows *what* it's working on alongside the timer.
    pub(crate) fn with_target(ui: &Ui, verbs: Vec<String>, target: Option<String>) -> Option<Self> {
        if verbs.is_empty() {
            return None;
        }
        let style = SpinnerStyle::for_ui(ui)?;
        let rhythm = Rhythm::new(verbs.len(), seed());
        Some(LiveSpinner {
            style,
            verbs,
            target,
            start: Instant::now(),
            rhythm,
        })
    }

    /// The current frame's status line (glyph + verb + target + elapsed),
    /// painted and fitted into `max_cols` cells (the verb and target are
    /// ellipsized), so it can never soft-wrap onto a second row.
    pub(crate) fn line_fitted(&self, max_cols: usize) -> String {
        spinner_frame(
            &self.style,
            &self.verbs,
            self.target.as_deref(),
            self.start,
            &self.rhythm,
            Some(max_cols),
        )
    }

    /// Advance one frame, rotating the verb on the same cadence as the thread.
    pub(crate) fn tick(&mut self) {
        self.rhythm.tick();
    }
}

/// Format an elapsed duration like `7s` or `1m07s`.
fn elapsed(start: Instant) -> String {
    let secs = start.elapsed().as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_frames_share_the_prompt_margin_and_never_wrap() {
        use crate::screen::doc::plain;
        use crate::width::str_width;

        let mut theme = harness_theme::Theme::default();
        for glyphs in [vec!["✶", "✦"], vec!["·", "🌙"]] {
            theme.voice.spinner_glyphs = glyphs.iter().map(|s| s.to_string()).collect();
            let ui = Ui::with(true, Arc::new(theme.clone()));
            let mut spinner = LiveSpinner::new(&ui, vec!["Reading".into()]).unwrap();
            let text_col = 3 + glyphs.iter().map(|g| str_width(g)).max().unwrap();
            for glyph in glyphs {
                let line = plain(&spinner.line_fitted(40));
                assert!(line.starts_with(&format!("  {glyph}")), "{line:?}");
                assert_eq!(str_width(line.split_once("Reading").unwrap().0), text_col);
                assert!(line.ends_with("s)"));
                for cols in 0..20 {
                    let line = plain(&spinner.line_fitted(cols));
                    assert!(str_width(&line) <= cols, "{cols}: {line:?}");
                }
                spinner.tick();
            }
        }
    }

    #[test]
    fn elapsed_formats_minutes() {
        assert_eq!(elapsed(Instant::now() - Duration::from_secs(7)), "7s");
        assert_eq!(elapsed(Instant::now() - Duration::from_secs(67)), "1m07s");
    }
}
