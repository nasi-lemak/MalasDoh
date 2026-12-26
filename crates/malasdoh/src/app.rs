//! The main window: connection list, session tabs, and the dialogs that answer
//! a connection's questions.

use crate::dlg::FitScreen as _;
use crate::listsel::KeyAction;

mod appearance;
mod backup;
mod backups;
mod bar;
mod compact;
mod form;
mod keys;
mod lasting;
mod layout;
mod organise;
mod palette;
mod rdp;
mod shortcuts;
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

/// Settings → Transfers.
fn transfers_ui(ui: &mut egui::Ui, t: &mut malasdoh_core::transfer::TransferOptions, skip_text: &mut String) {
    ui.add(egui::Slider::new(&mut t.parallel, 1..=8).text("Files copied at the same time, per connection"))
        .on_hover_text(
            "Each file waits for the server at every step; copying several at once keeps the link busy. \
         More helps most with many small files over a slow link.",
        );
    ui.checkbox(&mut t.verify, "Compare checksums (SHA-256) after copying").on_hover_text(
        "Computed on the server with sha256sum (or shasum), so nothing is downloaded again. \
         Skipped with a note when the server has neither.",
    );
    ui.checkbox(&mut t.backup, "Back up files on the server before an upload replaces them").on_hover_text(
        "Kept with the editor's backups (up to 20 MB per file): see Backups… on the file. Replaced text files \
         also go into the change journal, with what changed.",
    );
    ui.add_space(6.0);
    ui.label("Leave out of folder transfers (names or patterns, separated by commas):");
    if ui
        .add(
            egui::TextEdit::singleline(skip_text)
                .hint_text(".git, node_modules, *.tmp")
                .desired_width(crate::dlg::field_width(ui, 420.0)),
        )
        .changed()
    {
        t.skip = skip_text.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    ui.label(
        RichText::new(
            "A pattern with / matches a path inside the folder (e.g. build/**). What you select yourself is \
             always copied. Folder sync has its own list.",
        )
        .weak()
        .small(),
    );
    ui.add_space(6.0);
    ui.label(
        RichText::new(
            "Interrupted files continue where they stopped when you resume (Pause, or a lost connection). \
             Downloads and new uploads are written as name.malasdoh-part and renamed when complete; files \
             already on the server are written in place, keeping their owner and permissions.",
        )
        .weak()
        .small(),
    );
}

/// Editor for the config-check rules.
fn checks_ui(ui: &mut egui::Ui, rules: &mut Vec<ValidationRule>) {
    ui.label(
        "When you save a file whose path matches a rule, its check runs. \
         \"Before\" checks a copy and writes nothing if it fails; \"After\" writes, checks, and puts the original back on failure. \
         {file} is the file's path. The first matching rule wins.",
    );
    ui.add_space(4.0);
    let mut remove = None;
    let mut swap = None;
    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        egui::Grid::new("rules").striped(true).num_columns(8).spacing([6.0, 4.0]).show(ui, |ui| {
            for h in ["On", "Name", "Path pattern", "Check command", "When", "Then reload", "", ""] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();
            for (i, r) in rules.iter_mut().enumerate() {
                ui.checkbox(&mut r.enabled, "");
                ui.add(egui::TextEdit::singleline(&mut r.name).desired_width(140.0));
                ui.add(
                    egui::TextEdit::singleline(&mut r.pattern)
                        .desired_width(170.0)
                        .hint_text("/etc/nginx/** or *.json"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut r.check)
                        .desired_width(crate::dlg::field_width(ui, 250.0))
                        .font(egui::TextStyle::Monospace),
                );
                egui::ComboBox::from_id_salt(("when", i))
                    .width(70.0)
                    .selected_text(match r.when {
                        CheckWhen::BeforeWrite => "Before",
                        CheckWhen::AfterWrite => "After",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut r.when, CheckWhen::BeforeWrite, "Before writing (on a copy)");
                        ui.selectable_value(&mut r.when, CheckWhen::AfterWrite, "After writing (roll back)");
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut r.reload)
                        .desired_width(190.0)
                        .hint_text("systemctl reload …")
                        .font(egui::TextStyle::Monospace),
                );
                if ui
                    .add_enabled(i > 0, egui::Button::new("⬆").small())
                    .on_hover_text("Move up (earlier rules win)")
                    .clicked()
                {
                    swap = Some(i);
                }
                if ui.small_button("✖").clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });
    });
    if let Some(i) = swap {
        rules.swap(i - 1, i);
    }
    if let Some(i) = remove {
        rules.remove(i);
    }
    ui.horizontal(|ui| {
        if ui.button("+ Add rule").clicked() {
            rules.push(ValidationRule { name: "custom".into(), ..Default::default() });
        }
        if ui.button("Reset to defaults").clicked() {
            *rules = builtin_rules();
        }
    });
    ui.label(
        RichText::new(
            "Built-in checks: builtin:json, builtin:toml, builtin:yaml (no server tools needed); \
             builtin:postgresql, and builtin:postgresql-reload as a reload.",
        )
        .weak()
        .small(),
    );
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
        egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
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
        msg.push_str(" Saved passwords are not imported.");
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

    fn sidebar_ui(&mut self, ui: &mut egui::Ui) {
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

    // -----------------------------------------------------------------------

    fn question_ui(&mut self, ctx: &egui::Context) {
        // Questions from the active session first, then any other.
        let order: Vec<usize> = {
            let mut v: Vec<usize> = (0..self.sessions.len()).collect();
            v.sort_by_key(|&i| Some(self.sessions[i].id) != self.active);
            v
        };
        // A session's questions first, then those from "Run on many servers";
        // but the one being answered stays until it is: what was typed so far
        // must not end up with another server.
        let asking = self.answer.of.as_ref().map(|(id, _)| *id);
        let still = |id: SessionId| match id {
            MULTI_RUN => !self.multi.questions.is_empty(),
            _ => self.sessions.iter().any(|s| s.id == id && !s.questions.is_empty()),
        };
        let kept = asking.filter(|id| still(*id));
        let target = match kept {
            Some(MULTI_RUN) => None,
            Some(id) => self.sessions.iter().position(|s| s.id == id),
            None => order.into_iter().find(|&i| !self.sessions[i].questions.is_empty()),
        };
        if target.is_none() && self.multi.questions.is_empty() {
            self.answer = AnswerState::default();
            return;
        }
        let session_id = target.map_or(MULTI_RUN, |i| self.sessions[i].id);
        let in_front = target.is_some_and(|i| Some(self.sessions[i].id) == self.active);
        let (q, asker) = match target {
            Some(i) => self.sessions[i].questions.front().unwrap(),
            None => self.multi.questions.front().unwrap(),
        };
        let mut done: Option<bool> = None;
        // Who asks: a jump host asks for itself, not for the server behind it.
        let who = match (asker, target) {
            (Some(a), _) => Some(a.who.clone()),
            (None, Some(i)) => Some(Who::of(&self.sessions[i].profile)),
            (None, None) => None,
        };
        let on_the_way_to = asker.as_ref().and_then(|a| a.on_the_way_to.as_deref());
        let what = (session_id, format!("{who:?} {}", question_key(q)));
        if self.answer.of.as_ref() != Some(&what) {
            // The button of the question before, in the same place, may still
            // have the keyboard or be in the middle of a double click.
            ctx.memory_mut(|m| m.stop_text_input());
            if let Some(id) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            self.answer = AnswerState { of: Some(what), shown: Some(Instant::now()), ..Default::default() };
        }
        let a = &mut self.answer;
        let settled = a.shown.is_none_or(|t| t.elapsed() > SETTLE);
        if !settled {
            ctx.request_repaint_after(SETTLE);
        }
        // The terminal may have been typed in when this came up: what is
        // typed next was meant for it. Wait for a pause, or for a click if
        // this is about another server than the one in front.
        let typed = ctx.input(|i| i.events.iter().any(is_typing));
        let quiet = a.since.get_or_insert_with(Instant::now);
        if !a.ready && typed {
            *quiet = Instant::now();
        }
        let was_typing = *a.typing.get_or_insert(self.last_typed.is_some_and(|t| t.elapsed().as_secs_f32() < 2.0));
        let quiet = quiet.elapsed().as_secs_f32() > 0.7;
        a.ready |= !was_typing || (in_front && quiet);
        if !a.ready {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let ready = a.ready;
        crate::dlg::modal(ctx, "question".into(), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 520.0));
            let named = |ui: &mut egui::Ui| {
                if let Some(w) = &who {
                    w.line(ui);
                }
                if let Some(t) = on_the_way_to {
                    ui.label(format!("This is the jump host on the way to {t}, not {t} itself."));
                }
                if session_id == MULTI_RUN {
                    ui.label(RichText::new("For work on several servers").weak());
                }
            };
            // A box to type a secret in; and a click says it is meant.
            let secret = |ui: &mut egui::Ui, a: &mut AnswerState| {
                let r = ui.add(egui::TextEdit::singleline(&mut a.secret).password(true));
                if a.ready {
                    r.request_focus();
                } else {
                    a.ready = r.clicked() || r.gained_focus();
                    ui.label(RichText::new("You were typing somewhere else: click the box to answer this.").weak());
                }
            };
            match q {
                Question::HostKey(p, _) => {
                    let key = |ui: &mut egui::Ui, text: &str| {
                        ui.add(egui::Label::new(RichText::new(text).monospace().strong()).selectable(true));
                    };
                    if let Some(old) = &p.replaces {
                        ui.heading("This server's key changed");
                        named(ui);
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "{}:{} used to show another key. That happens when a server is installed again. It is also \
                                 what it looks like when someone else answers in its place, to read your password.",
                                p.host, p.port
                            ),
                        );
                        ui.add_space(4.0);
                        ui.label("Before:");
                        key(ui, old);
                        ui.label("Now:");
                        key(ui, &p.fingerprint);
                        ui.add_space(4.0);
                        ui.label("Go on only if whoever runs the server confirms the new one.");
                    } else {
                        ui.heading("New server");
                        named(ui);
                        ui.label(format!(
                            "This is the first time you connect to {}:{} from here. It shows this key:",
                            p.host, p.port
                        ));
                        ui.add_space(4.0);
                        ui.monospace(&p.algorithm);
                        key(ui, &p.fingerprint);
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Whoever gave you the login, or your hosting company's control panel, can tell you if that \
                                 is the server's. From then on MalasDoh warns you if it changes.",
                            )
                            .weak(),
                        );
                    }
                    if !p.other_keys.is_empty() {
                        ui.add_space(4.0);
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("You already trust a different key type for this host ({}). The server may have added a new key, or this may not be the same server.", p.other_keys.join(", ")),
                        );
                    }
                    if let Some(w) = &p.warning {
                        ui.add_space(4.0);
                        ui.colored_label(ui.visuals().warn_fg_color, w);
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                settled,
                                egui::Button::new(if p.replaces.is_some() {
                                    "Trust the new key"
                                } else {
                                    "Trust and connect"
                                }),
                            )
                            .clicked()
                        {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
                Question::Secret(p, _) => {
                    let (title, detail, retry) = match p {
                        SecretPrompt::Password { user, host, retry } => {
                            ("Password", format!("Password for {user}@{host}"), *retry)
                        }
                        SecretPrompt::Passphrase { key_path, retry } => {
                            ("Key passphrase", format!("Passphrase for {key_path}"), *retry)
                        }
                        SecretPrompt::ProxyPassword { user, proxy, retry } => {
                            ("Proxy password", format!("Password for {user} at the {proxy}"), *retry)
                        }
                    };
                    ui.heading(title);
                    named(ui);
                    if retry {
                        ui.colored_label(ui.visuals().error_fg_color, "That did not work. Try again.");
                    }
                    ui.label(detail);
                    secret(ui, a);
                    ui.checkbox(&mut a.remember, "Remember in the system keychain");
                    if ready && crate::dlg::enter(ui, false) {
                        done = Some(true);
                    }
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "OK")).clicked() {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
                Question::Keyboard(p, _) => {
                    ui.heading(if p.name.is_empty() { "The server asks" } else { &p.name });
                    named(ui);
                    if !p.instructions.is_empty() {
                        ui.label(&p.instructions);
                    }
                    a.fields.resize(p.prompts.len(), String::new());
                    for (i, (prompt, echo)) in p.prompts.iter().enumerate() {
                        ui.label(prompt);
                        let r = ui.add(egui::TextEdit::singleline(&mut a.fields[i]).password(!echo));
                        // The first box to start with; Tab still moves on to the next.
                        if i == 0 && ready && ui.memory(|m| m.focused().is_none()) {
                            r.request_focus();
                        }
                    }
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "OK")).clicked() || (ready && crate::dlg::enter(ui, false)) {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
                Question::Sudo { host, retry, note, .. } => {
                    ui.heading("sudo password");
                    named(ui);
                    if *retry {
                        ui.colored_label(ui.visuals().error_fg_color, "sudo did not accept that password.");
                    } else if let Some(n) = note {
                        ui.colored_label(ui.visuals().warn_fg_color, n);
                    }
                    ui.label(format!("Your password on {host}, for sudo."));
                    secret(ui, a);
                    ui.checkbox(&mut a.remember, "Remember in the system keychain").on_hover_text(
                        "Saved for this connection once sudo accepts it, so editing as root, root browsing and \
                         editing on many servers do not ask again. Otherwise it is kept in memory until you disconnect.",
                    );
                    if ready && crate::dlg::enter(ui, false) {
                        done = Some(true);
                    }
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "OK")).clicked() {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                            done = Some(false);
                        }
                    });
                }
            }
        });
        let Some(ok) = done else { return };
        let (q, _) = match target {
            Some(i) => self.sessions[i].questions.pop_front().unwrap(),
            None => self.multi.questions.pop_front().unwrap(),
        };
        let a = std::mem::take(&mut self.answer);
        match q {
            Question::HostKey(_, tx) => {
                let _ = tx.send(ok);
            }
            Question::Secret(_, tx) => {
                let _ = tx.send(ok.then_some(SecretAnswer { secret: a.secret, remember: a.remember }));
            }
            Question::Keyboard(_, tx) => {
                let _ = tx.send(ok.then_some(a.fields));
            }
            Question::Sudo { reply, .. } => {
                let _ = reply.send(ok.then_some(SudoAnswer { password: a.secret, remember: a.remember }));
            }
        }
    }

    fn cross_copy_ui(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.cross else { return };
        let targets: Vec<(SessionId, Who, String)> = self
            .sessions
            .iter()
            .filter(|s| s.id != c.from && s.state == ConnState::Connected && s.fs().is_some())
            .map(|s| (s.id, Who::of(&s.profile), s.browser.path.clone()))
            .collect();
        let from = self.sessions.iter().find(|s| s.id == c.from).map(|s| Who::of(&s.profile)).unwrap_or_default();
        // The only one there is needs no choosing.
        if c.to.is_none()
            && let [(id, _, dir)] = targets.as_slice()
        {
            c.to = Some(*id);
            c.dest = dir.clone();
        }
        let mut result = None;
        crate::dlg::modal(ctx, "cross-copy".into(), |ui| {
            ui.set_min_width(crate::dlg::at_most(ui, 460.0));
            ui.heading("Copy to another server");
            ui.label(RichText::new("From").strong());
            from.line(ui);
            for p in c.paths.iter().take(8) {
                ui.monospace(p);
            }
            if c.paths.len() > 8 {
                ui.label(format!("…and {} more", c.paths.len() - 8));
            }
            ui.separator();
            ui.label(RichText::new("To").strong());
            if targets.is_empty() {
                ui.colored_label(ui.visuals().warn_fg_color, "Connect to the destination server in another tab first.");
            }
            for (id, who, dir) in &targets {
                ui.horizontal(|ui| {
                    if ui.radio(c.to == Some(*id), &who.name).clicked() {
                        c.to = Some(*id);
                        c.dest = dir.clone();
                    }
                    if let Some(e) = &who.env {
                        crate::identity::small_badge(ui, e);
                    }
                    ui.label(RichText::new(&who.address).weak());
                });
            }
            ui.horizontal(|ui| {
                ui.label("Into folder");
                ui.add(egui::TextEdit::singleline(&mut c.dest).desired_width(crate::dlg::field_width(ui, 320.0)));
            });
            ui.checkbox(&mut c.replace, "Replace items that already exist there");
            if c.replace {
                ui.colored_label(ui.visuals().warn_fg_color, "What is replaced there is not backed up.");
            }
            ui.label(RichText::new("Files pass through this computer (a private temporary folder), so both servers only need to reach you.").weak().small());
            ui.horizontal(|ui| {
                let ok = c.to.is_some() && !c.dest.trim().is_empty();
                let name = targets.iter().find(|t| c.to == Some(t.0)).map(|t| t.1.name.as_str());
                let label = name.map_or("Copy".to_string(), |n| format!("Copy to {n}"));
                let b = if c.replace { crate::look::danger(ui, label) } else { crate::look::primary(ui, label) };
                if ui.add_enabled(ok, b).clicked() || (ok && !c.replace && crate::dlg::enter(ui, false)) {
                    result = Some(true);
                }
                if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                    result = Some(false);
                }
            });
        });
        match result {
            Some(true) => {
                let c = self.cross.take().unwrap();
                self.start_cross_copy(c);
            }
            Some(false) => self.cross = None,
            None => {}
        }
    }

    fn start_cross_copy(&mut self, c: CrossCopy) {
        let Some(to) = c.to else { return };
        let src = self
            .sessions
            .iter()
            .find(|s| s.id == c.from)
            .and_then(|s| Some((s.fs()?, s.checker()?, s.profile.display_name())));
        let Some((src_fs, src_check, src_name)) = src else {
            return self.notify("The source connection is gone", true);
        };
        let Some(dst) = self.sessions.iter_mut().find(|s| s.id == to) else { return };
        let (Some(dst_fs), Some(dst_check)) = (dst.fs(), dst.checker()) else { return };
        let limit = dst.transfer_limit(self.shared.transfer.read().unwrap().parallel);
        let backups = dst.profile.backup_dir(&self.shared.paths.backups_dir());
        let dest = c.dest.trim().to_string();
        let replace = c.replace;
        let tmp_root = self.shared.paths.edit_cache_dir();
        let events = self.shared.events.clone();
        // The tab shown stays: what is typed next is for that server.
        let what = crate::dlg::count(c.paths.len(), "item");
        let note = format!("Copying {what} to {}. Progress is in its tab.", dst.profile.display_name());
        for p in c.paths {
            let name = malasdoh_core::sftp::file_name(&p);
            let label = format!("Copy {name} from {src_name} to {}:{dest}", dst.profile.display_name());
            let (id, progress) = dst.add_transfer(label);
            let work = crate::relay::Relay {
                src: (src_fs.clone(), src_check.clone()),
                dst: (dst_fs.clone(), dst_check.clone()),
                dest: dest.clone(),
                replace,
                tmp: tmp_root.join(format!("copy-{}", uuid::Uuid::new_v4().simple())),
                backups: backups.clone(),
                opts: self.shared.transfer.read().unwrap().clone(),
                limit: limit.clone(),
            };
            let events = events.clone();
            self.shared.rt.spawn(async move {
                let result = work.run(&p, &progress).await;
                events.session(
                    to,
                    crate::session::SessionMsg::TransferDone { id, result: result.map_err(|e| format!("{e:#}")) },
                );
            });
        }
        self.notify(note, false);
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
            let (files, work, who) = (s.unsaved(), s.work(), Who::of(&s.profile));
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
            work.extend(s.work().into_iter().map(|w| format!("{w} ({on})")));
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

    fn settings_ui(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let before = self.settings.clone();
        let mut open = true;
        let mut theme_action: Option<appearance::ThemeAction> = None;
        let paths = self.shared.paths.clone();
        let tab = &mut self.settings_tab;
        let shown = egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(760.0)
            .fit_to_screen(ctx)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(tab, SettingsTab::General, "General");
                    ui.selectable_value(tab, SettingsTab::Appearance, "Appearance");
                    ui.selectable_value(tab, SettingsTab::Transfers, "Transfers");
                    ui.selectable_value(tab, SettingsTab::Checks, "Config checks");
                });
                ui.separator();
                let s = &mut self.settings;
                match tab {
                    SettingsTab::General => {
                        ui.checkbox(&mut s.review_before_save, "Show changes and ask before saving a remote file");
                        ui.checkbox(
                            &mut s.confirm_delete,
                            "Ask before deleting files on a server (production always asks)",
                        );
                        ui.checkbox(&mut s.reopen_on_start, "Reopen last session's connections and files on start");
                        if crate::lock::available() {
                            ui.checkbox(&mut s.app_lock, "Lock with fingerprint, face or PIN").on_hover_text(
                                "Asked when MalasDoh starts and when you come back to it after half a minute away. \
                                 Open connections stay open meanwhile.",
                            );
                        }
                        ui.add_space(8.0);
                        ui.label(RichText::new("Terminal").strong());
                        ui.checkbox(&mut s.copy_on_select, "Copy text as soon as it is selected");
                        ui.checkbox(&mut s.confirm_paste, "Ask before pasting several lines into a shell");
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Right click");
                            ui.radio_value(&mut s.right_click_menu, true, "opens a menu");
                            ui.radio_value(
                                &mut s.right_click_menu,
                                false,
                                "copies the selection, or pastes, at once (PuTTY style)",
                            );
                        });
                        #[cfg(not(target_os = "macos"))]
                        ui.checkbox(&mut s.ctrl_v_pastes, "Ctrl+V pastes")
                            .on_hover_text("Off: it goes to the program (Vim, Emacs). Ctrl+Shift+V always pastes.");
                        let alt = if cfg!(target_os = "macos") { "Option" } else { "Alt" };
                        ui.checkbox(&mut s.alt_is_meta, format!("{alt} with a key is a shortcut of the program"))
                            .on_hover_text("Such as Alt+B and Alt+F in a shell. Off: it types the character the keyboard has there.");
                        ui.label(
                            RichText::new(
                                "Middle click pastes; Ctrl+click opens a link. Programs that use the mouse get \
                                 these clicks; hold Shift to select or right-click in MalasDoh instead.",
                            )
                            .weak()
                            .small(),
                        );
                        ui.add_space(8.0);
                        ui.label(RichText::new("External editor").strong());
                        ui.label("Command ({file} = path; empty = system default):");
                        ui.add(egui::TextEdit::singleline(&mut s.external_editor).hint_text("e.g. code --wait {file}"));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Settings and connections: {}", paths.config_dir.display()))
                                .weak()
                                .small(),
                        );
                        self.backups.ui(ui, &paths.backups_dir());
                    }
                    SettingsTab::Appearance => {
                        appearance::appearance_ui(ui, s, &self.themes, &self.theme_errors, &mut theme_action);
                    }
                    SettingsTab::Transfers => transfers_ui(ui, &mut s.transfer, &mut self.skip_text),
                    SettingsTab::Checks => checks_ui(ui, &mut s.validation_rules),
                }
            });
        if crate::dlg::closes(ctx, &shown) {
            open = false;
        }
        self.show_settings = open;
        if !open {
            self.backups = Default::default();
        }
        if let Some(a) = theme_action {
            self.theme_action(ctx, a);
        }
        if self.settings != before {
            crate::look::apply(ctx, &self.themes, &look_choice(&self.settings));
            if self.settings.mono_font_file != before.mono_font_file
                && let Err(e) = crate::fonts::apply(ctx, &self.settings.mono_font_file)
            {
                self.notify(format!("Could not use that font: {e}"), true);
            }
            if let Err(e) = self.settings.save(&self.shared.paths.settings_file()) {
                self.notify(format!("Could not save settings: {e:#}"), true);
            }
            *self.shared.transfer.write().unwrap() = self.settings.transfer.clone();
        }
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

    /// Remember what is open, and keep unsaved edits as drafts.
    pub fn shutdown(&mut self) {
        self.persist_session();
        for s in &mut self.sessions {
            s.autosave_drafts(&self.shared);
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
    fn lock_screen(&mut self, ui: &mut egui::Ui) -> bool {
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
    fn paste_button(&mut self, ctx: &egui::Context) {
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
        egui::Panel::top("menu").show(ui, |ui| self.menu_ui(ui));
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
                s.focus_active();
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
