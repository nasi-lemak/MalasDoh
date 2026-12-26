//! Runs a piece of the interface without a window, for tests.

use egui::{Event, Key, Modifiers, Ui};

/// One frame of `show`, with `events`.
pub fn frame(ctx: &egui::Context, events: Vec<Event>, show: impl FnMut(&mut Ui)) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
        events,
        ..Default::default()
    };
    ctx.run_ui(input, show).textures_delta.clear();
}

pub fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
}

/// `show`n, then again with `k` pressed: a dialog needs a frame to open.
pub fn press(k: Key, modifiers: Modifiers, mut show: impl FnMut(&mut Ui)) {
    let ctx = egui::Context::default();
    frame(&ctx, vec![], &mut show);
    frame(&ctx, vec![key(k, modifiers)], &mut show);
}

/// Clicks on what says `label` in what is `show`n.
pub fn click(ctx: &egui::Context, label: &str, mut show: impl FnMut(&mut Ui)) {
    fn find(s: &egui::Shape, label: &str) -> Option<egui::Pos2> {
        match s {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect().center()),
            egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, label)),
            _ => None,
        }
    }
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, &mut show);
    out.textures_delta.clear();
    let pos = out.shapes.iter().find_map(|s| find(&s.shape, label)).unwrap_or_else(|| panic!("no {label:?} is shown"));
    let button = |pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    for e in [Event::PointerMoved(pos), button(true), button(false)] {
        frame(ctx, vec![e], &mut show);
    }
}

/// Every sign in the app's texts has a glyph in the bundled fonts, so none
/// shows as an empty box, whatever fonts the system has.
#[test]
fn every_sign_has_a_glyph() {
    fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    let ctx = egui::Context::default();
    ctx.set_fonts(crate::fonts::bundled());
    frame(&ctx, Vec::new(), |_| {});
    // Not `has_glyph`: it is wrong about the face that has the replacement sign.
    let has = |family| -> std::collections::BTreeSet<char> {
        ctx.fonts_mut(|f| f.fonts.font(&family).characters().keys().copied().collect())
    };
    let (text_font, mono_font) = (has(egui::FontFamily::Proportional), has(egui::FontFamily::Monospace));
    let mut missing = std::collections::BTreeMap::<char, String>::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        // Tests may hold any text; comments are not shown.
        let shown = text.split("#[cfg(test)]").next().unwrap_or_default();
        for (n, line) in shown.lines().enumerate() {
            let line = line.split("// ").next().unwrap_or_default();
            if line.trim_start().starts_with("//") {
                continue;
            }
            for c in line.chars().filter(|c| !c.is_ascii()) {
                let known = [text_font.contains(&c), mono_font.contains(&c)];
                if known.contains(&false) {
                    missing.entry(c).or_insert(format!(
                        "{}:{} (proportional {}, monospace {})",
                        f.display(),
                        n + 1,
                        known[0],
                        known[1]
                    ));
                }
            }
        }
    }
    assert!(missing.is_empty(), "no glyph for: {missing:#?}");
}
