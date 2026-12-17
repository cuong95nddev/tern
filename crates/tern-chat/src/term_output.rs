//! A command's output as a terminal would show it: colors and styles (SGR),
//! carriage returns and backspaces that overwrite, cursor moves and erases
//! within the last [`LIVE_LINES`] lines (a progress bar redraws in place),
//! and the other escapes dropped. There is no screen width: lines don't wrap.
//!
//! Lines that scroll out of the live window are fixed; past
//! [`TAIL_CHARS`] the oldest go ([`Screen::truncated`] says so).
//!
//! Nothing here draws: [`Screen::spans`] gives the text and its styled
//! ranges, for any front end.

use std::collections::VecDeque;
use std::ops::Range;

use unicode_width::UnicodeWidthChar;
use vte::{Params, Parser, Perform};

/// The lines a cursor can still reach, from the last one up.
pub const LIVE_LINES: usize = 64;

/// The most text kept, in characters: the tail of a longer output.
pub const TAIL_CHARS: usize = 64 * 1024;

/// The farthest column a cursor move goes: `ESC[999999999C` must not pad a
/// line past any limit.
const MAX_COL: usize = 2 * TAIL_CHARS;

/// A color as the program named it; the front end resolves it against its
/// palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color {
    /// One of the 16 ANSI colors (8 to 15 the bright ones).
    Ansi(u8),
    /// One of the 256 xterm colors.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// How text is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Pen {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub inverse: bool,
    pub fg: Option<Color>,
    pub bg: Option<Color>,
}

impl Pen {
    pub fn is_plain(&self) -> bool {
        *self == Pen::default()
    }
}

/// One column of a live line.
#[derive(Debug, Clone, PartialEq)]
struct Cell {
    /// Its character and the zero-width ones (combining marks) after it.
    text: String,
    pen: Pen,
    /// The right half of a wide character: it draws nothing.
    spacer: bool,
}

impl Cell {
    fn blank() -> Self {
        Self { text: " ".into(), pen: Pen::default(), spacer: false }
    }
}

/// A fixed line: its text in runs of one pen.
type Runs = Vec<(Pen, String)>;

/// A command's output, fed as it comes.
#[derive(Default)]
pub struct Screen {
    parser: Parser,
    term: Term,
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen").field("term", &self.term).finish_non_exhaustive()
    }
}

impl Screen {
    /// `bytes` shown from the start.
    pub fn of(bytes: &[u8]) -> Self {
        let mut s = Self::default();
        s.feed(bytes);
        s
    }

    /// The next bytes of the output. An escape or a character cut between
    /// two pieces is whole once the rest comes.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    /// Its oldest output went: what is shown is the tail.
    pub fn truncated(&self) -> bool {
        self.term.truncated
    }

    /// The text shown, its lines joined by `\n` (without the blank ones at
    /// the end), and the byte ranges of it drawn with a pen other than the
    /// plain one, in order.
    pub fn spans(&self) -> (String, Vec<(Range<usize>, Pen)>) {
        let mut text = String::new();
        let mut styled: Vec<(Range<usize>, Pen)> = Vec::new();
        let mut put = |pen: Pen, piece: &str, text: &mut String| {
            if piece.is_empty() {
                return;
            }
            let start = text.len();
            text.push_str(piece);
            if pen.is_plain() {
                return;
            }
            match styled.last_mut() {
                Some((r, p)) if *p == pen && r.end == start => r.end = text.len(),
                _ => styled.push((start..text.len(), pen)),
            }
        };
        let mut first = true;
        let mut newline = |text: &mut String| {
            if !std::mem::take(&mut first) {
                text.push('\n');
            }
        };
        for line in &self.term.settled {
            newline(&mut text);
            for (pen, piece) in line {
                put(*pen, piece, &mut text);
            }
        }
        // The blank lines at the end show nothing.
        let live = self.term.lines.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
        for line in &self.term.lines[..live] {
            newline(&mut text);
            for (pen, piece) in runs(line) {
                put(pen, &piece, &mut text);
            }
        }
        // Trailing blank fixed lines, when nothing live follows them.
        if live == 0 {
            let keep = text.trim_end_matches('\n').len();
            text.truncate(keep);
            styled.retain_mut(|(r, _)| {
                r.end = r.end.min(keep);
                r.start < r.end
            });
        }
        (text, styled)
    }
}

/// A live line's cells as runs of one pen.
fn runs(line: &[Cell]) -> Runs {
    let mut out: Runs = Vec::new();
    for c in line.iter().filter(|c| !c.spacer) {
        match out.last_mut() {
            Some((pen, text)) if *pen == c.pen => text.push_str(&c.text),
            _ => out.push((c.pen, c.text.clone())),
        }
    }
    out
}

#[derive(Debug)]
struct Term {
    /// The lines scrolled out of reach, oldest first.
    settled: VecDeque<Runs>,
    /// Their characters, newlines counted.
    settled_chars: usize,
    /// The live window: never empty.
    lines: Vec<Vec<Cell>>,
    row: usize,
    col: usize,
    pen: Pen,
    /// `ESC 7` and `CSI s`: the cursor (and for `ESC 7` the pen) to go back to.
    saved: Option<(usize, usize, Option<Pen>)>,
    truncated: bool,
}

impl Default for Term {
    fn default() -> Self {
        Self {
            settled: VecDeque::new(),
            settled_chars: 0,
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            pen: Pen::default(),
            saved: None,
            truncated: false,
        }
    }
}

impl Term {
    fn line(&mut self) -> &mut Vec<Cell> {
        &mut self.lines[self.row]
    }

    /// Put `c` at the cursor, over what is there, and move past it.
    fn write(&mut self, c: char) {
        let width = c.width().unwrap_or(0);
        let (col, pen) = (self.col, self.pen);
        let line = self.line();
        if width == 0 {
            // A combining mark joins the character before the cursor.
            let before = col.min(line.len());
            if let Some(cell) = line[..before].iter_mut().rev().find(|c| !c.spacer) {
                cell.text.push(c);
            }
            return;
        }
        if line.len() < col + width {
            line.resize(col + width, Cell::blank());
        }
        // Over half of a wide character: the other half goes too.
        if line[col].spacer && col > 0 {
            line[col - 1] = Cell::blank();
        }
        let end = col + width;
        if end < line.len() && line[end].spacer {
            line[end] = Cell::blank();
        }
        line[col] = Cell { text: c.to_string(), pen, spacer: false };
        for cell in &mut line[col + 1..end] {
            *cell = Cell { text: String::new(), pen, spacer: true };
        }
        self.col = end;
        // A line longer than all that is kept loses its start.
        let len = self.lines[self.row].len();
        if len > TAIL_CHARS {
            let cut = len - TAIL_CHARS;
            let line = self.line();
            line.drain(..cut);
            if line.first().is_some_and(|c| c.spacer) {
                line[0] = Cell::blank();
            }
            self.col = self.col.saturating_sub(cut);
            self.truncated = true;
        }
    }

    fn newline(&mut self) {
        self.row += 1;
        self.col = 0;
        if self.row == self.lines.len() {
            self.lines.push(Vec::new());
        }
        while self.lines.len() > LIVE_LINES {
            let line = self.lines.remove(0);
            self.settle(runs(&line));
            self.row -= 1;
            if let Some((row, _, _)) = &mut self.saved {
                *row = row.saturating_sub(1);
            }
        }
    }

    fn settle(&mut self, line: Runs) {
        self.settled_chars += line.iter().map(|(_, t)| t.chars().count()).sum::<usize>() + 1;
        self.settled.push_back(line);
        while self.settled_chars > TAIL_CHARS {
            let Some(old) = self.settled.pop_front() else { break };
            self.settled_chars -= old.iter().map(|(_, t)| t.chars().count()).sum::<usize>() + 1;
            self.truncated = true;
        }
    }

    fn move_to(&mut self, row: isize, col: isize) {
        self.row = row.clamp(0, self.lines.len() as isize - 1) as usize;
        self.col = col.clamp(0, MAX_COL as isize) as usize;
    }

    /// Erase in line: 0 the cursor to the end, 1 the start to the cursor, 2 all.
    fn erase_line(&mut self, mode: u16) {
        let col = self.col;
        let line = self.line();
        match mode {
            0 => line.truncate(col),
            1 => {
                for cell in line.iter_mut().take(col + 1) {
                    *cell = Cell::blank();
                }
            },
            2 => line.clear(),
            _ => {},
        }
    }

    fn erase_display(&mut self, mode: u16) {
        match mode {
            0 => {
                self.erase_line(0);
                self.lines.truncate(self.row + 1);
            },
            1 => {
                for line in &mut self.lines[..self.row] {
                    line.clear();
                }
                self.erase_line(1);
            },
            // The window goes; there is no screen to keep blank.
            2 => {
                self.lines = vec![Vec::new()];
                (self.row, self.col) = (0, 0);
            },
            3 => {
                if !self.settled.is_empty() {
                    self.truncated = true;
                }
                self.settled.clear();
                self.settled_chars = 0;
            },
            _ => {},
        }
    }

    fn sgr(&mut self, params: &Params) {
        let groups: Vec<&[u16]> = params.iter().collect();
        if groups.is_empty() {
            self.pen = Pen::default();
            return;
        }
        let p = &mut self.pen;
        let mut i = 0;
        while i < groups.len() {
            let group = groups[i];
            i += 1;
            match group[0] {
                0 => *p = Pen::default(),
                1 => p.bold = true,
                2 => p.dim = true,
                3 => p.italic = true,
                // `4:0` is underline off; `4:3` and the like a kind of underline.
                4 => p.underline = group.get(1) != Some(&0),
                7 => p.inverse = true,
                9 => p.strike = true,
                22 => (p.bold, p.dim) = (false, false),
                23 => p.italic = false,
                24 => p.underline = false,
                27 => p.inverse = false,
                29 => p.strike = false,
                n @ 30..=37 => p.fg = Some(Color::Ansi((n - 30) as u8)),
                n @ 90..=97 => p.fg = Some(Color::Ansi((n - 90 + 8) as u8)),
                n @ 40..=47 => p.bg = Some(Color::Ansi((n - 40) as u8)),
                n @ 100..=107 => p.bg = Some(Color::Ansi((n - 100 + 8) as u8)),
                39 => p.fg = None,
                49 => p.bg = None,
                code @ (38 | 48 | 58) => {
                    let color = if group.len() > 1 {
                        // Colon form: `38:5:n`, `38:2:r:g:b` or `38:2:id:r:g:b`.
                        match group[1] {
                            5 => group.get(2).map(|&n| Color::Indexed(n.min(255) as u8)),
                            2 => {
                                let rgb = if group.len() >= 6 { &group[3..6] } else { group.get(2..5).unwrap_or(&[]) };
                                (rgb.len() == 3).then(|| Color::Rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
                            },
                            _ => None,
                        }
                    } else {
                        // Semicolon form: the mode and its values are the next parameters.
                        let at = |k: usize| groups.get(i + k).map(|g| g[0]);
                        match at(0) {
                            Some(5) => {
                                let n = at(1);
                                i += 2;
                                n.filter(|&n| n <= 255).map(|n| Color::Indexed(n as u8))
                            },
                            Some(2) => {
                                let (r, g, b) = (at(1), at(2), at(3));
                                i += 4;
                                match (r, g, b) {
                                    (Some(r), Some(g), Some(b)) => Some(Color::Rgb(r as u8, g as u8, b as u8)),
                                    _ => None,
                                }
                            },
                            _ => {
                                i += 1;
                                None
                            },
                        }
                    };
                    // 58 (the underline's color) is read past: nothing draws it.
                    if let Some(color) = color {
                        match code {
                            38 => p.fg = Some(color),
                            48 => p.bg = Some(color),
                            _ => {},
                        }
                    }
                },
                _ => {},
            }
        }
    }
}

impl Perform for Term {
    fn print(&mut self, c: char) {
        self.write(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' | 0x0b | 0x0c => self.newline(),
            b'\r' => self.col = 0,
            0x08 => self.col = self.col.saturating_sub(1),
            b'\t' => self.col = ((self.col / 8 + 1) * 8).min(MAX_COL),
            _ => {},
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        // Private modes (`?25l`, ...) and the like change nothing shown here.
        if ignore || !intermediates.is_empty() {
            return;
        }
        if action == 'm' {
            self.sgr(params);
            return;
        }
        let nums: Vec<u16> = params.iter().map(|g| g[0]).collect();
        let n = nums.first().copied().unwrap_or(0).max(1) as isize;
        let (row, col) = (self.row as isize, self.col as isize);
        match action {
            'A' => self.move_to(row - n, col),
            'B' => self.move_to(row + n, col),
            'C' => self.move_to(row, col + n),
            'D' => self.move_to(row, col - n),
            'E' => self.move_to(row + n, 0),
            'F' => self.move_to(row - n, 0),
            'G' => self.move_to(row, n - 1),
            // Rows count from the top of the live window: there is no screen.
            'H' | 'f' => {
                let c = nums.get(1).copied().unwrap_or(0).max(1) as isize;
                self.move_to(n - 1, c - 1);
            },
            'K' => self.erase_line(nums.first().copied().unwrap_or(0)),
            'J' => self.erase_display(nums.first().copied().unwrap_or(0)),
            's' => self.saved = Some((self.row, self.col, None)),
            'u' => {
                if let Some((r, c, _)) = self.saved {
                    self.move_to(r as isize, c as isize);
                }
            },
            _ => {},
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if !intermediates.is_empty() {
            return;
        }
        match byte {
            b'7' => self.saved = Some((self.row, self.col, Some(self.pen))),
            b'8' => {
                if let Some((r, c, pen)) = self.saved {
                    self.move_to(r as isize, c as isize);
                    if let Some(pen) = pen {
                        self.pen = pen;
                    }
                }
            },
            b'M' => self.move_to(self.row as isize - 1, self.col as isize),
            _ => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> String {
        Screen::of(bytes).spans().0
    }

    #[test]
    fn plain_text_stays_as_it_is() {
        assert_eq!(text(b"a\nb\n"), "a\nb");
        assert_eq!(Screen::of(b"a\nb").spans().1, vec![]);
    }

    #[test]
    fn a_carriage_return_writes_over_the_line() {
        assert_eq!(text(b"prog 10%\rprog 100%\ndone"), "prog 100%\ndone");
        // A shorter line over a longer one keeps its end, as a terminal does.
        assert_eq!(text(b"abcdef\rxy"), "xycdef");
        assert_eq!(text(b"abcdef\rxy\x1b[K"), "xy");
    }

    #[test]
    fn colors_become_styled_ranges() {
        let (t, s) = Screen::of(b"\x1b[31mred\x1b[0m plain \x1b[1;38;5;208mhot\x1b[m").spans();
        assert_eq!(t, "red plain hot");
        assert_eq!(s[0], (0..3, Pen { fg: Some(Color::Ansi(1)), ..Pen::default() }));
        assert_eq!(s[1], (10..13, Pen { bold: true, fg: Some(Color::Indexed(208)), ..Pen::default() }));
        let (_, s) = Screen::of(b"\x1b[38;2;1;2;3mx\x1b[48:2::4:5:6my").spans();
        assert_eq!(s[0].1.fg, Some(Color::Rgb(1, 2, 3)));
        assert_eq!(s[1].1.bg, Some(Color::Rgb(4, 5, 6)));
    }

    #[test]
    fn an_escape_cut_between_pieces_still_applies() {
        let mut s = Screen::default();
        s.feed(b"\x1b[3");
        s.feed(b"2mok\xe2\x9c");
        s.feed(b"\x93");
        let (t, st) = s.spans();
        assert_eq!(t, "ok✓");
        assert_eq!(st[0].1.fg, Some(Color::Ansi(2)));
    }

    #[test]
    fn cursor_moves_redraw_lines_above() {
        // Two progress lines redrawn in place, as cargo and docker do.
        let out = b"a 1\nb 1\n\x1b[2A\x1b[2Ka 2\n\x1b[2Kb 2\n";
        assert_eq!(text(out), "a 2\nb 2");
    }

    #[test]
    fn private_modes_and_titles_show_nothing() {
        assert_eq!(text(b"\x1b[?25lhi\x1b]0;title\x07\x1b[?25h"), "hi");
    }

    #[test]
    fn wide_characters_take_two_columns() {
        // Over the left half of 本: its right half goes blank.
        assert_eq!(text("日本\r\x1b[2Cx".as_bytes()), "日x ");
    }

    #[test]
    fn the_oldest_output_goes_past_the_tail() {
        let line = "x".repeat(1000) + "\n";
        let s = Screen::of(line.repeat(200).as_bytes());
        assert!(s.truncated());
        let (t, _) = s.spans();
        assert!(t.chars().count() <= TAIL_CHARS + LIVE_LINES * 1001);
    }
}
