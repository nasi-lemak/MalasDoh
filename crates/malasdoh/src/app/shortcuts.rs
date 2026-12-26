//! App-wide keys: switching tabs, new and closing terminals, a new
//! connection, and finding one. Those with Ctrl+Shift work everywhere; plain
//! Ctrl ones (Ctrl+N; Ctrl+K, also Ctrl+Shift+K) only while you are not typing in a terminal or
//! a text box, where the shell or the box has a use for them.

use crate::dlg::FitScreen as _;
use egui::{Key, Modifiers};
use malasdoh_core::profile::Profile;

use super::App;
use super::form::ProfileForm;
use super::palette::Cmd;
use crate::session::ConnState;

/// The connection list's search box.
pub const SEARCH_ID: &str = "connection-search";

impl App {
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        if crate::shortcut::blocked(ctx) {
            return;
        }
        // Without Shift: with it, Ctrl+_ is for programs in the terminal.
        let zoom = ctx.input_mut(|i| {
            let mut hit = |k| crate::shortcut::consume(i, Modifiers::COMMAND, k);
            if hit(Key::Plus) || hit(Key::Equals) {
                Some(0.1)
            } else if hit(Key::Minus) {
                Some(-0.1)
            } else {
                hit(Key::Num0).then_some(0.0)
            }
        });
        if let Some(by) = zoom {
            self.set_scale(if by == 0.0 { 1.0 } else { self.settings.scale + by });
        }
        let typing = crate::shortcut::typing(ctx);
        let in_terminal = self
            .active
            .and_then(|id| self.sessions.iter().find(|s| s.id == id))
            .is_some_and(|s| s.typing_in_terminal());
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        let (next_tab, prev_tab, next_pane, prev_pane, new_term, close, cmds, max, files, find, new_conn, help) = ctx
            .input_mut(|i| {
                let prev_tab = crate::shortcut::consume(i, ctrl_shift, Key::Tab);
                let next_tab = crate::shortcut::consume(i, Modifiers::CTRL, Key::Tab);
                let prev_pane = crate::shortcut::consume(i, Modifiers::CTRL, Key::PageUp);
                let next_pane = crate::shortcut::consume(i, Modifiers::CTRL, Key::PageDown);
                let new_term = crate::shortcut::consume(i, Modifiers::COMMAND | Modifiers::SHIFT, Key::T);
                let close = crate::shortcut::consume(i, Modifiers::COMMAND | Modifiers::SHIFT, Key::W);
                let cmds = crate::shortcut::consume(i, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
                let max = crate::shortcut::consume(i, Modifiers::COMMAND | Modifiers::SHIFT, Key::M);
                let files = crate::shortcut::consume(i, Modifiers::COMMAND | Modifiers::SHIFT, Key::E);
                let find = crate::shortcut::consume(i, Modifiers::COMMAND | Modifiers::SHIFT, Key::K)
                    || !typing && crate::shortcut::consume(i, Modifiers::COMMAND, Key::K);
                let new_conn = !typing && crate::shortcut::consume(i, Modifiers::COMMAND, Key::N);
                // F1 means help to programs in the terminal too.
                let help = !in_terminal && i.consume_key(Modifiers::NONE, Key::F1);
                (next_tab, prev_tab, next_pane, prev_pane, new_term, close, cmds, max, files, find, new_conn, help)
            });
        if help {
            self.show_keys_help = !self.show_keys_help;
        }
        if next_tab || prev_tab {
            self.cycle_session(if next_tab { 1 } else { -1 });
        }
        if new_conn {
            self.form = Some(ProfileForm::new(Profile::default(), true));
        }
        if find {
            self.run(ctx, Cmd::FindConnection);
        }
        if cmds {
            self.run(ctx, Cmd::Commands);
        }
        if max && self.active.is_some() && !self.compact {
            self.run(ctx, Cmd::Maximise);
        }
        if files && self.active.is_some() && !self.compact {
            self.run(ctx, Cmd::GoToFiles);
        }
        // What is in front closes first, not the terminal behind it.
        let close = close && !crate::dlg::close_front(ctx);
        let Some(s) = self.active.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id)) else { return };
        if next_pane || prev_pane {
            s.cycle_pane(if next_pane { 1 } else { -1 });
        }
        if new_term && s.state == ConnState::Connected {
            s.open_terminal(&self.shared, &self.settings);
        }
        if close {
            s.close_active();
        }
    }

    /// Show the next (or previous) connection tab.
    fn cycle_session(&mut self, step: isize) {
        let n = self.sessions.len() as isize;
        if n == 0 {
            return;
        }
        let here = self.active.and_then(|id| self.sessions.iter().position(|s| s.id == id)).unwrap_or(0) as isize;
        let s = &mut self.sessions[(here + step).rem_euclid(n) as usize];
        self.active = Some(s.id);
        s.focus_current();
    }
}

/// Every shortcut, by where it works.
const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Anywhere",
        &[
            ("Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous connection"),
            ("Ctrl+PgDn / Ctrl+PgUp", "Next / previous terminal or file tab"),
            ("Ctrl+Shift+T", "New terminal"),
            (
                "Ctrl+Shift+W",
                "Close the terminal or file tab (asks about unsaved changes); so does a middle click on it",
            ),
            ("Ctrl+Shift+P", "All commands: also finds open tabs and files, and connections"),
            ("Ctrl+Shift+E", "To the server's files, this computer's if shown, and back to the terminal or file"),
            ("Ctrl+Shift+M", "Only the terminal or file, and back (so does a double click on its tab)"),
            ("Ctrl+Shift+K", "Find a connection, or type user@host"),
            ("Ctrl+K, Ctrl+N", "Find a connection, new connection (not while typing in a terminal or box)"),
            ("F1", "This list (not while in a terminal)"),
        ],
    ),
    (
        "Dialogs and windows",
        &[
            ("Enter", "The main button (OK, Save, Rename…), except where it deletes or overwrites"),
            ("Ctrl+Enter", "The main button where Enter types a new line, and to save to production"),
            ("Esc", "Cancel, or close the window"),
        ],
    ),
    (
        "Connection list (after a click, or Down from the search box)",
        &[
            ("↑ ↓, letters", "Move; jump to a name"),
            ("Enter", "Connect"),
            ("F2", "Edit"),
            ("Delete", "Delete (asks first)"),
            ("Shift+F10", "Its menu"),
            ("Enter in the search box", "Connect to the first match, or to a server typed as user@host:port"),
        ],
    ),
    (
        "File lists (after a click, or Ctrl+Shift+E)",
        &[
            ("↑ ↓ Home End PgUp PgDn", "Move (Shift extends)"),
            ("Letters", "Jump to a name"),
            ("Ctrl+A, Esc", "Select all, select none"),
            ("Enter", "Open"),
            ("Ctrl+Enter", "Copy to the other side: download, or upload"),
            ("F2, Delete", "Rename, delete"),
            ("Ctrl+C", "Copy the paths"),
            ("Ctrl+Shift+N", "New folder"),
            ("Backspace, Alt+↑", "Folder above"),
            ("Alt+← / Alt+→", "Back / forward"),
            ("F5", "Refresh"),
            ("Ctrl+L, Ctrl+F", "The path box, the filter box"),
            ("Shift+F10", "Its menu"),
        ],
    ),
    (
        "Other lists",
        &[
            ("Transfers: Delete, Space", "Cancel, pause or continue the selected"),
            ("Servers to run on: Space, Ctrl+A", "Tick, tick all"),
            ("Find files results: Enter", "Open in the editor"),
        ],
    ),
    ("Editor", &[("Ctrl+S", "Save"), ("Ctrl+F, Ctrl+H, F3", "Find, replace, find next"), ("Ctrl+G", "Go to line")]),
    ("Terminal", &[("Ctrl+Shift+F", "Search the scrollback")]),
];

impl App {
    pub(super) fn keys_help_ui(&mut self, ctx: &egui::Context) {
        if !self.show_keys_help {
            return;
        }
        let mut open = true;
        let shown = egui::Window::new("Keyboard shortcuts")
            .open(&mut open)
            .default_width(560.0)
            .default_height((ctx.content_rect().height() - 120.0).clamp(300.0, 720.0))
            .fit_to_screen(ctx)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (place, keys) in HELP {
                        ui.label(egui::RichText::new(*place).strong());
                        egui::Grid::new(("keys-help", *place)).num_columns(2).spacing([16.0, 2.0]).show(ui, |ui| {
                            for (k, what) in *keys {
                                ui.monospace(*k);
                                // Wraps on a narrow screen.
                                ui.add(egui::Label::new(*what).wrap());
                                ui.end_row();
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
            });
        if crate::dlg::closes(ctx, &shown) {
            open = false;
        }
        self.show_keys_help = open;
    }
}
