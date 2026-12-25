//! The connection form: what every connection needs first, the rest under
//! "More options" (open when something there is set).

use egui::RichText;
use malasdoh_core::destination;
use malasdoh_core::profile::{AuthMethod, Profile, ProfileId};
use malasdoh_core::secrets::SecretKey;

use super::{App, COMPACT_WIDTH};

pub(super) struct ProfileForm {
    profile: Profile,
    port: String,
    is_new: bool,
    error: Option<String>,
    forget_password: bool,
    forget_sudo: bool,
    /// Just opened: the field the cursor goes to (on a phone, with the
    /// keyboard).
    focus: Option<Field>,
    /// Open or close "More options" next frame: it starts open if something
    /// in it is set.
    more: Option<bool>,
    /// What a pasted ssh command said that was not taken over.
    left_out: Vec<String>,
    /// Opened from a connection that failed: saving tries it again.
    retry: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Name,
    Host,
}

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

/// Is something set that the form keeps under "More options"?
fn has_more(p: &Profile) -> bool {
    let d = Profile::default();
    p.jump.is_some()
        || !p.start_dir.is_empty()
        || !p.startup_command.is_empty()
        || p.follow_terminal
        || p.lasting_terminals
        || p.remote_backup
        || !p.proxy.is_none()
        || p.keepalive_secs != d.keepalive_secs
        || p.compression
        || p.forward_agent
        || !p.notes.is_empty()
        || !p.forwards.is_empty()
}

impl ProfileForm {
    pub(super) fn new(profile: Profile, is_new: bool) -> Self {
        Self {
            port: profile.port.to_string(),
            focus: Some(if profile.host.is_empty() { Field::Host } else { Field::Name }),
            more: Some(has_more(&profile)),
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
        if has_more(&self.profile) {
            self.more = Some(true);
        }
        self.left_out = d.ignored;
    }

    /// Check the fields and take them over; what is wrong otherwise.
    fn finish(&mut self) -> Result<Profile, String> {
        self.spread_host();
        self.profile.port = match self.port.trim().parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err("Port must be a number between 1 and 65535.".into()),
        };
        if matches!(&self.profile.auth, AuthMethod::Stored { id, .. } if id.is_nil()) {
            return Err("Choose which stored key to log in with.".into());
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
                let more = egui::CollapsingHeader::new("More options").id_salt(("profile-more", form.profile.id));
                more.open(form.more.take()).show(ui, |ui| {
                    fields(ui, "profile-more", &mut |ui| form.more_ui(ui, &others, &tunnels));
                    form.forwards_ui(ui);
                });
            });
            if !form.left_out.is_empty() {
                ui.label(
                    RichText::new(format!("Not taken over from the command: {}", form.left_out.join(", ")))
                        .color(ui.visuals().warn_fg_color),
                );
            }
            if let Some(e) = &form.error {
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
                form.error = Some(e);
                return;
            }
        };
        if let Err(e) = self.profiles.upsert(profile.clone()) {
            form.error = Some(sentence(&format!("{e:#}")));
            return;
        }
        let (forget, forget_sudo) = (form.forget_password, form.forget_sudo);
        // Open connections take the kind of terminal at once.
        for s in self.sessions.iter_mut().filter(|s| s.profile.id == profile.id) {
            s.profile.name = profile.name.clone();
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
        }
        if pasted || r.lost_focus() {
            form.spread_host();
        }
        ui.end_row();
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
        ui.add(egui::TextEdit::singleline(&mut form.port).desired_width(60.0));
        ui.end_row();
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
                                RichText::new("No stored keys yet: paste one in Tools → SSH keys.")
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
                if matches!(p.auth, AuthMethod::Password | AuthMethod::Auto) {
                    ui.checkbox(&mut p.sudo_uses_login_password, "Use the saved password for sudo too").on_hover_text(
                        "Tried before asking for the sudo password. Leave off if they differ: \
                                 a wrong sudo password is logged on the server.",
                    );
                }
                if !form.is_new {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut form.forget_password, "Forget saved password");
                        ui.checkbox(&mut form.forget_sudo, "Forget saved sudo password");
                    });
                }
            });
            ui.end_row();
        }
        ui.label("Name");
        let shown = if p.host.trim().is_empty() { "what the list shows".into() } else { p.destination() };
        let r = ui.add(egui::TextEdit::singleline(&mut p.name).hint_text(shown));
        if focus == Some(Field::Name) {
            r.request_focus();
        }
        ui.end_row();
        ui.label("Group");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut p.group).hint_text("Production").desired_width(200.0));
            egui::ComboBox::from_id_salt("groups").selected_text("…").width(30.0).show_ui(ui, |ui| {
                for g in groups.iter().filter(|g| !g.is_empty()) {
                    if ui.selectable_label(false, g).clicked() {
                        p.group = g.clone();
                    }
                }
            });
        });
        ui.end_row();
    }

    /// What most connections leave alone.
    fn more_ui(&mut self, ui: &mut egui::Ui, others: &[(ProfileId, String)], tunnels: &[(uuid::Uuid, String)]) {
        let p = &mut self.profile;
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
            ui.label("Start folder");
            ui.add(egui::TextEdit::singleline(&mut p.start_dir).hint_text("home directory"));
            ui.end_row();
            ui.label("Startup command");
            ui.add(egui::TextEdit::singleline(&mut p.startup_command).hint_text("e.g. sudo -i, or cd /var/www"))
                .on_hover_text("Typed into each new terminal after login");
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut p.follow_terminal, "File browser follows the terminal's folder").on_hover_text(
                    "After each command the browser moves to the terminal's current folder (bash and zsh, or shells that report it themselves)",
                );
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut p.lasting_terminals, "Terminals keep running if the connection drops").on_hover_text(
                    "Terminals run in tmux (or screen) on the server: what runs in them keeps going while the connection is down, and they come back when it reconnects, even after restarting MalasDoh. Closing a tab leaves its terminal running; end it from the terminal menu, or type exit. Where the server has neither tmux nor screen, terminals are ordinary ones.",
                );
            ui.end_row();
            ui.label("Backups");
            ui.checkbox(&mut p.remote_backup, "Also keep a .bak copy next to edited files on the server");
            ui.end_row();
        }
        // A Remote Desktop route through a server needs no proxy of its own.
        if p.rdp.as_ref().is_none_or(|r| r.via.is_none() && p.teleport.is_none()) {
            ui.label("Proxy");
            proxy_editor(ui, &mut p.proxy, tunnels);
            ui.end_row();
        }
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
            ui.label("Agent");
            ui.checkbox(&mut p.forward_agent, "Forward my SSH agent (ssh -A)").on_hover_text(
                "Lets programs on this server use your keys, e.g. git pull. Only for servers you trust: \
                     while you are connected, anyone with root there can use your keys too.",
            );
            ui.end_row();
        }
        ui.label("Notes");
        ui.add(egui::TextEdit::multiline(&mut p.notes).id(egui::Id::new("profile-notes")).desired_rows(2));
        ui.end_row();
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
        assert!(f.more == Some(false) && f.focus == Some(Field::Host));
        f.profile.host = "ssh -A -J bastion -p 2222 root@web".into();
        f.spread_host();
        assert_eq!((f.profile.host.as_str(), f.profile.user.as_str(), f.port.as_str()), ("web", "root", "2222"));
        assert!(f.more == Some(true), "agent forwarding is under More options");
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
        assert!(f.finish().is_err());
    }

    #[test]
    fn more_options_open_when_one_is_set() {
        let p = Profile { host: "web".into(), user: "root".into(), name: "web".into(), ..Default::default() };
        assert!(!has_more(&p));
        assert!(has_more(&Profile { notes: "x".into(), ..p.clone() }));
        assert!(has_more(&Profile { keepalive_secs: 0, ..p }));
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(sentence("host is required"), "Host is required.");
        assert_eq!(sentence("Ok."), "Ok.");
    }
}
