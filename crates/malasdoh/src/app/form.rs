//! The connection form: what every connection needs first, the rest in
//! sections that say what is set in them while closed.

use egui::RichText;
use malasdoh_core::destination;
use malasdoh_core::profile::{AuthMethod, Profile, ProfileId};
use malasdoh_core::secrets::SecretKey;

use super::{App, COMPACT_WIDTH};

pub(super) struct ProfileForm {
    profile: Profile,
    port: String,
    is_new: bool,
    /// What is wrong, beside the field it is about.
    error: Option<(Field, String)>,
    /// Whether the keychain has a password and a sudo password for it; looked
    /// up in the background.
    saved: Saved,
    forget_password: bool,
    forget_sudo: bool,
    /// Just opened: the field the cursor goes to (on a phone, with the
    /// keyboard).
    focus: Option<Field>,
    /// What a pasted ssh command said that was not taken over.
    left_out: Vec<String>,
    /// Opened from a connection that failed: saving tries it again.
    retry: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Field {
    Name,
    Host,
    Port,
    Auth,
    /// None in particular.
    Form,
}

/// `(password, sudo password)`: which the keychain has.
type Saved = std::sync::Arc<std::sync::OnceLock<(bool, bool)>>;

/// What a button (or Enter) asked for.
#[derive(Clone, Copy, PartialEq)]
enum Done {
    Cancel,
    Save,
    SaveAndConnect,
}

/// This computer's user name: what ssh logs in as when none is given. Empty
/// on phones.
pub(super) fn local_user() -> String {
    if cfg!(any(target_os = "android", target_os = "ios", target_env = "ohos")) {
        return String::new();
    }
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
}

/// The parts most connections leave alone.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Section {
    SignIn,
    Network,
    Terminal,
    Files,
    Notes,
}

impl Section {
    const ALL: [Section; 5] = [Section::SignIn, Section::Network, Section::Terminal, Section::Files, Section::Notes];

    fn title(self) -> &'static str {
        match self {
            Section::SignIn => "Signing in",
            Section::Network => "Network and routing",
            Section::Terminal => "Terminal",
            Section::Files => "Files and editing",
            Section::Notes => "Notes",
        }
    }

    /// What is set in it, for its closed header; empty: nothing.
    fn summary(self, p: &Profile, others: &[(ProfileId, String)]) -> String {
        let d = Profile::default();
        let mut v: Vec<String> = Vec::new();
        let mut add = |on: bool, what: &str| {
            if on {
                v.push(what.into());
            }
        };
        match self {
            Section::SignIn => {
                add(p.sudo_uses_login_password, "password used for sudo");
                add(p.forward_agent, "agent forwarded");
            }
            Section::Network => {
                let jump = p.jump.and_then(|j| others.iter().find(|(id, _)| *id == j)).map(|(_, n)| n.as_str());
                add(jump.is_some(), &format!("through {}", jump.unwrap_or_default()));
                add(!p.proxy.is_none(), &proxy_name(&p.proxy));
                add(!p.forwards.is_empty(), &crate::dlg::count(p.forwards.len(), "forward"));
                add(p.keepalive_secs != d.keepalive_secs, "keepalive changed");
                add(p.compression, "compressed");
            }
            Section::Terminal => {
                add(!p.startup_command.trim().is_empty(), "startup command");
                add(p.lasting_terminals, "keeps running if the connection drops");
            }
            Section::Files => {
                add(!p.start_dir.trim().is_empty(), &format!("starts in {}", p.start_dir.trim()));
                add(p.follow_terminal, "follows the terminal");
                add(p.remote_backup, ".bak copies");
            }
            Section::Notes => add(!p.notes.trim().is_empty(), p.notes.lines().next().unwrap_or_default()),
        }
        super::bar::shorten(&v.join(", "), 60)
    }

    /// Whether this kind of connection has it.
    fn applies(self, p: &Profile) -> bool {
        match (self, &p.rdp) {
            (_, None) | (Section::Notes, _) => true,
            // A Remote Desktop route through a server needs no proxy of its own.
            (Section::Network, Some(r)) => r.via.is_none() && p.teleport.is_none(),
            _ => false,
        }
    }
}

fn proxy_name(p: &malasdoh_core::proxy::Proxy) -> String {
    match p {
        malasdoh_core::proxy::Proxy::Command { .. } => "proxy command".into(),
        p => p.label(),
    }
}

impl ProfileForm {
    pub(super) fn new(profile: Profile, is_new: bool) -> Self {
        Self {
            port: profile.port.to_string(),
            focus: Some(if profile.host.is_empty() { Field::Host } else { Field::Name }),
            saved: Saved::default(),
            profile,
            is_new,
            error: None,
            forget_password: false,
            forget_sudo: false,
            left_out: Vec::new(),
            retry: false,
        }
    }

    /// For a connection that failed: saving connects again.
    pub(super) fn to_retry(profile: Profile, is_new: bool) -> Self {
        Self { focus: Some(Field::Host), retry: true, ..Self::new(profile, is_new) }
    }

    /// For a server typed in the search box that needs a closer look.
    pub(super) fn typed(text: &str) -> Self {
        let mut form = Self::new(Profile { host: text.trim().into(), ..Default::default() }, true);
        form.spread_host();
        form.focus = Some(Field::Host);
        form
    }

    /// Host holds more than a host (`user@host:port`, an ssh command):
    /// spread it over the fields.
    fn spread_host(&mut self) {
        if self.profile.rdp.is_some() || !destination::says_more_than_host(&self.profile.host) {
            return;
        }
        let Some(d) = destination::parse(&self.profile.host) else { return };
        d.apply(&mut self.profile);
        if let Some(port) = d.port {
            self.port = port.to_string();
        }
        self.left_out = d.ignored;
    }

    /// Check the fields and take them over; what is wrong otherwise.
    fn finish(&mut self) -> Result<Profile, (Field, String)> {
        self.spread_host();
        self.profile.port = match self.port.trim().parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err((Field::Port, PORT_RANGE.into())),
        };
        if matches!(&self.profile.auth, AuthMethod::Stored { id, .. } if id.is_nil()) {
            return Err((Field::Auth, "Choose which stored key to log in with.".into()));
        }
        if self.profile.host.trim().is_empty() {
            return Err((Field::Host, "The server's name or address is needed.".into()));
        }
        let mut p = self.profile.clone();
        p.host = p.host.trim().to_string();
        p.user = p.user.trim().to_string();
        if p.user.is_empty() && p.rdp.is_none() {
            p.user = local_user();
        }
        Ok(p)
    }
}

const PORT_RANGE: &str = "A number between 1 and 65535.";

/// `what` as a sentence: "host is required" becomes "Host is required."
fn sentence(what: &str) -> String {
    let mut c = what.chars();
    let first = c.next().map(|f| f.to_uppercase().collect::<String>()).unwrap_or_default();
    format!("{first}{}{}", c.as_str(), if what.ends_with('.') { "" } else { "." })
}

impl App {
    pub(super) fn form_ui(&mut self, ctx: &egui::Context) {
        let stored: Vec<(uuid::Uuid, String)> = self.key_store.keys.iter().map(|k| (k.id, k.name.clone())).collect();
        let tunnels: Vec<(uuid::Uuid, String)> = self.wg_store.tunnels.iter().map(|t| (t.id, t.name.clone())).collect();
        let Some(form) = &mut self.form else { return };
        let id = form.profile.id;
        if !form.is_new && std::sync::Arc::strong_count(&form.saved) == 1 && form.saved.get().is_none() {
            let (secrets, saved, ctx) = (self.shared.secrets.clone(), form.saved.clone(), ctx.clone());
            self.shared.rt.spawn_blocking(move || {
                let has = |k: SecretKey| secrets.get(&k).is_some();
                let _ = saved.set((has(SecretKey::Password(id)), has(SecretKey::SudoPassword(id))));
                ctx.request_repaint();
            });
        }
        let is_open =
            self.sessions.iter().any(|s| s.profile.id == id && s.state != crate::session::ConnState::Disconnected);
        let through: Vec<String> =
            self.profiles.profiles.iter().filter(|p| p.jump == Some(id)).map(|p| p.display_name()).collect();
        let mut result: Option<Done> = None;
        // SSH connections only: what a jump host or a Remote Desktop route can be.
        let others: Vec<(ProfileId, String)> = self
            .profiles
            .profiles
            .iter()
            .filter(|p| p.id != form.profile.id && p.rdp.is_none())
            .map(|p| (p.id, p.display_name()))
            .collect();
        let groups = self.profiles.groups();
        egui::Modal::new("profile-form".into()).show(ctx, |ui| {
            crate::dlg::fit_modal(ui);
            // On a phone: as wide as the screen, each label above its field.
            let screen = ctx.content_rect();
            let compact = screen.width() < COMPACT_WIDTH;
            if compact {
                ui.set_width(screen.width() - 40.0);
            } else {
                ui.set_min_width(crate::dlg::at_most(ui, 460.0));
            }
            ui.heading(if form.is_new { "New connection" } else { "Edit connection" });
            // A label beside its field, or above it on a phone.
            let fields = |ui: &mut egui::Ui, id: &str, body: &mut dyn FnMut(&mut egui::Ui)| {
                if compact {
                    body(ui);
                } else {
                    egui::Grid::new(id)
                        .num_columns(2)
                        .min_col_width(110.0)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| body(ui));
                }
            };
            // The buttons stay in view below the fields.
            egui::ScrollArea::vertical().max_height((screen.height() - 160.0).max(200.0)).show(ui, |ui| {
                fields(ui, "profile-grid", &mut |ui| {
                    form.essentials_ui(ui, &stored, &others, &groups);
                });
                for section in Section::ALL {
                    if !section.applies(&form.profile) {
                        continue;
                    }
                    let set = section.summary(&form.profile, &others);
                    let mut title = egui::text::LayoutJob::default();
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let v = ui.visuals();
                    title.append(section.title(), 0.0, egui::TextFormat::simple(font.clone(), v.text_color()));
                    if !set.is_empty() {
                        title.append(&set, 10.0, egui::TextFormat::simple(font, v.weak_text_color()));
                    }
                    egui::CollapsingHeader::new(title).id_salt(("profile", id, section.title())).show(ui, |ui| {
                        fields(ui, section.title(), &mut |ui| form.section_ui(ui, section, &others, &tunnels));
                        if section == Section::Network {
                            form.forwards_ui(ui);
                        }
                    });
                }
            });
            if is_open || !through.is_empty() {
                let mut notes = Vec::new();
                if is_open {
                    notes.push("It is open now: a new address, login or route is used when it reconnects.".to_string());
                }
                if !through.is_empty() {
                    let names: Vec<&str> = through.iter().map(String::as_str).collect();
                    let list = crate::identity::several(&names, 3);
                    notes.push(format!("{list} go through this one, so changes here reach them too."));
                }
                ui.label(RichText::new(notes.join(" ")).weak());
            }
            if !form.left_out.is_empty() {
                ui.label(
                    RichText::new(format!("Not taken over from the command: {}", form.left_out.join(", ")))
                        .color(ui.visuals().warn_fg_color),
                );
            }
            if let Some((Field::Form, e)) = &form.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let in_notes = ui.memory(|m| m.has_focus(egui::Id::new("profile-notes")));
                // A new connection is there to be used; a change to one is
                // mostly just that.
                let connect = if form.retry { "Save and try again" } else { "Save and connect" };
                let (main, other) = if form.is_new || form.retry {
                    ((connect, Done::SaveAndConnect), ("Save", Done::Save))
                } else {
                    (("Save changes", Done::Save), (connect, Done::SaveAndConnect))
                };
                if ui.add(crate::look::primary(ui, main.0)).clicked() || (!in_notes && crate::dlg::enter(ui, false)) {
                    result = Some(main.1);
                }
                if ui.button(other.0).clicked() {
                    result = Some(other.1);
                }
                if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                    result = Some(Done::Cancel);
                }
            });
        });
        match result {
            Some(Done::Cancel) => self.form = None,
            Some(done) => self.save_form(done == Done::SaveAndConnect),
            None => {}
        }
    }

    /// Save what the form says, and connect if asked to.
    fn save_form(&mut self, connect: bool) {
        let Some(form) = &mut self.form else { return };
        let profile = match form.finish() {
            Ok(p) => p,
            Err(e) => {
                form.focus = Some(e.0);
                form.error = Some(e);
                return;
            }
        };
        if let Err(e) = self.profiles.upsert(profile.clone()) {
            form.error = Some((Field::Form, sentence(&format!("{e:#}"))));
            return;
        }
        let (forget, forget_sudo) = (form.forget_password, form.forget_sudo);
        // Open connections take the kind of terminal at once.
        for s in self.sessions.iter_mut().filter(|s| s.profile.id == profile.id) {
            s.profile.name = profile.name.clone();
            s.profile.group = profile.group.clone();
            s.profile.environment = profile.environment.clone();
            s.profile.notes = profile.notes.clone();
            s.profile.lasting_terminals = profile.lasting_terminals;
            s.profile.lasting_offered = profile.lasting_offered;
            if profile.lasting_terminals {
                s.offer_lasting = false;
            }
        }
        let secrets = self.shared.secrets.clone();
        let id = profile.id;
        let forget = move || {
            if forget {
                secrets.delete(&SecretKey::Password(id));
            }
            if forget_sudo {
                secrets.delete(&SecretKey::SudoPassword(id));
            }
        };
        self.form = None;
        self.save_profiles();
        if connect {
            // First, so the connection does not use the password to forget.
            forget();
            self.open(id);
        } else {
            self.shared.rt.spawn_blocking(forget);
        }
    }
}

impl ProfileForm {
    /// What every connection needs.
    fn essentials_ui(
        &mut self,
        ui: &mut egui::Ui,
        stored: &[(uuid::Uuid, String)],
        others: &[(ProfileId, String)],
        groups: &[String],
    ) {
        let form = self;
        let focus = form.focus.take();
        let wrong = |error: &Option<(Field, String)>, field: Field| {
            error.as_ref().filter(|(f, _)| *f == field).map(|(_, e)| e.clone())
        };
        {
            let p = &mut form.profile;
            ui.label("Type");
            ui.horizontal(|ui| {
                let rdp = p.rdp.is_some();
                if ui.selectable_label(!rdp, "SSH").clicked() && rdp {
                    p.rdp = None;
                    if form.port.trim() == "3389" {
                        form.port = "22".into();
                    }
                }
                if ui.selectable_label(rdp, "Remote Desktop").clicked() && !rdp {
                    p.rdp = Some(Default::default());
                    if form.port.trim() == "22" {
                        form.port = "3389".into();
                    }
                }
            });
            ui.end_row();
        }
        ui.label("Host");
        let r = ui.add(
            egui::TextEdit::singleline(&mut form.profile.host).hint_text("web.example.com, or paste an ssh command"),
        );
        if focus == Some(Field::Host) {
            r.request_focus();
        }
        // `root@web:2222` typed or pasted here goes to the right fields: a
        // paste at once, typing when done with the field.
        let pasted = r.changed() && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
        if r.changed() {
            form.left_out.clear();
            form.error = None;
        }
        if pasted || r.lost_focus() {
            form.spread_host();
        }
        ui.end_row();
        error_row(ui, wrong(&form.error, Field::Host));
        let p = &mut form.profile;
        ui.label(if p.rdp.is_some() { "Windows user" } else { "User" });
        let me = local_user();
        ui.add(egui::TextEdit::singleline(&mut p.user).hint_text(if p.rdp.is_some() {
            "e.g. Administrator, or DOMAIN\\name (empty: asked)"
        } else if me.is_empty() {
            "root"
        } else {
            &me
        }));
        ui.end_row();
        ui.label("Port");
        let r = ui.add(egui::TextEdit::singleline(&mut form.port).desired_width(60.0));
        if focus == Some(Field::Port) {
            r.request_focus();
        }
        if r.changed() {
            form.error = None;
        }
        ui.end_row();
        // As soon as it is wrong, not only on Save.
        let bad = !form.port.trim().is_empty() && !form.port.trim().parse::<u16>().is_ok_and(|n| n > 0);
        error_row(ui, wrong(&form.error, Field::Port).or(bad.then(|| PORT_RANGE.into())));
        if let Some(rd) = &mut p.rdp {
            ui.label("Through");
            ui.vertical(|ui| {
                let none = if p.teleport.is_some() {
                    "Any Teleport server here that reaches it"
                } else {
                    "Directly (or through the Proxy below)"
                };
                let current = rd
                    .via
                    .and_then(|j| others.iter().find(|(id, _)| *id == j))
                    .map(|(_, n)| n.clone())
                    .unwrap_or_else(|| none.into());
                egui::ComboBox::from_id_salt("rdp-via").selected_text(current).show_ui(ui, |ui| {
                    ui.selectable_value(&mut rd.via, None, none);
                    for (id, name) in others {
                        ui.selectable_value(&mut rd.via, Some(*id), name);
                    }
                });
                ui.label(
                    RichText::new(
                        "MalasDoh forwards a local port through this SSH connection's server to the \
                                 desktop, then opens your Remote Desktop program on it.",
                    )
                    .weak()
                    .small(),
                );
            });
            ui.end_row();
        }
        if p.rdp.is_none() {
            ui.label("Authentication");
            ui.vertical(|ui| {
                egui::ComboBox::from_id_salt("auth").selected_text(p.auth.label()).show_ui(ui, |ui| {
                    let first_stored = stored
                        .first()
                        .map(|(id, n)| AuthMethod::Stored { id: *id, name: n.clone() })
                        .unwrap_or(AuthMethod::Stored { id: uuid::Uuid::nil(), name: String::new() });
                    for option in [
                        AuthMethod::Auto,
                        AuthMethod::Agent,
                        AuthMethod::Key { path: String::new() },
                        first_stored,
                        AuthMethod::Password,
                    ] {
                        let same = std::mem::discriminant(&option) == std::mem::discriminant(&p.auth);
                        if ui.selectable_label(same, option.label()).clicked() && !same {
                            p.auth = option;
                        }
                    }
                });
                match &mut p.auth {
                    AuthMethod::Key { path } => {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(path)
                                    .hint_text("~/.ssh/id_ed25519")
                                    .desired_width(crate::dlg::field_width(ui, 260.0)),
                            );
                            if (ui.button("Browse…").clicked() || crate::dialogs::ready("profile-key"))
                                && let Some(f) = crate::dialogs::FileDialog::new()
                                    .id("profile-key")
                                    .set_title("Choose a private key")
                                    .pick_file()
                            {
                                *path = f.display().to_string();
                            }
                        });
                        ui.label(RichText::new("OpenSSH, PEM or PuTTY .ppk keys").weak().small());
                    }
                    AuthMethod::Auto => {
                        ui.label(RichText::new("SSH agent, then ~/.ssh/id_* keys, then password").weak().small());
                    }
                    AuthMethod::Stored { id, name } => {
                        if stored.is_empty() {
                            ui.label(
                                RichText::new("No stored keys yet: paste one in Tools > SSH keys.")
                                    .small()
                                    .color(ui.visuals().warn_fg_color),
                            );
                        } else {
                            let shown = if name.is_empty() { "Choose a key".to_string() } else { name.clone() };
                            egui::ComboBox::from_id_salt("stored-key").selected_text(shown).show_ui(ui, |ui| {
                                for (sid, sname) in stored {
                                    if ui.selectable_label(*id == *sid, sname).clicked() {
                                        *id = *sid;
                                        *name = sname.clone();
                                    }
                                }
                            });
                            if !stored.iter().any(|(sid, _)| sid == id) && !id.is_nil() {
                                ui.label(
                                    RichText::new("That key was removed: choose another.")
                                        .small()
                                        .color(ui.visuals().warn_fg_color),
                                );
                            }
                        }
                        ui.label(RichText::new("A key pasted into MalasDoh, kept in the keychain").weak().small());
                    }
                    _ => {}
                }
            });
            ui.end_row();
            error_row(ui, wrong(&form.error, Field::Auth));
        }
        ui.label("Name");
        let shown = if p.host.trim().is_empty() { "optional: what the list shows".into() } else { p.destination() };
        let r = ui.add(egui::TextEdit::singleline(&mut p.name).hint_text(shown));
        if focus == Some(Field::Name) {
            r.request_focus();
        }
        ui.end_row();
        ui.label("Group");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut p.group).hint_text("optional, e.g. Production").desired_width(200.0),
            );
            egui::ComboBox::from_id_salt("groups").selected_text("…").width(30.0).show_ui(ui, |ui| {
                for g in groups.iter().filter(|g| !g.is_empty()) {
                    if ui.selectable_label(false, g).clicked() {
                        p.group = g.clone();
                    }
                }
            });
        });
        ui.end_row();
        ui.label("Environment");
        environment_ui(ui, p);
        ui.end_row();
    }

    fn section_ui(
        &mut self,
        ui: &mut egui::Ui,
        section: Section,
        others: &[(ProfileId, String)],
        tunnels: &[(uuid::Uuid, String)],
    ) {
        let saved = self.saved.get().copied();
        let p = &mut self.profile;
        match section {
            Section::SignIn => {
                if !self.is_new {
                    ui.label("Saved");
                    ui.vertical(|ui| {
                        let Some((password, sudo)) = saved else {
                            ui.label(RichText::new("Looking in the system keychain…").weak());
                            return;
                        };
                        if !password && !sudo {
                            ui.label(RichText::new("No passwords: they are asked for when needed.").weak());
                        }
                        if password {
                            ui.checkbox(&mut self.forget_password, "Forget the saved login password");
                        }
                        if sudo {
                            ui.checkbox(&mut self.forget_sudo, "Forget the saved sudo password");
                        }
                    });
                    ui.end_row();
                }
                if matches!(p.auth, AuthMethod::Password | AuthMethod::Auto) {
                    ui.label("sudo");
                    ui.checkbox(&mut p.sudo_uses_login_password, "Try the saved login password for sudo")
                        .on_hover_text(
                            "Before asking for the sudo password. Leave off if they differ: a wrong sudo password is \
                         logged on the server.",
                        );
                    ui.end_row();
                }
                ui.label("Agent");
                ui.vertical(|ui| {
                    ui.checkbox(&mut p.forward_agent, "Forward my SSH agent (ssh -A)").on_hover_text(
                        "Lets programs on this server use your keys, e.g. git pull. Only for servers you trust.",
                    );
                    if p.forward_agent {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            "While you are connected, anyone with root there can use your keys.",
                        );
                    }
                });
                ui.end_row();
            }
            Section::Network => {
                if p.rdp.is_none() {
                    ui.label("Jump host");
                    let current = p
                        .jump
                        .and_then(|j| others.iter().find(|(id, _)| *id == j))
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "None (direct)".into());
                    egui::ComboBox::from_id_salt("jump").selected_text(current).show_ui(ui, |ui| {
                        ui.selectable_value(&mut p.jump, None, "None (direct)");
                        for (id, name) in others {
                            ui.selectable_value(&mut p.jump, Some(*id), name);
                        }
                    });
                    ui.end_row();
                }
                ui.label("Proxy");
                proxy_editor(ui, &mut p.proxy, tunnels);
                ui.end_row();
                if p.rdp.is_none() {
                    ui.label("Keepalive");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut p.keepalive_secs).range(0..=3600).suffix(" s"));
                        ui.label(RichText::new("0 = off. Keeps idle sessions open through firewalls.").weak());
                    });
                    ui.end_row();
                    ui.label("Compression");
                    ui.checkbox(&mut p.compression, "Compress the connection (ssh -C)").on_hover_text(
                        "Helps with text and logs over a slow link. Costs CPU on both ends and does nothing \
                         for files that are already compressed (images, archives).",
                    );
                    ui.end_row();
                }
            }
            Section::Terminal => {
                ui.label("Startup command");
                ui.add(egui::TextEdit::singleline(&mut p.startup_command).hint_text("e.g. sudo -i, or cd /var/www"))
                    .on_hover_text("Typed into each new terminal after login");
                ui.end_row();
                ui.label("Lasting");
                ui.checkbox(&mut p.lasting_terminals, "Terminals keep running if the connection drops").on_hover_text(
                    "Terminals run in tmux (or screen) on the server: what runs in them keeps going while the \
                     connection is down, and they come back when it reconnects, even after restarting MalasDoh. \
                     Closing a tab leaves its terminal running; end it from the terminal menu, or type exit. Where \
                     the server has neither tmux nor screen, terminals are ordinary ones.",
                );
                ui.end_row();
            }
            Section::Files => {
                ui.label("Start folder");
                ui.add(egui::TextEdit::singleline(&mut p.start_dir).hint_text("home directory"));
                ui.end_row();
                ui.label("Follow");
                ui.checkbox(&mut p.follow_terminal, "The file list follows the terminal's folder").on_hover_text(
                    "After each command the list moves to the terminal's folder (bash and zsh, or shells that \
                     report it themselves)",
                );
                ui.end_row();
                ui.label("Backups");
                ui.checkbox(&mut p.remote_backup, "Also keep a .bak copy next to edited files on the server")
                    .on_hover_text("Besides the backups MalasDoh always keeps on this computer");
                ui.end_row();
            }
            Section::Notes => {
                ui.label("Notes");
                ui.add(egui::TextEdit::multiline(&mut p.notes).id(egui::Id::new("profile-notes")).desired_rows(2));
                ui.end_row();
            }
        }
    }

    fn forwards_ui(&mut self, ui: &mut egui::Ui) {
        let p = &mut self.profile;
        if p.rdp.is_some() {
            return;
        }
        egui::CollapsingHeader::new(format!("Port forwards ({})", p.forwards.len())).id_salt("profile-forwards").show(
            ui,
            |ui| {
                let mut remove = None;
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (i, f) in p.forwards.iter_mut().enumerate() {
                        egui::Grid::new(("fwd", i)).num_columns(2).show(ui, |ui| crate::forwards::spec_editor(ui, f));
                        if let Err(e) = f.validate() {
                            ui.colored_label(ui.visuals().warn_fg_color, e.to_string());
                        }
                        if ui.small_button("Remove this forward").clicked() {
                            remove = Some(i);
                        }
                        ui.separator();
                    }
                });
                if let Some(i) = remove {
                    p.forwards.remove(i);
                }
                if ui.button("+ Add forward").clicked() {
                    p.forwards.push(Default::default());
                }
            },
        );
    }
}

/// What is wrong with the field above.
fn error_row(ui: &mut egui::Ui, error: Option<String>) {
    if let Some(e) = error {
        ui.label("");
        ui.colored_label(ui.visuals().error_fg_color, e);
        ui.end_row();
    }
}

/// What the server is for: from its group, or set here.
fn environment_ui(ui: &mut egui::Ui, p: &mut Profile) {
    use malasdoh_core::environment::{Environment, LABELS};
    ui.horizontal(|ui| {
        let from_group = match Environment::of_group(&p.group) {
            Some(e) => format!("{} (from the group)", e.label),
            None => "Not set".into(),
        };
        let own = p.environment.as_deref().is_some_and(|e| !e.is_empty() && !LABELS.contains(&e));
        let current = match p.environment.as_deref() {
            None => from_group.clone(),
            Some("") => "None".into(),
            Some(_) if own => "Another label".into(),
            Some(e) => e.into(),
        };
        egui::ComboBox::from_id_salt("environment").selected_text(current).width(180.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut p.environment, None, from_group);
            for l in LABELS {
                ui.selectable_value(&mut p.environment, Some(l.to_string()), *l);
            }
            if ui.selectable_label(own, "Another label…").clicked() && !own {
                p.environment = Some("Custom".into());
            }
            ui.selectable_value(&mut p.environment, Some(String::new()), "None");
        });
        if own && let Some(label) = &mut p.environment {
            ui.add(egui::TextEdit::singleline(label).desired_width(110.0));
        }
        if let Some(e) = p.environment() {
            crate::identity::small_badge(ui, &e);
        }
    });
    if p.is_production() {
        ui.end_row();
        ui.label("");
        ui.label(RichText::new("Saving there takes Ctrl+Enter or a click, and deleting always asks.").weak().small());
    }
}

/// Direct, SOCKS5, HTTP CONNECT, a command (OpenSSH's ProxyCommand), or one
/// of MalasDoh's WireGuard tunnels.
fn proxy_editor(ui: &mut egui::Ui, proxy: &mut malasdoh_core::proxy::Proxy, tunnels: &[(uuid::Uuid, String)]) {
    use malasdoh_core::proxy::Proxy;
    ui.vertical(|ui| {
        let kind = match proxy {
            Proxy::None => "Direct",
            Proxy::Socks5 { .. } => "SOCKS5",
            Proxy::Http { .. } => "HTTP CONNECT",
            Proxy::Command { .. } => "Command",
            Proxy::TeleportTls { .. } => "Teleport",
            Proxy::WireGuard { .. } => "WireGuard",
        };
        egui::ComboBox::from_id_salt("proxy-kind").selected_text(kind).show_ui(ui, |ui| {
            if ui.selectable_label(kind == "Direct", "Direct").clicked() {
                *proxy = Proxy::None;
            }
            if ui.selectable_label(kind == "SOCKS5", "SOCKS5").clicked() && kind != "SOCKS5" {
                *proxy = Proxy::Socks5 { host: String::new(), port: 1080, user: String::new() };
            }
            if ui.selectable_label(kind == "HTTP CONNECT", "HTTP CONNECT").clicked() && kind != "HTTP CONNECT" {
                *proxy = Proxy::Http { host: String::new(), port: 3128, user: String::new() };
            }
            if ui.selectable_label(kind == "Command", "Command (ProxyCommand)").clicked() && kind != "Command" {
                *proxy = Proxy::Command { command: "nc -X connect -x proxy:3128 %h %p".into() };
            }
            if ui.selectable_label(kind == "WireGuard", "WireGuard").clicked()
                && kind != "WireGuard"
                && let Some((id, name)) = tunnels.first()
            {
                *proxy = Proxy::WireGuard { tunnel: *id, name: name.clone() };
            }
        });
        match proxy {
            Proxy::None => {}
            Proxy::Socks5 { host, port, user } | Proxy::Http { host, port, user } => {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(host).hint_text("proxy host").desired_width(160.0));
                    ui.add(egui::DragValue::new(port).range(1..=65535));
                    ui.add(egui::TextEdit::singleline(user).hint_text("user (optional)").desired_width(110.0))
                        .on_hover_text("The password is asked for when connecting, and kept in the OS keychain if you tick remember");
                });
            }
            Proxy::Command { command } => {
                ui.add(egui::TextEdit::singleline(command).desired_width(crate::dlg::field_width(ui, 320.0))).on_hover_text(
                    "Run on this computer; its input and output carry the SSH connection. %h, %p, %r: host, port, user",
                );
            }
            Proxy::TeleportTls { host, port, .. } => {
                ui.label(format!("Teleport proxy at {host}:{port} (set up from the Connection menu, Teleport…)"));
            }
            Proxy::WireGuard { tunnel, name } => {
                let shown = tunnels.iter().find(|(id, _)| id == tunnel).map(|(_, n)| n.clone());
                egui::ComboBox::from_id_salt("wg-tunnel")
                    .selected_text(shown.clone().unwrap_or_else(|| format!("{name} (missing)")))
                    .show_ui(ui, |ui| {
                        for (id, n) in tunnels {
                            if ui.selectable_label(id == tunnel, n).clicked() {
                                *tunnel = *id;
                                *name = n.clone();
                            }
                        }
                    });
                if shown.is_none() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "That configuration is not on this computer: import it (Connection menu, WireGuard…).",
                    );
                }
            }
        }
        if tunnels.is_empty() && matches!(proxy, Proxy::None) {
            ui.label(
                RichText::new("For WireGuard, import a configuration first (Connection menu, WireGuard…).").weak().small(),
            );
        }
        if !proxy.is_none() {
            ui.label(RichText::new("Used when this is the first hop (a jump host's own proxy is used otherwise).").weak().small());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_command_fills_the_fields() {
        let mut f = ProfileForm::new(Profile::default(), true);
        assert!(f.focus == Some(Field::Host));
        f.profile.host = "ssh -A -J bastion -p 2222 root@web".into();
        f.spread_host();
        assert_eq!((f.profile.host.as_str(), f.profile.user.as_str(), f.port.as_str()), ("web", "root", "2222"));
        assert_eq!(Section::SignIn.summary(&f.profile, &[]), "agent forwarded");
        assert_eq!(f.left_out, ["-J bastion"]);
        // Done once: a second look at the plain host changes nothing.
        f.spread_host();
        assert_eq!(f.left_out, ["-J bastion"]);
    }

    #[test]
    fn saving_reads_the_host_field_too() {
        let mut f = ProfileForm::new(Profile::default(), true);
        f.profile.host = " root@web:2222 ".into();
        let p = f.finish().unwrap();
        assert_eq!((p.host.as_str(), p.user.as_str(), p.port), ("web", "root", 2222));
        f.port = "0".into();
        assert_eq!(f.finish().unwrap_err().0, Field::Port);
        f.port = "22".into();
        f.profile.host = "  ".into();
        assert_eq!(f.finish().unwrap_err().0, Field::Host);
    }

    #[test]
    fn closed_sections_say_what_is_set_in_them() {
        let bastion = ProfileId::new();
        let others = [(bastion, "bastion".to_string())];
        let p = Profile { host: "web".into(), ..Default::default() };
        assert!(Section::ALL.iter().all(|s| s.summary(&p, &others).is_empty()));
        let p = Profile {
            jump: Some(bastion),
            proxy: malasdoh_core::proxy::Proxy::Command { command: "nc --password hunter2 %h".into() },
            keepalive_secs: 0,
            start_dir: "/srv".into(),
            ..p
        };
        let net = Section::Network.summary(&p, &others);
        assert_eq!(net, "through bastion, proxy command, keepalive changed");
        assert_eq!(Section::Files.summary(&p, &others), "starts in /srv");
        // A Remote Desktop has no terminal or files.
        let rdp = Profile { rdp: Some(Default::default()), ..Default::default() };
        let has: Vec<_> = Section::ALL.into_iter().filter(|s| s.applies(&rdp)).collect();
        assert_eq!(has, [Section::Network, Section::Notes]);
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(sentence("host is required"), "Host is required.");
        assert_eq!(sentence("Ok."), "Ok.");
    }
}
