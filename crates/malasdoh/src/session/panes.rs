//! The tabs of a connection: which is shown, which has the keyboard, and
//! drawing them.

use super::*;

impl Session {
    /// `pane` is about to close: if it is the one shown, the tab after it
    /// (or before, for the last one) is shown instead.
    pub(super) fn leave(&mut self, pane: Pane) {
        if self.active != Some(pane) {
            return;
        }
        let tabs: Vec<Pane> = self.panes().into_iter().map(|(p, _)| p).collect();
        self.active = next_shown(&tabs, pane);
        if self.active == self.split {
            self.split = None;
        }
    }

    /// The pane commands are for: of two side by side, the one that had the
    /// keyboard last.
    pub fn current(&self) -> Option<Pane> {
        self.split.filter(|_| self.split_last).or(self.active)
    }

    fn has_keyboard(&self, pane: Pane) -> bool {
        match pane {
            Pane::Term(id) => self.terms.iter().any(|t| t.id == id && t.term.had_focus),
            Pane::Editor(id) => self.editors.iter().any(|e| e.id == id && e.typing),
            Pane::Log(_) => false,
        }
    }

    /// "End it?" for a terminal asked to close while something runs in it.
    fn end_ask_ui(&mut self, ctx: &egui::Context) {
        let Some(id) = self.end_ask else { return };
        // It ended meanwhile, or was never more than a prompt.
        let Some(t) = self.terms.iter().find(|t| t.id == id && t.is_live()) else {
            self.end_ask = None;
            return;
        };
        let who = Who::of(&self.profile);
        let mut answer = None;
        crate::dlg::modal(ctx, egui::Id::new(("end-terminal", self.id)), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 480.0));
            ui.heading(format!("Close {}?", t.title()));
            who.line(ui);
            ui.label("Something is running in it, and ends with it.");
            ui.label(
                RichText::new("To leave something running, start it in a lasting terminal (⏷ next to + Terminal).")
                    .weak(),
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                // Not on Enter: that is typed into terminals all day.
                if ui.add(crate::look::danger(ui, "End it and close")).clicked() {
                    answer = Some(true);
                }
                if ui.button("Keep it open").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                    answer = Some(false);
                }
            });
        });
        let Some(end) = answer else { return };
        self.end_ask = None;
        if end {
            self.close_terminal(id);
        }
        self.focus_active();
    }

    /// "Save the changes?" for a file asked to close.
    pub(super) fn close_ask_ui(&mut self, ctx: &egui::Context, shared: &Shared, settings: &Settings) {
        // A save that was called off (or failed) does not close it later.
        if let Some(id) = self.close_after_save
            && !self.editors.iter().any(|e| e.id == id && !matches!(e.state, EditorState::Ready))
        {
            self.close_after_save = None;
        }
        let Some(id) = self.close_ask else { return };
        let Some(ed) = self.editors.iter_mut().find(|e| e.id == id) else {
            self.close_ask = None;
            return;
        };
        enum Answer {
            Save,
            Discard,
            Cancel,
        }
        let connected = self.state == ConnState::Connected;
        let who = Who::of(&self.profile);
        let mut answer = None;
        crate::dlg::modal(ctx, egui::Id::new(("close-file", self.id)), |ui| {
            ui.heading(format!("Save {} before closing it?", sftp::file_name(&ed.session.path)));
            who.line(ui);
            ui.monospace(&ed.session.path);
            ui.label(if connected {
                "Your changes are only in the editor, not on the server."
            } else {
                "Your changes are only in the editor. The server is not connected: reconnect to save them."
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let save = ui.add_enabled(connected, crate::look::primary(ui, "Save and close"));
                if save.clicked() || (connected && crate::dlg::enter(ui, false)) {
                    answer = Some(Answer::Save);
                }
                if ui.button("Keep editing").on_hover_text("Esc").clicked() || crate::dlg::escape(ui) {
                    answer = Some(Answer::Cancel);
                }
                ui.separator();
                if ui
                    .add(crate::look::danger(ui, "Discard changes"))
                    .on_hover_text("The changes are gone for good")
                    .clicked()
                {
                    answer = Some(Answer::Discard);
                }
            });
        });
        let Some(answer) = answer else { return };
        self.close_ask = None;
        match answer {
            Answer::Cancel => self.focus_active(),
            Answer::Discard => {
                shared.drafts.remove(self.profile.id, &ed.session.path, ed.access.is_sudo());
                self.close_editor(id);
                self.focus_active();
            }
            Answer::Save => {
                let action = ed.request_save(settings.review_before_save);
                self.close_after_save = Some(id);
                if let Some(a) = action {
                    self.editor_action(id, a, shared, settings);
                }
            }
        }
    }

    /// The terminal shown has the keyboard (on a phone, the rest makes room).
    /// In a terminal, or in a file.
    pub fn typing_in_pane(&self) -> bool {
        [self.active, self.split].into_iter().flatten().any(|p| self.has_keyboard(p))
    }

    pub fn typing_in_terminal(&self) -> bool {
        let shown = [self.active, self.split].into_iter().flatten();
        shown.filter(|p| matches!(p, Pane::Term(_))).any(|p| self.has_keyboard(p))
    }

    /// Give a file just opened the keyboard, unless that is in use.
    pub(super) fn focus_opened(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.focus_if_idle)
            && !crate::shortcut::typing(ctx)
            && !crate::shortcut::blocked(ctx)
            && !crate::look::is_touch(ctx)
        {
            self.focus_active();
        }
    }

    /// The file list that has the keyboard, for after a window or a dialog.
    pub fn focused_list(&self) -> Option<List> {
        if self.browser.has_keyboard() {
            Some(List::Server)
        } else {
            self.local.as_ref().filter(|l| l.has_keyboard()).map(|_| List::Local)
        }
    }

    /// The keyboard goes from the terminal or file to the server's files, to
    /// this computer's if shown, and back.
    pub fn next_list(&mut self, ctx: &egui::Context) {
        let next = match self.focused_list() {
            None => Some(List::Server),
            Some(List::Server) => self.local.is_some().then_some(List::Local),
            Some(List::Local) => None,
        };
        if !next.is_some_and(|l| self.focus_list(ctx, l)) {
            self.focus_active();
        }
    }

    /// Give the keyboard to a file list, if it is still shown.
    pub fn focus_list(&mut self, ctx: &egui::Context, list: List) -> bool {
        // From the terminal or a text box, which would keep it.
        ctx.memory_mut(|m| m.focused().map(|id| m.surrender_focus(id)));
        self.browser.drop_keyboard();
        if let Some(l) = &mut self.local {
            l.drop_keyboard();
        }
        match (list, &mut self.local) {
            (List::Server, _) => self.browser.take_keyboard(),
            (List::Local, Some(l)) => l.take_keyboard(),
            (List::Local, None) => return false,
        }
        true
    }

    /// Give the keyboard to the pane shown (after switching to it).
    pub fn focus_active(&mut self) {
        if let Some(p) = self.active {
            self.focus_pane(p);
        }
    }

    /// Give the keyboard back to the pane used last.
    pub fn focus_current(&mut self) {
        if let Some(p) = self.current() {
            self.focus_pane(p);
        }
    }

    /// Give the keyboard to `pane`, one of those shown.
    pub fn focus_pane(&mut self, pane: Pane) {
        self.split_last = self.split == Some(pane);
        match pane {
            Pane::Term(id) => {
                if let Some(t) = self.terms.iter_mut().find(|t| t.id == id) {
                    t.term.take_focus = true;
                }
            }
            Pane::Editor(id) => {
                if let Some(e) = self.editors.iter_mut().find(|e| e.id == id) {
                    e.focus();
                }
            }
            Pane::Log(_) => {}
        }
    }

    /// The next (or previous, with `step` -1) pane in tab order.
    pub fn cycle_pane(&mut self, step: isize) {
        let panes: Vec<Pane> = self.panes().into_iter().map(|(p, _)| p).collect();
        if panes.is_empty() {
            return;
        }
        let here = self.current().and_then(|a| panes.iter().position(|p| *p == a)).unwrap_or(0) as isize;
        let to = panes[(here + step).rem_euclid(panes.len() as isize) as usize];
        self.show_pane(to);
    }

    /// Close the pane in use, as [`Self::close_pane`].
    pub fn close_active(&mut self) {
        if let Some(p) = self.current() {
            self.close_pane(p);
        }
    }

    /// Close a terminal (asking when something runs in it), a followed log,
    /// or a file (asking about unsaved changes). If it was shown, the keyboard goes to what is shown next.
    pub fn close_pane(&mut self, pane: Pane) {
        let shown = self.active == Some(pane) || self.split == Some(pane);
        match pane {
            Pane::Term(id)
                if self.terms.iter().any(|t| t.id == id && t.is_live() && t.lasting.is_none() && t.term.running()) =>
            {
                self.end_ask = Some(id);
                return;
            }
            Pane::Term(id) => self.close_terminal(id),
            Pane::Log(id) => self.close_log(id),
            Pane::Editor(id) => self.close_file(id),
        }
        if shown {
            self.focus_active();
        }
    }

    /// Every pane, with its label, in tab order. Files of the same name say
    /// which folder they are in.
    pub fn panes(&self) -> Vec<(Pane, String)> {
        let mut v: Vec<(Pane, String)> = self.terms.iter().map(|t| (Pane::Term(t.id), t.title())).collect();
        v.extend(self.logs.iter().map(|l| (Pane::Log(l.id), l.title())));
        let name = |p: &str| malasdoh_core::sftp::file_name(p).to_string();
        v.extend(self.editors.iter().map(|e| {
            let path = &e.session.path;
            let twin = self.editors.iter().any(|o| o.id != e.id && name(&o.session.path) == name(path));
            let folder = name(&malasdoh_core::sftp::parent(path));
            let title = if twin && !folder.is_empty() { format!("{folder}/{}", e.title()) } else { e.title() };
            (Pane::Editor(e.id), title)
        }));
        v
    }

    /// What a pane's tab says when pointed at.
    pub fn pane_hint(&self, pane: Pane) -> String {
        match pane {
            Pane::Term(id) => match self.terms.iter().find(|t| t.id == id) {
                Some(t) => {
                    let mut s = t.term.cwd.clone().map(|d| format!("In {d}\n")).unwrap_or_default();
                    s.push_str(&match &t.lasting {
                        Some(name) => format!(
                            "Lasting ({name}): it keeps running on the server if the connection drops, and comes back \
                             on reconnect. In tmux, scroll back with Ctrl+B then [ (q to leave)."
                        ),
                        None => "Ends if the connection drops.".into(),
                    });
                    s
                }
                None => String::new(),
            },
            Pane::Log(id) => self.logs.iter().find(|l| l.id == id).map(|l| l.path.clone()).unwrap_or_default(),
            Pane::Editor(id) => {
                self.editors.iter().find(|e| e.id == id).map(|e| e.session.path.clone()).unwrap_or_default()
            }
        }
    }

    /// Show `pane` and give it the keyboard. In a split view, one that is
    /// shown stays where it is; another takes the place of the one in use.
    pub fn show_pane(&mut self, pane: Pane) {
        self.compact_view = CompactView::Panes;
        if self.split.is_none() || self.split != Some(pane) && self.active != Some(pane) && !self.split_last {
            self.active = Some(pane);
        } else if self.active != Some(pane) {
            self.split = Some(pane);
        }
        self.focus_pane(pane);
    }

    /// Move the tab at `from` to `to`, among those of `kind`.
    pub fn move_pane(&mut self, kind: Pane, from: usize, to: usize) {
        fn shift<T>(v: &mut Vec<T>, from: usize, to: usize) {
            if from < v.len() && to < v.len() {
                let x = v.remove(from);
                v.insert(to, x);
            }
        }
        match kind {
            Pane::Term(_) => shift(&mut self.terms, from, to),
            Pane::Log(_) => shift(&mut self.logs, from, to),
            Pane::Editor(_) => shift(&mut self.editors, from, to),
        }
    }

    /// Show a second pane beside the active one, or stop. With only one pane,
    /// a new terminal is opened for the other side.
    pub fn toggle_split(&mut self, shared: &Shared, settings: &Settings) {
        if let Some(right) = self.split.take() {
            // What was used last stays.
            if self.split_last {
                self.active = Some(right);
            }
            return self.focus_active();
        }
        let active = self.active;
        let other = self.panes().into_iter().map(|(p, _)| p).find(|p| Some(*p) != active);
        match other {
            Some(p) => {
                self.split = Some(p);
                self.focus_pane(p);
            }
            None if self.state == ConnState::Connected => {
                self.open_terminal(shared, settings);
                self.split = self.active;
                self.active = active;
                if let Some(p) = self.split {
                    self.focus_pane(p);
                }
            }
            None => {}
        }
    }

    pub fn pane_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        self.focus_opened(ui.ctx());
        self.offer_lasting_ui(ui, shared, settings);
        self.drafts_ui(ui, shared, settings);
        let panes = self.panes();
        // A split side that closed, or became the active pane, goes away.
        if self.split.is_some_and(|s| Some(s) == self.active || !panes.iter().any(|(p, _)| *p == s)) {
            self.split = None;
        }
        if self.split.is_some_and(|p| self.has_keyboard(p)) {
            self.split_last = true;
        } else if self.split.is_none() || self.active.is_some_and(|p| self.has_keyboard(p)) {
            self.split_last = false;
        }
        match (self.active, self.split) {
            (Some(left), Some(right)) => {
                let mut pick = None;
                let mut close = false;
                let half = ui.available_width() / 2.0;
                egui::Panel::right(egui::Id::new("split-side"))
                    .resizable(true)
                    .default_size(half)
                    .size_range(160.0..=(2.0 * half - 160.0).max(161.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let name = panes.iter().find(|(p, _)| *p == right).map(|(_, n)| n.clone());
                            egui::ComboBox::from_id_salt(("split-pick", self.id))
                                .selected_text(name.unwrap_or_default())
                                .show_ui(ui, |ui| {
                                    for (p, n) in panes.iter().filter(|(p, _)| *p != left) {
                                        if ui.selectable_label(*p == right, n).clicked() {
                                            pick = Some(*p);
                                        }
                                    }
                                });
                            if ui.small_button("✖").on_hover_text("Back to one pane").clicked() {
                                close = true;
                            }
                        });
                        self.render_pane(Some(right), ui, shared, settings);
                    });
                // A header on this side too, so the two line up.
                let name = panes.iter().find(|(p, _)| *p == left).map(|(_, n)| n.clone()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.set_min_height(ui.spacing().interact_size.y);
                    ui.label(RichText::new(name).weak());
                });
                self.render_pane(Some(left), ui, shared, settings);
                if pick.is_some() {
                    self.split = pick;
                } else if close {
                    self.split = None;
                }
            }
            (active, _) => self.render_pane(active, ui, shared, settings),
        }
        self.dialogs_ui(ui, shared, settings);
    }

    pub(super) fn render_pane(&mut self, pane: Option<Pane>, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        match pane {
            Some(Pane::Term(id)) => {
                let Some(t) = self.terms.iter_mut().find(|t| t.id == id) else { return };
                t.term.set_font_size(settings.terminal_font_size);
                let opts = crate::terminal::TermOptions {
                    theme: crate::look::terminal_theme(ui.ctx()),
                    copy_on_select: settings.copy_on_select,
                    ctrl_v_pastes: settings.ctrl_v_pastes,
                    alt_is_meta: settings.alt_is_meta,
                    confirm_paste: settings.confirm_paste,
                    right_click_menu: settings.right_click_menu,
                    touch: crate::look::is_touch(ui.ctx()),
                    // A hardware keyboard has the keys the row would add; but
                    // an on-screen keyboard showing is typed on.
                    on_screen_keys: crate::look::is_touch(ui.ctx())
                        && (!crate::look::hardware_keyboard(ui.ctx()) || crate::look::keyboard_up(ui.ctx())),
                    compact: crate::dlg::narrow(ui.ctx()),
                    tools: self.split.is_some() && !crate::dlg::narrow(ui.ctx()),
                };
                let out = t.term.ui(ui, &opts);
                if out.again {
                    t.ended = false;
                    if self.state == ConnState::Connected {
                        self.shell_again(id, shared);
                    } else if self.state == ConnState::Disconnected {
                        self.reconnect = true;
                    }
                    return;
                }
                if out.start_log {
                    let host = edit::host_backup_dir(
                        &shared.paths.data_dir.join("logs"),
                        &self.profile.host,
                        self.profile.port,
                    );
                    let stamp = time::OffsetDateTime::now_utc()
                        .format(&time::macros::format_description!("[year][month][day]-[hour][minute][second]Z"))
                        .unwrap_or_default();
                    let path = host.join(format!("{stamp}-terminal{id}.log"));
                    match t.term.start_log(path.clone()) {
                        Ok(()) => self.toast = Some((format!("Logging to {}", path.display()), false, Instant::now())),
                        Err(e) => self.toast = Some((format!("Could not start the log: {e}"), true, Instant::now())),
                    }
                }
                if let Some(tx) = &t.tx {
                    if let Some((c, r)) = out.resize {
                        let _ = tx.send(ShellCmd::Resize(c, r));
                    }
                    if !out.send.is_empty() {
                        t.used = true;
                        // Kept for "type into several terminals".
                        self.typed.push((id, out.send.clone()));
                        let _ = tx.send(ShellCmd::Input(out.send));
                    }
                }
            }
            Some(Pane::Editor(id)) => {
                let Some(ed) = self.editors.iter_mut().find(|e| e.id == id) else { return };
                let place = Place {
                    who: &Who::of(&self.profile),
                    connected: self.state == ConnState::Connected && self.fs.is_some(),
                    font_size: settings.editor_font_size,
                    review: settings.review_before_save,
                };
                if let Some(action) = ed.ui(ui, &place) {
                    self.editor_action(id, action, shared, settings);
                }
            }
            Some(Pane::Log(id)) => {
                let Some(l) = self.logs.iter_mut().find(|l| l.id == id) else { return };
                if let Some(LogAction::Restart) = l.ui(ui) {
                    let (path, sudo) = (l.path.clone(), l.sudo);
                    self.close_log(id);
                    self.follow(path, sudo, shared);
                }
            }
            None => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.3);
                    ui.label(RichText::new("Nothing open").strong());
                    ui.label("Double-click a file in the list to edit it, or work in a terminal.");
                    ui.add_space(6.0);
                    if self.state == ConnState::Connected
                        && ui.add(crate::look::primary(ui, "New terminal")).on_hover_text("Ctrl+Shift+T").clicked()
                    {
                        self.open_terminal(shared, settings);
                    }
                });
            }
        }
    }

    pub(super) fn dialogs_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        let checker = self.conn.clone().map(|c| (c, self.checker_sudo()));
        let backups =
            shared.transfer.read().unwrap().backup.then(|| self.profile.backup_dir(&shared.paths.backups_dir()));
        self.sync.ui(ui.ctx(), &Who::of(&self.profile), self.fs.as_ref(), checker, backups, shared, self.id);
        if let Some((path, backup)) = self.backups_ui(ui.ctx()) {
            self.restore_backup(path, backup, shared);
        }
        self.reviews_ui(ui.ctx(), shared);
        self.close_ask_ui(ui.ctx(), shared, settings);
        self.end_ask_ui(ui.ctx());
        self.not_opened_ui(ui.ctx(), shared, settings);
        match self.patch.ui(ui.ctx(), &Who::of(&self.profile), self.id) {
            Some(crate::patch_ui::PatchAction::Check { text, base, strip, sudo }) => {
                self.patch_check(text, base, strip, sudo, shared)
            }
            Some(crate::patch_ui::PatchAction::Apply) => self.patch_apply(shared, settings),
            None => {}
        }
        match self.find.ui(ui.ctx(), self.id) {
            Some(FindAction::Search { dir, name, contains, depth, sudo }) => {
                match commands::find(&dir, &name, &contains, depth, crate::find_ui::LIMIT) {
                    Ok(cmd) => self.run_find(cmd, sudo, shared),
                    Err(e) => self.find.done(Err(format!("{e:#}"))),
                }
            }
            Some(FindAction::Reveal(p)) => {
                self.reveal(&p, shared);
            }
            Some(FindAction::Open(p)) => self.open_file(p, false, shared, settings),
            None => {}
        }
    }
}
