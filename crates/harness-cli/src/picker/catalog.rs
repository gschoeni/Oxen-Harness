//! Searchable single-model choices for /model and each stage of a combo.
//! These menus accept custom IDs, so even a partial match must leave the
//! literal ID reachable. Question and approval cards keep their own keys.

use std::io::{self, IsTerminal};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};

use crate::screen::behind::Keep;
use crate::theme::Ui;
use crate::width::{fit, fit_tail, str_width};

use super::card::{card_rules, card_text_width, clear_block, draw_card, finish};
use super::core::{Outcome, Question};
use super::{centered_window, wrap_step, Choice, InputGuard};

/// A fresh pass over the visible rows repeats the heading at the top of
/// a scrolled window. Headings never take choice indices.
pub(crate) struct ModelSections {
    enabled: bool,
    previous: Option<bool>,
}

impl ModelSections {
    /// Reserve both rows even when only one group is in view, keeping page
    /// jumps stable. On very short screens retain the inline combo prefix.
    pub(crate) fn layout(room: usize, bounds: Option<(&str, &str)>) -> (usize, Self) {
        let enabled = room >= 4
            && bounds.is_some_and(|(first, last)| {
                crate::combo::is_menu_label(first) != crate::combo::is_menu_label(last)
            });
        let page = if enabled { room - 2 } else { room };
        (
            page,
            Self {
                enabled,
                previous: None,
            },
        )
    }

    pub(crate) fn row<'a>(
        &mut self,
        ui: &Ui,
        label: &'a str,
        width: usize,
    ) -> (Option<String>, &'a str) {
        if !self.enabled {
            return (None, label);
        }
        let combo = crate::combo::is_menu_label(label);
        let heading = (self.previous.replace(combo) != Some(combo)).then(|| {
            let title = if combo { "Combos" } else { "Models" };
            let rule = "─".repeat(width.saturating_sub(title.len() + 2));
            format!("{}  {}", ui.accent(title), ui.dim(&rule))
        });
        (
            heading,
            label.strip_prefix(crate::combo::PREFIX).unwrap_or(label),
        )
    }
}

pub(crate) fn select_model(
    ui: &Ui,
    header: &str,
    question: &str,
    options: &[Choice],
) -> io::Result<Option<String>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || options.is_empty() {
        return Ok(None);
    }
    let _guard = InputGuard::enter()?;
    let mut out = io::stdout();
    crossterm::execute!(out, event::EnableMouseCapture)?;
    let _mouse = MouseCapture;
    let mut list = Catalog::new(options);
    let mut prev = 0;
    loop {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let view = list.render(ui, header, question, cols.into(), rows.into());
        prev = draw_card(&mut out, &view.lines, prev, view.keep)?;
        let input = loop {
            let input = event::read()?;
            if !matches!(&input, Event::Mouse(m) if m.kind == MouseEventKind::Moved) {
                break input;
            }
        };
        match list.handle(input, view.page) {
            Outcome::Continue => {}
            Outcome::Cancel => {
                clear_block(&mut out, prev)?;
                return Ok(None);
            }
            Outcome::Submit(selected) => {
                let q = Question {
                    header,
                    question,
                    options,
                    multi: false,
                };
                finish(ui, &mut out, &q, &selected, prev)?;
                return Ok(selected.into_iter().next());
            }
        }
    }
}

struct MouseCapture;

impl Drop for MouseCapture {
    fn drop(&mut self) {
        if let Err(e) = crossterm::execute!(io::stdout(), event::DisableMouseCapture) {
            eprintln!("Unable to restore terminal mouse input ({e})");
        }
    }
}

struct View {
    lines: Vec<String>,
    keep: Keep,
    page: usize,
}

struct Catalog<'a> {
    options: &'a [Choice],
    query: String,
    /// None is the literal ID the user typed, listed after the model matches.
    matches: Vec<Option<&'a Choice>>,
    cursor: usize,
}

impl<'a> Catalog<'a> {
    fn new(options: &'a [Choice]) -> Self {
        Self {
            options,
            query: String::new(),
            matches: options.iter().map(Some).collect(),
            cursor: 0,
        }
    }

    fn filter(&mut self) {
        let typed = self.query.trim();
        let needle = typed.to_lowercase();
        let mut matches: Vec<_> = self
            .options
            .iter()
            .filter(|row| {
                row.label.to_lowercase().contains(&needle)
                    || row.description.to_lowercase().contains(&needle)
            })
            .collect();
        // An exact model ID wins, then a combo name, then prefix matches.
        // A literal ID that would resolve to the same choice is redundant.
        let combo = format!("{}{typed}", crate::combo::PREFIX);
        let rank = |row: &&Choice| {
            if row.label == typed {
                0
            } else if row.label.eq_ignore_ascii_case(&combo) {
                1
            } else if row.label.to_lowercase().starts_with(&needle) {
                2
            } else {
                3
            }
        };
        matches.sort_by_cached_key(rank);
        let custom = !typed.is_empty() && matches.first().is_none_or(|row| rank(row) > 1);
        let combos_first = matches
            .first()
            .is_some_and(|row| crate::combo::is_menu_label(&row.label));
        // Keep the best match first without interleaving the two sections.
        matches.sort_by_key(|row| crate::combo::is_menu_label(&row.label) != combos_first);
        self.matches.clear();
        self.matches.extend(matches.into_iter().map(Some));
        if custom {
            let at = if combos_first {
                self.len()
            } else {
                self.matches.partition_point(|row| {
                    row.is_some_and(|r| !crate::combo::is_menu_label(&r.label))
                })
            };
            self.matches.insert(at, None);
        }
        self.cursor = 0;
    }

    fn len(&self) -> usize {
        self.matches.len()
    }

    fn choice(&self, i: usize) -> Option<&Choice> {
        self.matches.get(i).copied().flatten()
    }

    fn handle(&mut self, input: Event, page: usize) -> Outcome {
        let last = self.len().saturating_sub(1);
        let key = match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Mouse(m) => {
                match m.kind {
                    MouseEventKind::ScrollDown => self.cursor = (self.cursor + 1).min(last),
                    MouseEventKind::ScrollUp => self.cursor = self.cursor.saturating_sub(1),
                    _ => {}
                }
                return Outcome::Continue;
            }
            Event::Paste(text) => {
                self.query.extend(text.chars().filter(|c| !c.is_control()));
                self.filter();
                return Outcome::Continue;
            }
            _ => return Outcome::Continue,
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => return Outcome::Cancel,
            KeyCode::Esc if self.query.is_empty() => return Outcome::Cancel,
            KeyCode::Esc => self.query.clear(),
            KeyCode::Char('u') if ctrl => self.query.clear(),
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char(c) if !ctrl && !c.is_control() => {
                if self.query.is_empty() && matches!(c, '1'..='9') {
                    let index = c as usize - '1' as usize;
                    let visible = centered_window(self.cursor, self.len(), page);
                    if let Some(row) = self.choice(index).filter(|_| visible.contains(&index)) {
                        return Outcome::Submit(vec![row.label.clone()]);
                    }
                }
                self.query.push(c);
            }
            KeyCode::Enter => {
                let value = self
                    .choice(self.cursor)
                    .map_or(self.query.trim(), |row| row.label.as_str());
                return Outcome::Submit(vec![value.to_string()]);
            }
            code => {
                self.cursor = match code {
                    KeyCode::Up | KeyCode::BackTab => wrap_step(self.cursor, -1, self.len()),
                    KeyCode::Down | KeyCode::Tab => wrap_step(self.cursor, 1, self.len()),
                    KeyCode::PageUp => self.cursor.saturating_sub(page),
                    KeyCode::PageDown => (self.cursor + page).min(last),
                    KeyCode::Home => 0,
                    KeyCode::End => last,
                    _ => self.cursor,
                };
                return Outcome::Continue;
            }
        }
        self.filter();
        Outcome::Continue
    }

    fn render(&self, ui: &Ui, header: &str, question: &str, width: usize, height: usize) -> View {
        let room = card_text_width(width).min(width.saturating_sub(6));
        let bar = ui.accent("│");
        let (top, bottom) = card_rules(ui, header, width);
        let mut lines = Vec::new();
        if height >= 7 {
            lines.push(top);
        }
        if height >= 10 {
            for line in super::wrap(question, room).into_iter().take(2) {
                lines.push(format!("  {bar}  {}", ui.strong(&line)));
            }
        }
        let count = format!("{}/{}", self.cursor + 1, self.len());
        let cap = room.saturating_sub(count.len() + 5);
        let query = if self.query.is_empty() {
            ui.dim(&fit("Type to filter or enter a model ID", cap))
        } else {
            ui.cream(&fit_tail(&self.query, cap))
        };
        lines.push(format!("  {bar}  {}  {}▏", ui.accent(&count), query));
        // Allow the focused row to expand without pushing the cursor or
        // key hints out of view. Other rows always take a single line.
        let details = self
            .choice(self.cursor)
            .filter(|row| {
                height >= 11 && str_width(&row.label) + str_width(&row.description) + 10 > room
            })
            .map(|row| super::wrap(&row.description, room.saturating_sub(2)))
            .unwrap_or_default();
        let details = &details[..details.len().min(2)];
        let mut foot = Vec::new();
        if height >= 5 {
            let esc = if self.query.is_empty() {
                "esc cancel"
            } else {
                "esc clear"
            };
            let hint = if room >= 60 {
                let edit = if self.query.is_empty() {
                    "1–9 pick"
                } else {
                    "⌫ edit"
                };
                format!("↑↓ move · PgUp/PgDn · Home/End · {edit} · enter · {esc}")
            } else {
                format!("↑↓ move · enter · {esc}")
            };
            foot.push(format!("  {bar}  {}", ui.dim(&fit(&hint, room))));
        }
        if height >= 7 {
            foot.push(bottom);
        }
        let available = height
            .saturating_sub(lines.len() + foot.len() + details.len() + 1)
            .max(1);
        let label = |i| self.choice(i).map_or("Use ID", |row| row.label.as_str());
        let bounds = (self.len() > 1).then(|| (label(0), label(self.len() - 1)));
        let (mut page, mut sections) = ModelSections::layout(available, bounds);
        // Keep all nine numbered shortcuts visible before spending rows on gaps.
        if page >= 9 + 2 {
            lines.insert(lines.len() - 1, format!("  {bar}"));
            foot.insert(0, format!("  {bar}"));
            page -= 2;
        }
        let window = centered_window(self.cursor, self.len(), page);
        let from = lines.len();
        let mut keep = Keep { from, focus: from };
        for i in window {
            let selected = i == self.cursor;
            let pointer = if selected { "❯" } else { " " };
            let number = if self.query.is_empty() {
                format!("{:>2}. ", i + 1)
            } else {
                String::new()
            };
            let prefix = format!("{pointer} {number}");
            let (title, name) = sections.row(ui, label(i), room);
            if let Some(title) = title {
                lines.push(format!("  {bar}  {title}"));
            }
            let description = self
                .choice(i)
                .map_or(self.query.trim(), |row| row.description.as_str());
            let body = if selected && !details.is_empty() {
                name.to_string()
            } else {
                format!("{name}  — {description}")
            };
            if selected {
                keep.focus = lines.len();
            }
            let row = fit(&format!("{prefix}{body}"), room);
            let styled = if selected {
                if ui.colored() {
                    format!(
                        "\x1b[7m{row}{}\x1b[0m",
                        " ".repeat(room.saturating_sub(str_width(&row)))
                    )
                } else {
                    row
                }
            } else {
                ui.cream(&row)
            };
            lines.push(format!("  {bar}  {styled}"));
            if selected {
                lines.extend(
                    details
                        .iter()
                        .map(|line| format!("  {bar}    {}", ui.dim(line))),
                );
            }
        }
        lines.extend(foot);
        View { lines, keep, page }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<Choice> {
        (0..45)
            .map(|n| Choice::new(format!("model-{n}"), format!("Friendly {n} · cloud")))
            .collect()
    }

    fn press(list: &mut Catalog, code: KeyCode) -> Outcome {
        list.handle(
            Event::Key(event::KeyEvent::new(code, KeyModifiers::NONE)),
            6,
        )
    }

    #[test]
    fn model_sections_do_not_take_a_number_or_a_cursor_stop() {
        let choices = [
            Choice::new("Combo · Team", "plan → implement"),
            Choice::new(crate::combo::NEW, "choose steps"),
            Choice::new("fast", "cloud"),
            Choice::new("large", "local ← current"),
        ];
        let mut list = Catalog::new(&choices);
        let render = |list: &Catalog| list.render(&Ui::plain(), "Model or combo", "Choose", 80, 24);
        let view = render(&list);
        let shown = view.lines.join("\n");
        let combos = shown.find("Combos").expect("combo heading");
        let models = shown.find("Models").expect("model heading");
        assert!(combos < shown.find("1. Team").unwrap());
        assert!(shown.find("2. + New combo").unwrap() < models);
        assert!(models < shown.find("3. fast").unwrap());
        assert!(view.lines[view.keep.focus].contains("❯  1. Team"));
        assert!(shown.contains("← current"));
        press(&mut list, KeyCode::Down);
        press(&mut list, KeyCode::Down);
        let view = render(&list);
        assert!(view.lines[view.keep.focus].contains("❯  3. fast"));
        assert!(matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["fast"]));
        assert!(
            matches!(press(&mut list, KeyCode::Char('1')), Outcome::Submit(v) if v == ["Combo · Team"])
        );
        list.handle(Event::Paste("large".into()), 6);
        assert!(!render(&list).lines.join("\n").contains("Combos"));
        press(&mut list, KeyCode::Esc);
        assert_eq!(list.cursor, 0);
    }

    #[test]
    fn model_picker_spaces_the_prompt_and_hints_without_crowding_out_shortcuts() {
        let choices = options();
        let list = Catalog::new(&choices);
        for (height, spaced) in [(24, true), (15, false)] {
            let view = list.render(&Ui::plain(), "plan", "Choose", 80, height);
            assert_eq!(view.lines[2].trim() == "│", spaced);
            assert_eq!(view.lines[view.lines.len() - 3].trim() == "│", spaced);
            assert!(view.lines.iter().any(|line| line.contains("9. model-8")));
            assert!(view.lines.len() < height);
        }
    }

    #[test]
    fn scrolling_always_keeps_the_selected_model_in_view() {
        let choices = options();
        let mut list = Catalog::new(&choices);
        list.cursor = 19;
        let ui = Ui::plain();
        for (code, expected) in [
            (KeyCode::Down, 20),
            (KeyCode::PageDown, 26),
            (KeyCode::PageUp, 20),
            (KeyCode::Home, 0),
            (KeyCode::Up, 44),
            (KeyCode::Down, 0),
            (KeyCode::End, 44),
            (KeyCode::PageDown, 44),
            (KeyCode::BackTab, 43),
        ] {
            press(&mut list, code);
            assert_eq!(list.cursor, expected);
            for (width, height) in [(80, 24), (40, 10), (32, 6)] {
                let view = list.render(
                    &ui,
                    "Model or combo",
                    "Choose a model for this chat",
                    width,
                    height,
                );
                assert!(view.lines.len() < height);
                assert!(
                    view.lines
                        .iter()
                        .all(|line| crate::width::str_width(line) < width),
                    "{:?}",
                    view.lines
                );
                let selected = &view.lines[view.keep.focus];
                assert!(
                    selected.contains('❯') && selected.contains(&choices[expected].label),
                    "{selected}"
                );
            }
        }
        assert!(
            matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["model-43"])
        );
    }

    #[test]
    fn filtering_narrows_by_title_and_preserves_custom_ids_and_shortcuts() {
        let choices = options();
        let mut list = Catalog::new(&choices);
        list.cursor = 20;
        for c in "friendly 3".chars() {
            assert!(matches!(
                press(&mut list, KeyCode::Char(c)),
                Outcome::Continue
            ));
        }
        press(&mut list, KeyCode::Down);
        assert!(
            matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["model-30"])
        );
        assert!(matches!(press(&mut list, KeyCode::Esc), Outcome::Continue));
        assert_eq!(list.cursor, 0);
        assert!(
            matches!(press(&mut list, KeyCode::Char('2')), Outcome::Submit(v) if v == ["model-1"])
        );
        list.handle(Event::Paste("custom-9\r\n".into()), 6);
        assert!(
            matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["custom-9"])
        );
        press(&mut list, KeyCode::Esc);
        assert!(matches!(press(&mut list, KeyCode::Esc), Outcome::Cancel));
    }

    #[test]
    fn wheel_stops_at_the_edges_and_digits_never_choose_an_invisible_row() {
        let choices = options();
        let mut list = Catalog::new(&choices);
        list.cursor = 43;
        let wheel = |kind| {
            Event::Mouse(event::MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        list.handle(wheel(MouseEventKind::ScrollDown), 6);
        list.handle(wheel(MouseEventKind::ScrollDown), 6);
        assert_eq!(list.cursor, 44);
        list.handle(wheel(MouseEventKind::ScrollUp), 6);
        assert_eq!(list.cursor, 43);
        assert!(matches!(
            press(&mut list, KeyCode::Char('2')),
            Outcome::Continue
        ));
        assert_eq!(list.query, "2");
    }

    #[test]
    fn highlighted_long_choices_reveal_the_price() {
        let choices = [Choice::new(
            "org/model-with-long-version-suffix",
            "Model Long Edition · oxen · $3/M in · $15/M out",
        )];
        let list = Catalog::new(&choices);
        let view = list.render(&Ui::plain(), "Model", "Choose", 80, 24);
        assert!(view.lines[view.keep.focus + 1].contains("$15/M out"));
    }

    #[test]
    fn a_custom_id_stays_with_models_when_a_combo_mentions_the_same_model() {
        let choices = [
            Choice::new("Combo · Team", "plan fast"),
            Choice::new("fast-plus", "cloud"),
        ];
        let mut list = Catalog::new(&choices);
        list.handle(Event::Paste("fast".into()), 6);
        let view = list.render(&Ui::plain(), "Model or combo", "Choose", 80, 24);
        let shown = view.lines.join("\n");
        assert!(
            shown.find("Use ID").unwrap() < shown.find("Combos").unwrap(),
            "{shown}"
        );
        press(&mut list, KeyCode::Down);
        assert!(matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["fast"]));
        press(&mut list, KeyCode::Down);
        assert!(
            matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["Combo · Team"])
        );
    }

    #[test]
    fn a_bare_combo_name_does_not_offer_a_misleading_custom_id() {
        let choices = [
            Choice::new("Combo · Team", "plan"),
            Choice::new("other", "cloud"),
        ];
        let mut list = Catalog::new(&choices);
        list.handle(Event::Paste("team".into()), 6);
        assert_eq!(list.len(), 1);
        press(&mut list, KeyCode::Backspace);
        press(&mut list, KeyCode::End);
        assert!(matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["tea"]));
    }

    #[test]
    fn an_exact_id_beats_a_combo_and_a_longer_id() {
        let choices = [
            Choice::new("Combo · fast", "plan"),
            Choice::new("fast-plus", "cloud"),
            Choice::new("fast", "local"),
        ];
        let mut list = Catalog::new(&choices);
        list.handle(Event::Paste("fast".into()), 6);
        assert!(matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["fast"]));
        press(&mut list, KeyCode::Down);
        assert!(
            matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["fast-plus"])
        );
        press(&mut list, KeyCode::Down);
        assert!(
            matches!(press(&mut list, KeyCode::Enter), Outcome::Submit(v) if v == ["Combo · fast"])
        );
    }
}
