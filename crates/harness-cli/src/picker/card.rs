//! The card skin and terminal mechanics of the picker: raw-mode ownership,
//! the framed "card" rendering, and the redraw-in-place block drawing shared
//! with the other card-style prompts (`picker::input`).

use std::io::{self, IsTerminal, Write};

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use crossterm::{cursor, queue, terminal};

use crate::screen::behind::{self, Keep};
use crate::theme::Ui;

use super::core::{on_key, one_line, truncate, wrap, Choice, Outcome, Question, State};

/// Present one question and collect the user's selection.
///
/// Returns the chosen label(s) — or free text typed into the "✎" row — or
/// `None` if the user cancelled or there's no interactive terminal.
pub fn select(
    ui: &Ui,
    header: &str,
    question: &str,
    options: &[Choice],
    multi: bool,
) -> io::Result<Option<Vec<String>>> {
    run(
        ui,
        header,
        question,
        options,
        multi,
        State::new(options.len()),
    )
}

/// A fixed set of rows with existing selections. At least one must remain checked.
pub fn checklist<const N: usize>(
    ui: &Ui,
    header: &str,
    question: &str,
    options: &[Choice; N],
    checked: &[bool; N],
) -> io::Result<Option<Vec<String>>> {
    run(
        ui,
        header,
        question,
        options,
        true,
        State::checklist(checked),
    )
}

fn run(
    ui: &Ui,
    header: &str,
    question: &str,
    options: &[Choice],
    multi: bool,
    state: State,
) -> io::Result<Option<Vec<String>>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || options.is_empty() {
        return Ok(None);
    }
    terminal::enable_raw_mode()?;
    let _guard = RawModeGuard;
    let mut out = io::stdout();
    queue!(out, cursor::Hide)?;
    out.flush()?;
    let q = Question {
        header,
        question,
        options,
        multi,
    };
    prompt_one(ui, &mut out, &q, state)
}

/// Restores cooked mode + the cursor when the picker exits (any path).
pub(super) struct RawModeGuard;

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = crossterm::execute!(io::stdout(), cursor::Show);
    }
}

fn prompt_one(
    ui: &Ui,
    out: &mut io::Stdout,
    q: &Question,
    mut state: State,
) -> io::Result<Option<Vec<String>>> {
    let mut prev_lines = 0usize;

    loop {
        let (width, height) = terminal::size()
            .map(|(w, h)| (w as usize, h as usize))
            .unwrap_or((80, 24));
        let (lines, keep) = render(ui, q, &state, width, height);
        prev_lines = draw_card(out, &lines, prev_lines, keep)?;

        let Some(key) = read_key()? else { continue };
        match on_key(q, &mut state, key) {
            Outcome::Continue => {}
            Outcome::Cancel => {
                clear_block(out, prev_lines)?;
                return Ok(None);
            }
            Outcome::Submit(selected) => {
                finish(ui, out, q, &selected, prev_lines)?;
                return Ok(Some(selected));
            }
        }
    }
}

/// Render the question as a framed "card" so it stands out from the surrounding
/// conversation: an accent top rule labelled with the question's header, an
/// accent bar down the left of every line, and a matching bottom rule.
///
/// Text wraps within the card's rules (at most [`CARD_MAX`] columns wide, so a
/// wide terminal still reads as a card, not a ribbon), and nothing the model
/// wrote is cut short when there's room: the question and each option's
/// description wrap onto as many rows as they need.
///
/// Every returned line must fit in `width` columns and the whole card in
/// `height` rows: the redraw ([`draw_block`]) moves the cursor up by the
/// *line count*, so a line the terminal soft-wraps — or a card taller than
/// the screen — would smear stale rows into the scrollback on every repaint.
/// When fully wrapped options don't fit, only the highlighted one wraps (the
/// rest show one truncated row each), and a list still too long scrolls
/// around the highlight. Where the question can scroll instead, [`Keep`] says
/// what of the card must not.
fn render(ui: &Ui, q: &Question, s: &State, width: usize, height: usize) -> (Vec<String>, Keep) {
    let (top, bottom) = card_rules(ui, q.header, width);
    let bar = ui.accent("│");
    let text_width = card_text_width(width);

    let mut head = vec![top, format!("  {bar}")];
    for segment in wrap(q.question, text_width) {
        head.push(format!("  {bar}  {}", ui.strong(&segment)));
    }
    head.push(format!("  {bar}"));

    let mut tail = Vec::new();
    let custom_active = s.cursor == q.options.len();
    if !s.fixed {
        let pointer = if custom_active {
            ui.accent("❯")
        } else {
            " ".into()
        };
        tail.push(format!(
            "  {bar}  {pointer}   {}",
            custom_row_text(ui, &s.input, custom_active, text_width.saturating_sub(6)),
        ));
    }
    tail.push(format!("  {bar}"));
    let hint = if s.fixed {
        "↑/↓ move · space toggle · enter confirm · esc cancel"
    } else if q.multi {
        "type your own answer · ↑/↓ move · space toggle · enter submit · esc cancel"
    } else {
        "type your own answer · ↑/↓ move · 1-9 jump · enter select · esc cancel"
    };
    for segment in wrap(hint, text_width) {
        tail.push(format!("  {bar}  {}", ui.dim(&segment)));
    }
    tail.push(bottom);

    // One row short of the screen, so the cursor's final newline never
    // scrolls the card's first row off the top.
    let budget = height.saturating_sub(1 + head.len() + tail.len());
    let option_rows = |wrap_all: bool| -> Vec<Vec<String>> {
        q.options
            .iter()
            .enumerate()
            .map(|(i, opt)| {
                let wrapped = wrap_all || i == s.cursor;
                option_lines(ui, q, s, i, opt, text_width, wrapped)
            })
            .collect()
    };
    let mut rows = option_rows(true);
    if rows.iter().map(Vec::len).sum::<usize>() > budget {
        rows = option_rows(false);
    }
    let gaps = rows.len().saturating_sub(1);
    if s.fixed && rows.iter().map(Vec::len).sum::<usize>() + gaps <= budget {
        for row in rows.iter_mut().take(gaps) {
            row.push(format!("  {bar}"));
        }
    }
    let total: usize = rows.iter().map(Vec::len).sum();
    let mut body = Vec::new();
    let from = head.len();
    let before = |rows: &[Vec<String>]| rows.iter().map(Vec::len).sum::<usize>();
    let mut focus = from + before(&rows[..s.cursor.min(rows.len())]);
    if total <= budget || rows.is_empty() {
        body.extend(rows.into_iter().flatten());
    } else {
        // Scroll: the highlighted option's rows, plus as many one-row
        // neighbours as fit beside two "n more" markers.
        let active = s.cursor.min(rows.len() - 1);
        let room = budget.saturating_sub(2 + rows[active].len());
        let window = crate::picker::centered_window(active, rows.len(), room + 1);
        let more =
            |n: usize, arrow: &str| format!("  {bar}    {}", ui.dim(&format!("{arrow} {n} more")));
        if window.start > 0 {
            body.push(more(window.start, "↑"));
        }
        let end = window.end;
        focus = from + body.len() + before(&rows[window.start..active]);
        for row in rows.drain(window) {
            body.extend(row);
        }
        if end < q.options.len() {
            body.push(more(q.options.len() - end, "↓"));
        }
    }

    head.extend(body);
    if custom_active {
        focus = head.len();
    }
    head.extend(tail);
    (head, Keep { from, focus })
}

/// The widest a card gets, rules included: past this, lines get too long to
/// read comfortably and the frame stops looking like one.
const CARD_MAX: usize = 100;

/// The columns a card's text gets: inside the `  │  ` gutter, within the
/// rule, with a one-column right margin (some terminals wrap on the last
/// column).
pub(super) fn card_text_width(width: usize) -> usize {
    card_span(width).saturating_sub(4)
}

/// How wide the card's rules run, from the corner glyph on.
fn card_span(width: usize) -> usize {
    width.saturating_sub(4).clamp(24, CARD_MAX)
}

/// One option's rows: `❯ 1. label  — description` when it fits on a line.
/// When it doesn't and `wrapped` is set, the label and the description each
/// wrap in full, the description indented beneath the label; otherwise the
/// option keeps to one row and truncates.
fn option_lines(
    ui: &Ui,
    q: &Question,
    s: &State,
    i: usize,
    opt: &Choice,
    text_width: usize,
    wrapped: bool,
) -> Vec<String> {
    let bar = ui.accent("│");
    let active = i == s.cursor;
    let pointer = if active { ui.accent("❯") } else { " ".into() };
    let marker_text = if s.fixed {
        if s.checked[i] {
            "☑".into()
        } else {
            "☐".into()
        }
    } else if q.multi {
        // A checked row carries its position in the answer, so an ordered
        // multi-select (a fallback chain) shows the order being built.
        match s.order.iter().position(|&j| j == i) {
            Some(n) => format!("◉{}", n + 1),
            None => "◯".to_string(),
        }
    } else {
        format!("{}.", i + 1)
    };
    let marker = if q.multi && s.checked[i] {
        ui.green(&marker_text)
    } else {
        ui.dim(&marker_text)
    };
    let style_label = |t: &str| if active { ui.strong(t) } else { ui.cream(t) };
    // `❯ 1. ` before the label: pointer, space, marker, space.
    let lead = 3 + crate::width::str_width(&marker_text);
    let room = text_width.saturating_sub(lead).max(8);
    let label_w = crate::width::str_width(&opt.label);
    let desc = opt.description.trim();
    let has_desc = !desc.is_empty();

    // `label  — desc` on one row.
    if !has_desc && label_w <= room
        || has_desc && label_w + 4 + crate::width::str_width(desc) <= room
    {
        let padding = if s.fixed && has_desc {
            let widest = q
                .options
                .iter()
                .map(|o| crate::width::str_width(&o.label))
                .max()
                .unwrap_or(0);
            (widest.saturating_sub(label_w)).min(room - label_w - 4 - crate::width::str_width(desc))
        } else {
            0
        };
        let desc = if has_desc {
            ui.dim(&format!("— {desc}"))
        } else {
            String::new()
        };
        return vec![format!(
            "  {bar}  {pointer} {marker} {}  {:padding$}{desc}",
            style_label(&opt.label),
            ""
        )];
    }

    if wrapped {
        let indent = " ".repeat(lead);
        let mut lines: Vec<String> = wrap(&opt.label, room)
            .into_iter()
            .enumerate()
            .map(|(n, seg)| {
                if n == 0 {
                    format!("  {bar}  {pointer} {marker} {}", style_label(&seg))
                } else {
                    format!("  {bar}  {indent}{}", style_label(&seg))
                }
            })
            .collect();
        if has_desc {
            lines.extend(
                wrap(desc, room)
                    .into_iter()
                    .map(|seg| format!("  {bar}  {indent}{}", ui.dim(&seg))),
            );
        }
        return lines;
    }

    // One truncated row: label + desc share the room; the label wins but
    // never all of it.
    let budget = room.saturating_sub(2);
    let label_cap = if has_desc {
        budget.saturating_sub(12).max(6).min(budget)
    } else {
        budget
    };
    let label_text = truncate(&opt.label, label_cap.max(1));
    let desc_cap = budget.saturating_sub(crate::width::str_width(&label_text) + 2);
    let desc = if has_desc && desc_cap >= 4 {
        ui.dim(&format!("— {}", truncate(desc, desc_cap)))
    } else {
        String::new()
    };
    vec![format!(
        "  {bar}  {pointer} {marker} {}  {desc}",
        style_label(&label_text)
    )]
}

/// The "✎" row: a placeholder until typing starts, then the draft with a
/// caret. A draft longer than `cap` shows its tail, so the cursor's
/// neighborhood stays visible while editing.
fn custom_row_text(ui: &Ui, input: &str, active: bool, cap: usize) -> String {
    if input.is_empty() {
        return ui.dim("✎ Type your own answer…");
    }
    let cap = cap.max(8);
    let shown = crate::width::fit_tail(input, cap);
    let caret = if active {
        ui.accent("▏")
    } else {
        String::new()
    };
    format!("{} {}{caret}", ui.dim("✎"), ui.cream(&shown))
}

/// The accent-colored top (labelled with the header) and bottom rules that frame
/// the question card, sized to the terminal width. Shared with the other
/// card-style prompts (`picker::input`).
pub(crate) fn card_rules(ui: &Ui, header: &str, width: usize) -> (String, String) {
    let label = if header.trim().is_empty() {
        "Question".to_string()
    } else {
        format!("[{header}]")
    };
    let span = card_span(width);
    let head = format!("╭─ {label} ");
    let top = format!(
        "{head}{}",
        "─".repeat(span.saturating_sub(crate::width::str_width(&head)))
    );
    let bottom = format!("╰{}", "─".repeat(span.saturating_sub(1)));
    (
        format!("  {}", ui.accent(&top)),
        format!("  {}", ui.accent(&bottom)),
    )
}

pub(super) fn finish(
    ui: &Ui,
    out: &mut io::Stdout,
    q: &Question,
    selected: &[String],
    prev_lines: usize,
) -> io::Result<()> {
    let width = terminal::size().map(|(w, _)| w as usize).unwrap_or(80);
    let mut answered = question_echo(ui, q.header, q.question, width);
    answered.push(format!(
        "  {} {} {}",
        ui.accent("│"),
        ui.green("✓ chosen:"),
        ui.cream(&selected.join(", "))
    ));
    if behind::add(&answered) {
        return Ok(());
    }
    clear_block(out, prev_lines)?;
    for line in answered {
        write!(out, "{line}\r\n")?;
    }
    out.flush()
}

/// How many rows the collapsed question may keep in the scrollback: enough
/// for any question a person wrote, while an approval's long command block
/// still collapses to a glance.
const ECHO_MAX_LINES: usize = 4;

/// The collapsed rows left behind once a choice is made: the accent bar (so
/// it still reads as the same card), the header chip, and the question
/// flattened and wrapped within the card's width — whole, up to
/// [`ECHO_MAX_LINES`] rows, so the scrollback records what was answered. A
/// multi-line question (an approval's command block) must never be written
/// raw here: in raw mode each bare `\n` staircases the rows that follow, and
/// a row wider than the terminal soft-wraps under the next prompt's redraw
/// math.
fn question_echo(ui: &Ui, header: &str, question: &str, width: usize) -> Vec<String> {
    let chip_text = if header.trim().is_empty() {
        String::new()
    } else {
        format!("[{header}] ")
    };
    // "  │ " is 4 columns; the text keeps to the card's width.
    let cap = card_span(width)
        .min(width.saturating_sub(1))
        .saturating_sub(2)
        .max(8);
    let flat = format!("{chip_text}{}", one_line(question));
    let mut segments = wrap(&flat, cap);
    if segments.len() > ECHO_MAX_LINES {
        segments.truncate(ECHO_MAX_LINES);
        if let Some(last) = segments.last_mut() {
            *last = crate::width::fit(&format!("{last} …"), cap);
        }
    }
    segments
        .into_iter()
        .enumerate()
        .map(|(n, seg)| {
            let text = match seg.strip_prefix(chip_text.as_str()) {
                Some(rest) if n == 0 && !chip_text.is_empty() => {
                    format!("{} {}", ui.accent(chip_text.trim_end()), ui.cream(rest))
                }
                _ => ui.cream(&seg),
            };
            format!("  {} {text}", ui.accent("│"))
        })
        .collect()
}

/// Redraw a block of lines in place: move up over the previous frame, clear
/// down, and print the new one — held as one synchronized frame (mode 2026)
/// so the clear is never visible on its own. Returns the new frame's line
/// count.
pub(crate) fn draw_block(out: &mut io::Stdout, lines: &[String], prev: usize) -> io::Result<usize> {
    // Without options of its own to keep, the end is what is being answered.
    let end = lines.len().saturating_sub(1);
    let from = lines.len() / 2;
    draw_card(out, lines, prev, Keep { from, focus: end })
}

pub(super) fn draw_card(
    out: &mut io::Stdout,
    lines: &[String],
    prev: usize,
    keep: Keep,
) -> io::Result<usize> {
    if behind::draw(out, lines, keep)? {
        return Ok(lines.len());
    }
    write!(out, "{}", crate::ansi::SYNC_BEGIN)?;
    if prev > 0 {
        queue!(
            out,
            cursor::MoveToPreviousLine(prev as u16),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        )?;
    }
    for line in lines {
        write!(out, "{line}\r\n")?;
    }
    write!(out, "{}", crate::ansi::SYNC_END)?;
    out.flush()?;
    Ok(lines.len())
}

/// Erase a previously drawn block (see [`draw_block`]).
pub(crate) fn clear_block(out: &mut io::Stdout, prev: usize) -> io::Result<()> {
    if behind::draw(out, &[], Keep::default())? {
        return Ok(());
    }
    if prev > 0 {
        queue!(
            out,
            cursor::MoveToPreviousLine(prev as u16),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        )?;
        out.flush()?;
    }
    Ok(())
}

pub(crate) fn read_key() -> io::Result<Option<KeyEvent>> {
    let event = event::read()?;
    if behind::scroll(&event) {
        return Ok(None);
    }
    match event {
        // Windows reports key release events too; act only on presses.
        Event::Key(k) if k.kind == KeyEventKind::Press => Ok(Some(k)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    fn card(ui: &Ui, q: &Question, s: &State, width: usize, height: usize) -> Vec<String> {
        let (lines, keep) = render(ui, q, s, width, height);
        assert!(keep.from <= keep.focus && keep.focus < lines.len());
        assert!(
            lines[keep.focus].contains('❯'),
            "the highlight is on the row to keep: {lines:?}"
        );
        lines
    }

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::super::core::Outcome;
    use super::*;

    fn options() -> Vec<Choice> {
        vec![
            Choice::new("SQLite", "Embedded, zero-config"),
            Choice::new("Postgres", "Server, scales further"),
        ]
    }

    fn question<'a>(
        header: &'a str,
        prompt: &'a str,
        options: &'a [Choice],
        multi: bool,
    ) -> Question<'a> {
        Question {
            header,
            question: prompt,
            options,
            multi,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_str(q: &Question, s: &mut State, text: &str) {
        for c in text.chars() {
            assert!(matches!(
                on_key(q, s, key(KeyCode::Char(c))),
                Outcome::Continue
            ));
        }
    }

    #[test]
    fn render_shows_chip_options_and_pointer() {
        let ui = Ui::plain();
        let opts = options();
        let q = question("Storage", "Which backend?", &opts, false);
        let lines = card(&ui, &q, &State::new(opts.len()), 80, 40);
        let joined = lines.join("\n");
        assert!(joined.contains("[Storage]"));
        assert!(joined.contains("Which backend?"));
        assert!(joined.contains("SQLite"));
        assert!(joined.contains("Type your own answer"));
        assert!(lines
            .iter()
            .any(|l| l.contains('❯') && l.contains("SQLite")));
    }

    #[test]
    fn render_shows_the_typed_draft_with_a_caret() {
        let ui = Ui::plain();
        let opts = options();
        let q = question("Location", "Where?", &opts, false);
        let mut s = State::new(opts.len());
        type_str(&q, &mut s, "fort laramie");
        let lines = card(&ui, &q, &s, 80, 40);
        let pen_row = lines
            .iter()
            .find(|l| l.contains("fort laramie"))
            .expect("the draft should render in the ✎ row");
        assert!(pen_row.contains('▏'), "active draft shows a caret");
        assert!(!lines.join(" ").contains("Type your own answer…"));
    }

    #[test]
    fn render_frames_the_question_as_a_card() {
        let ui = Ui::plain();
        let opts = options();
        let q = question("Storage", "Which backend?", &opts, false);
        let lines = card(&ui, &q, &State::new(opts.len()), 80, 40);
        // Top + bottom rules and a left bar on the content make it a distinct card.
        assert!(lines.first().unwrap().contains("╭─"));
        assert!(lines.last().unwrap().contains('╰'));
        assert!(lines
            .iter()
            .any(|l| l.contains("│") && l.contains("Which backend?")));
    }

    #[test]
    fn checklist_aligns_descriptions_and_only_spaces_rows_when_they_fit() {
        let opts = ["plan", "implement", "review"].map(|label| Choice::new(label, "TBD"));
        let q = question("Steps", "Choose steps", &opts, true);
        let mut s = State::checklist(&[true, true, false]);
        s.cursor = 1;
        for (height, spacing) in [(24, 2), (11, 1)] {
            let lines = card(&Ui::plain(), &q, &s, 80, height);
            assert!(lines.len() < height);
            let rows: Vec<_> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.contains("TBD"))
                .collect();
            assert_eq!(rows.len(), 3);
            for pair in rows.windows(2) {
                assert_eq!(pair[1].0 - pair[0].0, spacing);
                assert_eq!(
                    crate::width::str_width(pair[0].1),
                    crate::width::str_width(pair[1].1)
                );
            }
        }
    }

    #[test]
    fn checklist_preserves_one_or_more_choices_in_display_order() {
        let opts = options();
        let q = question("Steps", "Choose steps", &opts, true);
        let mut s = State::checklist(&[true, false]);
        let lines = card(&Ui::plain(), &q, &s, 80, 40).join("\n");
        assert!(lines.contains("☑") && lines.contains("☐"));
        assert!(!lines.contains("type your own"));
        type_str(&q, &mut s, " x");
        assert_eq!(s.checked, [true, false]);
        assert!(s.input.is_empty());
        on_key(&q, &mut s, key(KeyCode::Up));
        assert_eq!(s.cursor, 1);
        type_str(&q, &mut s, " 11");
        assert!(matches!(on_key(&q, &mut s, key(KeyCode::Enter)),
            Outcome::Submit(labels) if labels == ["SQLite", "Postgres"]));
    }

    #[test]
    fn multi_select_renders_checkboxes_and_hint() {
        let ui = Ui::plain();
        let opts = options();
        let q = question("Storage", "Which?", &opts, true);
        let mut s = State::new(opts.len());
        s.cursor = 1;
        s.toggle(0);
        let lines = card(&ui, &q, &s, 80, 40);
        let joined = lines.join("\n");
        // A checked row shows its position in the answer, so an ordered
        // multi-select reads back the chain being built.
        assert!(joined.contains("◉1"));
        assert!(joined.contains('◯'));
        assert!(joined.contains("space toggle"));
    }

    #[test]
    fn every_rendered_line_fits_the_terminal_width() {
        // A soft-wrapped line breaks the redraw math (MoveToPreviousLine counts
        // logical lines), smearing stale card rows into the scrollback on every
        // repaint. Long questions must wrap, long labels truncate, and a long
        // draft shows only its tail.
        let ui = Ui::plain();
        let opts = vec![
            Choice::new(
                "A rather long option label that keeps going well past any margin",
                "and a description that is itself long enough to need truncation for sure",
            ),
            Choice::new("Short", "brief"),
        ];
        let long_question = "Where does your trail begin? It shows as the \"Departing\" line \
             on the terminal welcome banner and on the desktop app's hero screen. Type a \
             place below, or pick a row.";
        for width in [40usize, 60, 80, 120] {
            let q = question("Location", long_question, &opts, false);
            let mut s = State::new(opts.len());
            type_str(
                &q,
                &mut s,
                "an extremely long hand-typed answer that would never fit on one row of a narrow terminal",
            );
            let lines = card(&ui, &q, &s, width, 40);
            for line in &lines {
                assert!(
                    line.chars().count() <= width,
                    "line overflows {width} cols: {line:?} ({} chars)",
                    line.chars().count()
                );
            }
            // The question is wrapped, not lost (phrases may split across
            // lines, so check for words from its start and end).
            assert!(lines.iter().any(|l| l.contains("Where does")));
            assert!(lines.iter().any(|l| l.contains("row.")));
        }
    }

    #[test]
    fn a_long_option_description_wraps_whole_inside_the_card() {
        // The screenshot case: a wide terminal, a description far longer
        // than one row. Every word must be on screen, and no row may run
        // past the card's rules.
        let ui = Ui::plain();
        let desc = "Use the published full video as ground truth, apply a documented \
             inner-crop mask, and keep the source's supplied example separately. This \
             gives a valid score for the one task that needs it.";
        let opts = vec![
            Choice::new("Allow derived inner crop", desc),
            Choice::new("Supplied pairs only", "Do not add a pair."),
        ];
        let q = question(
            "Outpainting",
            "May I create an inner-crop pair?",
            &opts,
            false,
        );
        for width in [60usize, 120, 250] {
            let lines = card(&ui, &q, &State::new(opts.len()), width, 50);
            let rule = lines[0].chars().count();
            for line in &lines {
                let w = line.chars().count();
                assert!(
                    w <= width.min(rule + 1),
                    "{w} cols past the card at {width}: {line:?}"
                );
            }
            let text = lines.join(" ");
            let words: Vec<&str> = text.split_whitespace().collect();
            for word in desc.split_whitespace() {
                assert!(words.contains(&word), "`{word}` missing at {width}");
            }
            assert!(
                !text.replace("answer…", "").contains('…'),
                "nothing truncated at {width}"
            );
        }
    }

    #[test]
    fn a_card_taller_than_the_screen_scrolls_around_the_highlight() {
        let ui = Ui::plain();
        let opts: Vec<Choice> = (0..40)
            .map(|i| {
                Choice::new(
                    format!("model-{i}"),
                    "a description long enough to wrap onto a second row at this width, surely",
                )
            })
            .collect();
        let q = question("Model", "Which one?", &opts, false);
        let mut s = State::new(opts.len());
        s.cursor = 20;
        let lines = card(&ui, &q, &s, 60, 20);
        assert!(lines.len() < 20, "{} rows on a 20-row screen", lines.len());
        let text = lines.join("\n");
        assert!(text.contains("model-20"), "the highlight stays in view");
        assert!(text.contains("↑") && text.contains("more"));
        assert!(text.contains("↓"));
        assert!(
            text.contains("Type your own answer"),
            "the ✎ row is never scrolled away"
        );
        assert!(lines.last().unwrap().contains('╰'));
    }

    #[test]
    fn collapsed_echo_keeps_the_whole_question_wrapped_in_the_card() {
        let ui = Ui::plain();
        let question = "The published outpainting example expands beyond the available \
             ground-truth video, so it cannot support a valid full-canvas score. May I \
             create a clearly labeled inner-crop pair?";
        let rows = question_echo(&ui, "Outpainting", question, 80);
        assert!(rows.len() > 1);
        assert!(rows[0].contains("[Outpainting] The published"));
        assert!(rows.last().unwrap().ends_with("inner-crop pair?"));
        assert!(rows.iter().all(|r| r.chars().count() <= 80));
    }

    #[test]
    fn collapsed_echo_is_fitted_and_capped_even_for_multi_line_questions() {
        let ui = Ui::plain();
        let question = "The agent wants to run:\n\n    cd /tmp && python3 - <<'PY'\n    import json\n    PY\n\nAllow it?";
        for width in [40usize, 80, 200] {
            let rows = question_echo(&ui, "approval", question, width);
            assert!(rows.len() <= ECHO_MAX_LINES);
            for row in &rows {
                assert!(!row.contains('\n'), "bare newline in echo: {row:?}");
                assert!(
                    row.chars().count() <= width,
                    "echo overflows {width}: {row:?}"
                );
            }
            assert!(rows[0].contains("[approval] The agent wants"), "{rows:?}");
        }
        let wide = question_echo(&ui, "approval", question, 200);
        assert!(wide.last().unwrap().ends_with("Allow it?"), "{wide:?}");
    }

    #[test]
    fn a_huge_question_echo_is_capped_with_an_ellipsis() {
        let ui = Ui::plain();
        let question = "word ".repeat(400);
        let rows = question_echo(&ui, "", &question, 80);
        assert_eq!(rows.len(), ECHO_MAX_LINES);
        assert!(rows.last().unwrap().ends_with('…'));
    }
}
