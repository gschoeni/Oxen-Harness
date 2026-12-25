//! The conversation behind a question or an approval, for the reader to look
//! back through before answering.
//!
//! A picker runs on a thread of its own, and the thread that owns the
//! [`Screen`](super::Screen) waits for its answer. The picker gets a copy of
//! the conversation and draws both, which keeps one writer on the terminal.
//! The copy can't fall behind, since nothing joins the conversation until the
//! question is answered.

use std::io::{self, Write};
use std::sync::Mutex;

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseEventKind};

use super::WHEEL_ROWS;
use crate::ansi::{SYNC_BEGIN, SYNC_END};

const MORE_ABOVE: &str = "  \x1b[7m ↑ PgUp shows the rest of this question \x1b[27m";

static BEHIND: Mutex<Option<Behind>> = Mutex::new(None);

/// Held for as long as a picker may draw the conversation behind it.
pub(crate) struct Lent(());

impl Drop for Lent {
    fn drop(&mut self) {
        if let Ok(mut behind) = BEHIND.lock() {
            *behind = None;
        }
    }
}

pub(super) fn lend(rows: Vec<String>) -> Lent {
    if let Ok(mut behind) = BEHIND.lock() {
        *behind = Some(Behind::new(rows));
    }
    Lent(())
}

/// False when there is no conversation to draw it under, and then the card is
/// the caller's to draw.
pub(crate) fn draw(out: &mut impl Write, card: &[String]) -> io::Result<bool> {
    let Some(frame) = with(|behind| {
        let (_, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        behind.frame(card, rows as usize)
    }) else {
        return Ok(false);
    };
    // The rows were laid out for the width there was when the question came
    // up. Without wrapping, a window made narrower since then cuts them off
    // where they would have pushed each other out of place.
    write!(out, "{SYNC_BEGIN}\x1b[?7l")?;
    for (n, row) in frame.iter().enumerate() {
        write!(out, "\x1b[{};1H\x1b[0m\x1b[2K{row}", n + 1)?;
    }
    write!(out, "\x1b[0m\x1b[?7h{SYNC_END}")?;
    out.flush()?;
    Ok(true)
}

pub(crate) fn scroll(event: &Event) -> bool {
    with(|behind| behind.scroll(event)).unwrap_or(false)
}

/// The next question is asked under this answer, which the picker's copy of the
/// conversation would otherwise lack. False when there is no such copy.
pub(crate) fn add(lines: &[String]) -> bool {
    with(|behind| {
        behind.rows.extend_from_slice(lines);
        behind.below = 0;
    })
    .is_some()
}

fn with<T>(act: impl FnOnce(&mut Behind) -> T) -> Option<T> {
    BEHIND.lock().ok()?.as_mut().map(act)
}

struct Behind {
    rows: Vec<String>,
    /// How many rows of the conversation are out of view under its window.
    below: usize,
    height: usize,
}

impl Behind {
    fn new(rows: Vec<String>) -> Self {
        Self {
            rows,
            below: 0,
            height: 0,
        }
    }

    fn frame(&mut self, card: &[String], height: usize) -> Vec<String> {
        // Of a card taller than the terminal, only the end stays in place, where
        // the options are. The rest scrolls with the conversation, since nobody
        // should have to approve a command they can't read.
        let stays = if card.len() > height {
            (height * 2 / 3).max(1)
        } else {
            card.len()
        };
        let (head, card) = card.split_at(card.len() - stays.min(card.len()));
        self.height = height - card.len();
        let total = self.rows.len() + head.len();
        self.below = self.below.min(total.saturating_sub(self.height));
        let end = total - self.below;
        let start = end.saturating_sub(self.height);
        let above = self.rows.iter().chain(head);
        let mut frame: Vec<String> = above.skip(start).take(end - start).cloned().collect();
        let unread = start > self.rows.len();
        if let Some(first) = frame.first_mut().filter(|_| unread) {
            *first = MORE_ABOVE.to_string();
        }
        frame.extend_from_slice(card);
        frame.resize(height, String::new());
        frame
    }

    fn scroll(&mut self, event: &Event) -> bool {
        let page = self.height.saturating_sub(2).max(1) as isize;
        let up = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::PageUp => page,
                KeyCode::PageDown => -page,
                _ => return false,
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => WHEEL_ROWS,
                MouseEventKind::ScrollDown => -WHEEL_ROWS,
                _ => return false,
            },
            _ => return false,
        };
        self.below = self.below.saturating_add_signed(up);
        true
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyEvent, KeyModifiers, MouseEvent};

    use super::*;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn wheel(kind: MouseEventKind) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn a_question_leaves_the_conversation_above_it_in_reach() {
        let said = (1..=30).map(|n| format!("line {n}")).collect();
        let mut behind = Behind::new(said);
        let card = ["question", "answer"].map(String::from);
        let seen = |behind: &mut Behind| {
            let frame = behind.frame(&card, 10);
            assert_eq!(frame.len(), 10);
            assert_eq!(frame[8..], card, "the question stays where it is");
            (frame[0].clone(), frame[7].clone())
        };
        let window = |from: usize| (format!("line {from}"), format!("line {}", from + 7));
        assert_eq!(seen(&mut behind), window(23));
        assert!(behind.scroll(&key(KeyCode::PageUp)));
        assert_eq!(seen(&mut behind), window(17));
        assert!(behind.scroll(&wheel(MouseEventKind::ScrollUp)));
        assert_eq!(seen(&mut behind), window(14));
        assert!(behind.scroll(&wheel(MouseEventKind::ScrollDown)));
        assert_eq!(seen(&mut behind), window(17));
        for _ in 0..9 {
            behind.scroll(&key(KeyCode::PageUp));
            seen(&mut behind);
        }
        assert_eq!(
            seen(&mut behind),
            window(1),
            "the beginning is the end of it"
        );
        assert!(behind.scroll(&key(KeyCode::PageDown)));
        assert_eq!(seen(&mut behind), window(7));
        assert!(!behind.scroll(&key(KeyCode::Down)), "the picker's own key");
    }

    #[test]
    fn a_card_sits_right_under_a_short_conversation() {
        let mut behind = Behind::new(vec!["hello".into()]);
        let card = ["question", "answer"].map(String::from);
        assert_eq!(
            behind.frame(&card, 5),
            ["hello", "question", "answer", "", ""]
        );
        assert_eq!(behind.frame(&card, 1), ["answer"], "a tiny terminal");
    }

    #[test]
    fn all_of_a_question_taller_than_the_terminal_can_be_read() {
        let mut behind = Behind::new(vec!["hello".into()]);
        let mut card: Vec<String> = (1..=30).map(|n| format!("command {n}")).collect();
        card.extend(["approve".into(), "deny".into()]);
        let mut read = std::collections::HashSet::new();
        let first = behind.frame(&card, 12);
        assert_eq!(first[0], MORE_ABOVE);
        for _ in 0..20 {
            let frame = behind.frame(&card, 12);
            assert_eq!(frame.len(), 12);
            assert_eq!(frame[10..], card[30..], "the options stay in place");
            read.extend(frame);
            behind.scroll(&key(KeyCode::PageUp));
        }
        assert!(card.iter().all(|row| read.contains(row)));
        assert!(read.contains("hello"));
    }
}
