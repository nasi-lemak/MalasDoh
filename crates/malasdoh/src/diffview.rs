//! Shows a [`Diff`]: as one list or side by side, with the changed part of
//! each line marked, and steps from one difference to the next. Every
//! comparison in the app uses it. Only the rows in view are drawn, so a
//! large diff scrolls as well as a small one.

use std::ops::Range;
use std::sync::Arc;

use egui::{Color32, FontId, Id, Key, Modifiers, Rect, RichText, TextFormat};
use malasdoh_core::diff::{Diff, LineKind};

/// Narrower than this, two columns are too thin to read.
const TWO_COLUMNS: f32 = 560.0;
/// Characters before a line's text: its number, and + or −.
const MARGIN: usize = 8;

#[derive(Clone, Debug, PartialEq)]
struct Cell {
    /// Only on the first row of a line that takes several.
    no: Option<usize>,
    kind: LineKind,
    text: String,
    /// The part (bytes of `text`) that differs from the line it replaces.
    strong: Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// Between two parts of the file.
    Gap(String),
    One(Cell),
    Two(Option<Cell>, Option<Cell>),
}

struct Rows {
    key: (u64, bool, usize),
    rows: Vec<Row>,
    /// The first row of each difference.
    starts: Vec<usize>,
}

/// The bytes of `a` and `b` between what they start and end with in common;
/// nothing when they share too little for that to help.
fn changed_part(a: &str, b: &str) -> (Range<usize>, Range<usize>) {
    let start: usize = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    let (ra, rb) = (&a[start..], &b[start..]);
    let end: usize =
        ra.chars().rev().zip(rb.chars().rev()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    if a[..start].trim().is_empty() && a[a.len() - end..].trim().is_empty() {
        return (0..0, 0..0);
    }
    (start..a.len() - end, start..b.len() - end)
}

/// One line as rows of at most `cols` columns, so nothing is cut off.
fn wrap(no: Option<usize>, kind: LineKind, line: &str, strong: Range<usize>, cols: usize) -> Vec<Cell> {
    let cols = cols.max(10);
    let mut out = Vec::new();
    let mut cell = Cell { no, kind, text: String::new(), strong: 0..0 };
    let mut width = 0;
    let mut push = |cell: &mut Cell, width: &mut usize| {
        out.push(std::mem::replace(cell, Cell { no: None, kind, text: String::new(), strong: 0..0 }));
        *width = 0;
    };
    for (i, c) in line.char_indices() {
        // Wide characters take two columns; a tab shows as four spaces.
        let w = if c == '\t' {
            4
        } else if c.is_ascii() {
            1
        } else {
            2
        };
        if width + w > cols {
            push(&mut cell, &mut width);
        }
        let from = cell.text.len();
        if c == '\t' {
            cell.text.push_str("    ")
        } else {
            cell.text.push(c)
        }
        if strong.contains(&i) {
            if cell.strong.is_empty() {
                cell.strong.start = from;
            }
            cell.strong.end = cell.text.len();
        }
        width += w;
    }
    push(&mut cell, &mut width);
    out
}

fn build(d: &Diff, two: bool, cols: usize) -> (Vec<Row>, Vec<usize>) {
    let (mut rows, mut starts) = (Vec::new(), Vec::new());
    for h in &d.hunks {
        rows.push(Row::Gap(format!("Line {}", h.new_start.max(1))));
        let mut i = 0;
        while i < h.lines.len() {
            let l = &h.lines[i];
            if l.kind == LineKind::Context {
                let left = wrap(l.old_no, l.kind, &l.text, 0..0, cols);
                let right = wrap(l.new_no, l.kind, &l.text, 0..0, cols);
                if two {
                    rows.extend(left.into_iter().zip(right).map(|(a, b)| Row::Two(Some(a), Some(b))));
                } else {
                    rows.extend(right.into_iter().map(Row::One));
                }
                i += 1;
                continue;
            }
            // A run of changed lines: what went, and what came in its place.
            let run = &h.lines[i..];
            let run = &run[..run.iter().position(|l| l.kind == LineKind::Context).unwrap_or(run.len())];
            i += run.len();
            starts.push(rows.len());
            let old: Vec<_> = run.iter().filter(|l| l.kind == LineKind::Removed).collect();
            let new: Vec<_> = run.iter().filter(|l| l.kind == LineKind::Added).collect();
            let strong: Vec<_> = old.iter().zip(&new).map(|(a, b)| changed_part(&a.text, &b.text)).collect();
            let cells = |k: usize, removed: bool| -> Vec<Cell> {
                let part = strong.get(k).cloned().unwrap_or_default();
                match if removed { old.get(k) } else { new.get(k) } {
                    Some(l) => {
                        let (no, part) = if removed { (l.old_no, part.0) } else { (l.new_no, part.1) };
                        wrap(no, l.kind, &l.text, part, cols)
                    }
                    None => Vec::new(),
                }
            };
            if two {
                for k in 0..old.len().max(new.len()) {
                    let (mut a, mut b) = (cells(k, true).into_iter(), cells(k, false).into_iter());
                    loop {
                        match (a.next(), b.next()) {
                            (None, None) => break,
                            (x, y) => rows.push(Row::Two(x, y)),
                        }
                    }
                }
            } else {
                rows.extend((0..old.len()).flat_map(|k| cells(k, true)).map(Row::One));
                rows.extend((0..new.len()).flat_map(|k| cells(k, false)).map(Row::One));
            }
        }
    }
    (rows, starts)
}

#[derive(Clone, Copy, Default)]
struct View {
    stamp: u64,
    current: usize,
}

fn two_id() -> Id {
    Id::new("diff-two-columns")
}

fn cell_ui(ui: &mut egui::Ui, rect: Rect, cell: Option<&Cell>, font: &FontId, id: Id) {
    let s = crate::look::sem(ui.ctx());
    let v = ui.visuals();
    let Some(cell) = cell else {
        ui.painter().rect_filled(rect, 0.0, v.faint_bg_color);
        return;
    };
    let (sign, bg) = match cell.kind {
        LineKind::Context => (' ', Color32::TRANSPARENT),
        LineKind::Added => ('+', s.add_bg),
        LineKind::Removed => ('−', s.del_bg),
    };
    ui.painter().rect_filled(rect, 0.0, bg);
    let plain = |color| TextFormat::simple(font.clone(), color);
    let mut job = egui::text::LayoutJob::default();
    let no = cell.no.map(|n| n.to_string()).unwrap_or_default();
    let sign = if cell.no.is_some() || cell.kind == LineKind::Context { sign } else { ' ' };
    job.append(
        &format!("{no:>5} {sign} "),
        0.0,
        plain(if bg == Color32::TRANSPARENT { v.weak_text_color() } else { v.text_color() }),
    );
    let (a, b) = (cell.strong.start, cell.strong.end);
    job.append(&cell.text[..a], 0.0, plain(v.text_color()));
    // Underlined as well: the colour alone is not enough for everyone.
    let line = egui::Stroke::new(1.0, v.text_color());
    let marked = TextFormat { background: bg, underline: line, ..plain(v.strong_text_color()) };
    job.append(&cell.text[a..b], 0.0, marked);
    job.append(&cell.text[b..], 0.0, plain(v.text_color()));
    job.wrap.max_width = f32::INFINITY;
    ui.scope_builder(egui::UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        ui.add(egui::Label::new(job).selectable(true).extend());
    });
}

/// Show `d`, scrolling within `max_height`. `names` say what the old and the
/// new side are ("On the server", "Your version").
pub fn show(ui: &mut egui::Ui, d: &Diff, id: Id, max_height: f32, names: [&str; 2]) {
    if d.is_empty() {
        ui.label("No differences.");
        return;
    }
    let ctx = ui.ctx().clone();
    let wide = ui.available_width() >= TWO_COLUMNS && !crate::dlg::low(ui.ctx());
    let mut two = ctx.data(|m| m.get_temp::<bool>(two_id())).unwrap_or(false);
    let mut view: View = ctx.data(|m| m.get_temp(id)).unwrap_or_default();
    if view.stamp != d.stamp {
        view = View { stamp: d.stamp, current: 0 };
    }
    let total = {
        let mut n = 0;
        for h in &d.hunks {
            let mut before = LineKind::Context;
            for l in &h.lines {
                n += usize::from(l.kind != LineKind::Context && before == LineKind::Context);
                before = l.kind;
            }
        }
        n
    };
    let mut go = None;
    let keys = crate::dlg::in_use(ui);
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{}: +{} −{} lines", crate::dlg::count(total, "difference"), d.added, d.removed));
        if total > 1 {
            ui.separator();
            if ui.small_button("Previous").on_hover_text("Previous difference (Shift+F7)").clicked()
                || keys && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::F7))
            {
                go = Some((view.current + total - 1) % total);
            }
            if ui.small_button("Next").on_hover_text("Next difference (F7)").clicked()
                || keys && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F7))
            {
                go = Some((view.current + 1) % total);
            }
            ui.label(RichText::new(format!("{} of {total}", view.current + 1)).weak());
        }
        if wide {
            ui.separator();
            ui.selectable_value(&mut two, false, "One column");
            ui.selectable_value(&mut two, true, "Side by side");
        }
    });
    if let Some(n) = go {
        view.current = n;
    }
    ctx.data_mut(|m| {
        m.insert_temp(two_id(), two);
        m.insert_temp(id, view);
    });
    let two = two && wide;

    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let (row_h, char_w) = ctx.fonts_mut(|f| (f.row_height(&font).ceil() + 1.0, f.glyph_width(&font, '0')));
    let bar = ui.spacing().scroll.allocated_width() + 4.0;
    let width = ui.available_width() - bar;
    let side = if two { (width - 6.0) / 2.0 } else { width };
    let cols = ((side / char_w).floor() as usize).saturating_sub(MARGIN);
    let key = (d.stamp, two, cols);
    let cached = ctx.data(|m| m.get_temp::<Arc<Rows>>(id.with("rows"))).filter(|r| r.key == key);
    let rows = cached.unwrap_or_else(|| {
        let (rows, starts) = build(d, two, cols);
        let rows = Arc::new(Rows { key, rows, starts });
        ctx.data_mut(|m| m.insert_temp(id.with("rows"), rows.clone()));
        rows
    });

    if two {
        ui.horizontal(|ui| {
            // Each above its column, and no wider.
            let gap = ui.spacing().item_spacing.x;
            for name in names {
                ui.allocate_ui(egui::vec2(side + 6.0 - gap, ui.spacing().interact_size.y), |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate()).on_hover_text(name);
                });
            }
        });
    } else {
        // Side by side when both fit, else one above the other.
        let sem = crate::look::sem(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            for (sign, color, name) in [("−", sem.bad, names[0]), ("+", sem.good, names[1])] {
                let mut job = egui::text::LayoutJob::default();
                let font = egui::TextStyle::Body.resolve(ui.style());
                job.append(sign, 0.0, egui::TextFormat::simple(font.clone(), color));
                job.append(name, 6.0, egui::TextFormat::simple(font, ui.visuals().text_color()));
                let wide = ui.fonts_mut(|f| f.layout_job(job.clone())).size().x > ui.max_rect().width();
                let label = egui::Label::new(job);
                ui.add(if wide { label.truncate() } else { label.extend() }).on_hover_text(name);
                ui.add_space(16.0);
            }
        });
    }
    let mut area = egui::ScrollArea::vertical().id_salt(id).max_height(max_height).auto_shrink([false, true]);
    if let Some(n) = go
        && let Some(row) = rows.starts.get(n)
    {
        area = area.vertical_scroll_offset((row.saturating_sub(3)) as f32 * row_h);
    }
    let here = rows.starts.get(view.current).copied().filter(|_| total > 1);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        area.show_rows(ui, row_h, rows.rows.len(), |ui, range| {
            for i in range {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::hover());
                match &rows.rows[i] {
                    Row::Gap(text) => {
                        ui.painter().rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
                        ui.painter().text(
                            rect.left_center() + egui::vec2(6.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            text,
                            egui::TextStyle::Small.resolve(ui.style()),
                            ui.visuals().weak_text_color(),
                        );
                    }
                    Row::One(c) => cell_ui(ui, rect, Some(c), &font, id.with(i)),
                    Row::Two(a, b) => {
                        let left = Rect::from_min_size(rect.min, egui::vec2(side, row_h));
                        let right = left.translate(egui::vec2(side + 6.0, 0.0));
                        cell_ui(ui, left, a.as_ref(), &font, id.with((i, 0)));
                        cell_ui(ui, right, b.as_ref(), &font, id.with((i, 1)));
                    }
                }
                // Where Previous and Next have got to.
                if here == Some(i) {
                    let bar = Rect::from_min_size(rect.min, egui::vec2(3.0, row_h));
                    ui.painter().rect_filled(bar, 0.0, crate::look::sem(ui.ctx()).accent);
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use malasdoh_core::diff::diff;

    #[test]
    fn marks_only_what_changed_in_a_line() {
        let (a, b) = changed_part("listen 80;", "listen 8080;");
        assert_eq!((a, b), (9..9, 9..11));
        // Nothing in common: marking everything says nothing.
        assert_eq!(changed_part("abc", "xyz"), (0..0, 0..0));
        // Not in the middle of a character.
        let (a, _) = changed_part("né 1", "nè 1");
        assert_eq!(&"né 1"[a], "é");
    }

    #[test]
    fn long_lines_wrap_and_keep_their_text() {
        let line = "a".repeat(25) + "\tend";
        let cells = wrap(Some(7), LineKind::Added, &line, 25..29, 10);
        assert_eq!(cells.iter().map(|c| c.text.as_str()).collect::<String>(), line.replace('\t', "    "));
        assert_eq!(cells.iter().map(|c| c.no).collect::<Vec<_>>(), [Some(7), None, None, None]);
        assert!(cells[0].strong.is_empty() && !cells[2].strong.is_empty());
    }

    #[test]
    fn side_by_side_pairs_replaced_lines() {
        let d = diff("a\nb\nc\nd\n", "a\nB\nc\nd\ne\n", 3);
        let (rows, starts) = build(&d, true, 80);
        assert_eq!(starts.len(), 2);
        let Row::Two(Some(old), Some(new)) = &rows[starts[0]] else { panic!() };
        assert_eq!((old.text.as_str(), new.text.as_str()), ("b", "B"));
        let Row::Two(None, Some(new)) = &rows[starts[1]] else { panic!() };
        assert_eq!((new.text.as_str(), new.no), ("e", Some(5)));
        // One column: the old line, then the new.
        let (rows, starts) = build(&d, false, 80);
        let Row::One(c) = &rows[starts[0]] else { panic!() };
        assert_eq!((c.kind, c.text.as_str()), (LineKind::Removed, "b"));
    }
}
