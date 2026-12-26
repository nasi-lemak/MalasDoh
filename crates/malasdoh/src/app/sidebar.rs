//! The list of connections at the left.

use super::*;

impl App {
    pub(super) fn sidebar_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Connections");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("+").on_hover_text("New connection (Ctrl+N)").clicked() {
                    self.form = Some(ProfileForm::new(Profile::default(), true));
                }
            });
        });
        // With a terminal open, the one that also works from there: Ctrl+K
        // stays the shell's, and a name typed after it would be run.
        let hint = match self.sessions.is_empty() {
            _ if crate::look::is_touch(ui.ctx()) => "Search, or user@host",
            true => "Search, or user@host (Ctrl+K)",
            false => "Search (Ctrl+Shift+K)",
        };
        let search = ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .id(egui::Id::new(shortcuts::SEARCH_ID))
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        );
        // Enter connects to the first match; ↓ goes down into the list.
        if search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.filter.trim().is_empty() {
            self.search_enter();
        }
        if search.has_focus()
            && let Some(&first) = self.side_order.first()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
        {
            search.surrender_focus();
            self.side_sel.only(&first);
            self.side_sel.focused = true;
        }
        ui.separator();
        if self.quick_connect_ui(ui) {
            return;
        }
        if self.profiles.profiles.is_empty() {
            ui.label("No saved connections yet.");
            if ui.button("New connection…").clicked() {
                self.form = Some(ProfileForm::new(Profile::default(), true));
            }
            if ui.button("Import from ~/.ssh/config").clicked() {
                self.import_ssh_config();
            }
            return;
        }
        // On a phone the list is what is seen first, not the welcome page.
        if self.compact && self.sessions.is_empty() && !self.last.tabs.is_empty() {
            if ui.add(crate::look::primary(ui, "Reopen last session")).clicked() {
                self.reopen_last();
                self.layout.show_connections = false;
                return;
            }
            ui.separator();
        }
        let mut connect = None;
        let mut another = None;
        let mut edit = None;
        // The list's keys, once it was clicked: arrows, letters, Enter, F2, Delete.
        let profiles = &self.profiles;
        let (key, scroll) = self
            .side_sel
            .keys(ui.ctx(), &self.side_order, |id| profiles.get(*id).map(|p| p.display_name()).unwrap_or_default());
        match key {
            Some(KeyAction::Open(id)) => connect = Some(id),
            Some(KeyAction::Rename(id)) => edit = Some(id),
            Some(KeyAction::Delete) if !self.side_sel.selected.is_empty() => {
                self.organise = Some(organise::Organise::Delete(self.side_sel.selected.clone()));
            }
            Some(KeyAction::FocusFilter) => {
                self.side_sel.focused = false;
                crate::shortcut::focus_select(
                    ui.ctx(),
                    egui::Id::new(shortcuts::SEARCH_ID),
                    self.filter.chars().count(),
                );
            }
            _ => {}
        }
        if let Some(i) = scroll {
            self.side_scroll = self.side_order.get(i).copied();
        }
        // What is marked follows the tab shown, for the two not to name
        // different servers; unless the list is being used.
        let shown = self.active.and_then(|id| self.sessions.iter().find(|s| s.id == id)).map(|s| s.profile.id);
        if shown != self.side_shown && !self.side_sel.focused {
            self.side_shown = shown;
            match shown.filter(|id| self.profiles.get(*id).is_some()) {
                Some(id) => {
                    self.side_sel.only(&id);
                    self.side_scroll = Some(id);
                }
                None => self.side_sel.clear(),
            }
        }
        let mut order = Vec::new();
        let mut duplicate = None;
        let mut rdp_via = None;
        let mut group_proxy = None;
        let mut toggled = None;
        let mut many = None;
        let prev_order = self.side_order.clone();
        let tunnels: Vec<(uuid::Uuid, String)> = self.wg_store.tunnels.iter().map(|t| (t.id, t.name.clone())).collect();
        // A line stays free below the list for the hint.
        let hint_height = ui.text_style_height(&egui::TextStyle::Small) + 2.0 * ui.spacing().item_spacing.y;
        let list_height = (ui.available_height() - hint_height).max(60.0);
        let list = egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(list_height).show(ui, |ui| {
            let groups = self.profiles.groups();
            for group in &groups {
                let mut members: Vec<&Profile> = self
                    .profiles
                    .profiles
                    .iter()
                    .filter(|p| p.group.trim() == group.as_str())
                    .filter(|p| tabs::matches(p, &self.filter))
                    .collect();
                if members.is_empty() {
                    continue;
                }
                members.sort_by_cached_key(|p| malasdoh_core::names::name_key(&p.display_name()));
                let ids: Vec<ProfileId> = members.iter().map(|p| p.id).collect();
                let title = if group.is_empty() { "Ungrouped".to_string() } else { group.clone() };
                // Open while searching; otherwise as it was left.
                let open = !self.filter.trim().is_empty() || !self.layout.collapsed.contains(group);
                let n = members.len();
                let room = ((ui.available_width() - 30.0) / 6.6).max(12.0) as usize;
                let title = bar::shorten(&title, room);
                let title = if open { title } else { format!("{title}  ({n})") };
                let header = egui::CollapsingHeader::new(title).id_salt(("group", group)).open(Some(open));
                let shown = header.show(ui, |ui| {
                    for p in members {
                        let rdp = p.rdp.is_some();
                        let dot = if self.sessions.iter().any(|s| s.profile.id == p.id) { 14.0 } else { 0.0 };
                        let room = ((ui.available_width() - 30.0 - dot) / 6.6).max(12.0) as usize;
                        let name = bar::shorten_server(&p.display_name(), room - if rdp { 6 } else { 0 });
                        let label = if rdp { format!("{name} · RDP") } else { name };
                        let what = if rdp {
                            format!(
                                "Remote Desktop to {}:{}{}",
                                p.host,
                                p.port,
                                if p.user.is_empty() { String::new() } else { format!(" as {}", p.user) }
                            )
                        } else {
                            format!("{}\n{}", p.destination(), p.auth.label())
                        };
                        order.push(p.id);
                        // A dot in its status colour when it is open in a tab.
                        let open = self.sessions.iter().find(|s| s.profile.id == p.id);
                        let open_already = open.is_some();
                        let selected = self.side_sel.contains(&p.id);
                        let status =
                            open.map(|s| s.status_mark(ui.ctx())).or_else(|| self.desktops.status_mark(ui.ctx(), p.id));
                        let mut job = crate::look::status_label(ui, status, &label, selected);
                        // Its own label only: most have their group's, which is
                        // right above them.
                        if let Some(e) = p.environment().filter(|_| p.environment.is_some()) {
                            job.append(" ", 0.0, egui::TextFormat::default());
                            crate::identity::append_short(ui, &mut job, &e);
                        }
                        let row = egui::vec2(ui.available_width(), 0.0);
                        let button = egui::Button::selectable(selected, job).truncate().min_size(row);
                        let r = ui.add(button).on_hover_text(format!(
                            "{what}{}{}",
                            if open.is_some() { "\nOpen in a tab" } else { "" },
                            if p.notes.is_empty() { String::new() } else { format!("\n{}", p.notes) }
                        ));
                        if r.clicked() {
                            let m = ui.input(|i| i.modifiers);
                            self.side_sel.click(&prev_order, &p.id, m.command, m.shift);
                        } else if r.secondary_clicked() {
                            if !self.side_sel.contains(&p.id) {
                                self.side_sel.only(&p.id);
                            }
                            self.side_sel.focused = true;
                        }
                        // A touch screen has no double click: a tap opens it (a long
                        // press shows the menu).
                        if r.double_clicked() || (r.clicked() && crate::look::is_touch(ui.ctx())) {
                            connect = Some(p.id);
                        }
                        if self.side_scroll == Some(p.id) {
                            r.scroll_to_me(None);
                            self.side_scroll = None;
                        }
                        let picked = self.side_sel.selected.clone();
                        self.side_sel.menu_popup(&r, &p.id).show(|ui| {
                            crate::dlg::tall(ui, |ui| {
                                if picked.len() > 1 && picked.contains(&p.id) {
                                    if let Some(m) = organise::many_menu(ui, &groups, picked.len()) {
                                        many = Some((picked, m));
                                        ui.close();
                                    }
                                    return;
                                }
                                let open = match (rdp, open_already) {
                                    (true, _) => "Open Remote Desktop",
                                    (false, true) => "Show its tab",
                                    (false, false) => "Connect",
                                };
                                if ui.add(egui::Button::new(open).shortcut_text("Enter")).clicked() {
                                    connect = Some(p.id);
                                    ui.close();
                                }
                                if open_already
                                    && ui
                                        .button("Open another tab")
                                        .on_hover_text("A second connection to the same server")
                                        .clicked()
                                {
                                    another = Some(p.id);
                                    ui.close();
                                }
                                if ui.add(egui::Button::new("Edit…").shortcut_text("F2")).clicked() {
                                    edit = Some(p.id);
                                    ui.close();
                                }
                                if ui.button("Duplicate").clicked() {
                                    duplicate = Some(p.id);
                                    ui.close();
                                }
                                if !rdp && ui.button("Copy ssh command").clicked() {
                                    let port = if p.port == 22 { String::new() } else { format!(" -p {}", p.port) };
                                    ui.ctx().copy_text(format!("ssh {}@{}{port}", p.user, p.host));
                                    ui.close();
                                }
                                if !rdp && ui
                                .button("Remote Desktop through this…")
                                .on_hover_text(
                                    "A Windows machine this server can reach, opened in your Remote Desktop program",
                                )
                                .clicked()
                            {
                                rdp_via = Some(p.id);
                                ui.close();
                            }
                                if let Some(g) = organise::group_menu(ui, &groups, Some(p.group.trim())) {
                                    many = Some((vec![p.id], g));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.add(egui::Button::new("Delete…").shortcut_text("Del")).clicked() {
                                    many = Some((vec![p.id], ManyAct::Delete));
                                    ui.close();
                                }
                            })
                        });
                    }
                });
                if shown.header_response.clicked() {
                    toggled = Some(group.clone());
                }
                shown.header_response.context_menu(|ui| {
                    if ui.button("Select all in it").clicked() {
                        many = Some((ids.clone(), ManyAct::Select));
                        ui.close();
                    }
                    if ui.button("Change all…").on_hover_text("User, sign-in, jump host, environment").clicked() {
                        many = Some((ids.clone(), ManyAct::Change));
                        ui.close();
                    }
                    if !group.is_empty() && ui.button("Rename…").clicked() {
                        many = Some((ids.clone(), ManyAct::Rename(group.clone())));
                        ui.close();
                    }
                    ui.separator();
                    if tunnels.is_empty() {
                        ui.add_enabled(false, egui::Button::new("Use WireGuard for all"))
                            .on_disabled_hover_text("Import a configuration first: Connection > WireGuard…");
                    } else {
                        ui.menu_button("Use WireGuard for all", |ui| {
                            for (id, name) in &tunnels {
                                if ui.button(name).clicked() {
                                    group_proxy = Some((
                                        group.clone(),
                                        malasdoh_core::proxy::Proxy::WireGuard { tunnel: *id, name: name.clone() },
                                    ));
                                    ui.close();
                                }
                            }
                        });
                    }
                    if ui.button("Stop using WireGuard for all").clicked() {
                        group_proxy = Some((group.clone(), malasdoh_core::proxy::Proxy::None));
                        ui.close();
                    }
                });
            }
        });
        if order.is_empty() && !self.filter.trim().is_empty() {
            ui.label(RichText::new("No connection matches.").weak());
        }
        self.side_order = order;
        self.side_sel.track_focus(ui, list.inner_rect);
        if let Some(g) = toggled
            && self.filter.trim().is_empty()
            && !self.layout.collapsed.remove(&g)
        {
            self.layout.collapsed.insert(g);
        }
        if let Some((ids, act)) = many {
            self.many_act(ids, act);
        }
        if let Some((group, proxy)) = group_proxy {
            self.set_group_proxy(&group, proxy);
        }
        let hint = if crate::look::is_touch(ui.ctx()) {
            "Tap to connect, hold for more".to_string()
        } else if self.side_sel.selected.len() > 1 {
            format!("{} selected: right-click to change them", self.side_sel.selected.len())
        } else {
            "Double-click or Enter to connect".to_string()
        };
        ui.label(RichText::new(hint).weak().small());
        if let Some(id) = connect {
            self.open(id);
        }
        if let Some(id) = another {
            self.open_tab(id);
        }
        if let Some(p) = edit.and_then(|id| self.profiles.get(id).cloned()) {
            self.form = Some(ProfileForm::new(p, false));
        }
        if let Some(via) = rdp_via.and_then(|id| self.profiles.get(id).cloned()) {
            let p = Profile {
                name: String::new(),
                group: via.group.clone(),
                port: 3389,
                rdp: Some(malasdoh_core::profile::RemoteDesktop { via: Some(via.id) }),
                ..Default::default()
            };
            self.form = Some(ProfileForm::new(p, true));
        }
        if let Some(mut p) = duplicate.and_then(|id| self.profiles.get(id).cloned()) {
            p.id = ProfileId::new();
            p.name = format!("{} (copy)", p.display_name());
            self.form = Some(ProfileForm::new(p, true));
        }
    }
}
