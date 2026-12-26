//! Many saved connections at once: moving them to a group, giving them the
//! same user, sign-in, jump host or environment, and deleting them.

use malasdoh_core::environment::LABELS;
use malasdoh_core::profile::{AuthMethod, Profile, ProfileId, ProfileStore};
use malasdoh_core::secrets::SecretKey;

use super::App;
use crate::dlg::count;

/// Chosen in a menu, for the connections it was opened on.
pub(super) enum ManyAct {
    Select,
    Connect,
    Change,
    Delete,
    Rename(String),
    /// Into this group.
    Move(String),
    /// Into one still to be named.
    MoveToNew,
}

pub(super) enum Organise {
    /// "Change 12 connections": what is `Some` is changed.
    Change {
        ids: Vec<ProfileId>,
        change: Change,
        error: Option<String>,
    },
    RenameGroup {
        from: String,
        to: String,
        fresh: bool,
    },
    Delete(Vec<ProfileId>),
}

#[derive(Default, Clone)]
pub(super) struct Change {
    group: Option<String>,
    user: Option<String>,
    auth: Option<AuthMethod>,
    jump: Option<Option<ProfileId>>,
    environment: Option<Option<String>>,
}

impl Change {
    fn is_empty(&self) -> bool {
        self.group.is_none()
            && self.user.is_none()
            && self.auth.is_none()
            && self.jump.is_none()
            && self.environment.is_none()
    }

    fn apply(&self, p: &mut Profile) {
        if let Some(g) = &self.group {
            p.group = g.trim().into();
        }
        if let Some(u) = &self.user {
            p.user = u.trim().into();
        }
        if let Some(e) = &self.environment {
            p.environment = e.clone();
        }
        // The rest is SSH's.
        if p.rdp.is_none() {
            if let Some(a) = &self.auth {
                p.auth = a.clone();
            }
            // Not through itself.
            if let Some(j) = self.jump.filter(|j| *j != Some(p.id)) {
                p.jump = j;
            }
        }
    }
}

/// All of `ids` changed, or (with a reason) none.
fn change_all(store: &ProfileStore, ids: &[ProfileId], change: &Change) -> Result<ProfileStore, String> {
    let mut new = store.clone();
    for p in new.profiles.iter_mut().filter(|p| ids.contains(&p.id)) {
        change.apply(p);
    }
    for id in ids {
        let Some(p) = new.get(*id) else { continue };
        p.validate().and_then(|_| new.chain(*id)).map_err(|e| format!("{}: {e:#}", p.display_name()))?;
    }
    Ok(new)
}

/// Those whose environment label (Production…) would be another, or none.
fn labels_lost(before: &ProfileStore, after: &ProfileStore, ids: &[ProfileId]) -> Vec<String> {
    let label = |s: &ProfileStore, id| s.get(id).and_then(|p| p.environment()).map(|e| e.label);
    let was_production = |id: &&ProfileId| before.get(**id).is_some_and(|p| p.is_production());
    ids.iter()
        .filter(was_production)
        .filter(|id| label(before, **id) != label(after, **id))
        .filter_map(|id| before.get(*id).map(|p| p.display_name()))
        .collect()
}

/// A box to tick, and what goes with it once it is.
fn option<T>(
    ui: &mut egui::Ui,
    label: &str,
    v: &mut Option<T>,
    first: impl FnOnce() -> T,
    body: impl FnOnce(&mut egui::Ui, &mut T),
) {
    let mut on = v.is_some();
    if ui.checkbox(&mut on, label).changed() {
        *v = on.then(first);
    }
    match v {
        Some(v) => body(ui, v),
        None => {
            ui.weak("as it is");
        }
    }
    ui.end_row();
}

/// "Move to ⏵": the groups there are, but for `here`.
pub(super) fn group_menu(ui: &mut egui::Ui, groups: &[String], here: Option<&str>) -> Option<ManyAct> {
    let mut act = None;
    ui.menu_button("Move to", |ui| {
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for g in groups.iter().filter(|g| Some(g.as_str()) != here) {
                if ui.button(if g.is_empty() { "No group" } else { g }).clicked() {
                    act = Some(ManyAct::Move(g.clone()));
                }
            }
        });
        if ui.button("New group…").clicked() {
            act = Some(ManyAct::MoveToNew);
        }
    });
    act
}

pub(super) fn many_menu(ui: &mut egui::Ui, groups: &[String], n: usize) -> Option<ManyAct> {
    let mut act = None;
    if ui.button(format!("Connect to all {n}")).clicked() {
        act = Some(ManyAct::Connect);
    }
    if ui.button(format!("Change {n}…")).on_hover_text("User, sign-in, jump host, environment").clicked() {
        act = Some(ManyAct::Change);
    }
    if let Some(a) = group_menu(ui, groups, None) {
        act = Some(a);
    }
    ui.separator();
    if ui.add(egui::Button::new(format!("Delete {n}…")).shortcut_text("Del")).clicked() {
        act = Some(ManyAct::Delete);
    }
    act
}

impl App {
    pub(super) fn many_act(&mut self, ids: Vec<ProfileId>, act: ManyAct) {
        let change = |change| Some(Organise::Change { ids: ids.clone(), change, error: None });
        match act {
            ManyAct::Select => {
                self.side_sel.selected = ids;
                self.side_sel.focused = true;
            }
            ManyAct::Connect => ids.into_iter().for_each(|id| self.open(id)),
            ManyAct::Change => self.organise = change(Change::default()),
            ManyAct::Delete => self.organise = Some(Organise::Delete(ids)),
            ManyAct::Rename(from) => {
                self.organise = Some(Organise::RenameGroup { to: from.clone(), from, fresh: true })
            }
            ManyAct::Move(to) => self.move_to_group(ids, &to),
            ManyAct::MoveToNew => {
                self.organise = change(Change { group: Some(String::new()), ..Default::default() });
            }
        }
    }

    fn store_changed(&mut self, new: ProfileStore, ids: &[ProfileId], said: String) {
        self.profiles = new;
        self.save_profiles();
        // Open tabs show the new names and colours at once.
        for s in self.sessions.iter_mut().filter(|s| ids.contains(&s.profile.id)) {
            if let Some(p) = self.profiles.get(s.profile.id) {
                s.profile.group = p.group.clone();
                s.profile.environment = p.environment.clone();
            }
        }
        self.notify(said, false);
    }

    /// Into `group`, at once: easily put back. Where the Production label
    /// would go with it, the dialog says so first.
    fn move_to_group(&mut self, ids: Vec<ProfileId>, group: &str) {
        let change = Change { group: Some(group.into()), ..Default::default() };
        match change_all(&self.profiles, &ids, &change) {
            Ok(new) if labels_lost(&self.profiles, &new, &ids).is_empty() => {
                let name = if group.is_empty() { "no group" } else { group };
                let said = format!("{} moved to {name}.", count(ids.len(), "connection"));
                self.store_changed(new, &ids, said);
            }
            _ => self.organise = Some(Organise::Change { ids, change, error: None }),
        }
    }

    pub(super) fn organise_ui(&mut self, ctx: &egui::Context) {
        let Some(mut what) = self.organise.take() else { return };
        let mut done = false;
        match &mut what {
            Organise::Change { ids, change, error } => {
                ids.retain(|id| self.profiles.get(*id).is_some());
                let r = crate::dlg::modal(ctx, "organise".into(), |ui| {
                    ui.set_max_width(crate::dlg::at_most(ui, 520.0));
                    ui.heading(format!("Change {}", count(ids.len(), "connection")));
                    let names: Vec<String> =
                        ids.iter().filter_map(|id| self.profiles.get(*id)).map(|p| p.display_name()).collect();
                    let names: Vec<&str> = names.iter().map(String::as_str).collect();
                    ui.weak(crate::identity::several(&names, 6));
                    ui.add_space(6.0);
                    egui::Grid::new("organise-fields").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                        self.change_fields(ui, change);
                    });
                    if let Ok(new) = change_all(&self.profiles, ids, change) {
                        let lost = labels_lost(&self.profiles, &new, ids);
                        if !lost.is_empty() {
                            let lost: Vec<&str> = lost.iter().map(String::as_str).collect();
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!(
                                    "No longer marked as production: {}. Changes there will be asked about less.",
                                    crate::identity::several(&lost, 4)
                                ),
                            );
                        }
                    }
                    if let Some(e) = error {
                        ui.colored_label(ui.visuals().error_fg_color, format!("Nothing was changed. {e}"));
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let go = egui::Button::new(format!("Change {}", count(ids.len(), "connection")));
                        if ui.add_enabled(!change.is_empty(), go).clicked() {
                            match change_all(&self.profiles, ids, change) {
                                Ok(new) => {
                                    self.store_changed(
                                        new,
                                        ids,
                                        format!("{} changed.", count(ids.len(), "connection")),
                                    );
                                    done = true;
                                }
                                Err(e) => *error = Some(e),
                            }
                        }
                        done |= ui.button("Cancel").clicked() || crate::dlg::escape(ui);
                    });
                });
                done |= r.should_close() || ids.is_empty();
            }
            Organise::RenameGroup { from, to, fresh } => {
                let r = crate::dlg::modal(ctx, "rename-group".into(), |ui| {
                    ui.set_max_width(crate::dlg::at_most(ui, 420.0));
                    ui.heading(format!("Rename the group {from}"));
                    let field = ui.add(egui::TextEdit::singleline(to).desired_width(f32::INFINITY));
                    if std::mem::take(fresh) {
                        field.request_focus();
                    }
                    let to = to.trim().to_string();
                    let ids: Vec<ProfileId> =
                        self.profiles.profiles.iter().filter(|p| p.group.trim() == from).map(|p| p.id).collect();
                    let change = Change { group: Some(to.clone()), ..Default::default() };
                    let new = change_all(&self.profiles, &ids, &change);
                    if self.profiles.groups().contains(&to) && to != *from {
                        ui.label(format!("{to} exists: its connections and these will be together."));
                    }
                    if new.as_ref().is_ok_and(|n| !labels_lost(&self.profiles, n, &ids).is_empty()) {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "These are marked as production by their group's name, and no longer will be.",
                        );
                    }
                    ui.horizontal(|ui| {
                        let ready = !to.is_empty() && to != *from;
                        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let go = ui.add_enabled(ready, crate::look::primary(ui, "Rename")).clicked();
                        if ready
                            && (go || enter)
                            && let Ok(new) = new
                        {
                            self.store_changed(new, &ids, format!("{from} is now {to}."));
                            done = true;
                        }
                        done |= ui.button("Cancel").clicked() || crate::dlg::escape(ui);
                    });
                });
                done |= r.should_close();
            }
            Organise::Delete(ids) => {
                ids.retain(|id| self.profiles.get(*id).is_some());
                let r = crate::dlg::modal(ctx, "confirm-delete-profiles".into(), |ui| {
                    ui.set_max_width(crate::dlg::at_most(ui, 520.0));
                    let named = |id: &ProfileId| self.profiles.get(*id).map(|p| p.display_name());
                    let names: Vec<String> = ids.iter().filter_map(named).collect();
                    match names.as_slice() {
                        [one] => ui.heading(format!("Delete the connection {one}?")),
                        all => ui.heading(format!("Delete {} connections?", all.len())),
                    };
                    if names.len() > 1 {
                        let all: Vec<&str> = names.iter().map(String::as_str).collect();
                        ui.label(crate::identity::several(&all, 12));
                    }
                    ui.label(
                        "Settings and saved passwords are removed from this computer. Nothing on a server is touched.",
                    );
                    let through: Vec<String> = (self.profiles.profiles.iter())
                        .filter(|p| p.jump.is_some_and(|j| ids.contains(&j)) && !ids.contains(&p.id))
                        .map(|p| p.display_name())
                        .collect();
                    if !through.is_empty() {
                        let names: Vec<&str> = through.iter().map(String::as_str).collect();
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "The way to {} goes through here: without it, they connect directly.",
                                crate::identity::several(&names, 4)
                            ),
                        );
                    }
                    ui.horizontal(|ui| {
                        let label = match ids.len() {
                            1 => "Delete connection".to_string(),
                            n => format!("Delete {n} connections"),
                        };
                        if ui.add(crate::look::danger(ui, label)).clicked() {
                            self.delete_profiles(ids);
                            done = true;
                        }
                        done |= ui.button("Cancel").clicked() || crate::dlg::escape(ui);
                    });
                });
                done |= r.should_close() || ids.is_empty();
            }
        }
        if !done {
            self.organise = Some(what);
        }
    }

    fn change_fields(&self, ui: &mut egui::Ui, change: &mut Change) {
        let line = |ui: &mut egui::Ui, v: &mut String| {
            ui.add(egui::TextEdit::singleline(v).desired_width(240.0));
        };
        option(ui, "Group", &mut change.group, String::new, |ui, g| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(g).desired_width(200.0));
                ui.menu_button("⏷", |ui| {
                    for known in self.profiles.groups().iter().filter(|g| !g.is_empty()) {
                        if ui.button(known).clicked() {
                            *g = known.clone();
                            ui.close();
                        }
                    }
                });
            });
        });
        option(ui, "User", &mut change.user, String::new, line);
        option(
            ui,
            "Sign in with",
            &mut change.auth,
            || AuthMethod::Auto,
            |ui, a| {
                // The plain ways, and the keys other connections use.
                let mut all = vec![AuthMethod::Auto, AuthMethod::Agent, AuthMethod::Password];
                for p in &self.profiles.profiles {
                    if !all.contains(&p.auth) {
                        all.push(p.auth.clone());
                    }
                }
                egui::ComboBox::from_id_salt("organise-auth").selected_text(named(a)).width(240.0).show_ui(ui, |ui| {
                    for m in all {
                        let text = named(&m);
                        ui.selectable_value(a, m, text);
                    }
                });
            },
        );
        option(
            ui,
            "Jump host",
            &mut change.jump,
            || None,
            |ui, j| {
                let name = |id: &Option<ProfileId>| {
                    id.and_then(|id| self.profiles.get(id)).map_or("None (directly)".into(), |p| p.display_name())
                };
                egui::ComboBox::from_id_salt("organise-jump").selected_text(name(j)).width(240.0).show_ui(ui, |ui| {
                    ui.selectable_value(j, None, name(&None));
                    for p in self.profiles.profiles.iter().filter(|p| p.rdp.is_none()) {
                        ui.selectable_value(j, Some(p.id), p.display_name());
                    }
                });
            },
        );
        option(
            ui,
            "Environment",
            &mut change.environment,
            || None,
            |ui, e| {
                let text = match e.as_deref() {
                    None => "From the group's name",
                    Some("") => "None",
                    Some(l) => l,
                };
                egui::ComboBox::from_id_salt("organise-env").selected_text(text).width(240.0).show_ui(ui, |ui| {
                    ui.selectable_value(e, None, "From the group's name");
                    for l in LABELS {
                        ui.selectable_value(e, Some(l.to_string()), *l);
                    }
                    ui.selectable_value(e, Some(String::new()), "None");
                });
            },
        );
    }

    fn delete_profiles(&mut self, ids: &[ProfileId]) {
        let mut orphaned = Vec::new();
        for id in ids {
            orphaned.extend(self.profiles.remove(*id));
        }
        orphaned.retain(|o| !ids.contains(o));
        let (secrets, gone) = (self.shared.secrets.clone(), ids.to_vec());
        self.shared.rt.spawn_blocking(move || {
            for id in gone {
                secrets.delete(&SecretKey::Password(id));
                secrets.delete(&SecretKey::SudoPassword(id));
            }
        });
        self.save_profiles();
        self.side_sel.retain(|id| !ids.contains(id));
        if !orphaned.is_empty() {
            let n = count(orphaned.len(), "connection");
            self.notify(format!("{n} went through what was deleted, and will now connect directly"), false);
        }
    }
}

fn named(a: &AuthMethod) -> String {
    match a {
        AuthMethod::Key { path, .. } => format!("Key file {path}"),
        AuthMethod::Stored { name, .. } => format!("Stored key {name}"),
        a => a.label().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (ProfileStore, Vec<ProfileId>) {
        let mut s = ProfileStore::default();
        for (n, g) in [("bastion", "Infra"), ("web-1", "Production"), ("web-2", "Production")] {
            let p = Profile {
                name: n.into(),
                group: g.into(),
                host: format!("{n}.example"),
                user: "me".into(),
                ..Default::default()
            };
            s.upsert(p).unwrap();
        }
        let ids = s.profiles.iter().map(|p| p.id).collect();
        (s, ids)
    }

    #[test]
    fn all_or_none_are_changed() {
        let (s, ids) = store();
        let through = Change { jump: Some(Some(ids[0])), user: Some("deploy ".into()), ..Default::default() };
        let new = change_all(&s, &ids, &through).unwrap();
        // The jump host does not go through itself.
        assert_eq!(new.profiles.iter().map(|p| p.jump).collect::<Vec<_>>(), [None, Some(ids[0]), Some(ids[0])]);
        assert!(new.profiles.iter().all(|p| p.user == "deploy"));
        // A loop: refused, for all.
        let back = Change { jump: Some(Some(ids[1])), ..Default::default() };
        assert!(change_all(&new, &ids[..1], &back).unwrap_err().contains("bastion"));
        let none = Change { user: Some(" ".into()), ..Default::default() };
        assert!(change_all(&s, &ids, &none).is_err());
    }

    #[test]
    fn losing_the_production_label_is_noticed() {
        let (s, ids) = store();
        let to = |g: &str| Change { group: Some(g.into()), ..Default::default() };
        let lost = |c: &Change| labels_lost(&s, &change_all(&s, &ids, c).unwrap(), &ids);
        assert_eq!(lost(&to("Old")), ["web-1", "web-2"]);
        assert!(lost(&to("Shop / prod")).is_empty());
        let kept = Change { environment: Some(Some("Production".into())), ..to("Old") };
        assert!(lost(&kept).is_empty());
    }
}
