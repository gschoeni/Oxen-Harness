//! Breaks text a model streams (its thinking, a tool call's arguments) into
//! lines for the screen.
//!
//! The region's tail (the spinner) sits right under the last line written, so
//! text can only land there a whole line at a time.

use crate::width::{char_width, str_width};

#[derive(Default)]
pub(super) struct ThinkingLines {
    line: String,
    cells: usize,
}

impl ThinkingLines {
    /// Take in a piece of thinking and return the lines it completed, each at
    /// most `max` cells. A line completes at a newline or when it is full, so
    /// a model that never writes a newline still shows up as it goes.
    pub(super) fn push(&mut self, text: &str, max: usize) -> Vec<String> {
        let max = max.max(1);
        let mut done = Vec::new();
        for c in text.chars() {
            if c == '\n' {
                done.extend(self.finish());
                continue;
            }
            let c = if c == '\t' { ' ' } else { c };
            // A raw escape would reach the terminal as a command.
            if c.is_control() {
                continue;
            }
            let cells = char_width(c);
            if self.cells + cells > max {
                done.extend(self.wrap(c));
                if c == ' ' {
                    continue;
                }
            }
            self.line.push(c);
            self.cells += cells;
        }
        done
    }

    /// The line still being written, left in place.
    pub(super) fn unfinished(&self) -> Option<&str> {
        (!self.line.trim().is_empty()).then_some(self.line.as_str())
    }

    /// Take the unfinished line, if it has anything in it.
    pub(super) fn finish(&mut self) -> Option<String> {
        self.cells = 0;
        let line = std::mem::take(&mut self.line);
        let line = line.trim_end();
        (!line.is_empty()).then(|| line.to_string())
    }

    /// Complete the full line before `next`, carrying a word it would split
    /// over to the new line.
    fn wrap(&mut self, next: char) -> Option<String> {
        let carried = match self.line.rfind(' ') {
            Some(space) if next != ' ' => self.line.split_off(space + 1),
            _ => String::new(),
        };
        let done = self.finish();
        self.cells = str_width(&carried);
        self.line = carried;
        done
    }
}

#[cfg(test)]
mod tests {
    use super::ThinkingLines;

    fn lines(pieces: &[&str], max: usize) -> Vec<String> {
        let mut thinking = ThinkingLines::default();
        let mut out: Vec<String> = pieces
            .iter()
            .flat_map(|piece| thinking.push(piece, max))
            .collect();
        out.extend(thinking.finish());
        out
    }

    #[test]
    fn wraps_between_words_across_pieces_and_drops_blank_lines() {
        assert_eq!(
            lines(&["the ox pu", "lls the plow\n\n", "slowly"], 10),
            ["the ox", "pulls the", "plow", "slowly"]
        );
    }

    #[test]
    fn text_without_spaces_or_newlines_still_comes_out_as_it_fills() {
        let mut thinking = ThinkingLines::default();
        assert_eq!(thinking.push("/////////", 4), ["////", "////"]);
        assert_eq!(thinking.finish().as_deref(), Some("/"));
    }

    #[test]
    fn wide_characters_count_as_two_cells() {
        assert_eq!(lines(&["節奏節奏"], 5), ["節奏", "節奏"]);
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        assert_eq!(lines(&["a\x1b[2Jb\x07\tc\r"], 20), ["a[2Jb c"]);
    }
}
