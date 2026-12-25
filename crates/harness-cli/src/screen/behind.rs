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

/// What has to stay in view of a card taller than the terminal.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Keep {
    /// The row its options start at. What is above can be scrolled.
    pub(crate) from: usize,
    /// The first row of the option that Enter would take.
    pub(crate) focus: usize,
}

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
pub(crate) fn draw(out: &mut impl Write, card: &[String], keep: Keep) -> io::Result<bool> {
    let Some(frame) = with(|behind| {
        let (_, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        behind.frame(card, keep, rows as usize)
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

    fn frame(&mut self, card: &[String], keep: Keep, height: usize) -> Vec<String> {
        // Of a card taller than the terminal, only the options stay in place. The
        // rest scrolls with the conversation, since nobody should have to
        // approve a command they can't read, or an option they can't see.
        let (head, card) = if card.len() <= height {
            card.split_at(0)
        } else {
            let (head, options) = card.split_at(keep.from.min(card.len()));
            // One row for the hint and one to read.
            let room = height.saturating_sub(2).max(1).min(options.len());
            let focus = keep.focus.saturating_sub(keep.from);
            let start = match options.len() <= room {
                true => 0,
                false => focus.min(options.len() - room),
            };
            (head, &options[start..start + room])
        };
        self.height = height - card.len();
        let total = self.rows.len() + head.len();
        self.below = self.below.min(total.saturating_sub(self.height));
        let end = total - self.below;
        let start = end.saturating_sub(self.height);
        let above = self.rows.iter().chain(head);
        let mut frame: Vec<String> = above.skip(start).take(end - start).cloned().collect();
        let unread = start > self.rows.len() && frame.len() > 1;
        if let Some(first) = frame.first_mut().filter(|_| unread) {
            *first = MORE_ABOVE.to_string();
        }
        frame.extend_from_slice(card);
        frame.resize(height, String::new());
        frame
    }

    fn scroll(&mut self, event: &Event) -> bool {
        let page = self.height.saturating_sub(2).max(1) as isize;
        // In a small window the wheel must not jump past rows either.
        let wheel = WHEEL_ROWS.min(page);
        let up = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::PageUp => page,
                KeyCode::PageDown => -page,
                _ => return false,
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => wheel,
                MouseEventKind::ScrollDown => -wheel,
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
            let frame = behind.frame(&card, Keep::default(), 10);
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
            behind.frame(&card, Keep::default(), 5),
            ["hello", "question", "answer", "", ""]
        );
        let keep = Keep { from: 1, focus: 1 };
        assert_eq!(behind.frame(&card, keep, 1), ["answer"], "a tiny terminal");
    }

    #[test]
    fn neither_the_wheel_nor_a_tiny_terminal_skips_part_of_a_question() {
        let card: Vec<String> = (1..=20).map(|n| format!("row {n}")).collect();
        let keep = Keep {
            from: 12,
            focus: 13,
        };
        let wheel = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        for height in 3..16 {
            for up in [&wheel, &key(KeyCode::PageUp)] {
                let mut behind = Behind::new(vec!["hello".into()]);
                let mut read = std::collections::HashSet::new();
                for _ in 0..30 {
                    let frame = behind.frame(&card, keep, height);
                    assert!(frame.contains(&card[13]), "{height}: {frame:?}");
                    read.extend(frame);
                    behind.scroll(up);
                }
                assert!(card[..12].iter().all(|r| read.contains(r)), "{height}");
            }
        }
    }

    #[test]
    fn all_of_a_question_taller_than_the_terminal_can_be_read() {
        let mut behind = Behind::new(vec!["hello".into()]);
        let mut card: Vec<String> = (1..=30).map(|n| format!("command {n}")).collect();
        card.extend(["approve".into(), "deny".into()]);
        let mut read = std::collections::HashSet::new();
        let keep = Keep {
            from: 30,
            focus: 31,
        };
        let first = behind.frame(&card, keep, 12);
        assert_eq!(first[0], MORE_ABOVE);
        for _ in 0..20 {
            let frame = behind.frame(&card, keep, 12);
            assert_eq!(frame.len(), 12);
            assert_eq!(frame[10..], card[30..], "the options stay in place");
            read.extend(frame);
            behind.scroll(&key(KeyCode::PageUp));
        }
        assert!(card.iter().all(|row| read.contains(row)));
        assert!(read.contains("hello"));
        // With no room for every option, the one Enter takes is there.
        let keep = Keep { from: 5, focus: 9 };
        assert!(behind.frame(&card, keep, 4).contains(&card[9]));
    }
}
