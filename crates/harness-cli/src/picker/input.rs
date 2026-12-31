//! A card-framed single-line input prompt — the free-text sibling of the
//! selection card. Used for secrets (`/auth`, the Brave key) with masked echo
//! so a pasted key never lands in the terminal scrollback or prompt history.
//!
//! Arrows edit in place, Enter submits, Esc/Ctrl-C cancels, Ctrl-U clears.
//! Pasted text is captured atomically (bracketed paste) with stray newlines
//! dropped, so a trailing one doesn't submit a half-entered value. Blocking,
//! like `picker::select` — call from a blocking context.

use std::io::{self, IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{cursor, terminal};

use crate::live::LineInput;
use crate::theme::Ui;

use super::card::{card_rules, clear_block, draw_block};

/// What the input card asks for and how it presents itself.
pub(crate) struct CardInputSpec<'a> {
    /// The `[chip]` label on the card's top rule (e.g. "Authenticate").
    pub(crate) header: &'a str,
    /// The bold ask ("Paste your Oxen API key for hub.oxen.ai").
    pub(crate) title: &'a str,
    /// Dim helper lines under the title (where to get one, where it's stored).
    pub(crate) help: &'a [String],
    /// The input row's prompt label (e.g. "key ❯").
    pub(crate) prompt: &'a str,
    /// The initial text, with the cursor at its end. Enter accepts it as-is.
    pub(crate) initial: &'a str,
    /// Echo typed characters as `•` and never print the value afterwards.
    pub(crate) mask: bool,
    /// The collapsed one-line echo after the card closes (e.g. "🔑 Oxen API
    /// key:") — followed by what happened, never the masked value itself.
    pub(crate) collapse_label: &'a str,
}

/// How the input card closed. Cancel (Esc/Ctrl-C) and skip (Enter on an empty
/// value) are distinct on purpose: a multi-card flow treats cancel as "abort
/// the whole flow" and skip as "leave this piece as it is".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CardInput {
    /// Enter on a non-empty value.
    Entered(String),
    /// Enter on an empty value, or stdin/stdout isn't a terminal.
    Skipped,
    /// Esc or Ctrl-C.
    Cancelled,
}

impl CardInput {
    /// The entered value, treating skip and cancel alike (for single-card
    /// callers with no flow to abort).
    pub(crate) fn entered(self) -> Option<String> {
        match self {
            CardInput::Entered(v) => Some(v),
            CardInput::Skipped | CardInput::Cancelled => None,
        }
    }
}

/// Show the card and read one line.
pub(crate) fn card_input(ui: &Ui, spec: &CardInputSpec) -> io::Result<CardInput> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(CardInput::Skipped);
    }
    let _guard = InputGuard::enter()?;
    let mut out = io::stdout();

    let mut value = LineInput::new(spec.initial);
    let mut prev_lines = 0usize;
    let entered = loop {
        let width = terminal::size().map(|(w, _)| w as usize).unwrap_or(80);
        let lines = render_card(ui, spec, &value, width);
        prev_lines = draw_block(&mut out, &lines, prev_lines)?;

        match event::read()? {
            Event::Paste(text) => value.paste(&text),
            Event::Key(k) if k.kind == KeyEventKind::Repeat => value.edit(k.code, k.modifiers),
            Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Esc => break None,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break None,
                KeyCode::Enter => break Some(value.text().trim().to_string()),
                _ => value.edit(k.code, k.modifiers),
            },
            _ => {}
        }
    };
    clear_block(&mut out, prev_lines)?;
    let result = match entered {
        Some(v) if !v.is_empty() => CardInput::Entered(v),
        Some(_) => CardInput::Skipped,
        None => CardInput::Cancelled,
    };
    // Collapse the card to a single line echoing what happened. A masked value
    // is described by length only; a plain one is echoed back.
    let outcome = match &result {
        CardInput::Entered(v) => {
            if spec.mask {
                ui.dim(&format!("entered ({} characters)", v.chars().count()))
            } else {
                ui.cream(v)
            }
        }
        CardInput::Skipped => ui.dim("skipped"),
        CardInput::Cancelled => ui.dim("cancelled"),
    };
    write!(
        out,
        "  {} {} {outcome}\r\n",
        ui.accent("│"),
        ui.cream(spec.collapse_label)
    )?;
    out.flush()?;
    Ok(result)
}

/// Restores cooked mode, bracketed paste, and the cursor on any exit path.
pub(crate) struct InputGuard;

// Legacy Windows consoles cannot report bracketed pastes. Cursor restoration
// and the rest of the picker still work on those consoles.
pub(crate) fn bracketed_paste(enable: bool) -> io::Result<()> {
    #[cfg(windows)]
    if !crossterm::Command::is_ansi_code_supported(&event::EnableBracketedPaste) {
        return Ok(());
    }
    if enable {
        crossterm::execute!(io::stdout(), event::EnableBracketedPaste)
    } else {
        crossterm::execute!(io::stdout(), event::DisableBracketedPaste)
    }
}

impl InputGuard {
    pub(crate) fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        bracketed_paste(true)?;
        crossterm::execute!(io::stdout(), cursor::Hide)?;
        Ok(guard)
    }
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        // Best effort on early exits, including a failed card draw.
        if let Err(e) = terminal::disable_raw_mode() {
            eprintln!("Unable to restore terminal input ({e})");
        }
        if let Err(e) = bracketed_paste(false) {
            eprintln!("Unable to restore paste mode ({e})");
        }
        if let Err(e) = crossterm::execute!(io::stdout(), cursor::Show) {
            eprintln!("Unable to restore terminal cursor ({e})");
        }
    }
}

/// The input card: title, helper lines, the (possibly bullet-masked) input row
/// with a caret, and the key hints, laid out for a `width`-column terminal.
fn render_card(ui: &Ui, spec: &CardInputSpec, value: &LineInput, width: usize) -> Vec<String> {
    let (top, bottom) = card_rules(ui, spec.header, width);
    let bar = ui.accent("│");
    let text_width = super::card::card_text_width(width);
    let room = text_width.saturating_sub(crate::width::str_width(spec.prompt) + 1);
    let shown = value.render(room, spec.mask);
    let mut lines = vec![top, format!("  {bar}")];
    lines.push(format!("  {bar}  {}", ui.strong(spec.title)));
    for help in spec.help {
        for line in super::wrap(help, text_width) {
            lines.push(format!("  {bar}  {}", ui.dim(&line)));
        }
    }
    lines.push(format!("  {bar}"));
    lines.push(format!("  {bar}  {} {shown}", ui.brown(spec.prompt)));
    lines.push(format!("  {bar}"));
    for hint in super::wrap(
        "←/→ move · enter save · esc cancel · ctrl-u clear",
        text_width,
    ) {
        lines.push(format!("  {bar}  {}", ui.dim(&hint)));
    }
    lines.push(bottom);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec<'a>(help: &'a [String], mask: bool) -> CardInputSpec<'a> {
        CardInputSpec {
            header: "Authenticate",
            title: "Paste your Oxen API key for hub.oxen.ai",
            help,
            prompt: "key ❯",
            initial: "",
            mask,
            collapse_label: "🔑 Oxen API key:",
        }
    }

    #[test]
    fn edit_a_suggested_name_without_retyping_the_second_model() {
        let mut name = LineInput::new("GPT + DeepSeek");
        for _ in 0..12 {
            name.edit(KeyCode::Left, KeyModifiers::NONE);
        }
        name.edit(KeyCode::Right, KeyModifiers::NONE);
        for c in " 6.3 Astra".chars() {
            name.edit(KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert_eq!(name.text(), "GPT 6.3 Astra + DeepSeek");
        assert!(name
            .render(60, false)
            .contains("Astra\x1b[7m \x1b[0m+ DeepSeek"));
    }

    #[test]
    fn editing_and_paste_respect_character_boundaries_and_clear_resets_the_cursor() {
        let mut name = LineInput::new("星⚡ + Coder");
        name.edit(KeyCode::Home, KeyModifiers::NONE);
        name.edit(KeyCode::Delete, KeyModifiers::NONE);
        name.edit(KeyCode::Right, KeyModifiers::NONE);
        name.edit(KeyCode::Backspace, KeyModifiers::NONE);
        name.paste("天\r\n王");
        assert_eq!(name.text(), "天王 + Coder");
        name.edit(KeyCode::End, KeyModifiers::NONE);
        name.edit(KeyCode::Left, KeyModifiers::NONE);
        name.edit(KeyCode::Char('u'), KeyModifiers::CONTROL);
        name.paste("New");
        assert_eq!(name.text(), "New");
    }

    #[test]
    fn card_text_is_literal_even_when_it_looks_like_a_chat_attachment() {
        let mut name = LineInput::new("[Image #1]");
        name.edit(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(name.text(), "[Image #1");
    }

    #[test]
    fn long_inputs_keep_the_caret_visible_and_secrets_masked_mid_line() {
        let mut name = LineInput::new("long name before 星!");
        name.edit(KeyCode::Left, KeyModifiers::NONE);
        name.edit(KeyCode::Left, KeyModifiers::NONE);
        let shown = name.render(10, false);
        assert!(shown.contains("\x1b[7m星\x1b[0m"));
        assert!(crate::width::display_width(&shown) <= 10);
        let masked = name.render(10, true);
        assert!(masked.contains("\x1b[7m•\x1b[0m"));
        assert!(!masked.contains('星'));
        assert!(!masked.contains('!'));
        name.edit(KeyCode::End, KeyModifiers::NONE);
        assert_eq!(name.render(5, true), "••••\x1b[7m \x1b[0m");
    }

    #[test]
    fn masked_card_shows_bullets_and_never_the_value() {
        let ui = Ui::plain();
        let help = vec!["Get one at https://hub.oxen.ai/settings".to_string()];
        let lines = render_card(&ui, &spec(&help, true), &LineInput::new("sk-abc"), 80);
        let joined = lines.join("\n");
        assert!(joined.contains("hub.oxen.ai"));
        assert!(joined.contains("••••••"));
        assert!(joined.contains("esc cancel"));
        assert!(!joined.contains("sk-"), "masked value must never echo");
    }

    #[test]
    fn long_model_summaries_fit_the_name_card() {
        let help = [format!("implement · {}", "x".repeat(90))];
        let mut spec = spec(&help, false);
        spec.title = "Name this combo";
        let lines = render_card(&Ui::plain(), &spec, &LineInput::new("Planner + Coder"), 54);
        assert!(
            lines
                .iter()
                .all(|line| crate::width::display_width(line) < 54),
            "{lines:?}"
        );
    }

    #[test]
    fn plain_card_echoes_the_value_and_windows_a_long_one() {
        let ui = Ui::plain();
        let lines = render_card(&ui, &spec(&[], false), &LineInput::new("hello"), 80);
        assert!(lines.join("\n").contains("hello"));
        let long = "x".repeat(500);
        let lines = render_card(&ui, &spec(&[], false), &LineInput::new(&long), 80);
        for line in &lines {
            assert!(
                crate::width::display_width(line) < 80,
                "input row must not soft-wrap: {} chars",
                line.chars().count()
            );
        }
    }
}
