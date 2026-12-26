//! The main window: connection list, session tabs, and the dialogs that answer
//! a connection's questions.

use crate::dlg::FitScreen as _;
use crate::listsel::KeyAction;

mod appearance;
mod backup;
mod backups;
mod bar;
mod compact;
mod copying;
mod device;
mod form;
mod keys;
mod lasting;
mod layout;
mod organise;
mod palette;
mod questions;
mod rdp;
mod settings_win;
mod shortcuts;
mod sidebar;
mod tabs;
mod teleport;
mod welcome;
mod wireguard;

use organise::ManyAct;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use egui::{Align, Layout, RichText};
use malasdoh_core::known_hosts::KnownHosts;
use malasdoh_core::profile::{Profile, ProfileId, ProfileStore};
use malasdoh_core::secrets::{OsKeychain, SecretStore};
use malasdoh_core::ssh::{SecretAnswer, SecretPrompt};
use malasdoh_core::validate::{CheckWhen, ValidationRule, builtin_rules};
use malasdoh_core::{AppPaths, ssh_config};

use crate::bridge::{AppEvent, EventKind, Events, MULTI_RUN, Question, SessionId, SudoAnswer};
use crate::compare::Compares;
use crate::identity::Who;
use crate::journal_ui::JournalWindow;
use crate::keys_ui::KeysWindow;
use crate::multiedit::MultiEdit;
use crate::multirun::MultiRun;
use crate::restore::{LastSession, Recent};
use crate::session::{ConnState, Pane, Session, Shared};
use crate::settings::Settings;
use crate::snippets::{self, Snippet, SnippetStore, Use};
use form::ProfileForm;
use malasdoh_core::journal::Journal;
use palette::Cmd;

pub struct App {
    shared: Shared,
    _rt: tokio::runtime::Runtime,
    rx: mpsc::Receiver<AppEvent>,
    settings: Settings,
    profiles: ProfileStore,
    sessions: Vec<Session>,
    active: Option<SessionId>,
    next_session: SessionId,
    filter: String,
    /// The connection list's selection, and its rows as shown last frame.
    side_sel: crate::listsel::Selection<ProfileId>,
    /// The connection in front when the list last followed it.
    side_shown: Option<ProfileId>,
    side_order: Vec<ProfileId>,
    /// A row to bring into view (the keyboard moved to it).
    side_scroll: Option<ProfileId>,
    form: Option<ProfileForm>,
    /// A dialog about several connections, or a group, or deleting one.
    organise: Option<organise::Organise>,
    /// Files of MalasDoh's own that could not be read at the start.
    unreadable: Vec<malasdoh_core::store::Unreadable>,
    /// "Use WireGuard for all" that would replace other proxies: asking.
    group_proxy: Option<(String, malasdoh_core::proxy::Proxy, wireguard::GroupPlan)>,
    confirm_close: Option<SessionId>,
    /// The tab in front last frame: a new one is scrolled into view.
    tab_seen: Option<SessionId>,
    show_settings: bool,
    backups: backups::Backups,
    answer: AnswerState,
    toast: Option<(String, bool, Instant)>,
    /// Asking whether to quit with unsaved changes; `quit`: yes, go.
    confirm_quit: bool,
    quit: bool,
    settings_tab: SettingsTab,
    snippets: SnippetStore,
    show_snippets: bool,
    pending_snippet: Option<PendingSnippet>,
    multi: MultiRun,
    multi_edit: MultiEdit,
    layout: layout::Layout,
    /// When something was last typed in a terminal, an editor or a box.
    last_typed: Option<Instant>,
    /// The layout as last written.
    layout_written: layout::Layout,
    palette: Option<palette::Palette>,
    had_windows: bool,
    /// The file list that had the keyboard when the first of them opened.
    list_before: Option<(SessionId, crate::session::List)>,
    /// The window is narrow (a phone): one thing at a time, not side by side.
    compact: bool,
    /// Wider, but not wide enough for everything side by side.
    small: bool,
    /// Text for the field with this id, from the touch-screen Paste button.
    paste_into: Option<(egui::Id, String)>,
    /// Locked (phones, with the setting on): only the lock screen shows.
    locked: bool,
    /// The system's unlock prompt is up.
    unlock_asked: bool,
    /// When the app went to the background.
    /// By the clock on the wall: the other one stops while a phone sleeps.
    away_since: Option<std::time::SystemTime>,
    /// The list of keyboard shortcuts (F1).
    show_keys_help: bool,
    /// Built-in themes, then those from the themes folder.
    themes: Vec<crate::look::AppTheme>,
    /// Theme files that could not be read, and why.
    theme_errors: Vec<String>,
    last_local_dir: Option<std::path::PathBuf>,
    cross: Option<CrossCopy>,
    compares: Compares,
    journal: Journal,
    journal_win: JournalWindow,
    keys_win: KeysWindow,
    /// Keys pasted into Tools → SSH keys.
    key_store: malasdoh_core::stored_keys::KeyStore,
    /// Settings → Transfers' skip list as typed.
    skip_text: String,
    teleport: malasdoh_core::teleport::TeleportStore,
    teleport_win: crate::teleport_ui::TeleportWindow,
    wg_store: malasdoh_core::wireguard::WgStore,
    wg_win: crate::wireguard_ui::WireGuardWindow,
    desktops: crate::rdp_ui::DesktopsWindow,
    export_dlg: Option<backup::ExportDialog>,
    import_dlg: Option<backup::ImportDialog>,
    /// "Type into several terminals": the sessions that get what is typed.
    broadcast: Option<Vec<SessionId>>,
    /// What was open when MalasDoh last closed, until it is reopened.
    last: LastSession,
    /// Connections used lately, for the start page.
    recent: Recent,
    /// The last state written to disk, so it is only written when it changes.
    last_written: String,
    last_persist: Instant,
    last_draft_save: Instant,
    /// [`Self::tick`] was called for this frame.
    ticked: bool,
    /// A connection was opened in this run; before that, the saved session
    /// is left alone so quitting at the start screen does not lose it.
    touched: bool,
}

/// The connections used lately, in the settings folder.
const RECENT_FILE: &str = "recent.toml";
const LAYOUT_FILE: &str = "layout.toml";

/// "Copy to another server": what, from where, and to where.
struct CrossCopy {
    from: SessionId,
    paths: Vec<String>,
    to: Option<SessionId>,
    dest: String,
    /// Overwrite items that already exist at the destination.
    replace: bool,
}

/// A snippet waiting for its `{{placeholders}}` to be filled in.
struct PendingSnippet {
    session: Option<SessionId>,
    snippet: Snippet,
    values: Vec<(String, String)>,
    how: Use,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsTab {
    #[default]
    General,
    Appearance,
    Transfers,
    Checks,
}

/// The theme the settings ask for, in the form `look::apply` takes.
fn look_choice(s: &Settings) -> crate::look::Choice<'_> {
    crate::look::Choice {
        theme: &s.ui_theme,
        system_dark: &s.system_dark_theme,
        system_light: &s.system_light_theme,
        accent: &s.accent,
        terminal: &s.terminal_theme,
    }
}

/// A drop-down of themes; `filter` keeps only dark (`Some(true)`) or light ones.
fn theme_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut String,
    themes: &[crate::look::AppTheme],
    filter: Option<bool>,
    follow: bool,
) {
    egui::ComboBox::from_id_salt(id).selected_text(value.as_str()).width(200.0).height(480.0).show_ui(ui, |ui| {
        let mut mine = false;
        for t in themes.iter().filter(|t| filter.is_none_or(|d| t.dark == d)) {
            if t.file.is_some() && !mine {
                ui.separator();
                ui.label(RichText::new("Your own").weak().small());
                mine = true;
            }
            let label = if t.dark || t.name.to_lowercase().contains("light") {
                t.name.clone()
            } else {
                format!("{} (light)", t.name)
            };
            ui.selectable_value(value, t.name.clone(), label);
        }
        if follow {
            ui.separator();
            ui.selectable_value(value, crate::look::FOLLOW_SYSTEM.to_string(), crate::look::FOLLOW_SYSTEM)
                .on_hover_text("Dark or light with the system, each with a theme you choose");
        }
    });
}

/// Text typed into the current question dialog.
#[derive(Default)]
struct AnswerState {
    /// When this question came up.
    shown: Option<Instant>,
    /// The question this answers: another one starts empty.
    of: Option<(SessionId, String)>,
    /// When it came up, or the last key typed before it was `ready`.
    since: Option<Instant>,
    /// Whether something was being typed when it came up.
    typing: Option<bool>,
    /// What is typed goes into its box.
    ready: bool,
    secret: String,
    remember: bool,
    fields: Vec<String>,
}

impl App {
    /// The app in eframe's desktop window.
    #[cfg(feature = "desktop")]
    pub fn new(cc: &eframe::CreationContext<'_>, paths: AppPaths) -> Self {
        Self::with_context(&cc.egui_ctx, paths)
    }

    /// The app drawing into `ctx`, for any window system: eframe on the
    /// desktop, or a platform's own (HarmonyOS). Call [`App::frame`] each
    /// frame and [`App::shutdown`] before it goes away.
    pub fn with_context(egui_ctx: &egui::Context, paths: AppPaths) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("malasdoh-net")
            .build()
            .expect("tokio runtime");
        let (events, rx) = Events::new(egui_ctx.clone());
        let mut unreadable = Vec::new();
        let settings = Settings::load(&paths, &mut unreadable);
        let (themes, theme_errors) = crate::look::load_all(&paths.themes_dir());
        crate::look::apply(egui_ctx, &themes, &look_choice(&settings));
        egui_ctx.set_fonts(crate::fonts::bundled());
        let font_error = crate::fonts::apply(egui_ctx, &settings.mono_font_file).err();
        let toast = font_error.map(|e| (format!("Could not use the terminal font: {e}"), true, Instant::now()));
        let profiles = ProfileStore::load(&paths.profiles_file(), &mut unreadable);
        let snippets_path = paths.config_dir.join("snippets.toml");
        let paths_journal = paths.journal_file();
        let settings_skip = settings.transfer.skip.join(", ");
        let wg_store = malasdoh_core::wireguard::WgStore::load(paths.wireguard_file(), &mut unreadable);
        let key_store = malasdoh_core::stored_keys::KeyStore::load(paths.ssh_keys_file(), &mut unreadable);
        let teleport = malasdoh_core::teleport::TeleportStore::load(paths.teleport_file(), &mut unreadable);
        let snippets = SnippetStore::load(&snippets_path, &mut unreadable);
        // Copies made for external editors are kept a week, then tidied away.
        let cache = paths.edit_cache_dir();
        rt.spawn_blocking(move || {
            malasdoh_core::paths::remove_older_than(&cache, std::time::Duration::from_secs(7 * 86400))
        });
        let shared = Shared {
            drafts: malasdoh_core::drafts::Drafts::new(paths.drafts_dir()),
            rt: rt.handle().clone(),
            events,
            secrets: Arc::new(OsKeychain) as Arc<dyn SecretStore>,
            known_hosts: KnownHosts::standard(paths.known_hosts_file(), vec![paths.teleport_dir().join("known_hosts")]),
            paths,
            transfer: Arc::new(std::sync::RwLock::new(settings.transfer.clone())),
            wireguard: Arc::new(std::sync::RwLock::new(wg_store.configs())),
            stored_keys: Arc::new(std::sync::RwLock::new(key_store.map())),
        };
        let layout = layout::Layout::load(&shared.paths.config_dir.join(LAYOUT_FILE));
        let recent = Recent::load(&shared.paths.config_dir.join(RECENT_FILE));
        let mut app = Self {
            shared,
            _rt: rt,
            rx,
            settings,
            profiles,
            sessions: Vec::new(),
            active: None,
            next_session: 1,
            filter: String::new(),
            side_sel: Default::default(),
            side_shown: None,
            side_order: Vec::new(),
            side_scroll: None,
            form: None,
            organise: None,
            group_proxy: None,
            confirm_close: None,
            tab_seen: None,
            show_settings: false,
            backups: Default::default(),
            answer: AnswerState::default(),
            toast,
            confirm_quit: false,
            quit: false,
            settings_tab: SettingsTab::General,
            snippets,
            show_snippets: false,
            pending_snippet: None,
            multi: MultiRun::default(),
            multi_edit: MultiEdit::default(),
            layout: layout.clone(),
            last_typed: None,
            layout_written: layout,
            palette: None,
            had_windows: false,
            list_before: None,
            compact: false,
            small: false,
            paste_into: None,
            locked: false,
            unlock_asked: false,
            away_since: None,
            show_keys_help: false,
            themes,
            theme_errors,
            last_local_dir: None,
            cross: None,
            compares: Compares::default(),
            journal: Journal::new(paths_journal),
            journal_win: JournalWindow::default(),
            keys_win: KeysWindow::default(),
            key_store,
            skip_text: settings_skip,
            teleport,
            unreadable,
            teleport_win: Default::default(),
            desktops: Default::default(),
            wg_store,
            wg_win: Default::default(),
            broadcast: None,
            export_dlg: None,
            import_dlg: None,
            last: LastSession::default(),
            recent,
            last_written: String::new(),
            last_persist: Instant::now(),
            last_draft_save: Instant::now(),
            ticked: false,
            touched: false,
        };
        let mut last = LastSession::load(&app.shared.paths.config_dir.join("session.toml"));
        last.retain_profiles(|id| app.profiles.get(id).is_some());
        app.last_written = last.to_toml();
        app.last = last;
        if app.settings.reopen_on_start {
            app.reopen_last();
        }
        // Ours, which keeps the size chosen (`App::set_scale`).
        egui_ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
            // egui's own Ctrl+Q would end every shell on every server. It is
            // XON in a terminal, and vim's; on a Mac, ⌘Q is the system's way.
            if !cfg!(target_os = "macos") {
                o.quit_shortcuts.clear();
            }
        });
        egui_ctx.set_zoom_factor(app.settings.scale);
        // Phones with the app lock on: locked from the start.
        app.locked = app.settings.app_lock && crate::lock::available();
        app
    }

    fn reopen_last(&mut self) {
        let last = std::mem::take(&mut self.last);
        let mut active = None;
        for (i, tab) in last.tabs.into_iter().enumerate() {
            self.open_tab(tab.profile);
            if let Some(s) = self.sessions.last_mut()
                && s.profile.id == tab.profile
            {
                if last.active == Some(i) {
                    active = Some(s.id);
                }
                s.restore = Some(tab);
            }
        }
        if active.is_some() {
            self.active = active;
        }
    }

    fn snapshot(&self) -> LastSession {
        LastSession {
            tabs: self.sessions.iter().map(|s| s.snapshot()).collect(),
            active: self.active.and_then(|id| self.sessions.iter().position(|s| s.id == id)),
        }
    }

    /// Write what is open, if it changed. Cheap enough to call every few
    /// seconds; also called on exit.
    fn persist_session(&mut self) {
        self.last_persist = Instant::now();
        // On a phone the list opens and closes all the time: not a choice.
        if !self.compact && self.layout != self.layout_written {
            self.layout_written = self.layout.clone();
            if let Err(e) = self.layout.save(&self.shared.paths.config_dir.join(LAYOUT_FILE)) {
                tracing::warn!("could not save the window layout: {e:#}");
            }
        }
        if !self.touched {
            return;
        }
        let text = self.snapshot().to_toml();
        if text != self.last_written {
            let path = self.shared.paths.config_dir.join("session.toml");
            match malasdoh_core::paths::write_atomic(&path, text.as_bytes()) {
                Ok(()) => self.last_written = text,
                Err(e) => tracing::warn!("could not save the open session: {e:#}"),
            }
        }
    }

    fn notify(&mut self, msg: impl Into<String>, error: bool) {
        self.toast = Some((msg.into(), error, Instant::now()));
    }

    /// Said once, before anything is done with what is missing.
    fn unreadable_ui(&mut self, ctx: &egui::Context) {
        if self.unreadable.is_empty() {
            return;
        }
        let mut done = false;
        crate::dlg::modal(ctx, egui::Id::new("unreadable"), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 600.0));
            ui.heading("Some of MalasDoh's own files could not be read");
            egui::ScrollArea::vertical().max_height(ui.ctx().content_rect().height() - 160.0).show(ui, |ui| {
                for u in &self.unreadable {
                    let p = &self.shared.paths;
                    let what = match &u.path {
                        x if *x == p.profiles_file() => "Connections",
                        x if *x == p.settings_file() => "Settings",
                        x if *x == p.wireguard_file() => "WireGuard configurations",
                        x if *x == p.ssh_keys_file() => "SSH keys",
                        x if *x == p.teleport_file() => "Teleport clusters",
                        _ => "Snippets",
                    };
                    ui.add_space(4.0);
                    ui.label(RichText::new(what).strong());
                    ui.label(if u.left_out.is_empty() {
                        "Nothing in the file could be read, so MalasDoh starts without it.".to_string()
                    } else {
                        format!("Left out: {}. The others are here.", crate::dlg::some_of(&u.left_out, 8))
                    });
                    match &u.kept {
                        Some(k) => {
                            ui.label("The file as it was is kept, whatever is saved from now on:");
                            ui.horizontal_wrapped(|ui| {
                                ui.monospace(k.display().to_string());
                                if ui.small_button("Copy path").clicked() {
                                    ui.ctx().copy_text(k.display().to_string());
                                }
                            });
                        }
                        None => {
                            let text = format!(
                                "No copy could be made: the next change replaces {}. Copy it yourself first.",
                                u.path.display()
                            );
                            ui.colored_label(ui.visuals().error_fg_color, text);
                        }
                    }
                    ui.push_id(&u.path, |ui| {
                        ui.collapsing("Details", |ui| {
                            ui.add(egui::Label::new(RichText::new(&u.error).monospace()).selectable(true));
                        });
                    });
                }
            });
            ui.add_space(4.0);
            done = ui.button("OK").clicked() || crate::dlg::escape(ui);
        });
        if done {
            self.unreadable.clear();
        }
    }

    fn save_profiles(&mut self) {
        if let Err(e) = self.profiles.save(&self.shared.paths.profiles_file()) {
            self.notify(format!("Could not save connections: {e:#}"), true);
        }
    }

    /// Take in what came from the servers, for a few milliseconds at most:
    /// the window keeps up with keys and clicks however much a program prints.
    fn drain_events(&mut self, ctx: &egui::Context) {
        let start = Instant::now();
        loop {
            if start.elapsed() > Duration::from_millis(8) {
                ctx.request_repaint();
                break;
            }
            let Ok(ev) = self.rx.try_recv() else { break };
            let ev = match ev {
                AppEvent { kind: EventKind::Compare(m), .. } => {
                    self.compares.handle(m);
                    continue;
                }
                AppEvent { kind: EventKind::Keys(m), .. } => {
                    self.keys_win.handle(m, &self.sessions);
                    continue;
                }
                AppEvent { kind: EventKind::Teleport(m), .. } => {
                    let actions = self.teleport_win.handle(m, &self.teleport, &self.profiles);
                    self.teleport_actions(actions);
                    continue;
                }
                AppEvent { kind: EventKind::Rdp(m), .. } => {
                    self.desktop_msg(m);
                    continue;
                }
                AppEvent { kind: EventKind::Session(crate::session::SessionMsg::TeleportLogin(c)), session } => {
                    self.teleport_win.ask_login(c, session);
                    continue;
                }
                ev => ev,
            };
            if ev.session == MULTI_RUN {
                match ev.kind {
                    EventKind::Question(q, asker) => self.multi.questions.push_back((q, asker)),
                    EventKind::Multi(m) => self.multi.handle(m),
                    EventKind::MultiEdit(m) => self.multi_edit.handle(m),
                    _ => {}
                }
                continue;
            }
            let Some(s) = self.sessions.iter_mut().find(|s| s.id == ev.session) else { continue };
            match ev.kind {
                EventKind::Status(msg) => {
                    if let ConnState::Connecting(_) = s.state {
                        s.state = ConnState::Connecting(msg);
                    }
                }
                EventKind::Question(q, asker) => s.questions.push_back((q, asker)),
                EventKind::Session(msg) => {
                    // Copied from another server's tab, which is likely still
                    // the one shown. A failure is not hidden by a later success.
                    if let crate::session::SessionMsg::TransferDone { result, .. } = &msg {
                        let on = s.profile.display_name();
                        match result {
                            Ok(done) if self.toast.as_ref().is_none_or(|t| !t.1) => {
                                self.toast = Some((format!("{on}: {done}"), false, Instant::now()));
                            }
                            Ok(_) => {}
                            Err(e) => self.toast = Some((format!("{on}: {e}"), true, Instant::now())),
                        }
                    }
                    s.handle(msg, &self.shared, &self.settings);
                    if std::mem::take(&mut s.just_connected) {
                        let profile = s.profile.clone();
                        let quick = std::mem::take(&mut s.quick);
                        self.connected(profile, quick);
                    }
                }
                EventKind::Multi(_)
                | EventKind::MultiEdit(_)
                | EventKind::Compare(_)
                | EventKind::Keys(_)
                | EventKind::Teleport(_)
                | EventKind::Rdp(_) => {}
            }
        }
    }

    /// Add imported connections, skipping ones already here (same user,
    /// host and port), so importing twice is harmless.
    fn add_imported(&mut self, found: anyhow::Result<Vec<malasdoh_core::import::Found>>, from: &str) {
        let found = match found {
            Ok(f) => f,
            Err(e) => return self.notify(format!("Could not import from {from}: {e:#}"), true),
        };
        if found.is_empty() {
            return self.notify(format!("No saved SSH sessions found in {from}."), false);
        }
        let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
        let (added, skipped, lost) = malasdoh_core::import::add(&mut self.profiles, found, &user);
        self.save_profiles();
        let mut msg = format!("Imported {} from {from}.", crate::dlg::count(added, "connection"));
        if skipped > 0 {
            msg.push_str(&format!(" {skipped} were already here."));
        }
        msg.push_str(" Saved passwords are not imported, nor sessions of other kinds (Telnet, serial, FTP).");
        if !lost.is_empty() {
            msg.push_str(&format!(
                " Without the way there they had, which MalasDoh does not support: {}. They would connect directly.",
                crate::dlg::some_of(&lost, 4)
            ));
        }
        self.notify(msg, !lost.is_empty());
    }

    fn import_ssh_config(&mut self) {
        let Some(path) = malasdoh_core::paths::user_ssh_dir().map(|d| d.join("config")) else {
            return self.notify("No home directory found", true);
        };
        if !path.exists() {
            let msg = format!("Nothing to import: there is no {} on this computer.", path.display());
            return self.notify(msg, false);
        }
        let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
        match ssh_config::import_file(&path, &user) {
            Ok(found) => {
                let mut added = 0;
                // Map imported ids to existing ones so re-importing is harmless.
                let mut remap = std::collections::HashMap::new();
                for p in &found {
                    if let Some(existing) = self.profiles.profiles.iter().find(|e| e.name == p.name && e.host == p.host)
                    {
                        remap.insert(p.id, existing.id);
                    }
                }
                for mut p in found {
                    if remap.contains_key(&p.id) {
                        continue;
                    }
                    p.jump = p.jump.map(|j| remap.get(&j).copied().unwrap_or(j));
                    if p.user.is_empty() {
                        p.user = user.clone();
                    }
                    if self.profiles.upsert(p).is_ok() {
                        added += 1;
                    }
                }
                self.save_profiles();
                self.notify(
                    format!("Imported {} from {}", crate::dlg::count(added, "connection"), path.display()),
                    false,
                );
            }
            Err(e) => self.notify(format!("Could not read {}: {e}", path.display()), true),
        }
    }

    // -----------------------------------------------------------------------

    fn menu_ui(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            let list = self.layout.list_shown() && !self.layout.maximised;
            if ui.selectable_label(list, "☰").on_hover_text("Show or hide the connection list").clicked() {
                self.run(ui.ctx(), Cmd::Connections);
            }
            ui.menu_button("Connection", |ui| {
                self.item(ui, Cmd::NewConnection);
                self.item(ui, Cmd::FindConnection);
                ui.separator();
                self.item(ui, Cmd::EditConnection);
                self.item(ui, Cmd::Reconnect);
                self.item(ui, Cmd::Disconnect);
                self.item(ui, Cmd::CloseConnection);
                ui.separator();
                ui.menu_button("Import", |ui| {
                    self.item(ui, Cmd::ImportSshConfig);
                    self.item(ui, Cmd::ImportPutty);
                    self.item(ui, Cmd::ImportWinScp);
                    if ui.button("Import a WinSCP.ini file…").clicked() {
                        self.import_winscp_ini();
                        ui.close();
                    }
                    self.item(ui, Cmd::Import);
                });
                self.item(ui, Cmd::Export);
                ui.separator();
                self.item(ui, Cmd::Teleport);
                self.item(ui, Cmd::WireGuard);
                ui.separator();
                self.item(ui, Cmd::Settings);
                self.item(ui, Cmd::Quit);
            });
            if crate::dialogs::ready("winscp-ini") {
                self.import_winscp_ini();
            }
            if !self.compact {
                ui.menu_button("View", |ui| {
                    self.item(ui, Cmd::Commands);
                    ui.separator();
                    for c in [Cmd::Connections, Cmd::Files, Cmd::LocalFiles, Cmd::Split, Cmd::Maximise] {
                        self.item(ui, c);
                    }
                    ui.separator();
                    self.item(ui, Cmd::LargerText);
                    self.item(ui, Cmd::SmallerText);
                    self.item(ui, Cmd::Larger);
                    self.item(ui, Cmd::Smaller);
                });
            }
            ui.menu_button("Tools", |ui| {
                self.item(ui, Cmd::RunOnMany);
                self.item(ui, Cmd::EditOnMany);
                self.item(ui, Cmd::TypeIntoMany);
                ui.separator();
                self.item(ui, Cmd::Journal);
                self.item(ui, Cmd::Snippets);
                self.item(ui, Cmd::Keys);
                ui.separator();
                self.item(ui, Cmd::Help);
            });
            ui.separator();
            self.tabs_ui(ui);
        });
    }

    fn import_winscp_ini(&mut self) {
        let picked = crate::dialogs::FileDialog::new().id("winscp-ini").add_filter("WinSCP.ini", &["ini"]).pick_file();
        let Some(f) = picked else { return };
        let found = std::fs::read_to_string(&f)
            .map(|t| malasdoh_core::import::parse_winscp_ini(&t))
            .map_err(|e| anyhow::anyhow!("reading {}: {e}", f.display()));
        self.add_imported(found, "WinSCP.ini");
    }

    fn session_ui(&mut self, ui: &mut egui::Ui) {
        let Some(idx) = self.active.and_then(|id| self.sessions.iter().position(|s| s.id == id)) else {
            return self.welcome_ui(ui);
        };
        let shared = self.shared.clone();
        let settings = self.settings.clone();
        let s = &mut self.sessions[idx];
        // Files picked for an upload (on phones, the picker answers later).
        if crate::dialogs::ready(crate::session::UPLOAD_ID) {
            s.browser_action(crate::browser::Action::UploadPick, &shared, &settings);
        }

        if self.state_ui(ui, idx) {
            return;
        }
        let s = &mut self.sessions[idx];

        let compact = self.compact;
        let mut chosen_snippet = None;
        let mut bar_act = None;
        if compact {
            // A phone: the server's files, this device's and the terminals
            // take turns.
            use crate::session::CompactView as V;
            if s.local.is_none() && s.compact_view == V::Local {
                s.compact_view = V::Files;
            }
            s.split = None;
            // A file that opened (it arrives a moment after the tap): show it.
            if s.active != s.compact_seen {
                if matches!(s.active, Some(Pane::Editor(_))) {
                    s.compact_view = V::Panes;
                }
                s.compact_seen = s.active;
            }
            // Typing with the keyboard up: the terminal or the file gets
            // all the room there is.
            let typing = s.compact_view == V::Panes && s.typing_in_pane() && crate::look::keyboard_up(ui.ctx());
            if !typing {
                chosen_snippet = compact::bar(ui, s, &shared, &settings, &self.snippets, &mut self.last_local_dir);
                ui.separator();
            }
            match s.compact_view {
                V::Panes => s.pane_ui(ui, &shared, &settings),
                V::Files => {
                    s.files_ui(ui, &shared, &settings);
                }
                V::Local => s.local_ui(ui, &shared, &settings),
            }
        } else {
            bar_act = bar::identity_bar(ui, s, &self.layout, &self.snippets);
            if s.local.is_some() && !self.layout.maximised {
                layout::Layout::side(ui, "local-files", &mut self.layout.local, 900.0, |ui| {
                    s.local_ui(ui, &shared, &settings);
                });
            }
            if self.layout.show_files && !self.layout.maximised {
                layout::Layout::side(ui, "server-files", &mut self.layout.files, 700.0, |ui| {
                    // With this computer's files beside it, say which side is which.
                    if s.local.is_some() {
                        ui.label(RichText::new(format!("Server: {}", s.profile.display_name())).strong());
                    }
                    s.files_ui(ui, &shared, &settings);
                });
            }
            // Clear of the line beside the file list.
            let room = ui.available_rect_before_wrap();
            let room = room.with_min_x(room.min.x + 8.0);
            let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(room));
            bar_act = bar_act.or(bar::pane_tabs(ui, s, &shared, &settings));
            ui.separator();
            s.pane_ui(ui, &shared, &settings);
        }
        let save_forwards = s.forwards_ui(ui.ctx(), &shared).map(|specs| (s.profile.id, specs));
        let (sid, pid) = (s.id, s.profile.id);

        if let Some((msg, err, _)) = s.toast.take() {
            self.toast = Some((msg, err, Instant::now()));
        }
        if let Some(paths) = s.cross_copy.take() {
            self.cross = Some(CrossCopy { from: sid, paths, to: None, dest: String::new(), replace: false });
        }
        let compare = s.compare.take();
        let bookmarks = std::mem::take(&mut s.bookmarks_changed).then(|| s.profile.bookmarks.clone());
        let lasting = std::mem::take(&mut s.lasting_choice_changed)
            .then_some((s.profile.lasting_terminals, s.profile.lasting_offered));
        if let Some((path, sudo)) = s.edit_many.take() {
            self.multi_edit.show_with(path, pid, sudo);
        }
        if let Some(path) = s.history.take() {
            self.journal_win.show(&self.journal, Some(path));
        }
        // Bookmarks belong to the saved connection.
        if let Some(b) = bookmarks
            && let Some(mut p) = self.profiles.get(pid).cloned()
        {
            p.bookmarks = b;
            if self.profiles.upsert(p).is_ok() {
                self.save_profiles();
            }
        }
        if let Some((on, offered)) = lasting
            && let Some(mut p) = self.profiles.get(pid).cloned()
        {
            p.lasting_terminals = on;
            p.lasting_offered = offered;
            if self.profiles.upsert(p).is_ok() {
                self.save_profiles();
            }
        }
        if let Some(req) = compare {
            self.compares.request(req, sid, &self.sessions, &self.shared);
        }
        match bar_act {
            Some(bar::BarAct::Run(cmd)) => self.run(ui.ctx(), cmd),
            Some(bar::BarAct::Tab(a)) => self.tab_act(a),
            Some(bar::BarAct::Snippet(sn, how)) => chosen_snippet = Some((sn, how)),
            None => {}
        }
        if let Some((snippet, how)) = chosen_snippet {
            self.use_snippet(Some(sid), Some(pid), snippet, how, Vec::new());
        }
        if let Some((id, specs)) = save_forwards
            && let Some(mut p) = self.profiles.get(id).cloned()
        {
            p.forwards = specs;
            if self.profiles.upsert(p).is_ok() {
                self.save_profiles();
                self.notify("Saved port forwards to the connection.", false);
            }
        }
    }

    /// Use a snippet, asking for its placeholders first if it has any.
    fn use_snippet(
        &mut self,
        session: Option<SessionId>,
        profile: Option<ProfileId>,
        snippet: Snippet,
        how: Use,
        values: Vec<(String, String)>,
    ) {
        let names = snippets::placeholders(&snippet.command);
        let filled: std::collections::HashMap<String, String> = values.iter().cloned().collect();
        if names.iter().any(|n| !filled.contains_key(n)) {
            let values = names.into_iter().map(|n| (n, String::new())).collect();
            self.pending_snippet = Some(PendingSnippet { session, snippet, values, how });
            return;
        }
        let command = snippets::fill(&snippet.command, &filled);
        match how {
            Use::Multi => self.multi.show_with(command, profile),
            Use::Insert | Use::Run => {
                if let Some(s) = session.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id)) {
                    let mut bytes = command.into_bytes();
                    if how == Use::Run {
                        bytes.push(b'\r');
                    }
                    s.send_to_terminal(bytes);
                }
            }
        }
    }

    fn snippet_windows_ui(&mut self, ctx: &egui::Context) {
        if self.show_snippets {
            let mut open = true;
            let mut changed = false;
            let shown =
                egui::Window::new("Snippets").open(&mut open).default_width(760.0).fit_to_screen(ctx).show(ctx, |ui| {
                    changed = snippets::manager_ui(ui, &mut self.snippets);
                });
            if crate::dlg::closes(ctx, &shown) {
                open = false;
            }
            self.show_snippets = open;
            if changed && let Err(e) = self.snippets.save(&self.shared.paths.config_dir.join("snippets.toml")) {
                self.notify(format!("Could not save snippets: {e:#}"), true);
            }
        }
        let mut result = None;
        if let Some(p) = &mut self.pending_snippet {
            crate::dlg::modal(ctx, "snippet-values".into(), |ui| {
                ui.heading(&p.snippet.name);
                ui.monospace(&p.snippet.command);
                egui::Grid::new("snippet-values-grid").num_columns(2).show(ui, |ui| {
                    for (i, (name, value)) in p.values.iter_mut().enumerate() {
                        ui.label(name.as_str());
                        let r = ui.text_edit_singleline(value);
                        if i == 0 && !r.has_focus() && value.is_empty() {
                            r.request_focus();
                        }
                        ui.end_row();
                    }
                });
                let filled: std::collections::HashMap<String, String> = p.values.iter().cloned().collect();
                ui.label(RichText::new(snippets::fill(&p.snippet.command, &filled)).monospace().weak());
                ui.horizontal(|ui| {
                    if ui.add(crate::look::primary(ui, "OK")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        result = Some(true);
                    }
                    if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                        result = Some(false);
                    }
                });
            });
        }
        match result {
            Some(true) => {
                let p = self.pending_snippet.take().unwrap();
                let profile = p.session.and_then(|id| self.sessions.iter().find(|s| s.id == id)).map(|s| s.profile.id);
                self.use_snippet(p.session, profile, p.snippet, p.how, p.values);
            }
            Some(false) => self.pending_snippet = None,
            None => {}
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        if self.confirm_quit {
            let (files, work) = self.pending();
            crate::dlg::modal(ctx, "confirm-quit".into(), |ui| {
                ui.set_max_width(crate::dlg::at_most(ui, 560.0));
                ui.heading(if work.is_empty() {
                    "Quit with unsaved changes?"
                } else {
                    "Quit and stop what is running?"
                });
                pending_ui(ui, &files, &work);
                if !files.is_empty() {
                    ui.label("The edits are kept on this computer and offered the next time you connect.");
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    // Enter only where nothing is lost by it.
                    let quit = if work.is_empty() {
                        ui.add(crate::look::primary(ui, "Quit, keep the edits")).clicked()
                            || crate::dlg::enter(ui, false)
                    } else {
                        ui.add(crate::look::danger(ui, "Stop and quit")).clicked()
                    };
                    if quit {
                        self.quit = true;
                        self.confirm_quit = false;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                        self.confirm_quit = false;
                    }
                });
            });
        }
        if let Some(id) = self.confirm_close {
            let mut result = None;
            let Some(s) = self.sessions.iter().find(|s| s.id == id) else {
                self.confirm_close = None;
                return;
            };
            let (files, mut work, who) = (s.unsaved(), s.work(), Who::of(&s.profile));
            work.extend(s.programs());
            crate::dlg::modal(ctx, "confirm-close".into(), |ui| {
                ui.set_max_width(crate::dlg::at_most(ui, 560.0));
                ui.heading(format!("Close {}?", who.name));
                who.line(ui);
                pending_ui(ui, &files, &work);
                if !files.is_empty() {
                    ui.label(format!(
                        "Kept edits stay on this computer and are offered when you next connect to {}.",
                        who.name
                    ));
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    // Enter only where nothing is lost by it.
                    let close = match (work.is_empty(), files.is_empty()) {
                        (true, _) => {
                            ui.add(crate::look::primary(ui, "Close, keep the edits")).on_hover_text("Enter").clicked()
                                || crate::dlg::enter(ui, false)
                        }
                        (false, true) => ui.add(crate::look::danger(ui, "Stop and close")).clicked(),
                        (false, false) => ui.add(crate::look::danger(ui, "Stop and close, keep the edits")).clicked(),
                    };
                    if close {
                        result = Some(false);
                    }
                    if !files.is_empty() && ui.add(crate::look::danger(ui, "Close and discard the edits")).clicked() {
                        result = Some(true);
                    }
                    if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                        result = None;
                        self.confirm_close = None;
                    }
                });
            });
            if let Some(discard) = result {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                    if discard {
                        s.discard_drafts(&self.shared);
                    } else {
                        s.autosave_drafts(&self.shared);
                    }
                }
                self.close_session(id);
                self.confirm_close = None;
            }
        }
    }

    /// Everything quitting would leave unsaved, and everything it would stop.
    fn pending(&self) -> (Vec<String>, Vec<String>) {
        let (mut files, mut work) = (Vec::new(), Vec::new());
        for s in &self.sessions {
            let on = s.profile.display_name();
            files.extend(s.unsaved().into_iter().map(|f| format!("{f} on {on}")));
            work.extend(s.work().into_iter().chain(s.programs()).map(|w| format!("{w} ({on})")));
        }
        if self.multi_edit.saving() {
            work.push("Saving a file to many servers".into());
        }
        if let Some(path) = self.multi_edit.unsaved() {
            work.push(format!("Edits to {path} for many servers: not kept"));
        }
        if self.multi.running() {
            work.push("Running a command on many servers".into());
        }
        for d in self.desktops.open_names(true) {
            work.push(format!("Remote Desktop to {d}"));
        }
        (files, work)
    }

    /// The bottom bar: the connection shown and its transfers, on the left.
    fn status_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let up = self.sessions.iter().filter(|s| s.state == ConnState::Connected).count();
            let text = match self.sessions.len() {
                0 => "Not connected".to_string(),
                n if n == up => format!("{} open", crate::dlg::count(n, "connection")),
                n => format!("{up} of {n} connected"),
            };
            ui.label(RichText::new(text).small().weak());
            // What runs, also behind the tab shown.
            for s in &self.sessions {
                let failed = s.browser.transfers.failed();
                if failed > 0 {
                    let text =
                        format!("· {}: {} failed", s.profile.display_name(), crate::dlg::count(failed, "transfer"));
                    ui.label(RichText::new(text).small().color(ui.visuals().warn_fg_color));
                }
                if let Some(text) = bar::busy_text(&s.work()) {
                    let text = format!("· {}: {text}", s.profile.display_name());
                    ui.add(egui::Label::new(RichText::new(text).small()).truncate());
                }
            }
            let desktops = self.desktops.open_names(false);
            if !desktops.is_empty() {
                let text = format!("{} open", crate::dlg::count(desktops.len(), "remote desktop"));
                if ui.small_button(text).on_hover_text(crate::dlg::some_of(&desktops, 20)).clicked() {
                    self.desktops.open = true;
                }
            }
            if let Some(s) = self.active.and_then(|id| self.sessions.iter().find(|s| s.id == id))
                && s.browser.root
            {
                ui.label(RichText::new("· files as root").small().color(ui.visuals().warn_fg_color));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::look::is_touch(ui.ctx()) {
                    return;
                }
                ui.label(RichText::new(format!("MalasDoh {}", env!("CARGO_PKG_VERSION"))).weak().small());
                if ui.small_button("F1").on_hover_text("Keyboard shortcuts").clicked() {
                    self.show_keys_help = true;
                }
            });
        });
    }

    /// The latest notice, as a card in the bottom-right corner; it goes
    /// away by itself, or when clicked.
    fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some((msg, err, at)) = &self.toast else { return };
        if at.elapsed() > Duration::from_secs(if *err { 15 } else { 6 }) {
            self.toast = None;
            return;
        }
        let sem = crate::look::sem(ctx);
        let (icon, color) = if *err { ("⚠", sem.bad) } else { ("✔", sem.good) };
        let mut close = false;
        egui::Area::new(egui::Id::new("toast"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -34.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let r = egui::Frame::popup(ui.style())
                    .stroke(egui::Stroke::new(1.0, color))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(crate::dlg::at_most(ui, 440.0));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(icon).color(color).strong());
                            ui.add(egui::Label::new(msg.as_str()).wrap());
                        });
                    })
                    .response;
                close = r.interact(egui::Sense::click()).on_hover_text("Click to close").clicked();
            });
        if close {
            self.toast = None;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

impl App {
    fn broadcast_ui(&mut self, ui: &mut egui::Ui) {
        let Some(set) = &mut self.broadcast else { return };
        let mut stop = false;
        ui.horizontal_wrapped(|ui| {
            let fg = crate::look::sem(ui.ctx()).on_danger;
            ui.label(egui::RichText::new("⌨ Typing here also goes to every server ticked:").strong().color(fg));
            for s in self.sessions.iter().filter(|s| s.state == ConnState::Connected) {
                let mut on = set.contains(&s.id);
                let env = s.profile.environment().map(|e| format!(" ({})", e.short())).unwrap_or_default();
                let name = egui::RichText::new(format!("{}{env}", s.profile.display_name())).color(fg);
                if ui.checkbox(&mut on, name).changed() {
                    if on {
                        set.push(s.id);
                    } else {
                        set.retain(|x| *x != s.id);
                    }
                }
            }
            if ui.button("Stop typing into several").clicked() {
                stop = true;
            }
        });
        if stop {
            self.broadcast = None;
        }
    }

    /// Send what was typed in a chosen session's terminal to the current
    /// terminal of every other chosen session.
    fn send_broadcast(&mut self) {
        let typed: Vec<(SessionId, Vec<u8>)> = self
            .sessions
            .iter_mut()
            .flat_map(|s| {
                let id = s.id;
                std::mem::take(&mut s.typed).into_iter().map(move |(_, b)| (id, b))
            })
            .collect();
        let Some(set) = &self.broadcast else { return };
        for (from, bytes) in typed {
            if !set.contains(&from) {
                continue;
            }
            for s in self.sessions.iter().filter(|s| s.id != from && set.contains(&s.id)) {
                s.echo_input(&bytes);
            }
        }
    }
}

/// The files that are not saved and the work that would stop, as lists.
fn pending_ui(ui: &mut egui::Ui, files: &[String], work: &[String]) {
    for (title, list) in [("Not saved to the server:", files), ("Stopped or lost by this:", work)] {
        if list.is_empty() {
            continue;
        }
        ui.label(RichText::new(title).strong());
        for x in list.iter().take(8) {
            ui.add(egui::Label::new(format!("  • {x}")).truncate());
        }
        if list.len() > 8 {
            ui.label(format!("  and {} more", list.len() - 8));
        }
        ui.add_space(4.0);
    }
}

/// How long a new host key is shown before it can be trusted: longer than a
/// double click on the one before.
const SETTLE: Duration = Duration::from_millis(600);

/// Tells one question from the next.
fn question_key(q: &Question) -> String {
    match q {
        Question::HostKey(p, _) => format!("key {}:{} {}", p.host, p.port, p.fingerprint),
        Question::Secret(p, _) => match p {
            SecretPrompt::Password { user, host, retry } => format!("password {user}@{host} {retry}"),
            SecretPrompt::Passphrase { key_path, retry } => format!("passphrase {key_path} {retry}"),
            SecretPrompt::ProxyPassword { user, proxy, retry } => format!("proxy {user}@{proxy} {retry}"),
        },
        Question::Keyboard(p, _) => format!("ask {} {} {:?}", p.name, p.instructions, p.prompts),
        Question::Sudo { host, retry, .. } => format!("sudo {host} {retry}"),
    }
}

#[cfg(feature = "desktop")]
impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
        self.ticked = true;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }
}

/// Keys, or a word from a touch screen's keyboard.
fn is_typing(e: &egui::Event) -> bool {
    use egui::{Event, ImeEvent};
    matches!(
        e,
        Event::Text(_)
            | Event::Key { .. }
            | Event::Paste(_)
            | Event::Ime(ImeEvent::Commit(_) | ImeEvent::Preedit { .. })
    )
}

/// Long enough away for the app lock. A clock set back does not get past it.
fn long_ago(t: std::time::SystemTime) -> bool {
    t.elapsed().map_or(true, |gone| gone > Duration::from_secs(30))
}

impl App {
    /// Remember what is open, and keep unsaved edits as drafts.
    pub fn shutdown(&mut self) {
        self.persist_session();
        for s in &mut self.sessions {
            s.autosave_drafts(&self.shared);
        }
    }

    /// One frame of the whole window, drawn into `ui` (the window's root).
    pub fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if !std::mem::take(&mut self.ticked) {
            self.tick(&ctx);
        }

        if self.answer.of.is_none() && ctx.input(|i| i.events.iter().any(is_typing)) && crate::shortcut::typing(&ctx) {
            self.last_typed = Some(Instant::now());
        }
        self.shortcuts(&ctx);
        ctx.set_zoom_factor(self.settings.scale);
        self.compact = crate::dlg::narrow(&ctx);
        self.small = !self.compact && ui.available_width() < layout::Layout::SMALL;
        self.layout.tucked &= self.small && self.active.is_some();
        let typing = self.compact
            && crate::look::keyboard_up(&ctx)
            && self
                .active
                .and_then(|id| self.sessions.iter().find(|s| s.id == id))
                .is_some_and(|s| s.compact_view == crate::session::CompactView::Panes && s.typing_in_pane());
        // An export picked for import (on phones, the picker answers later).
        if crate::dialogs::ready(backup::IMPORT_ID) {
            self.start_import();
        }
        // Nor has one on its side with the keyboard up for the menu, while
        // typing: hiding the keyboard brings it back.
        if !(typing && crate::dlg::very_low(&ctx)) {
            egui::Panel::top("menu").show(ui, |ui| self.menu_ui(ui));
        }
        // A phone on its side has no row to spare for "1 connection open".
        let idle = self.sessions.iter().all(|s| s.work().is_empty() && !s.browser.root);
        if !typing && !(crate::look::is_touch(&ctx) && self.compact && idle) {
            egui::Panel::bottom("status").show(ui, |ui| self.status_ui(ui));
        }
        if self.broadcast.is_some() {
            egui::Panel::top("broadcast")
                .frame(egui::Frame::side_top_panel(ui.style()).fill(crate::look::sem(ui.ctx()).danger))
                .show(ui, |ui| self.broadcast_ui(ui));
        }
        if self.compact && self.layout.show_connections {
            // A phone: the connection list fills the screen until one is picked.
            let before = self.active;
            egui::CentralPanel::default().show(ui, |ui| self.sidebar_ui(ui));
            if self.active != before && self.active.is_some() {
                self.layout.show_connections = false;
            }
        } else {
            if self.layout.list_shown() && !(self.layout.maximised && self.active.is_some()) {
                let mut width = self.layout.connections;
                layout::Layout::side(ui, "connections", &mut width, 0.0, |ui| self.sidebar_ui(ui));
                self.layout.connections = width;
            }
            egui::CentralPanel::default().show(ui, |ui| self.session_ui(ui));
        }
        self.send_broadcast();

        self.palette_ui(&ctx);
        self.form_ui(&ctx);
        self.confirm_ui(&ctx);
        self.cross_copy_ui(&ctx);
        self.backup_ui(&ctx);
        self.settings_ui(&ctx);
        self.snippet_windows_ui(&ctx);
        self.keys_help_ui(&ctx);
        self.group_proxy_ui(&ctx);
        self.organise_ui(&ctx);
        self.unreadable_ui(&ctx);
        self.toast_ui(&ctx);
        self.multi.ui(&ctx, &self.profiles, &self.snippets, &self.shared);
        self.multi_edit.ui(&ctx, &self.profiles, &self.shared, &self.settings.validation_rules);
        match self.journal_win.ui(&ctx, &self.journal, &self.sessions) {
            Some(crate::journal_ui::Asked::Compare(a, b)) => self.compares.open(a, b, &self.sessions, &self.shared),
            Some(crate::journal_ui::Asked::Restore { session, path, backup }) => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == session) {
                    s.restore_backup(path, backup, &self.shared);
                    self.active = Some(session);
                }
            }
            None => {}
        }
        self.compares.ui(&ctx, &self.sessions, &self.shared);
        let profiles = &self.profiles;
        let used = |id| {
            profiles
                .profiles
                .iter()
                .filter(|p| p.teleport == Some(id))
                .map(|p| p.display_name())
                .collect::<Vec<String>>()
        };
        let actions = self.teleport_win.ui(&ctx, &self.teleport, &self.shared, &used);
        self.teleport_actions(actions);
        for a in self.desktops.ui(&ctx, &self.shared.rt, &crate::rdp_ui::Env::new(&self.shared)) {
            match a {
                crate::rdp_ui::RdpAction::Open(id) => self.open_desktop(id),
            }
        }
        let profiles = &self.profiles;
        let used = |id: uuid::Uuid| {
            profiles
                .profiles
                .iter()
                .filter(|p| matches!(&p.proxy, malasdoh_core::proxy::Proxy::WireGuard { tunnel, .. } if *tunnel == id))
                .map(|p| p.display_name())
                .collect()
        };
        let actions = self.wg_win.ui(&ctx, &self.wg_store, &used);
        self.wireguard_actions(&ctx, actions);
        let actions = self.keys_win.ui(&ctx, &self.sessions, &self.shared, &self.key_store);
        self.key_actions(actions);
        self.question_ui(&ctx);
        // The last window or dialog closed: the keyboard goes back to where it was.
        let windows = crate::dlg::any_window(&ctx) || ctx.memory(|m| m.top_modal_layer().is_some());
        let had = std::mem::replace(&mut self.had_windows, windows);
        let active = self.active.and_then(|id| self.sessions.iter_mut().find(|s| s.id == id));
        if windows && !had {
            self.list_before = active.and_then(|s| Some((s.id, s.focused_list()?)));
        } else if had && !windows {
            let list = self.list_before.take();
            if !self.compact
                && !crate::look::is_touch(&ctx)
                && !crate::shortcut::typing(&ctx)
                && !self.side_sel.focused
                && let Some(s) = active
                && s.focused_list().is_none()
                // To the list a dialog about a file was opened from, not to a
                // terminal: what is typed next is not meant for that.
                && !list.is_some_and(|(id, l)| id == s.id && s.focus_list(&ctx, l))
            {
                s.focus_current();
            }
        }
    }

    /// What goes on whether or not the window can be seen: the servers'
    /// answers, connections that drop, files saved in external editors,
    /// drafts of unsaved edits.
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.drain_events(ctx);

        // Closing the window with unsaved edits or something running asks first.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit && self.pending() != (Vec::new(), Vec::new()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.confirm_quit = true;
        }

        let shared = self.shared.clone();
        for s in &mut self.sessions {
            s.check_alive();
            if let Some(say) = s.poll_external(self.active == Some(s.id), &shared, &self.settings) {
                self.toast = Some((format!("{}: {say}", s.profile.display_name()), false, Instant::now()));
            }
        }
        let again: Vec<_> =
            self.sessions.iter_mut().filter_map(|s| std::mem::take(&mut s.reconnect).then_some(s.id)).collect();
        for id in again {
            self.reconnect(id);
        }
        if self.last_persist.elapsed() > Duration::from_secs(5) {
            self.persist_session();
        }
        if self.last_draft_save.elapsed() > Duration::from_secs(3) {
            self.last_draft_save = Instant::now();
            for s in &mut self.sessions {
                s.autosave_drafts(&shared);
            }
        }

        // Keep polling while something is in flight.
        let busy = self.sessions.iter().any(|s| {
            matches!(s.state, ConnState::Connecting(_)) || s.browser.transfers.items.iter().any(|t| t.is_active())
        });
        if busy {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else if !self.sessions.is_empty() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}
