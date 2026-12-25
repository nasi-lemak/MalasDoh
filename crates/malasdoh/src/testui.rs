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
