//! What the phone apps tell the app: touch, the keyboard, going to the
//! background and coming back, the lock.

use super::*;

impl App {
    /// Sizes for a touch screen (phones, tablets): larger buttons and rows,
    /// and on-screen keys over the terminal.
    pub fn set_touch(&mut self, ctx: &egui::Context, touch: bool) {
        crate::look::set_touch(ctx, touch);
    }

    /// The platform says whether the on-screen keyboard is showing: while it
    /// is, typing in a terminal on a phone hides all but the terminal and its
    /// keys.
    pub fn set_keyboard_up(&self, ctx: &egui::Context, up: bool) {
        crate::look::set_keyboard_up(ctx, up);
    }

    /// The platform says whether a hardware keyboard is attached: if so, the
    /// terminal's row of extra keys goes.
    pub fn set_hardware_keyboard(&self, ctx: &egui::Context, attached: bool) {
        crate::look::set_hardware_keyboard(ctx, attached);
    }

    /// Connections open or opening: a phone keeps the app running for them.
    pub fn open_connections(&self) -> usize {
        self.sessions.iter().filter(|s| matches!(s.state, ConnState::Connected | ConnState::Connecting(_))).count()
    }

    /// Gone to the background (a phone): saves what is open, and starts the
    /// clock for the app lock.
    pub fn went_away(&mut self) {
        self.went_away_at(std::time::SystemTime::now());
    }

    /// The same, for a platform that only got to say so later.
    pub fn went_away_at(&mut self, since: std::time::SystemTime) {
        for t in self.sessions.iter_mut().flat_map(|s| s.terms.iter_mut()) {
            t.term.refocus = t.term.had_focus;
        }
        self.shutdown();
        self.away_since = Some(since);
    }

    /// Whether the app lock is on: what is on the screen is then also kept
    /// out of the system's list of recent apps, where it can be.
    pub fn is_private(&self) -> bool {
        self.settings.app_lock && crate::lock::available()
    }

    /// Back in front after time in the background (a phone): connect again
    /// what dropped meanwhile. Lasting terminals come back as they were;
    /// open files keep their edits. With the app lock on, after half a
    /// minute away it asks to be unlocked first.
    pub fn resumed(&mut self) {
        if self.settings.app_lock && crate::lock::available() && self.away_since.take().is_some_and(long_ago) {
            self.locked = true;
            self.unlock_asked = false;
        }
        for t in self.sessions.iter_mut().flat_map(|s| s.terms.iter_mut()) {
            t.term.take_focus |= std::mem::take(&mut t.term.refocus);
        }
        let shared = self.shared.clone();
        for s in &mut self.sessions {
            s.check_alive();
            if s.state == ConnState::Disconnected && !s.disconnected_by_user {
                s.connect(&shared);
            }
        }
    }

    /// [`Self::frame`] for phones and tablets: drawn inside the part of the
    /// screen the system leaves free (egui's root covers all of it, under the
    /// status bar and the notch too), with the rest in the panel colour.
    pub fn frame_in_safe_area(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.lock_screen(ui) {
            return;
        }
        if let Some((id, text)) = self.paste_into.take() {
            // The Paste button below was tapped: the field has its focus back.
            ctx.memory_mut(|m| m.request_focus(id));
            ctx.input_mut(|i| i.events.push(egui::Event::Paste(text)));
        }
        // Android's Back: closes a menu, a dialog or a window, like Escape;
        // with none open, goes from a connection back to the list.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::BrowserBack)) {
            if egui::Popup::is_any_open(&ctx) {
                let ev = |pressed| egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                ctx.input_mut(|i| i.events.extend([ev(true), ev(false)]));
            } else {
                crate::dlg::press_back(&ctx);
            }
        }
        ui.painter().rect_filled(ctx.viewport_rect(), 0.0, ui.visuals().panel_fill);
        let free = ctx.content_rect();
        ui.scope_builder(egui::UiBuilder::new().max_rect(free), |ui| self.frame(ui));
        if crate::dlg::take_back(&ctx) && self.compact && !self.layout.show_connections && self.active.is_some() {
            self.layout.show_connections = true;
        }
        self.paste_button(&ctx);
    }

    /// Locked: the lock screen, and nothing else, until the system's prompt
    /// says so. Returns whether it is locked.
    pub(super) fn lock_screen(&mut self, ui: &mut egui::Ui) -> bool {
        if !self.locked {
            return false;
        }
        if let Some(ok) = crate::lock::take_answer() {
            self.unlock_asked = false;
            if ok {
                self.locked = false;
                return false;
            }
        }
        if !self.unlock_asked {
            // Ask straight away; the button asks again after a cancel.
            self.unlock_asked = true;
            crate::lock::ask();
        }
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(ctx.viewport_rect(), 0.0, ui.visuals().panel_fill);
        let free = ctx.content_rect();
        ui.scope_builder(egui::UiBuilder::new().max_rect(free), |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(free.height() / 3.0);
                ui.heading("MalasDoh is locked");
                ui.label(RichText::new("Open connections stay open.").weak());
                ui.add_space(12.0);
                if ui.add(crate::look::primary(ui, "Unlock")).clicked() {
                    self.unlock_asked = true;
                    crate::lock::ask();
                }
            });
        });
        // The answer arrives from another thread: look again soon.
        ctx.request_repaint_after(Duration::from_millis(250));
        true
    }

    /// A touch screen's keyboard may have no way to paste (the iPhone's
    /// has none): a Paste button under the text field being typed in.
    pub(super) fn paste_button(&mut self, ctx: &egui::Context) {
        if !crate::look::is_touch(ctx) || !crate::clipboard::available() {
            return;
        }
        let Some(ime) = ctx.output(|o| o.ime) else { return };
        let Some(field) = ctx.memory(|m| m.focused()) else { return };
        if ime.purpose == egui::IMEPurpose::Terminal {
            return; // The terminal has its own, in its row of keys.
        }
        egui::Area::new(egui::Id::new("paste-button"))
            .order(egui::Order::Tooltip)
            .fixed_pos(ime.rect.left_bottom() + egui::vec2(0.0, 4.0))
            .show(ctx, |ui| {
                if ui.button("Paste").clicked()
                    && let Some(text) = crate::clipboard::read()
                {
                    self.paste_into = Some((field, text));
                    ctx.request_repaint();
                }
            });
    }
}
