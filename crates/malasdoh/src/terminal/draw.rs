//! Drawing the terminal's cells.

use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Pos2, Rect, Stroke, Vec2};

use super::engine::{Engine, Spot};
use crate::themes::Theme;

/// The grid on the screen.
#[derive(Clone)]
pub struct Cells {
    pub rect: Rect,
    pub font: FontId,
    pub w: f32,
    pub h: f32,
    pub rows: u16,
    pub cols: u16,
}

impl Cells {
    /// The cell at `p` (the nearest, outside), and whether in its right half.
    pub fn at(&self, p: Pos2) -> (u16, u16, bool) {
        let x = ((p.x - self.rect.left()) / self.w).clamp(0.0, f32::from(self.cols) - 0.01);
        let row = ((p.y - self.rect.top()) / self.h).floor().clamp(0.0, f32::from(self.rows - 1)) as u16;
        (row, x as u16, x.fract() > 0.5)
    }

    pub fn place(&self, row: u16, col: u16, wide: u16) -> Rect {
        let min = self.rect.min + Vec2::new(f32::from(col) * self.w, f32::from(row) * self.h);
        Rect::from_min_size(min, Vec2::new(self.w * f32::from(wide), self.h))
    }
}

pub struct Look<'a> {
    pub theme: &'a Theme,
    pub focused: bool,
    /// Places found by a search, in order, and which one is current.
    pub found: &'a [(Spot, Spot)],
    pub current: usize,
    /// Text an input method is composing.
    pub composing: &'a str,
}

/// Neighbouring cells drawn as one piece of text.
struct Run {
    start: u16,
    text: String,
    format: TextFormat,
}

pub fn paint(ui: &egui::Ui, engine: &Engine, cells: &Cells, look: &Look) {
    let painter = ui.painter_at(cells.rect);
    let th = look.theme;
    let term = &engine.term;
    let colors = term.colors();
    let base = |i: usize, own: Color32| colors[i].map_or(own, to32);
    let ground = base(NamedColor::Background as usize, th.bg);
    if ground != th.bg {
        painter.rect_filled(cells.rect, 0.0, ground);
    }
    let dim = too_faint(th, ground);
    let selection = term.selection.as_ref().and_then(|s| s.to_range(term));
    let cursor = term.grid().cursor.point;
    let shape = if engine.mode().contains(TermMode::SHOW_CURSOR) && engine.offset() == 0 {
        term.cursor_style().shape
    } else {
        CursorShape::Hidden
    };
    let block = shape == CursorShape::Block && look.focused && look.composing.is_empty();
    let top = engine.spot(engine.point(0, 0)).line;
    let mut hits = look.found.partition_point(|(_, end)| end.line < top);

    for row in 0..cells.rows {
        let mut runs: Vec<Run> = Vec::new();
        let mut ground_from: Option<(u16, Color32)> = None;
        let fill = |from: u16, to: u16, c: Color32| {
            painter.rect_filled(cells.place(row, from, to - from), 0.0, c);
        };
        for (col, cell) in engine.row(row).iter().enumerate() {
            let point = engine.point(row, col as u16);
            let (mut fg, mut bg) = (color(cell.fg, cell, th, colors), color_bg(cell.bg, th, colors));
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = crate::look::mix(bg, fg, 0.6);
            }
            if selection.is_some_and(|s| s.contains(point)) {
                bg = th.selection;
            }
            let spot = engine.spot(point);
            while look.found.get(hits).is_some_and(|(_, end)| *end < spot) {
                hits += 1;
            }
            if look.found.get(hits).is_some_and(|(start, _)| *start <= spot) {
                // The theme's yellow: strong for the current one, faint for
                // the others, text readable on each.
                let yellow = th.ansi[3];
                (fg, bg) =
                    if hits == look.current { (th.bg, yellow) } else { (th.fg, crate::look::mix(th.bg, yellow, 0.4)) };
            }
            if block && point == cursor {
                (fg, bg) = (th.bg, base(NamedColor::Cursor as usize, th.cursor));
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            if bg == ground
                && let Some((_, better)) = dim.iter().find(|(c, _)| *c == fg)
            {
                fg = *better;
            }
            // The background, over as many cells as have the same.
            let col = col as u16;
            if ground_from.is_none_or(|(_, c)| c != bg) {
                if let Some((from, c)) = ground_from
                    && c != ground
                {
                    fill(from, col, c);
                }
                ground_from = Some((col, bg));
            }
            let lined = cell.flags.intersects(Flags::ALL_UNDERLINES);
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let blank = cell.c == ' ' || cell.c == '\0' || cell.c == '\t';
            if blank && !lined && !cell.flags.contains(Flags::STRIKEOUT) {
                // Between words: one piece of text rather than two.
                if let Some(r) = runs.last_mut().filter(|r| {
                    let plain = r.format.underline == Stroke::NONE && r.format.strikethrough == Stroke::NONE;
                    plain && r.text.is_ascii() && usize::from(r.start) + r.text.len() == usize::from(col)
                }) {
                    r.text.push(' ');
                }
                continue;
            }
            let line = |on: bool| if on { Stroke::new(1.0, fg) } else { Stroke::NONE };
            let format = TextFormat {
                font_id: cells.font.clone(),
                color: fg,
                italics: cell.flags.contains(Flags::ITALIC),
                underline: line(lined),
                strikethrough: line(cell.flags.contains(Flags::STRIKEOUT)),
                ..Default::default()
            };
            let c = if blank { ' ' } else { cell.c };
            // Anything that may be of another width goes on its own, so what
            // follows stays in its column.
            let joins = c.is_ascii() && cell.zerowidth().is_none();
            match runs.last_mut() {
                Some(r)
                    if joins
                        && r.text.is_ascii()
                        && r.format == format
                        && r.start as usize + r.text.len() == usize::from(col) =>
                {
                    r.text.push(c);
                }
                _ => {
                    let mut text = String::from(c);
                    text.extend(cell.zerowidth().into_iter().flatten());
                    runs.push(Run { start: col, text, format });
                }
            }
        }
        if let Some((from, c)) = ground_from
            && c != ground
        {
            fill(from, cells.cols, c);
        }
        for r in runs {
            let single = !r.text.is_ascii();
            if single && let Some(c) = r.text.chars().next().filter(|_| r.text.chars().nth(1).is_none()) {
                if boxes(&painter, cells.place(row, r.start, 1), c, r.format.color) {
                    continue;
                }
                crate::fonts::need(ui.ctx(), c);
            }
            let wide = if single && engine.row(row)[r.start as usize].flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            let color = r.format.color;
            let mut job = LayoutJob::default();
            job.append(&r.text, 0.0, r.format);
            job.wrap.max_width = f32::INFINITY;
            let galley = painter.ctx().fonts_mut(|f| f.layout_job(job));
            let place = cells.place(row, r.start, wide);
            // In the middle of its cells, and level with the rest.
            let x = if single { place.center().x - galley.size().x / 2.0 } else { place.left() };
            let y = if single { place.center().y - galley.size().y / 2.0 } else { place.top() };
            painter.galley(Pos2::new(x, y), galley, color);
        }
    }

    let (Ok(row), col) = (u16::try_from(cursor.line.0), cursor.column.0 as u16) else { return };
    let wide = if term.grid()[cursor].flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
    let at = cells.place(row, col, wide);
    let ink = base(NamedColor::Cursor as usize, th.cursor);
    if !look.composing.is_empty() && engine.offset() == 0 {
        let font = cells.font.clone();
        let galley = painter.layout_no_wrap(look.composing.to_string(), font, th.fg);
        let back = Rect::from_min_size(at.min, Vec2::new(galley.size().x, cells.h));
        painter.rect_filled(back, 0.0, th.selection);
        painter.galley(at.min, galley, th.fg);
        painter.hline(back.x_range(), back.bottom() - 1.0, Stroke::new(1.0, ink));
        return;
    }
    match shape {
        CursorShape::Hidden => {}
        _ if !look.focused => {
            painter.rect_stroke(at, 0.0, Stroke::new(1.0, ink), egui::StrokeKind::Inside);
        }
        CursorShape::Block => {}
        CursorShape::Beam => {
            painter.rect_filled(at.with_max_x(at.left() + 2.0), 0.0, ink);
        }
        CursorShape::Underline => {
            painter.rect_filled(at.with_min_y(at.bottom() - 2.0), 0.0, ink);
        }
        CursorShape::HollowBlock => {
            painter.rect_stroke(at, 0.0, Stroke::new(1.0, ink), egui::StrokeKind::Inside);
        }
    }
}

/// Lines and blocks, drawn to the edges of the cell: from a font there would
/// be gaps between the rows. Whether `c` was one.
fn boxes(painter: &egui::Painter, r: Rect, c: char, ink: Color32) -> bool {
    // Which arms there are, and how thick: left, right, up, down; 1 thin, 2
    // thick, 3 double.
    let arms: [u8; 4] = match c {
        '─' => [1, 1, 0, 0],
        '━' => [2, 2, 0, 0],
        '│' => [0, 0, 1, 1],
        '┃' => [0, 0, 2, 2],
        '┌' | '╭' => [0, 1, 0, 1],
        '┐' | '╮' => [1, 0, 0, 1],
        '└' | '╰' => [0, 1, 1, 0],
        '┘' | '╯' => [1, 0, 1, 0],
        '├' => [0, 1, 1, 1],
        '┤' => [1, 0, 1, 1],
        '┬' => [1, 1, 0, 1],
        '┴' => [1, 1, 1, 0],
        '┼' => [1, 1, 1, 1],
        '╴' => [1, 0, 0, 0],
        '╵' => [0, 0, 1, 0],
        '╶' => [0, 1, 0, 0],
        '╷' => [0, 0, 0, 1],
        '┏' => [0, 2, 0, 2],
        '┓' => [2, 0, 0, 2],
        '┗' => [0, 2, 2, 0],
        '┛' => [2, 0, 2, 0],
        '┣' => [0, 2, 2, 2],
        '┫' => [2, 0, 2, 2],
        '┳' => [2, 2, 0, 2],
        '┻' => [2, 2, 2, 0],
        '╋' => [2, 2, 2, 2],
        '═' => [3, 3, 0, 0],
        '║' => [0, 0, 3, 3],
        '╔' => [0, 3, 0, 3],
        '╗' => [3, 0, 0, 3],
        '╚' => [0, 3, 3, 0],
        '╝' => [3, 0, 3, 0],
        '╠' => [0, 3, 3, 3],
        '╣' => [3, 0, 3, 3],
        '╦' => [3, 3, 0, 3],
        '╩' => [3, 3, 3, 0],
        '╬' => [3, 3, 3, 3],
        _ => return blocks(painter, r, c, ink),
    };
    let px = 1.0 / painter.pixels_per_point();
    let round = |v: f32| (v / px).round() * px;
    let (cx, cy) = (round(r.center().x), round(r.center().y));
    let thin = round((r.width() / 8.0).max(px)).max(px);
    let double = arms.contains(&3);
    // A double line is two thin ones, `gap` to each side of the middle.
    let gap = if double { round((r.width() / 5.0).max(2.0 * px)) } else { 0.0 };
    let bar = |x0: f32, x1: f32, y0: f32, y1: f32| {
        painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1)), 0.0, ink);
    };
    let [l, r_, u, d] = arms.map(|a| a > 0);
    for (i, arm) in arms.into_iter().enumerate() {
        let half = round(if arm == 2 { thin } else { thin / 2.0 }).max(px / 2.0);
        let offsets: &[f32] = match arm {
            0 => continue,
            3 => &[-gap, gap],
            _ => &[0.0],
        };
        let (across, opposite) =
            if i < 2 { ((u, d), if i == 0 { r_ } else { l }) } else { ((l, r_), if i == 2 { d } else { u }) };
        for &o in offsets {
            // How far past the middle: a double line stops at the one it
            // meets on its side, and goes round the other at a corner.
            let meets = if o < 0.0 { across.0 } else { across.1 };
            let past = if arm != 3 || (opposite && !meets) {
                0.0
            } else if meets {
                -gap
            } else {
                gap
            } + half;
            match i {
                0 => bar(r.left(), cx + past, cy + o - half, cy + o + half),
                1 => bar(cx - past, r.right(), cy + o - half, cy + o + half),
                2 => bar(cx + o - half, cx + o + half, r.top(), cy + past),
                _ => bar(cx + o - half, cx + o + half, cy - past, r.bottom()),
            }
        }
    }
    true
}

fn blocks(painter: &egui::Painter, r: Rect, c: char, ink: Color32) -> bool {
    let part = |x0: f32, x1: f32, y0: f32, y1: f32| {
        let at = |x: f32, y: f32| Pos2::new(r.left() + x * r.width(), r.top() + y * r.height());
        painter.rect_filled(Rect::from_min_max(at(x0, y0), at(x1, y1)), 0.0, ink);
    };
    match c {
        '▀' => part(0.0, 1.0, 0.0, 0.5),
        '▁'..='█' => part(0.0, 1.0, 1.0 - (c as u32 - '▀' as u32) as f32 / 8.0, 1.0),
        '▉'..='▏' => part(0.0, 1.0 - (c as u32 - '█' as u32) as f32 / 8.0, 0.0, 1.0),
        '▐' => part(0.5, 1.0, 0.0, 1.0),
        '░' | '▒' | '▓' => {
            let much = 0.25 * (c as u32 - '░' as u32 + 1) as f32;
            painter.rect_filled(r, 0.0, ink.gamma_multiply(much));
        }
        '▔' => part(0.0, 1.0, 0.0, 0.125),
        '▕' => part(0.875, 1.0, 0.0, 1.0),
        _ => return false,
    }
    true
}

pub fn to32(c: Rgb) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

/// Colour `i` of the 256, then of the text (256), background and cursor.
pub fn indexed(i: usize, th: &Theme) -> Color32 {
    match i {
        0..16 => th.ansi[i],
        16..232 => {
            let i = i as u8 - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        232..=255 => {
            let v = 8 + (i as u8 - 232) * 10;
            Color32::from_rgb(v, v, v)
        }
        257 => th.bg,
        258 => th.cursor,
        // Faint versions of the first eight.
        259..=266 => crate::look::mix(th.bg, th.ansi[i - 259], 0.6),
        _ => th.fg,
    }
}

/// The theme's colours that can hardly be read on its background (`ls` in
/// dark blue), and what is drawn instead. Black, white and greys are left
/// alone: they are often meant to be faint.
fn too_faint(th: &Theme, ground: Color32) -> Vec<(Color32, Color32)> {
    use crate::look::{contrast, mix};
    let colours = (1..7).chain(9..15).map(|i| th.ansi[i]);
    let faint = colours.filter(|c| contrast(*c, ground) < 3.0);
    faint
        .map(|c| {
            (c, (1..=10).map(|t| mix(c, th.fg, t as f32 / 10.0)).find(|m| contrast(*m, ground) >= 3.0).unwrap_or(th.fg))
        })
        .collect()
}

fn color(c: Color, cell: &Cell, th: &Theme, colors: &Colors) -> Color32 {
    let i = match c {
        Color::Spec(rgb) => return to32(rgb),
        Color::Named(n) => n as usize,
        Color::Indexed(i) => i as usize,
    };
    // Bold brightens the first 8 colours, as xterm does.
    let i = if i < 8 && cell.flags.contains(Flags::BOLD) { i + 8 } else { i };
    colors[i].map_or_else(|| indexed(i, th), to32)
}

fn color_bg(c: Color, th: &Theme, colors: &Colors) -> Color32 {
    let i = match c {
        Color::Spec(rgb) => return to32(rgb),
        Color::Named(n) => n as usize,
        Color::Indexed(i) => i as usize,
    };
    colors[i].map_or_else(|| indexed(i, th), to32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_can_be_read() {
        for t in crate::themes::THEMES {
            for (_, better) in too_faint(t, t.bg) {
                assert!(crate::look::contrast(better, t.bg) >= 3.0, "{}", t.name);
            }
        }
        let t = &crate::themes::THEMES[0];
        assert!(too_faint(t, t.bg).iter().all(|(c, _)| t.ansi.contains(c)));
    }

    #[test]
    fn colours() {
        let t = &crate::themes::THEMES[0];
        assert_eq!(indexed(1, t), t.ansi[1]);
        assert_eq!(indexed(16, t), Color32::from_rgb(0, 0, 0));
        assert_eq!(indexed(231, t), Color32::from_rgb(255, 255, 255));
        let none = Colors::default();
        let plain = Cell::default();
        let bold = Cell { flags: Flags::BOLD, ..Default::default() };
        assert_eq!(color(Color::Indexed(1), &plain, t, &none), t.ansi[1]);
        assert_eq!(color(Color::Indexed(1), &bold, t, &none), t.ansi[9]);
        assert_eq!(color(Color::Named(NamedColor::Foreground), &bold, t, &none), t.fg);
        assert_eq!(color_bg(Color::Named(NamedColor::Background), t, &none), t.bg);
        assert_eq!(color(Color::Spec(Rgb { r: 1, g: 2, b: 3 }), &plain, t, &none), Color32::from_rgb(1, 2, 3));
    }
}
