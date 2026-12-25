//! Pictures in the conversation.
//!
//! The conversation is laid out as rows of text, and a picture covers several
//! of them. Each row it covers carries a mark saying which slice of which
//! picture belongs there. Folding, scrolling, and selecting move the marks
//! like any other row, and the painter reads them back off the finished frame
//! to draw only the slices that are in view.

use std::collections::HashMap;
use std::path::Path;

use crate::graphics::{self, Protocol};

/// An operating system command no terminal knows. [`super::doc::plain`] drops
/// it, and it is never sent.
const MARK: &str = "\x1b]oxen-picture;";
const INDENT: usize = 4;

/// Decoded pictures kept for cropping. Each is a few megabytes.
const KEPT: usize = 8;

#[cfg(not(test))]
fn protocol() -> Protocol {
    Protocol::detect()
}

#[cfg(test)]
thread_local! {
    pub(super) static PROTOCOL: std::cell::Cell<Protocol> =
        const { std::cell::Cell::new(Protocol::None) };
}

/// Tests choose, or what they see would depend on the terminal they run in.
#[cfg(test)]
fn protocol() -> Protocol {
    PROTOCOL.with(std::cell::Cell::get)
}

#[derive(Debug, Clone, PartialEq)]
struct Mark {
    row: usize,
    rows: usize,
    cols: usize,
    path: String,
}

impl Mark {
    fn read(line: &str) -> Option<Self> {
        let (_, rest) = line.split_once(MARK)?;
        let mut fields = rest.strip_suffix('\x07')?.splitn(4, ';');
        let mut number = || fields.next()?.parse().ok();
        let (row, rows, cols) = (number()?, number()?, number()?);
        Some(Self {
            row,
            rows,
            cols,
            path: fields.next()?.to_string(),
        })
    }
}

/// The rows a picture takes, or `None` when it can't be drawn here.
pub(super) fn rows(path: &str, width: usize, most: (usize, usize)) -> Option<Vec<String>> {
    if protocol() == Protocol::None || path.chars().any(char::is_control) {
        return None;
    }
    let (wide, high) = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    let room = most.0.min(width.saturating_sub(INDENT)).max(1);
    let (cols, rows) = graphics::fit_cells(wide, high, room, most.1);
    let line = |row| format!("{}{MARK}{row};{rows};{cols};{path}\x07", " ".repeat(INDENT));
    Some((0..rows).map(line).collect())
}

pub(super) fn label(path: Option<&str>) -> String {
    match path {
        Some(path) => format!("[image: {path}]"),
        None => "[image]".into(),
    }
}

pub(crate) fn is_part(line: &str) -> bool {
    line.contains(MARK)
}

/// What is sent to the terminal for a row, whose picture is drawn separately.
pub(crate) fn without_mark(line: &str) -> &str {
    line.split_once(MARK).map_or(line, |(before, _)| before)
}

/// Rows for somewhere that can't draw pictures, which get their path.
pub(super) fn as_text(rows: Vec<String>) -> Vec<String> {
    let line = |row: String| match Mark::read(&row) {
        None => Some(row),
        Some(mark) if mark.row == 0 => Some(format!("    {}", label(Some(&mark.path)))),
        Some(_) => None,
    };
    rows.into_iter().filter_map(line).collect()
}

/// Rows for the terminal's own scrollback, where a picture is drawn once and
/// scrolls along with the text from then on.
pub(super) fn for_scrollback(rows: Vec<String>) -> Vec<String> {
    let line = |row: String| match Mark::read(&row) {
        None => Some(row),
        Some(mark) if mark.row > 0 => None,
        Some(mark) => {
            let file = Path::new(&mark.path);
            let placed = graphics::place(file, protocol(), mark.cols, mark.rows);
            Some(match placed {
                // The rows come first. Drawn at the bottom of the window
                // without them, the picture would have nowhere to go.
                Some(placed) => format!(
                    "{}\r\x1b[{rows}A{}{}\x1b[{rows}B\r",
                    "\n".repeat(placed.rows),
                    " ".repeat(INDENT),
                    placed.sequence,
                    rows = placed.rows,
                ),
                None => format!("    {}", label(Some(&mark.path))),
            })
        }
    };
    rows.into_iter().filter_map(line).collect()
}

/// One picture's part of the window.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    mark: Mark,
    /// The window row its first visible slice is on.
    at: usize,
    count: usize,
}

fn shown_in(frame: &[String]) -> Vec<Shown> {
    let mut out: Vec<Shown> = Vec::new();
    for (at, line) in frame.iter().enumerate() {
        let Some(mark) = Mark::read(line) else {
            continue;
        };
        if let Some(last) = out.last_mut() {
            let next = last.mark.row + last.count;
            if last.at + last.count == at && last.mark.path == mark.path && next == mark.row {
                last.count += 1;
                continue;
            }
        }
        out.push(Shown { mark, at, count: 1 });
    }
    out
}

struct Sent {
    id: u32,
    size: (u32, u32),
}

/// What the terminal has been sent and is showing.
#[derive(Default)]
pub(crate) struct Pictures {
    sent: HashMap<String, Sent>,
    kept: Vec<(String, image::DynamicImage)>,
    drawn: Vec<Shown>,
}

impl Pictures {
    /// What it takes to go from the last frame's pictures to this one's, to be
    /// written after the frame's rows. `rewritten` when rows under a picture were,
    /// which wipes it off some terminals.
    pub(crate) fn draw(&mut self, frame: &[String], rewritten: bool) -> String {
        let shown = shown_in(frame);
        if shown == self.drawn && !(rewritten && !shown.is_empty()) {
            return String::new();
        }
        let mut out = String::new();
        if protocol() == Protocol::Kitty {
            out.push_str(graphics::KITTY_REMOVE_ALL);
        }
        for (n, picture) in shown.iter().enumerate() {
            let place = match protocol() {
                Protocol::Kitty => self.kitty(picture, n as u32 + 1),
                Protocol::Iterm2 => self.iterm(picture),
                Protocol::None => None,
            };
            if let Some(place) = place {
                let (row, column) = (picture.at + 1, INDENT + 1);
                out.push_str(&format!("\x1b[{row};{column}H{place}"));
            }
        }
        self.drawn = shown;
        out
    }

    /// Before something else draws on the window. These pictures float over the
    /// text and would cover it.
    pub(crate) fn clear(&mut self) -> &'static str {
        let any = !std::mem::take(&mut self.drawn).is_empty();
        match protocol() {
            Protocol::Kitty if any => graphics::KITTY_REMOVE_ALL,
            _ => "",
        }
    }

    /// A new alternate screen starts without anything the last one was sent.
    pub(super) fn forget(&mut self) {
        self.sent.clear();
        self.drawn.clear();
    }

    /// The picture is sent once, and after that each frame only says which
    /// part of it goes where.
    fn kitty(&mut self, picture: &Shown, placement: u32) -> Option<String> {
        let path = &picture.mark.path;
        let mut out = String::new();
        if !self.sent.contains_key(path) {
            let image = load(path)?;
            let id = self.sent.len() as u32 + 1;
            out.push_str(&graphics::kitty_transmit(id, &graphics::png(&image)?));
            let size = (image.width(), image.height());
            self.sent.insert(path.clone(), Sent { id, size });
        }
        let sent = self.sent.get(path)?;
        let (top, height) = slice(picture, sent.size.1);
        out.push_str(&format!(
            "\x1b_Ga=p,i={},p={placement},q=2,C=1,x=0,y={top},w={},h={height},c={},r={}\x1b\\",
            sent.id, sent.size.0, picture.mark.cols, picture.count
        ));
        Some(out)
    }

    /// This protocol can't refer back to a picture, so the visible part is sent.
    fn iterm(&mut self, picture: &Shown) -> Option<String> {
        let path = &picture.mark.path;
        if !self.kept.iter().any(|(kept, _)| kept == path) {
            let image = load(path)?;
            if self.kept.len() == KEPT {
                self.kept.remove(0);
            }
            self.kept.push((path.clone(), image));
        }
        let (_, image) = self.kept.iter().find(|(kept, _)| kept == path)?;
        let (top, height) = slice(picture, image.height());
        let part = image.crop_imm(0, top, image.width(), height);
        let png = graphics::png(&part)?;
        Some(graphics::iterm2_stretched(
            &png,
            picture.mark.cols,
            picture.count,
        ))
    }
}

fn load(path: &str) -> Option<image::DynamicImage> {
    graphics::thumbnail(&std::fs::read(path).ok()?)
}

/// The first pixel row in view, and how many.
fn slice(picture: &Shown, height: u32) -> (u32, u32) {
    let pixel = |row: usize| (row as u64 * height as u64 / picture.mark.rows.max(1) as u64) as u32;
    let top = pixel(picture.mark.row).min(height.saturating_sub(1));
    let end = pixel(picture.mark.row + picture.count).min(height);
    (top, end.saturating_sub(top).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(dir: &tempfile::TempDir, name: &str) -> String {
        let path = dir.path().join(name);
        image::RgbImage::new(40, 40).save(&path).unwrap();
        path.display().to_string()
    }

    fn drawable(protocol: Protocol) -> (tempfile::TempDir, String, Vec<String>) {
        PROTOCOL.with(|p| p.set(protocol));
        let dir = tempfile::tempdir().unwrap();
        let path = picture(&dir, "a;b.png");
        let rows = rows(&path, 80, (16, 8)).unwrap();
        assert_eq!(rows.len(), 8);
        (dir, path, rows)
    }

    #[test]
    fn a_picture_partly_out_of_view_draws_the_part_in_view() {
        let (_dir, _, rows) = drawable(Protocol::Kitty);
        let mut pictures = Pictures::default();
        let first = pictures.draw(&rows, true);
        assert!(first.contains("a=t"), "sent");
        assert!(first.contains("y=0,w=40,h=40,c=16,r=8"));
        assert_eq!(pictures.draw(&rows, false), "", "nothing moved");

        let scrolled = pictures.draw(&rows[6..], false);
        assert!(!scrolled.contains("a=t"), "sent only once");
        assert!(scrolled.starts_with(graphics::KITTY_REMOVE_ALL));
        assert!(scrolled.contains("\x1b[1;5H"));
        assert!(scrolled.contains("y=30,w=40,h=10,c=16,r=2"), "{scrolled:?}");

        assert_eq!(pictures.draw(&[], false), graphics::KITTY_REMOVE_ALL);
        assert_eq!(pictures.clear(), "");
        pictures.forget();
        assert!(pictures.draw(&rows, false).contains("a=t"), "sent again");
    }

    #[test]
    fn iterm_is_sent_the_visible_part() {
        let (_dir, _, rows) = drawable(Protocol::Iterm2);
        let mut pictures = Pictures::default();
        let drawn = pictures.draw(&rows[4..], true);
        assert!(drawn.contains("width=16;height=4;"), "{drawn:.120}");
    }

    #[test]
    fn a_mark_is_never_sent_and_reads_as_the_path_elsewhere() {
        let (_dir, path, rows) = drawable(Protocol::Kitty);
        assert_eq!(without_mark(&rows[3]).trim(), "");
        assert_eq!(super::super::doc::plain(&rows[3]).trim(), "");
        let text = as_text(rows.clone());
        assert_eq!(text, [format!("    [image: {path}]")]);
        let printed = for_scrollback(rows);
        assert_eq!(printed.len(), 1);
        assert!(printed[0].contains("\x1b_Ga=T") && !printed[0].contains(MARK));
    }

    #[test]
    fn a_missing_file_takes_no_rows() {
        PROTOCOL.with(|p| p.set(Protocol::Kitty));
        assert!(rows("/no/such/picture.png", 80, (16, 8)).is_none());
    }
}
