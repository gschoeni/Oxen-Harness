//! No private previews on the normal screen or in terminal scrollback.
use std::io::{self, Write};

use crate::{
    picker::{bracketed_paste, centered_window, wrap},
    width::ellipsize,
};
use crossterm::{
    cursor, execute, queue,
    style::{Attribute, SetAttribute},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};

use super::{safe, Mode, Note, Picker, View};

pub(super) struct Terminal(bool);

impl Terminal {
    pub fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self(true);
        execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)?;
        bracketed_paste(true)?;
        Ok(guard)
    }
    pub fn restore(&mut self) -> io::Result<()> {
        if self.0 {
            let paste = bracketed_paste(false);
            let restored = execute!(
                io::stdout(),
                SetAttribute(Attribute::Reset),
                cursor::Show,
                LeaveAlternateScreen
            );
            terminal::disable_raw_mode()?;
            restored?;
            self.0 = false;
            paste?;
        }
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // The command reports normal teardown errors. Also recover on early returns.
        if let Err(e) = self.restore() {
            eprintln!("Unable to restore memory picker terminal ({e})");
        }
    }
}

pub(super) fn row(
    out: &mut impl Write,
    y: usize,
    width: usize,
    text: &str,
    highlight: bool,
) -> io::Result<()> {
    let line = ellipsize(&safe(text).replace('\n', " "), width.saturating_sub(3));
    queue!(
        out,
        cursor::MoveTo(0, y as u16),
        Clear(ClearType::CurrentLine)
    )?;
    if highlight {
        queue!(out, SetAttribute(Attribute::Reverse))?;
    }
    write!(out, " {line} ")?;
    queue!(out, SetAttribute(Attribute::Reset))
}

fn preview(p: &Picker, n: &Note, rows: &[&Note]) -> String {
    if p.diff && matches!(p.mode, Mode::Browse | Mode::Review) {
        return n
            .changes
            .as_deref()
            .unwrap_or("No previous copy to compare. Press d to return.")
            .to_owned();
    }
    let mut text = String::new();
    if p.mode == Mode::Review {
        if let Some((a, other)) = p.advice.get(&n.revision) {
            text.push_str(&format!("{} · {}\n", a.kind, a.reason));
            if let Some(other) = other
                .as_ref()
                .and_then(|id| rows.iter().find(|item| &item.revision == id))
            {
                text.push_str(&format!("Related · {}\n", other.title));
            }
            if let Some(body) = &a.replacement {
                if a.kind == "duplicate" && other.is_some() {
                    text.push_str("m Merge into this draft and deselect the related note\n");
                } else {
                    text.push_str("m Use suggested draft\n");
                }
                text.push_str(&format!("{body}\n\nCurrent copy\n"));
            }
        }
    }
    let body = p.body(n);
    // Browsing favors the guidance. Confirmation and sharing always show
    // the complete copy, including its Markdown metadata.
    if p.mode == Mode::Browse {
        if let Some((header, content)) = body
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n"))
        {
            if let Some(description) = header.lines().find_map(|s| s.strip_prefix("description:")) {
                text.push_str(description.trim());
                text.push_str("\n\n");
            }
            text.push_str(content.trim_start());
            return text;
        }
    }
    text.push_str(body);
    text
}

pub(super) fn draw(
    p: &mut Picker,
    rows: &[&Note],
    used: &[String],
    root: &str,
    destination: Option<&str>,
) -> io::Result<usize> {
    let (w, h) = terminal::size()?;
    let (w, h) = (usize::from(w), usize::from(h));
    let mut out = io::stdout().lock();
    if w < 44 || h < 14 {
        queue!(out, Clear(ClearType::All))?;
        row(&mut out, 0, w, "Enlarge terminal · Esc to leave", false)?;
        out.flush()?;
        return Ok(1);
    }
    let saved = p.view == View::Saved;
    let view = match p.view {
        View::New => "New",
        View::All => "All",
        View::Saved => "Saved",
    };
    let heading = match p.mode {
        Mode::Browse => format!(
            "Memories  /  {view}  ·  {} selected  ·  {root}",
            p.selected.len()
        ),
        Mode::Review => format!("Review {} selected  ·  {root}", p.selected.len()),
        Mode::Consent => format!(
            "Send {} to {}?",
            rows.len(),
            destination.unwrap_or("chat model")
        ),
        Mode::Forget => "Forget this saved copy? The original file stays intact.".into(),
        Mode::Save => "Save changes to this project copy only?".into(),
    };
    row(&mut out, 0, w, &heading, true)?;
    let info = match p.mode {
        Mode::Consent => "Hosted calls can cost credits. Only these titles and texts will be sent.",
        Mode::Review if rows.iter().any(|n| n.update) => {
            "Updates replace saved text. Excerpts may reach your model."
        }
        Mode::Review => "Excerpts may reach your model. Codex notes can span projects.",
        _ if p.searching => "Type to search · Enter browse · Esc clear",
        _ if saved => "Saved in this project · • marks memories in the last request",
        _ => "Claude is project-specific. Codex may span projects. Check for secrets.",
    };
    row(&mut out, 1, w, info, false)?;
    let position = if rows.is_empty() { 0 } else { p.cursor + 1 };
    let filter = if p.mode == Mode::Browse {
        format!("Search  {}{}", p.query, if p.searching { "▏" } else { "" })
    } else {
        String::new()
    };
    row(
        &mut out,
        2,
        w,
        &format!("{position}/{}   {filter}", rows.len()),
        false,
    )?;
    let count = ((h - 9) / 2).min(10).min(rows.len()).max(1);
    let start = centered_window(p.cursor, rows.len(), count).start;
    for i in 0..count {
        let label = if let Some(n) = rows.get(start + i) {
            let mark = if saved {
                if used.contains(&n.revision) {
                    " • "
                } else {
                    "   "
                }
            } else if p.selected.contains(&n.revision) {
                "[x]"
            } else {
                "[ ]"
            };
            let tag = if p.drafts.contains_key(&n.revision) {
                "edited"
            } else if n.update {
                "updated"
            } else if n.dismissed {
                "skipped"
            } else {
                ""
            };
            let advice = if p.advice.contains_key(&n.revision) {
                "✦"
            } else {
                " "
            };
            format!("{mark} {advice} {:<6} {tag:<7} {}", n.source, n.title)
        } else {
            "No matches. Tab to change lists or Esc to clear search.".into()
        };
        row(
            &mut out,
            3 + i,
            w,
            &label,
            start + i == p.cursor && !rows.is_empty(),
        )?;
    }
    let y = count + 3;
    let visible = h - y - 4;
    let mut lines = Vec::new();
    let mut title = String::new();
    if let Some(n) = rows.get(p.cursor) {
        title = if p.diff {
            "Changes from saved copy  − / +".into()
        } else {
            n.title.clone()
        };
        lines = wrap(&safe(&preview(p, n, rows)), w - 3);
    }
    p.scroll = p.scroll.min(lines.len().saturating_sub(visible));
    let page = if lines.len() > visible {
        format!("{}–{}/{}  ", p.scroll + 1, p.scroll + visible, lines.len())
    } else {
        String::new()
    };
    row(&mut out, y, w, &format!("── {page}{title}"), false)?;
    for i in 0..visible {
        row(
            &mut out,
            y + 1 + i,
            w,
            lines.get(p.scroll + i).map_or("", String::as_str),
            false,
        )?;
    }
    let (hint, action) = match p.mode {
        Mode::Save => ("← → Read", "y Save copy   Esc Cancel"),
        Mode::Forget => ("← → Read", "y Forget copy   Esc Cancel"),
        Mode::Consent => (
            "↑ ↓ Inspect each note   ← → Read",
            "y Send for review   Esc Cancel",
        ),
        Mode::Review if destination.is_none() => (
            "Space Remove   e Edit   d Diff   ← → Read",
            "y Import selected   Esc Back",
        ),
        Mode::Review => (
            "Space Remove   e Edit   d Diff   a AI review   ← → Read",
            "y Import selected   Esc Back",
        ),
        Mode::Browse if saved => (
            "↑ ↓ Move   ← → Read   / Search   Tab Lists",
            "e Edit copy   f Forget   Esc Exit",
        ),
        Mode::Browse => (
            "↑ ↓ Move   ← → Read   / Search   Tab Lists   e Edit   d Diff",
            "Space Select   Enter Review   Esc Exit   * Toggle visible",
        ),
    };
    let warning = if p.message.is_empty()
        && rows.get(p.cursor).is_some_and(|n| {
            harness_agent::memory_sensitive(&n.title) || harness_agent::memory_sensitive(p.body(n))
        }) {
        "Possible credential. Check this copy before sharing."
    } else {
        &p.message
    };
    row(&mut out, h - 3, w, warning, false)?;
    row(&mut out, h - 2, w, hint, false)?;
    row(&mut out, h - 1, w, action, true)?;
    out.flush()?;
    Ok(visible)
}
