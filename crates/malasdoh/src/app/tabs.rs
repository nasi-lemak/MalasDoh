//! Connections and their tabs: opening one (or going to the tab it already
//! has), connecting again, closing, and what is shown while there is no
//! connection.

use egui::{Align, Layout, RichText};
use malasdoh_core::destination::{self, Destination};
use malasdoh_core::profile::{Profile, ProfileId};

use super::form::{self, ProfileForm};
use super::{App, RECENT_FILE};
use crate::bridge::SessionId;
use crate::session::{ConnState, Session};

/// What a tab, its menu, or the card of a connection that is down asked for.
pub(super) enum Act {
    Show(SessionId),
    Close(SessionId),
    CloseOthers(SessionId),
    Another(ProfileId),
    Edit(SessionId),
    Reconnect(SessionId),
    NewKey(SessionId),
    Disconnect(SessionId),
    Cancel(SessionId),
}

/// Names for the tabs: the second tab of a connection says so.
fn tab_names(names: &[String]) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| match names[..i].iter().filter(|x| *x == n).count() {
            0 => n.clone(),
            before => format!("{n} ({})", before + 1),
        })
        .collect()
}

/// Does `p` match what is typed in the search box? Every word has to be
/// somewhere in its name, address, user, group or notes.
pub(super) fn matches(p: &Profile, filter: &str) -> bool {
    let all = format!("{} {} {} {}", p.name, p.destination(), p.group, p.notes).to_lowercase();
    filter.to_lowercase().split_whitespace().all(|w| all.contains(w))
}

/// Why a connection failed in plain words, with what to check, for the
/// failures whose own message says little.
fn explain(error: &str) -> Option<&'static str> {
    let e = error.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| e.contains(w));
    if has(&["connection refused", "actively refused"]) {
        Some("Nothing accepts connections on that port. Is the port right, and is the SSH server running?")
    } else if has(&["name or service not known", "nodename nor servname", "no such host", "no address associated"]) {
        Some("That host name was not found. Is it spelled right, and is it one only a VPN or office network knows?")
    } else if has(&["failed to lookup address", "name resolution"]) {
        Some("That host name could not be looked up. Is this computer online, and is the name spelled right?")
    } else if has(&["no route to host", "unreachable"]) {
        Some("There is no way to that address from this network. Are you online, or is a VPN needed?")
    } else if has(&["ssh handshake"]) && has(&["it hung up", "said nothing"]) {
        Some(
            "Something is there, but it did not talk SSH. Is the port right? An SSH server also hangs up like this when \
             it is too busy, or has blocked your address after failed logins.",
        )
    } else if has(&["timed out", "did not answer"]) {
        Some("No answer. Is the address right, or is a firewall or a missing VPN in the way?")
    } else if has(&["reading key"]) && has(&["no such file", "cannot find the"]) {
        Some("The key file is not there. Choose it again, or another way to sign in, in the connection's settings.")
    } else if has(&["reading key"]) && has(&["permission denied", "access is denied"]) {
        Some("You are not allowed to read the key file on this computer.")
    } else {
        None
    }
}

/// The server said no to the login: which one, what was tried, what to check.
fn refused(error: &str, p: &Profile) -> Option<String> {
    let rest = error.split("authentication failed for ").nth(1)?;
    let who = rest.split(" (").next()?.trim();
    let (user, host) = who.rsplit_once('@')?;
    // No user name set: the one of this computer's login was used.
    if host != p.host || (!p.user.is_empty() && user != p.user) {
        return Some(format!("{who}, on the way to this server, refused the login. Edit that connection's sign-in."));
    }
    let between =
        |from: &str, to: &str| Some(rest.split_once(from)?.1.split(to).next()?.trim_end_matches(')').to_string());
    let accepts = between("the server accepts: ", "; tried").unwrap_or_default();
    let tried = rest.split_once("; tried: ").map_or("nothing", |(_, t)| t.strip_suffix(')').unwrap_or(t));
    let password = tried.contains("a password");
    let key = tried.contains("key");
    let takes_keys = accepts.contains("publickey");
    let takes_password = accepts.contains("password") || accepts.contains("keyboard-interactive");
    let check = match (password, key) {
        (true, false) => format!("Is the user name {user} right, and the password?"),
        (true, true) => format!("Is the user name {user} right, and the password? None of the keys is allowed there."),
        (false, true) if takes_password => {
            // Asking questions may be for a code alone.
            let also = match accepts.split([',', ' ']).any(|m| m == "password") {
                true => "also takes a password",
                false => "may also take a password (it asks questions)",
            };
            format!("Is this key in the server's authorized_keys? The server {also}: choose that under Authentication.")
        }
        (false, true) => {
            format!("Is the user name {user} right? The server takes only keys listed in its authorized_keys file.")
        }
        (false, false) if takes_keys && !takes_password => {
            "The server takes only keys, not passwords, and there was none to try. Ask whoever runs it to allow your \
             key, or choose the key file they gave you."
                .into()
        }
        (false, false) => "Choose another way to sign in, under Authentication.".into(),
    };
    let tried = if tried == "nothing" { String::new() } else { format!(" Tried: {tried}.") };
    Some(format!("The server refused the login.{tried} {check}"))
}

/// Without "(os error 111)", which says nothing the words before it do not.
fn tidy(error: &str) -> String {
    let mut out = error.to_string();
    while let Some(at) = out.find(" (os error ") {
        let Some(end) = out[at..].find(')') else { break };
        out.replace_range(at..at + end + 1, "");
    }
    out
}

impl App {
    /// Open connection `id`: go to its tab if it has one (connecting again if
    /// it is down), or else a new tab.
    pub(super) fn open(&mut self, id: ProfileId) {
        let shown = self.active.and_then(|a| self.sessions.iter().position(|s| s.id == a && s.profile.id == id));
        let Some(i) = shown.or_else(|| self.sessions.iter().position(|s| s.profile.id == id)) else {
            return self.open_tab(id);
        };
        self.show_tab(self.sessions[i].id);
        if matches!(self.sessions[i].state, ConnState::Failed { .. } | ConnState::Disconnected) {
            self.reconnect(self.sessions[i].id);
        }
    }

    /// Connect to `id` in a new tab, also if it has one already.
    pub(super) fn open_tab(&mut self, id: ProfileId) {
        if self.profiles.get(id).is_some_and(|p| p.rdp.is_some()) {
            self.used(id);
            return self.open_desktop(id);
        }
        match self.profiles.chain(id) {
            Ok(chain) => self.start(chain, false),
            Err(e) => self.notify(format!("{e:#}"), true),
        }
    }

    fn start(&mut self, chain: Vec<Profile>, quick: bool) {
        let sid = self.next_session;
        self.next_session += 1;
        let mut s = Session::new(sid, chain);
        s.quick = quick;
        s.connect(&self.shared);
        self.sessions.push(s);
        self.show_tab(sid);
        self.touched = true;
    }

    fn show_tab(&mut self, id: SessionId) {
        self.active = Some(id);
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
            s.focus_current();
        }
        // On a phone the list covers the connection.
        if self.compact {
            self.layout.show_connections = false;
        }
        self.layout.tucked = self.small;
    }

    /// Connect a tab again, as the connection is set up now: it may have been
    /// edited since.
    pub(super) fn reconnect(&mut self, id: SessionId) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
        if let Ok(chain) = self.profiles.chain(s.profile.id) {
            s.set_chain(chain);
        }
        s.connect(&self.shared);
    }

    /// A connection came up. One typed in the search box is kept from now
    /// on (a mistyped one that never connected is not).
    pub(super) fn connected(&mut self, profile: Profile, quick: bool) {
        let id = profile.id;
        if quick && self.profiles.get(id).is_none() {
            let name = profile.display_name();
            if self.profiles.upsert(profile).is_ok() {
                self.save_profiles();
                self.notify(format!("{name} is now in your connections."), false);
            }
        }
        self.used(id);
    }

    /// Put `id` first on the start page's list.
    fn used(&mut self, id: ProfileId) {
        if self.profiles.get(id).is_none() || !self.recent.used(id) {
            return;
        }
        if let Err(e) = self.recent.save(&self.shared.paths.config_dir.join(RECENT_FILE)) {
            tracing::warn!("could not save the recent connections: {e:#}");
        }
    }

    /// The server typed in the search box, if it is one: `user@host`,
    /// `host:port`, an ssh command, or an address with a dot in it.
    pub(super) fn typed_server(&self) -> Option<Destination> {
        let text = self.filter.trim();
        let d = destination::parse(text)?;
        (destination::says_more_than_host(text) || d.host.contains(['.', ':'])).then_some(d)
    }

    /// `d` as a connection, with ssh's defaults for what it does not say.
    fn as_profile(d: &Destination) -> Profile {
        let mut p = Profile { user: form::local_user(), ..Default::default() };
        d.apply(&mut p);
        p
    }

    /// The saved connection to exactly the same place.
    fn saved_as(&self, p: &Profile) -> Option<ProfileId> {
        let same = |q: &&Profile| q.rdp.is_none() && q.host == p.host && q.port == p.port && q.user == p.user;
        self.profiles.profiles.iter().find(same).map(|q| q.id)
    }

    /// Connect to a server typed in the search box, without the form unless
    /// something is missing.
    pub(super) fn quick_connect(&mut self, d: &Destination) {
        let text = std::mem::take(&mut self.filter);
        let p = Self::as_profile(d);
        if let Some(id) = self.saved_as(&p) {
            self.open(id);
        } else if p.validate().is_err() || !d.ignored.is_empty() {
            self.form = Some(ProfileForm::typed(&text));
        } else {
            self.start(vec![p], true);
        }
    }

    /// Enter in the search box: the server typed there, or the first match.
    pub(super) fn search_enter(&mut self) {
        let typed = self.typed_server();
        let explicit = destination::says_more_than_host(&self.filter);
        match (typed, self.side_order.first().copied()) {
            // Not the first match: root@10.0.0.5 is also in root@10.0.0.50.
            (Some(d), _) if explicit => self.quick_connect(&d),
            (_, Some(first)) => {
                self.filter.clear();
                self.open(first);
            }
            (Some(d), None) => self.quick_connect(&d),
            (None, None) => {}
        }
    }

    /// Under the search box: connect to the server typed there. Returns
    /// whether that was clicked.
    pub(super) fn quick_connect_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(d) = self.typed_server() else { return false };
        let p = Self::as_profile(&d);
        // One already in the list shows there.
        if self.saved_as(&p).is_some() {
            return false;
        }
        let button = crate::look::primary(ui, format!("Connect to {}", p.destination())).truncate();
        let clicked = ui.add(button).on_hover_text("It is added to the list once connected (Enter)").clicked();
        if clicked {
            self.quick_connect(&d);
        }
        clicked
    }

    /// The connection tabs, in what is left of the menu bar. More than fit
    /// scroll sideways, and are all in the list at the end.
    pub(super) fn tabs_ui(&mut self, ui: &mut egui::Ui) {
        if self.sessions.is_empty() {
            return;
        }
        let mut act = None;
        let names: Vec<String> = self.sessions.iter().map(|s| s.profile.display_name()).collect();
        let names = tab_names(&names);
        let moved = std::mem::replace(&mut self.tab_seen, self.active) != self.active;
        let key = egui::Id::new("tabs-overflow");
        let overflow: bool = ui.data(|d| d.get_temp(key)).unwrap_or(false);
        // Also when the bar got narrower or wider: the one in front stays in view.
        let room = ui.available_width();
        let was = ui.data_mut(|d| d.get_temp_mut_or(key.with("room"), room).to_owned());
        ui.data_mut(|d| d.insert_temp(key.with("room"), room));
        let moved = moved || (was - room).abs() > 0.5 || ui.data(|d| d.get_temp(key.with("again"))).unwrap_or(false);
        let mut placed = Vec::new();
        let shown = ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if overflow {
                ui.menu_button(format!("{} ⏷", self.sessions.len()), |ui| {
                    egui::ScrollArea::vertical().max_height(500.0).show(ui, |ui| {
                        for (s, name) in self.sessions.iter().zip(&names) {
                            let selected = self.active == Some(s.id);
                            if ui.selectable_label(selected, tab_text(ui, s, name, selected)).clicked() {
                                act = Some(Act::Show(s.id));
                                ui.close();
                            }
                        }
                    });
                })
                .response
                .on_hover_text("All open connections");
            }
            // The mouse wheel moves them without Shift.
            ui.style_mut().always_scroll_the_only_direction = true;
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                egui::ScrollArea::horizontal()
                    .id_salt("connection-tabs")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (s, name) in self.sessions.iter().zip(&names) {
                                let selected = self.active == Some(s.id);
                                let text = tab_text(ui, s, name, selected);
                                let id = egui::Id::new(("connection-tab", s.id));
                                let (r, closed) = super::bar::tab(ui, id, selected, text, "Close this connection");
                                let r = r.on_hover_text(hint(s));
                                if r.clicked() {
                                    act = Some(Act::Show(s.id));
                                }
                                if r.middle_clicked() || closed {
                                    act = Some(Act::Close(s.id));
                                }
                                r.context_menu(|ui| tab_menu(ui, s, self.sessions.len(), &mut act));
                                if selected && moved {
                                    r.scroll_to_me(None);
                                }
                                placed.push(r);
                            }
                        });
                    })
            })
            .inner
        });
        let over = shown.inner.content_size.x > shown.inner.inner_rect.width() + 1.0;
        // With the list gone there is a little more room: not so little that
        // the two would take turns.
        let over = over || (overflow && shown.inner.content_size.x > shown.inner.inner_rect.width() - 60.0);
        ui.data_mut(|d| {
            d.insert_temp(key, over);
            // The list at the end takes room from the tabs once it shows.
            // So does a tab that grew (an unsaved mark).
            let wide = shown.inner.content_size.x;
            let before = d.get_temp::<f32>(key.with("wide")).unwrap_or(wide);
            d.insert_temp(key.with("wide"), wide);
            d.insert_temp(key.with("again"), over != overflow || (before - wide).abs() > 0.5);
        });
        if let Some((from, to)) = super::bar::dragged(ui, &placed) {
            let s = self.sessions.remove(from);
            self.sessions.insert(to, s);
        }
        if let Some(a) = act {
            self.tab_act(a);
        }
    }

    pub(super) fn tab_act(&mut self, act: Act) {
        match act {
            Act::Show(id) => self.show_tab(id),
            Act::Close(id) => {
                if self
                    .sessions
                    .iter()
                    .any(|s| s.id == id && (s.has_unsaved() || !s.work().is_empty() || !s.programs().is_empty()))
                {
                    self.confirm_close = Some(id);
                } else {
                    self.close_session(id);
                }
            }
            Act::CloseOthers(id) => {
                self.show_tab(id);
                let idle =
                    |s: &&Session| s.id != id && !s.has_unsaved() && s.work().is_empty() && s.programs().is_empty();
                let others: Vec<SessionId> = self.sessions.iter().filter(idle).map(|s| s.id).collect();
                for o in others {
                    self.close_session(o);
                }
                if self.sessions.len() > 1 {
                    self.notify("Still open: connections with unsaved changes or something running.", false);
                }
            }
            Act::Another(p) => self.open_tab(p),
            Act::Edit(id) => {
                let Some(s) = self.sessions.iter().find(|s| s.id == id) else { return };
                let down = matches!(s.state, ConnState::Failed { .. });
                let saved = self.profiles.get(s.profile.id).cloned();
                let is_new = saved.is_none();
                let p = saved.unwrap_or_else(|| s.profile.clone());
                self.form = Some(if down { ProfileForm::to_retry(p, is_new) } else { ProfileForm::new(p, is_new) });
            }
            Act::Reconnect(id) => self.reconnect(id),
            Act::NewKey(id) => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                    s.ask_changed_key = true;
                }
                self.reconnect(id);
            }
            Act::Disconnect(id) => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                    s.disconnect(&self.shared);
                }
            }
            Act::Cancel(id) => {
                // Nothing was open in it yet: the tab goes too.
                let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) else { return };
                if s.is_blank() {
                    self.close_session(id);
                } else {
                    s.disconnect(&self.shared);
                }
            }
        }
    }

    pub(super) fn close_session(&mut self, id: SessionId) {
        let Some(i) = self.sessions.iter().position(|s| s.id == id) else { return };
        self.sessions[i].disconnect(&self.shared);
        self.sessions.remove(i);
        // Its neighbour comes to the front.
        if self.active == Some(id) {
            self.active = self.sessions.get(i).or(self.sessions.last()).map(|s| s.id);
        }
    }

    /// What there is to say about a connection that is not up. Returns
    /// whether that is all there is to show.
    pub(super) fn state_ui(&mut self, ui: &mut egui::Ui, idx: usize) -> bool {
        let s = &self.sessions[idx];
        let mut act = None;
        let blank = s.state != ConnState::Connected && s.is_blank();
        match &s.state {
            ConnState::Connected => {}
            // Nothing else to show: a card in the middle.
            _ if blank => {
                let width = (ui.available_width() - 32.0).min(480.0);
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() * 0.2).min(140.0));
                    ui.allocate_ui_with_layout(egui::vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                        egui::Frame::group(ui.style()).inner_margin(16.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(s.profile.display_name()).heading());
                                if let Some(e) = s.profile.environment() {
                                    crate::identity::badge(ui, &e);
                                }
                            });
                            if !s.profile.name.trim().is_empty() {
                                ui.label(RichText::new(s.profile.destination()).weak());
                            }
                            if let Some(r) = s.route() {
                                ui.label(RichText::new(format!("through {r}")).weak());
                            }
                            ui.add_space(8.0);
                            down_ui(ui, s, &mut act);
                        });
                    });
                });
            }
            _ => {
                down_ui(ui, s, &mut act);
                ui.separator();
            }
        }
        if let Some(a) = act {
            // The tab may be gone, or another one in front, after this.
            self.tab_act(a);
            return true;
        }
        blank
    }
}

/// The environment, the state's mark, the name, and whether something in it
/// is unsaved.
fn tab_text(ui: &egui::Ui, s: &Session, name: &str, selected: bool) -> egui::text::LayoutJob {
    let name = super::bar::shorten_server(name, 28);
    let name = if s.has_unsaved() { format!("{name} •") } else { name };
    let mut job = egui::text::LayoutJob::default();
    if let Some(e) = s.profile.environment() {
        crate::identity::append_short(ui, &mut job, &e);
    }
    let rest = crate::look::status_label(ui, Some(s.status_mark(ui.ctx())), &name, selected);
    for section in &rest.sections {
        job.append(&rest.text[section.byte_range.start.0..section.byte_range.end.0], 0.0, section.format.clone());
    }
    job
}

fn hint(s: &Session) -> String {
    let mut text = s.profile.destination();
    if let Some(r) = s.route() {
        text.push_str(&format!("\nThrough {r}"));
    }
    let unsaved = s.unsaved();
    if !unsaved.is_empty() {
        text.push_str(&format!("\nUnsaved: {}", unsaved.join(", ")));
    }
    text.push_str("\nDrag to move, middle click to close. Ctrl+Tab: next connection.");
    text
}

/// Connecting, failed or disconnected, and what can be done about it.
fn down_ui(ui: &mut egui::Ui, s: &Session, act: &mut Option<Act>) {
    match &s.state {
        ConnState::Connected => {}
        ConnState::Connecting(msg) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add(egui::Label::new(msg).wrap());
            });
            ui.add_space(4.0);
            if ui.button("Cancel").clicked() {
                *act = Some(Act::Cancel(s.id));
            }
        }
        ConnState::Failed { error, forgettable_key } => {
            ui.colored_label(ui.visuals().error_fg_color, RichText::new("Could not connect").strong());
            let error = tidy(error);
            match refused(&error, &s.profile).or_else(|| explain(&error).map(String::from)) {
                Some(why) => {
                    ui.label(why);
                    ui.add(egui::Label::new(RichText::new(&error).weak().small()).selectable(true));
                }
                None => {
                    ui.add(egui::Label::new(&error).selectable(true));
                }
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                // While the key differs, trying again only fails again.
                let again = if *forgettable_key {
                    egui::Button::new("Try again")
                } else {
                    crate::look::primary(ui, "Try again")
                };
                if ui.add(again).clicked() {
                    *act = Some(Act::Reconnect(s.id));
                }
                if *forgettable_key
                    && ui
                        .button("Look at the new key…")
                        .on_hover_text("Shows both keys; the old one stays trusted unless you accept the new one")
                        .clicked()
                {
                    *act = Some(Act::NewKey(s.id));
                }
                if ui.button("Edit connection…").clicked() {
                    *act = Some(Act::Edit(s.id));
                }
                if ui.button("Copy details").on_hover_text("The error text, to look up or pass on").clicked() {
                    ui.ctx().copy_text(format!("{}: {error}", s.profile.destination()));
                }
                if s.is_blank() && ui.button("Close").clicked() {
                    *act = Some(Act::Close(s.id));
                }
            });
        }
        ConnState::Disconnected => {
            ui.horizontal_wrapped(|ui| {
                let lasting = s.terms.iter().filter(|t| t.lasting.is_some()).count();
                let again = match (s.terms.len(), lasting) {
                    (0, _) => "",
                    (all, l) if all == l => {
                        " Reconnecting goes back into its terminals: they run on unless the server restarted."
                    }
                    (_, 0) => " Reconnecting starts new terminals: what ran in these has ended.",
                    _ => " Reconnecting goes back into the lasting terminals; the others start again.",
                };
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("○ Disconnected. Open files keep your edits.{again}"),
                );
                if ui.add(crate::look::primary(ui, "Reconnect")).clicked() {
                    *act = Some(Act::Reconnect(s.id));
                }
            });
        }
    }
}

/// A tab's right-click menu.
fn tab_menu(ui: &mut egui::Ui, s: &Session, tabs: usize, act: &mut Option<Act>) {
    let mut item = |ui: &mut egui::Ui, label: &str, a: Act| {
        if ui.button(label).clicked() {
            *act = Some(a);
            ui.close();
        }
    };
    match s.state {
        ConnState::Connected => item(ui, "Disconnect", Act::Disconnect(s.id)),
        ConnState::Connecting(_) => item(ui, "Cancel", Act::Cancel(s.id)),
        _ => item(ui, "Reconnect", Act::Reconnect(s.id)),
    }
    if !s.quick {
        item(ui, "Open another tab", Act::Another(s.profile.id));
    }
    item(ui, "Edit connection…", Act::Edit(s.id));
    ui.separator();
    item(ui, "Close", Act::Close(s.id));
    if tabs > 1 {
        item(ui, "Close the others", Act::CloseOthers(s.id));
    }
}

#[cfg(test)]
mod tests {
    use malasdoh_core::profile::AuthMethod;

    use super::*;

    #[test]
    fn a_refused_login_says_who_refused_and_what_was_tried() {
        let p = Profile {
            host: "web".into(),
            user: "root".into(),
            auth: AuthMethod::Key { path: "~/.ssh/work".into() },
            ..Default::default()
        };
        let why = |accepts: &str, tried: &str| {
            let e = format!("authentication failed for root@web (the server accepts: {accepts}; tried: {tried})");
            refused(&e, &p).unwrap()
        };
        let own = why("publickey", "the key file ~/.ssh/work");
        assert!(own.contains("Tried: the key file ~/.ssh/work.") && own.contains("only keys"), "{own}");
        let wrong = why("publickey, password", "a password (3 times)");
        assert!(wrong.contains("a password (3 times)") && !wrong.contains("key"), "{wrong}");
        let none = why("publickey", "nothing");
        assert!(none.contains("not passwords") && !none.contains("Tried"), "{none}");
        let hop = refused("authentication failed for me@bastion (the server accepts: publickey; tried: nothing)", &p);
        assert!(hop.unwrap().starts_with("me@bastion, on the way"));
        assert_eq!(refused("could not reach web:22: Connection refused", &p), None);
        assert!(explain("reading key /x: No such file or directory").unwrap().contains("key file is not there"));
    }

    #[test]
    fn second_tabs_are_numbered() {
        let n = |v: &[&str]| tab_names(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(n(&["web", "db", "web", "web"]), ["web", "db", "web (2)", "web (3)"]);
    }

    #[test]
    fn search_looks_everywhere() {
        let p = Profile {
            name: "Web 1".into(),
            host: "10.0.0.5".into(),
            user: "deploy".into(),
            group: "Production".into(),
            notes: "nginx, blue".into(),
            ..Default::default()
        };
        for hit in ["", "  ", "web", "0.0.5", "deploy", "PROD web", "nginx", "deploy@10"] {
            assert!(matches(&p, hit), "{hit:?}");
        }
        assert!(!matches(&p, "web staging"));
    }

    #[test]
    fn failures_say_what_to_check() {
        let refused = "could not reach web:2222: Connection refused (os error 111)";
        assert!(explain(refused).unwrap().contains("port"));
        assert_eq!(tidy(refused), "could not reach web:2222: Connection refused");
        assert!(
            explain("failed to lookup address information: Name or service not known").unwrap().contains("spelled")
        );
        assert!(explain("timed out connecting to web:22").is_some());
        assert_eq!(explain("the server refused the login"), None);
        assert_eq!(tidy("odd (os error"), "odd (os error");
    }
}
