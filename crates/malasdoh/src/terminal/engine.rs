//! The terminal itself: what the server sends goes in, and the screen, the
//! lines above it and the answers to the program's questions come out. The
//! emulation is Alacritty's; nothing here draws or knows about egui.

use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};

/// Lines kept above the screen.
pub const SCROLLBACK: usize = 10_000;

/// What the emulator wants done; collected while output is processed.
#[derive(Clone, Default)]
pub struct Outbox(Arc<Mutex<Vec<Event>>>);

impl EventListener for Outbox {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}

struct Size {
    rows: usize,
    cols: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// What came of some output, besides what is on the screen.
#[derive(Default)]
pub struct Fed {
    /// Answers to the program (where is the cursor, what are you).
    pub reply: Vec<u8>,
    /// Text a program put on the clipboard (OSC 52). Asking what is on it is
    /// never answered.
    pub copied: Option<String>,
}

/// A place in the text that stays with it as lines scroll by: the line,
/// counted since the terminal opened, and the column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Spot {
    pub line: i64,
    pub col: usize,
}

pub struct Engine {
    pub term: Term<Outbox>,
    parser: Processor,
    outbox: Outbox,
    /// Lines that have scrolled off the top of the screen so far.
    scrolled: i64,
    /// Output came since the last [`Engine::find`].
    pub changed: bool,
}

/// How much of the text a click selects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pick {
    Cells,
    Word,
    Line,
}

impl Engine {
    pub fn new(rows: u16, cols: u16) -> Self {
        let outbox = Outbox::default();
        let config = Config {
            scrolling_history: SCROLLBACK,
            // A path or an address is one word.
            semantic_escape_chars: ",│`|\"' ()[]{}<>\t".into(),
            ..Default::default()
        };
        let term = Term::new(config, &Size { rows: rows.into(), cols: cols.into() }, outbox.clone());
        Self { term, parser: Processor::new(), outbox, scrolled: 0, changed: false }
    }

    /// Process output. `color` is what an indexed colour (or 256, the text,
    /// 257, the background, and 258, the cursor) looks like, for programs that
    /// ask.
    pub fn feed(&mut self, bytes: &[u8], color: impl Fn(usize) -> Rgb) -> Fed {
        self.counting(|e| e.parser.advance(&mut e.term, bytes));
        self.changed = true;
        self.answer(color)
    }

    /// A program can hold back drawing until a screen is complete, for a
    /// moment. How long until it is shown anyway.
    pub fn held_back(&mut self) -> Option<std::time::Duration> {
        let until = self.parser.sync_timeout().sync_timeout()?;
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            self.counting(|e| e.parser.stop_sync(&mut e.term));
            self.changed = true;
            return None;
        }
        Some(left)
    }

    /// Run `f`, and count the lines that scroll away meanwhile. The view
    /// moves along with them when it is not at the bottom, which tells.
    fn counting(&mut self, f: impl FnOnce(&mut Self)) {
        let at_bottom = self.offset() == 0;
        let had = self.history();
        if at_bottom && had > 0 {
            self.term.scroll_display(Scroll::Delta(1));
        }
        let from = self.offset();
        f(self);
        let grown = self.history().saturating_sub(had);
        self.scrolled += grown.max(self.offset().saturating_sub(from)) as i64;
        if at_bottom {
            self.term.scroll_display(Scroll::Bottom);
        }
    }

    fn answer(&mut self, color: impl Fn(usize) -> Rgb) -> Fed {
        let mut out = Fed::default();
        for e in std::mem::take(&mut *self.outbox.0.lock().unwrap()) {
            match e {
                Event::PtyWrite(s) => out.reply.extend_from_slice(s.as_bytes()),
                Event::ColorRequest(i, format) => {
                    let c = self.term.colors()[i].unwrap_or_else(|| color(i));
                    out.reply.extend_from_slice(format(c).as_bytes());
                }
                Event::TextAreaSizeRequest(format) => {
                    let (rows, cols) = self.size();
                    // Nominal cells: nothing here draws pictures.
                    let size = WindowSize { num_lines: rows, num_cols: cols, cell_width: 8, cell_height: 16 };
                    out.reply.extend_from_slice(format(size).as_bytes());
                }
                Event::ClipboardStore(_, text) => out.copied = Some(text),
                _ => {}
            }
        }
        out
    }

    /// (rows, columns)
    pub fn size(&self) -> (u16, u16) {
        (self.term.screen_lines() as u16, self.term.columns() as u16)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = (usize::from(rows), usize::from(cols));
        let before = self.history();
        self.term.resize(Size { rows, cols });
        // Lines that wrap anew push others out at the top, also while there
        // is room below the last one. Taking that room away and giving it
        // back brings them in again.
        let grid = self.term.grid();
        let below = (grid.cursor.point.line.0 + 1..rows as i32).rev();
        let free = below.take_while(|l| grid[Line(*l)].is_clear()).count();
        let back = self.history().saturating_sub(before).min(free);
        if back > 0 && !self.mode().contains(TermMode::ALT_SCREEN) {
            self.term.resize(Size { rows: rows - back, cols });
            self.term.resize(Size { rows, cols });
        }
        self.changed = true;
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Lines above the screen.
    pub fn history(&self) -> usize {
        self.term.history_size()
    }

    /// How many lines the view is above the bottom.
    pub fn offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// Up is positive.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn go_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// The place shown at (row, column) of the view.
    pub fn point(&self, row: u16, col: u16) -> Point {
        Point::new(Line(i32::from(row) - self.offset() as i32), Column(col.into()))
    }

    pub fn spot(&self, p: Point) -> Spot {
        Spot { line: self.scrolled + i64::from(p.line.0), col: p.column.0 }
    }

    /// Row `row` of the view, and whether it goes on in the next one.
    pub fn row(&self, row: u16) -> &[Cell] {
        let line = &self.term.grid()[self.point(row, 0).line];
        &line[Column(0)..Column(self.term.columns())]
    }

    /// The text around row `row` as the program wrote it, one character per
    /// cell, with lines that wrapped joined, and where in it the row starts.
    pub fn joined(&self, row: u16) -> (String, usize) {
        let grid = self.term.grid();
        let wraps = |l: Line| grid[l][self.term.last_column()].flags.contains(Flags::WRAPLINE);
        let here = self.point(row, 0).line;
        // A web address is a few rows at most.
        let mut first = here;
        while first > self.term.topmost_line() && here - first < 10 && wraps(first - 1) {
            first -= 1;
        }
        let mut last = here;
        while last < self.term.bottommost_line() && last - here < 10 && wraps(last) {
            last += 1;
        }
        let mut text = String::new();
        let mut line = first;
        while line <= last {
            text.extend(grid[line][Column(0)..Column(self.term.columns())].iter().map(|c| c.c));
            line += 1;
        }
        (text, (here - first).0 as usize * self.term.columns())
    }

    pub fn select(&mut self, pick: Pick, row: u16, col: u16, right_half: bool) {
        let ty = match pick {
            Pick::Cells => SelectionType::Simple,
            Pick::Word => SelectionType::Semantic,
            Pick::Line => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, self.point(row, col), side(right_half)));
    }

    pub fn extend(&mut self, row: u16, col: u16, right_half: bool) {
        let p = self.point(row, col);
        if let Some(s) = &mut self.term.selection {
            s.update(p, side(right_half));
        }
    }

    pub fn unselect(&mut self) {
        self.term.selection = None;
    }

    /// The selected text; `None` for nothing, or only a click.
    pub fn selected(&self) -> Option<String> {
        self.term.selection_to_string().filter(|t| !t.is_empty())
    }

    /// Everything still kept.
    pub fn all_text(&self) -> String {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        self.term.bounds_to_string(start, end)
    }

    /// Every place `text` is found, oldest first: the first and last cell.
    /// Capitals count only if there are any in `text`.
    pub fn find(&mut self, text: &str) -> Vec<(Spot, Spot)> {
        self.changed = false;
        let mut pattern = String::new();
        for c in text.chars() {
            if !c.is_alphanumeric() && c.is_ascii() && !c.is_ascii_whitespace() {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        if pattern.is_empty() {
            return Vec::new();
        }
        let Ok(mut regex) = RegexSearch::new(&pattern) else { return Vec::new() };
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        RegexIter::new(start, end, Direction::Right, &self.term, &mut regex)
            .map(|m| (self.spot(*m.start()), self.spot(*m.end())))
            .collect()
    }

    /// Scroll so `at` is in the middle of the view.
    pub fn show(&mut self, at: Spot) {
        let line = at.line - self.scrolled;
        let middle = self.term.screen_lines() as i64 / 2;
        let offset = (middle - line).clamp(0, self.history() as i64);
        self.scroll(offset as i32 - self.offset() as i32);
    }
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(rows: u16, cols: u16, text: &str) -> Engine {
        let mut e = Engine::new(rows, cols);
        feed(&mut e, text);
        e
    }

    fn feed(e: &mut Engine, text: &str) -> Fed {
        e.feed(text.as_bytes(), |_| Rgb { r: 1, g: 2, b: 3 })
    }

    fn row(e: &Engine, r: u16) -> String {
        e.row(r).iter().map(|c| c.c).collect::<String>().trim_end().to_string()
    }

    fn numbered(range: std::ops::Range<i32>) -> String {
        range.map(|i| format!("line {i}\r\n")).collect()
    }

    /// Making the window smaller, then larger, loses nothing.
    #[test]
    fn resizing_keeps_all_the_text() {
        let long = "0123456789".repeat(12);
        let mut e = engine(24, 80, &format!("{}{long}\r\nIMPORTANT", numbered(0..40)));
        let before = e.all_text();
        for (rows, cols) in [(10, 80), (24, 80), (24, 30), (5, 20), (40, 120), (24, 80)] {
            e.resize(rows, cols);
            assert!(e.all_text().contains(&long), "{rows}x{cols}");
            assert!(e.all_text().trim_end().ends_with("IMPORTANT"), "{rows}x{cols}");
            assert!((0..rows).any(|r| row(&e, r) == "IMPORTANT"), "{rows}x{cols}: the newest line is on screen");
        }
        assert_eq!(e.all_text().trim_end(), before.trim_end());
    }

    /// Where there is room below, nothing goes out at the top.
    #[test]
    fn wrapping_anew_uses_the_room_there_is() {
        let long = "0123456789".repeat(4);
        let mut e = engine(20, 80, &format!("first\r\n{long}\r\n{long}\r\n$ "));
        e.resize(20, 30);
        assert_eq!((row(&e, 0), row(&e, 5), e.history()), ("first".into(), "$".into(), 0));
        // What a program has drawn below the cursor stays as well.
        feed(&mut e, "\x1b[18;1Hbelow\x1b[6;3H");
        e.resize(20, 15);
        assert!(e.all_text().contains("first") && e.all_text().contains("below"));
        // With no room, the newest lines are what is seen.
        let mut e = engine(4, 80, &format!("first\r\n{long}\r\n{long}\r\n$ "));
        e.resize(4, 30);
        assert_eq!((row(&e, 3), e.history()), ("$".into(), 2));
    }

    /// Reading back stays where it is while more arrives, also once old lines
    /// start to go.
    #[test]
    fn output_does_not_move_what_is_being_read() {
        for history in [100, SCROLLBACK as i32 + 500] {
            let mut e = engine(10, 40, &numbered(0..history));
            e.scroll(30);
            let (seen, at) = (row(&e, 3), e.spot(e.point(3, 0)));
            e.select(Pick::Word, 3, 0, false);
            feed(&mut e, &numbered(5000..5020));
            assert_eq!(row(&e, 3), seen, "{history}");
            assert_eq!(e.spot(e.point(3, 0)), at, "{history}");
            assert_eq!(e.selected().as_deref(), Some("line"));
            e.go_to_bottom();
            feed(&mut e, &numbered(5020..5023));
            assert_eq!(row(&e, 8), "line 5022");
            // Still the same text, now far up.
            e.show(at);
            assert!((0..10).any(|r| row(&e, r) == seen && e.spot(e.point(r, 0)) == at), "{history}");
        }
    }

    #[test]
    fn selecting() {
        let mut e = engine(10, 20, "ls /var/log/syslog.1 done\r\nsecond line");
        e.select(Pick::Word, 0, 5, false);
        assert_eq!(e.selected().as_deref(), Some("/var/log/syslog.1"), "across a wrapped line");
        e.select(Pick::Line, 0, 5, false);
        assert_eq!(e.selected().as_deref().map(str::trim_end), Some("ls /var/log/syslog.1 done"));
        e.select(Pick::Cells, 1, 0, false);
        assert_eq!(e.selected(), None, "a click");
        e.extend(2, 5, true);
        assert_eq!(e.selected().as_deref(), Some("done\nsecond").map(|_| " done\nsecond"));
        assert_eq!(e.joined(1), (format!("{:<40}", "ls /var/log/syslog.1 done"), 20));
    }

    #[test]
    fn finding() {
        let mut e = engine(5, 40, &numbered(0..100));
        let hits = e.find("line 7");
        // "line 7" and "line 70" to "line 79".
        assert_eq!(hits.len(), 11);
        assert_eq!((hits[0].0, hits[0].1.col), (Spot { line: 7, col: 0 }, 5));
        e.show(hits[0].0);
        assert!((0..5).any(|r| row(&e, r) == "line 7"));
        assert_eq!(e.find("LINE 7").len(), 0);
        assert_eq!(e.find("(.*").len(), 0, "not a pattern");
        feed(&mut e, "a (.* b\r\n");
        assert!(e.changed);
        assert_eq!(e.find("(.*").len(), 1);
    }

    #[test]
    fn answers_programs() {
        let mut e = Engine::new(24, 80);
        assert_eq!(feed(&mut e, "abc\x1b[6n").reply, b"\x1b[1;4R");
        assert!(!feed(&mut e, "\x1b[c").reply.is_empty());
        assert!(feed(&mut e, "\x1b]11;?\x07").reply.starts_with(b"\x1b]11;rgb:0101/0202/0303"));
        // The clipboard can be set, and never read.
        assert_eq!(feed(&mut e, "\x1b]52;c;aGVsbG8=\x07").copied.as_deref(), Some("hello"));
        let asked = feed(&mut e, "\x1b]52;c;?\x07");
        assert!(asked.reply.is_empty() && asked.copied.is_none());
        assert!(feed(&mut e, "plain").reply.is_empty());
    }

    /// Lines as mc and tmux draw them on servers without UTF-8, and a
    /// repeated character as htop sends it.
    #[test]
    fn line_drawing_and_repeats() {
        let e = engine(5, 20, "\x1b(0lqk\x1b(B x\x1b[4b|");
        assert_eq!(row(&e, 0), "┌─┐ xxxxx|");
    }
}
