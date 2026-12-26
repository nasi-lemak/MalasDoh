//! Change one file on many servers: edit it once (from one server's copy),
//! see what that does to each server's own copy, then save to all of them
//! the safe way (conflict check, backups, config check, journal entry).
//!
//! "Apply my change" carries just the lines you changed, so the parts that
//! differ per server are kept, and a server whose copy does not match around
//! the change is left alone. "Same content" replaces the whole file.

use crate::dlg::FitScreen as _;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use egui::RichText;
use malasdoh_core::diff;
use malasdoh_core::edit::{self, Access, EditSession, RemoteIo, SaveError, SaveOptions};
use malasdoh_core::journal::{self, Journal};
use malasdoh_core::patch::{self, Applied};
use malasdoh_core::profile::{Profile, ProfileId, ProfileStore};
use malasdoh_core::ssh::{self, ConnectContext};
use malasdoh_core::validate::{ValidationRule, find_rule};

use crate::bridge::{EventKind, Events, MULTI_RUN, UiPrompter};
use crate::dlg::count;
use crate::editor::SaveNote;
use crate::identity::{self, Who};
use crate::multirun::{host_picker, targets_line};
use crate::session::{Session, Shared};

const TIMEOUT: Duration = Duration::from_secs(90);

pub enum EditMsg {
    Loaded { run: u64, from: ProfileId, result: Result<String, String> },
    Checked { run: u64, index: usize, result: Result<Prepared, String> },
    Saved { run: u64, index: usize, result: Result<SaveNote, NotSaved> },
    SaveDone { run: u64 },
}

/// Why a server's copy was not saved.
pub struct NotSaved {
    text: String,
    /// It may have been changed, in part or in full.
    unknown: bool,
}

impl NotSaved {
    fn of(e: &anyhow::Error) -> Self {
        let known = |text: &str| Self { text: text.into(), unknown: false };
        match e.downcast_ref::<SaveError>() {
            Some(SaveError::Conflict { .. }) => {
                known("not saved: the file changed there after the preview. Preview again.")
            }
            Some(SaveError::Deleted) => {
                known("not saved: the file was deleted there after the preview. Preview again.")
            }
            Some(SaveError::RollbackFailed { .. } | SaveError::VerifyFailed { .. } | SaveError::Unconfirmed { .. }) => {
                Self { text: format!("open the file there and look: {e:#}"), unknown: true }
            }
            _ => known(&format!("{e:#}")),
        }
    }
}

/// One server's copy, read and ready to save.
pub struct Prepared {
    io: RemoteIo,
    /// `None`: the file is not there and will be created.
    session: Option<EditSession>,
    old_text: String,
    new_text: String,
    /// Placed by the changed lines alone (the copy differs close by).
    loose: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Change,
    Replace,
}

enum Check {
    Waiting,
    Ready { prep: Box<Prepared>, added: usize, removed: usize },
    Already(Box<Prepared>),
    Failed(String),
}

struct Host {
    id: ProfileId,
    who: Who,
    check: Check,
    saved: Option<Result<SaveNote, NotSaved>>,
}

pub struct MultiEdit {
    pub open: bool,
    path: String,
    selected: BTreeSet<ProfileId>,
    filter: String,
    reference: Option<ProfileId>,
    as_root: bool,
    mode: Mode,
    /// The reference server's copy as loaded, and as edited.
    original: Option<String>,
    /// The server `original` came from.
    loaded_from: Option<ProfileId>,
    /// The path `original` was read from.
    loaded_path: String,
    /// Another file was asked for while this one has unsaved changes.
    next: Option<(String, ProfileId, bool)>,
    /// Stop before the next server.
    stop: Arc<AtomicBool>,
    text: String,
    loading: bool,
    load_error: Option<String>,
    hosts: Vec<Host>,
    run: u64,
    saving: bool,
    /// Asking before a save on production servers.
    confirm: bool,
    keep_going: bool,
    expanded: Option<usize>,
    rt: Option<tokio::runtime::Handle>,
}

impl Default for MultiEdit {
    fn default() -> Self {
        Self {
            open: false,
            path: String::new(),
            selected: BTreeSet::new(),
            filter: String::new(),
            reference: None,
            as_root: false,
            mode: Mode::Change,
            original: None,
            loaded_from: None,
            loaded_path: String::new(),
            next: None,
            stop: Arc::default(),
            text: String::new(),
            loading: false,
            load_error: None,
            hosts: Vec::new(),
            run: 0,
            saving: false,
            confirm: false,
            keep_going: false,
            expanded: None,
            rt: None,
        }
    }
}

/// What `edited` (made from `original`) does to `have`: the new text (`None`
/// when the change is already there), and whether it was placed by the
/// changed lines alone. First with three lines of context that must match
/// as in a normal patch; if this copy differs that close to the change, then
/// with less context, but only where the lines occur exactly once.
pub fn carry_change(original: &str, edited: &str, have: &str, path: &str) -> Result<(Option<String>, bool), String> {
    let mut first_error = None;
    for context in [3, 1, 0] {
        let patch_text = diff::unified_context(original, edited, path, context);
        let Some(fp) = patch::parse(&patch_text).map_err(|e| format!("{e:#}"))?.into_iter().next() else {
            return Ok((None, false));
        };
        let applied = if context == 3 { patch::apply(have, &fp) } else { patch::apply_unique(have, &fp) };
        match applied {
            Ok(Applied::Changed(t)) => return Ok((Some(t), context < 3)),
            Ok(Applied::AlreadyApplied) => return Ok((None, context < 3)),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    let e = first_error.map(|e| e.to_string()).unwrap_or_default();
    Err(format!("{e}; this server's copy differs where the change goes"))
}

impl MultiEdit {
    /// Open on a file, with the server it came from as the reference.
    pub fn show_with(&mut self, path: String, from: ProfileId, sudo: bool) {
        self.open = true;
        if self.path != path || self.reference != Some(from) {
            if self.saving || self.unsaved().is_some() {
                self.next = Some((path, from, sudo));
                return;
            }
            self.switch_to(path, from, sudo);
        }
        self.selected.insert(from);
    }

    fn switch_to(&mut self, path: String, from: ProfileId, sudo: bool) {
        self.reset();
        self.path = path;
        self.reference = Some(from);
        self.as_root = sudo;
        self.selected.insert(from);
    }

    /// The path of the file whose edits are not on every server yet.
    pub fn unsaved(&self) -> Option<&str> {
        let changed = self.original.as_deref().is_some_and(|o| o != self.text);
        let everywhere = !self.hosts.is_empty()
            && self.hosts.iter().all(|h| matches!(h.saved, Some(Ok(_))) || matches!(h.check, Check::Already(_)));
        (changed && !everywhere).then_some(self.loaded_path.as_str())
    }

    fn reset(&mut self) {
        self.original = None;
        self.loaded_from = None;
        self.text.clear();
        self.load_error = None;
        self.clear_hosts();
    }

    /// Other servers were picked: a preview of the ones before must not be
    /// saved. Results of a save stay to be read.
    fn picked_others(&mut self) {
        if self.hosts.iter().all(|h| h.saved.is_none()) {
            self.clear_hosts();
        }
    }

    fn clear_hosts(&mut self) {
        self.run += 1;
        // Answers to earlier runs are ignored from here on.
        self.loading = false;
        self.saving = false;
        self.expanded = None;
        for h in self.hosts.drain(..) {
            if let Check::Ready { prep, .. } | Check::Already(prep) = h.check {
                let conn = prep.io.conn.clone();
                if let Some(rt) = &self.rt {
                    rt.spawn(async move { conn.disconnect().await });
                }
            }
        }
    }

    pub fn handle(&mut self, msg: EditMsg) {
        match msg {
            EditMsg::Loaded { run, from, result } if run == self.run => {
                self.loading = false;
                match result {
                    Ok(t) => {
                        self.text = t.clone();
                        self.original = Some(t);
                        self.loaded_from = Some(from);
                        self.loaded_path = self.path.trim().to_string();
                        self.load_error = None;
                    }
                    Err(e) => self.load_error = Some(e),
                }
            }
            EditMsg::Checked { run, index, result } if run == self.run => {
                let Some(h) = self.hosts.get_mut(index) else { return };
                h.check = match result {
                    Err(e) => Check::Failed(e),
                    Ok(p) if p.session.is_some() && p.old_text == p.new_text => Check::Already(Box::new(p)),
                    Ok(p) => {
                        let d = diff::diff(&p.old_text, &p.new_text, 0);
                        Check::Ready { added: d.added, removed: d.removed, prep: Box::new(p) }
                    }
                };
            }
            EditMsg::Saved { run, index, result } if run == self.run => {
                if let Some(h) = self.hosts.get_mut(index) {
                    h.saved = Some(result);
                }
            }
            EditMsg::SaveDone { run } if run == self.run => self.saving = false,
            _ => {}
        }
    }

    pub fn saving(&self) -> bool {
        self.saving
    }

    fn busy(&self) -> bool {
        self.loading || self.saving || self.hosts.iter().any(|h| matches!(h.check, Check::Waiting))
    }

    fn connect_ctx(shared: &Shared) -> ConnectContext<UiPrompter> {
        let prompter = Arc::new(UiPrompter::new(shared.events.clone(), MULTI_RUN));
        let mut ctx = ConnectContext::new(shared.known_hosts.clone(), shared.secrets.clone(), prompter);
        ctx.wireguard = shared.wireguard.clone();
        ctx.stored_keys = shared.stored_keys.clone();
        ctx
    }

    /// Connect and get ready to read and write files as the chosen user.
    /// As root, sudo uses the server's saved sudo password or asks for it
    /// (in turn with the other servers' questions).
    async fn io_for(
        chain: Vec<Profile>,
        ctx: &ConnectContext<UiPrompter>,
        events: &Events,
        as_root: bool,
    ) -> anyhow::Result<RemoteIo> {
        let target = chain.last().cloned().context("no server")?;
        let conn = Arc::new(ssh::connect(chain, ctx).await?);
        let access = if as_root {
            let got = crate::sudo::obtain(&conn, &target, &ctx.secrets, events, MULTI_RUN)
                .await
                .map_err(|e| anyhow::anyhow!("sudo: {e}"))?;
            Access::Sudo { password: got.password }
        } else {
            Access::Sftp
        };
        let fs = conn.open_fs().await?;
        Ok(RemoteIo { fs, conn, access })
    }

    /// Connect (no time limit: it may wait for the user's answers), then do
    /// `work` within [`TIMEOUT`].
    async fn with_io<T, F, Fut>(
        chain: Vec<Profile>,
        ctx: &ConnectContext<UiPrompter>,
        events: &Events,
        as_root: bool,
        work: F,
    ) -> Result<T, String>
    where
        F: FnOnce(RemoteIo) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<T>>,
    {
        let io = Self::io_for(chain, ctx, events, as_root).await.map_err(|e| format!("{e:#}"))?;
        match tokio::time::timeout(TIMEOUT, work(io)).await {
            Ok(r) => r.map_err(|e| format!("{e:#}")),
            Err(_) => Err("timed out".into()),
        }
    }

    fn load(&mut self, profiles: &ProfileStore, shared: &Shared) {
        let Some(id) = self.reference else { return };
        let chain = match profiles.chain(id) {
            Ok(c) => c,
            Err(e) => return self.load_error = Some(format!("{e:#}")),
        };
        self.clear_hosts();
        self.loading = true;
        let (run, path, as_root, ctx, events) =
            (self.run, self.path.trim().to_string(), self.as_root, Self::connect_ctx(shared), shared.events.clone());
        shared.rt.spawn(async move {
            let result = Self::with_io(chain, &ctx, &events, as_root, |io| async move {
                let s = io.open(&path).await;
                io.conn.disconnect().await;
                anyhow::Ok(s?.base_text)
            })
            .await;
            events.send(MULTI_RUN, EventKind::MultiEdit(EditMsg::Loaded { run, from: id, result }));
        });
    }

    fn preview(&mut self, profiles: &ProfileStore, shared: &Shared) {
        self.clear_hosts();
        let mut hosts: Vec<(Host, Vec<Profile>)> = Vec::new();
        for id in &self.selected {
            let (Some(p), Ok(chain)) = (profiles.get(*id), profiles.chain(*id)) else { continue };
            let host = Host { id: *id, who: Who::of(p), check: Check::Waiting, saved: None };
            hosts.push((host, chain));
        }
        hosts.sort_by_key(|(h, _)| malasdoh_core::names::name_key(&h.who.name));
        let sem = Arc::new(tokio::sync::Semaphore::new(8));
        let original = self.original.clone().unwrap_or_default();
        for (index, (_, chain)) in hosts.iter().enumerate() {
            let (run, path, as_root, mode) = (self.run, self.path.trim().to_string(), self.as_root, self.mode);
            let (chain, ctx, events, sem) =
                (chain.clone(), Self::connect_ctx(shared), shared.events.clone(), sem.clone());
            let (original, edited) = (original.clone(), self.text.clone());
            shared.rt.spawn(async move {
                let _permit = sem.acquire().await;
                let work = |io: RemoteIo| async move {
                    let exists = io.read_bytes(&path).await?.is_some();
                    let prep = if !exists {
                        if mode == Mode::Change {
                            anyhow::bail!("{path} does not exist here");
                        }
                        Prepared { io, session: None, old_text: String::new(), new_text: edited, loose: false }
                    } else {
                        let session = io.open(&path).await?;
                        let old_text = session.base_text.clone();
                        let (new_text, loose) = match mode {
                            Mode::Replace => (edited, false),
                            Mode::Change => {
                                let (t, loose) =
                                    carry_change(&original, &edited, &old_text, &path).map_err(anyhow::Error::msg)?;
                                (t.unwrap_or_else(|| old_text.clone()), loose)
                            }
                        };
                        Prepared { io, session: Some(session), old_text, new_text, loose }
                    };
                    anyhow::Ok(prep)
                };
                let result = Self::with_io(chain, &ctx, &events, as_root, work).await;
                events.send(MULTI_RUN, EventKind::MultiEdit(EditMsg::Checked { run, index, result }));
            });
        }
        self.hosts = hosts.into_iter().map(|(h, _)| h).collect();
    }

    /// Save to the ready servers in order, stopping at the first failure
    /// unless told to keep going.
    fn save(&mut self, profiles: &ProfileStore, shared: &Shared, rules: &[ValidationRule]) {
        let path = self.path.trim().to_string();
        let mut jobs = Vec::new();
        for (index, h) in self.hosts.iter().enumerate() {
            let (Check::Ready { prep, .. }, Some(p)) = (&h.check, profiles.get(h.id)) else { continue };
            let opts = SaveOptions {
                local_backup_dir: Some(p.backup_dir(&shared.paths.backups_dir())),
                remote_backup: p.remote_backup,
                over: edit::Over::Nothing,
                validation: find_rule(rules, &path).cloned(),
            };
            let entry = Session::journal_entry(p, &path, self.as_root);
            jobs.push((index, prep.io.clone(), prep.session.clone(), prep.new_text.clone(), opts, entry));
        }
        if jobs.is_empty() {
            return;
        }
        self.saving = true;
        self.stop = Arc::default();
        let stop = self.stop.clone();
        let (run, keep_going, events) = (self.run, self.keep_going, shared.events.clone());
        let journal = Journal::new(shared.paths.journal_file());
        shared.rt.spawn(async move {
            for (index, io, session, text, opts, entry) in jobs {
                let server = entry.connection.clone();
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let result = match session {
                    Some(mut session) => {
                        let saved = io.save(&mut session, &text, &opts).await;
                        if let Some(e) = journal::entry_for(entry, &saved, &session.base_text, &text) {
                            let _ = journal.append(&e);
                        }
                        saved.map(|rep| SaveNote::new(rep, &server))
                    }
                    None => {
                        let made = io.create_checked(&path, text.as_bytes(), 0o644).await;
                        if made.is_ok() {
                            let e = journal::Entry { time: journal::now(), ..entry }.with_change("", &text);
                            let _ = journal.append(&e);
                        }
                        made.map(|_| SaveNote::created())
                    }
                };
                let failed = result.is_err();
                let result = result.map_err(|e| NotSaved::of(&e));
                events.send(MULTI_RUN, EventKind::MultiEdit(EditMsg::Saved { run, index, result }));
                if failed && !keep_going {
                    break;
                }
            }
            events.send(MULTI_RUN, EventKind::MultiEdit(EditMsg::SaveDone { run }));
        });
    }

    pub fn ui(&mut self, ctx: &egui::Context, profiles: &ProfileStore, shared: &Shared, rules: &[ValidationRule]) {
        if !self.open {
            return;
        }
        self.rt = Some(shared.rt.clone());
        let mut open = true;
        let (mut load, mut preview, mut save) = (false, false, false);
        let shown = egui::Window::new("Edit a file on many servers")
            .open(&mut open)
            .default_width(980.0)
            .default_height(640.0)
            .fit_to_screen(ctx)
            .show(ctx, |ui| {
                let busy = self.busy();
                if self.next.is_some() {
                    self.next_ui(ui);
                    ui.separator();
                }
                egui::Panel::left("multi-edit-hosts").resizable(true).default_size(230.0).show(ui, |ui| {
                    let was = self.selected.clone();
                    ui.add_enabled_ui(!busy, |ui| host_picker(ui, profiles, &mut self.selected, &mut self.filter));
                    if self.selected != was {
                        self.picked_others();
                    }
                });
                // Clear of the line beside the list.
                let left = egui::Margin { left: 8, ..Default::default() };
                egui::Frame::new().inner_margin(left).show(ui, |ui| {
                    if self.reference.is_none_or(|r| !self.selected.contains(&r)) {
                        self.reference = self
                            .selected
                            .iter()
                            .min_by_key(|id| profiles.get(**id).map(|p| p.display_name().to_lowercase()))
                            .copied();
                    }
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("File").strong());
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.path)
                                    .hint_text("/etc/nginx/nginx.conf")
                                    .desired_width(crate::dlg::field_width(ui, 320.0)),
                            );
                            crate::dlg::first_field(ui, &r);
                            if r.changed() {
                                self.clear_hosts();
                            }
                            if ui
                                .checkbox(&mut self.as_root, "As root (sudo)")
                                .on_hover_text(
                                    "Uses each server's saved sudo password, or asks for it once per server \
                                 (tick Remember to save it for next time)",
                                )
                                .changed()
                            {
                                self.clear_hosts();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Start from the copy on");
                            let name = |id: ProfileId| profiles.get(id).map(|p| p.display_name()).unwrap_or_default();
                            let current = self.reference.map(name).unwrap_or_else(|| "(pick servers)".into());
                            egui::ComboBox::from_id_salt("multi-edit-ref").selected_text(current).show_ui(ui, |ui| {
                                for id in self.selected.clone() {
                                    ui.selectable_value(&mut self.reference, Some(id), name(id));
                                }
                            });
                            let can = self.reference.is_some() && !self.path.trim().is_empty();
                            // Loading replaces what was typed: the button says so.
                            let b = match (&self.original, self.unsaved().is_some()) {
                                (None, _) => crate::look::primary(ui, "Load"),
                                (Some(_), false) => egui::Button::new("Load again"),
                                (Some(_), true) => crate::look::danger(ui, "Discard my changes and load again"),
                            };
                            if ui.add_enabled(can, b).clicked() {
                                load = true;
                            }
                            if self.loading {
                                ui.spinner();
                            } else if let Some(from) = self.loaded_from
                                && self.original.is_some()
                                && (self.reference != Some(from) || self.path.trim() != self.loaded_path)
                            {
                                ui.label(
                                    RichText::new(format!(
                                        "The text below is {} from {}",
                                        self.loaded_path,
                                        name(from)
                                    ))
                                    .weak(),
                                );
                            }
                        });
                        ui.horizontal(|ui| {
                            let before = self.mode;
                            ui.radio_value(&mut self.mode, Mode::Change, "Apply my change").on_hover_text(
                                "Only the lines you change are carried over; each server keeps its own differences",
                            );
                            ui.radio_value(&mut self.mode, Mode::Replace, "Same content everywhere")
                                .on_hover_text("Every server gets exactly this text (created where missing)");
                            if self.mode != before {
                                self.clear_hosts();
                            }
                        });
                    });
                    if let Some(e) = &self.load_error {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    if self.original.is_some() {
                        egui::ScrollArea::vertical().id_salt("multi-edit-text").max_height(240.0).show(ui, |ui| {
                            let r = ui.add_enabled(
                                !busy,
                                egui::TextEdit::multiline(&mut self.text)
                                    .code_editor()
                                    .desired_rows(10)
                                    .desired_width(f32::INFINITY),
                            );
                            if r.changed() {
                                self.clear_hosts();
                            }
                        });
                    }
                    let changed = self.original.as_deref().is_some_and(|o| o != self.text);
                    let same_file = self.path.trim() == self.loaded_path;
                    let picked: Vec<Who> =
                        self.selected.iter().filter_map(|id| profiles.get(*id)).map(Who::of).collect();
                    targets_line(ui, &picked);
                    ui.horizontal_wrapped(|ui| {
                        let can_preview = !busy
                            && same_file
                            && !self.selected.is_empty()
                            && self.original.is_some()
                            && (changed || self.mode == Mode::Replace);
                        let ready = self.hosts.iter().filter(|h| matches!(h.check, Check::Ready { .. })).count();
                        let any_saved = self.hosts.iter().any(|h| h.saved.is_some());
                        let can_save = !busy && ready > 0 && !any_saved;
                        let label = format!("Preview on {}", count(self.selected.len(), "server"));
                        let b = if can_save { egui::Button::new(label) } else { crate::look::primary(ui, label) };
                        let b = ui
                            .add_enabled(can_preview, b)
                            .on_hover_text("Read each server's copy and work out the change, without writing");
                        let b = if !same_file && self.original.is_some() {
                            b.on_disabled_hover_text("The path has changed: load the file first")
                        } else if self.original.is_some() && !changed && self.mode == Mode::Change {
                            b.on_disabled_hover_text("Change the text first")
                        } else {
                            b
                        };
                        if b.clicked() {
                            preview = true;
                        }
                        let label = format!("Save to {}", count(ready, "server"));
                        if can_save && ui.add(crate::look::primary(ui, label)).clicked() {
                            if self.to_save().any(|h| h.who.is_production()) {
                                self.confirm = true;
                            } else {
                                save = true;
                            }
                        }
                        if self.saving
                            && ui
                                .button("Stop after this server")
                                .on_hover_text("The servers not reached yet are left as they are")
                                .clicked()
                        {
                            self.stop.store(true, Ordering::Relaxed);
                        }
                        ui.checkbox(&mut self.keep_going, "Keep going past failures")
                            .on_hover_text("Otherwise saving stops at the first server that fails");
                        if busy {
                            ui.spinner();
                            ui.ctx().request_repaint_after(Duration::from_millis(250));
                        }
                    });
                    ui.separator();
                    self.results_ui(ui);
                });
            });
        if self.hosts.is_empty() && crate::dlg::closes(ctx, &shown) {
            open = false;
        }
        // Closing would cut the connections it is saving over.
        if self.saving {
            open = true;
        }
        if self.confirm {
            self.confirm_ui(ctx, rules, &mut save);
        }
        if !open {
            self.clear_hosts();
        }
        self.open = open;
        if load {
            self.load(profiles, shared);
        } else if preview {
            self.preview(profiles, shared);
        } else if save {
            self.save(profiles, shared, rules);
        }
    }

    /// The servers a save would change.
    fn to_save(&self) -> impl Iterator<Item = &Host> {
        self.hosts.iter().filter(|h| matches!(h.check, Check::Ready { .. }))
    }

    fn confirm_ui(&mut self, ctx: &egui::Context, rules: &[ValidationRule], save: &mut bool) {
        let mut servers: Vec<Who> = self.to_save().map(|h| h.who.clone()).collect();
        servers.sort_by_key(|w| (!w.is_production(), malasdoh_core::names::name_key(&w.name)));
        let loose = self.to_save().filter(|h| matches!(&h.check, Check::Ready { prep, .. } if prep.loose)).count();
        if servers.is_empty() || self.saving {
            self.confirm = false;
            return;
        }
        crate::dlg::modal(ctx, "multi-edit-confirm".into(), |ui| {
            let production = servers.iter().filter(|w| w.is_production()).count();
            let all = count(servers.len(), "server");
            ui.heading(if production == servers.len() {
                format!("Save to {}?", count(production, "production server"))
            } else {
                format!("Save to {all}, {production} of them production?")
            });
            if self.as_root {
                ui.label(RichText::new("As root:").weak());
            }
            ui.monospace(&self.loaded_path);
            ui.separator();
            crate::multirun::server_list(ui, &servers);
            let out: Vec<String> =
                self.hosts.iter().filter(|h| matches!(h.check, Check::Failed(_))).map(|h| h.who.name.clone()).collect();
            if !out.is_empty() {
                let text = format!("Left out, for the reason in the list: {}.", crate::dlg::some_of(&out, 5));
                ui.colored_label(ui.visuals().warn_fg_color, text);
            }
            if loose > 0 {
                let text = format!(
                    "On {} the change was placed by its lines alone. Look at the difference there first.",
                    count(loose, "server")
                );
                ui.colored_label(ui.visuals().warn_fg_color, text);
            }
            let check = match find_rule(rules, self.loaded_path.trim()) {
                Some(r) => format!(" It is checked with {} on each.", r.name),
                None => String::new(),
            };
            let order = match (servers.len(), self.keep_going) {
                (1, _) => "",
                (_, true) => " One server after another, going on past one that fails.",
                (_, false) => " One server after another, stopping at the first that fails.",
            };
            ui.label(RichText::new(format!("The file as it was is backed up.{check}{order}")).weak());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                // Not with Enter.
                if ui.add(crate::look::danger(ui, format!("Save to {all}"))).clicked() {
                    self.confirm = false;
                    *save = true;
                }
                if ui.button("Cancel").clicked() || crate::dlg::escape(ui) {
                    self.confirm = false;
                }
            });
        });
    }

    /// Another file was asked for: what about the changes to this one?
    fn next_ui(&mut self, ui: &mut egui::Ui) {
        let Some((path, from, sudo)) = self.next.clone() else { return };
        let saving = self.saving;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{} has changes that are not on every server. Open {path} instead?", self.loaded_path),
            );
            if ui.button("Keep editing this one").clicked() {
                self.next = None;
            }
            let b = crate::look::danger(ui, "Discard the changes and open it");
            if ui.add_enabled(!saving, b).clicked() {
                self.next = None;
                self.switch_to(path, from, sudo);
            }
        });
    }

    fn results_ui(&mut self, ui: &mut egui::Ui) {
        if self.hosts.is_empty() {
            let hint = if self.original.is_none() {
                "Pick the servers and the file, then load it from one of them to edit."
            } else {
                "Edit the text, then preview to see what it does on each server. Nothing is written until you save."
            };
            ui.label(RichText::new(hint).weak());
            return;
        }
        let ok = crate::look::sem(ui.ctx()).good;
        let err = ui.visuals().error_fg_color;
        let weak = ui.visuals().weak_text_color();
        let warn = ui.visuals().warn_fg_color;
        let count = |f: fn(&Check) -> bool| self.hosts.iter().filter(|h| f(&h.check)).count();
        let saved_ok = self.hosts.iter().filter(|h| matches!(h.saved, Some(Ok(_)))).count();
        let unknown = self.hosts.iter().filter(|h| matches!(&h.saved, Some(Err(e)) if e.unknown)).count();
        let refused = self.hosts.iter().filter(|h| matches!(h.saved, Some(Err(_)))).count() - unknown;
        let saved_bad = refused + unknown;
        let started = self.saving || saved_ok + saved_bad > 0;
        let ready = count(|c| matches!(c, Check::Ready { .. }));
        let parts = [
            (saved_ok, "✔", "saved"),
            (unknown, "⚠", "unknown"),
            (refused, "✖", "not saved"),
            (ready - (saved_ok + saved_bad).min(ready), "", if started { "not tried" } else { "to change" }),
            (count(|c| matches!(c, Check::Already(_))), "", "already like this"),
            (count(|c| matches!(c, Check::Failed(_))), "✖", "left out"),
            (count(|c| matches!(c, Check::Waiting)), "", "being read"),
        ];
        let text: Vec<String> = parts
            .iter()
            .filter(|p| p.0 > 0)
            .map(|(n, mark, what)| format!("{mark} {n} {what}").trim().into())
            .collect();
        ui.label(text.join(" · "));
        let mut toggle = None;
        egui::ScrollArea::vertical().id_salt("multi-edit-results").auto_shrink([false, false]).show(ui, |ui| {
            for (i, h) in self.hosts.iter().enumerate() {
                ui.horizontal(|ui| {
                    // Once saved or refused, that is what there is to say.
                    let settled = h.saved.is_some();
                    let (text, color) = match &h.check {
                        Check::Ready { added, removed, prep } if settled && prep.session.is_some() => {
                            (format!("+{added} -{removed}"), weak)
                        }
                        Check::Ready { .. } if settled => (String::new(), weak),
                        Check::Waiting => ("reading…".to_string(), weak),
                        Check::Ready { prep, .. } if prep.session.is_none() => ("new file".to_string(), ok),
                        Check::Ready { added, removed, prep } if prep.loose => {
                            (format!("ready  +{added} -{removed}  (placed by the changed lines; check the diff)"), warn)
                        }
                        Check::Ready { added, removed, .. } => (format!("ready  +{added} -{removed}"), ok),
                        Check::Already(_) => ("already like this".to_string(), weak),
                        Check::Failed(m) => (m.clone(), err),
                    };
                    if matches!(h.check, Check::Ready { .. })
                        && ui.small_button(if self.expanded == Some(i) { "Hide" } else { "Show" }).clicked()
                    {
                        toggle = Some(i);
                    }
                    if let Some(e) = &h.who.env {
                        identity::small_badge(ui, e);
                    }
                    ui.strong(&h.who.name).on_hover_text(&h.who.address);
                    ui.colored_label(color, text);
                    match &h.saved {
                        Some(Ok(m)) => m.label(ui),
                        Some(Err(m)) if m.unknown => {
                            ui.colored_label(warn, format!("⚠ Unknown: {}", m.text));
                        }
                        Some(Err(m)) => {
                            ui.colored_label(err, format!("✖ {}", m.text));
                        }
                        None if started && matches!(h.check, Check::Ready { .. }) => {
                            let text = if self.saving { "waiting" } else { "not tried: unchanged" };
                            ui.label(RichText::new(text).weak());
                        }
                        None => {}
                    }
                });
                if self.expanded == Some(i)
                    && let Check::Ready { prep, .. } = &h.check
                {
                    let d = diff::diff(&prep.old_text, &prep.new_text, 3);
                    crate::diffview::show(
                        ui,
                        &d,
                        egui::Id::new(("multi-edit-diff", i)),
                        400.0,
                        match h.saved {
                            Some(Ok(_)) => ["Before", "Saved"],
                            _ => ["On the server when previewed", "After the change"],
                        },
                    );
                }
            }
        });
        if let Some(i) = toggle {
            self.expanded = if self.expanded == Some(i) { None } else { Some(i) };
        }
        if started && !self.saving && saved_ok + saved_bad < ready {
            let why = if saved_bad > 0 { "at the first server that could not be saved" } else { "as asked" };
            ui.colored_label(
                warn,
                format!(
                    "Stopped {why}. The servers marked saved are changed (each has a backup, and is in the change \
                     history); {}. Preview again to go on with the rest.",
                    if unknown > 0 {
                        "the one marked unknown may be: look at the file there first; the others are not"
                    } else {
                        "the others are not"
                    }
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_may_have_been_written_is_not_called_unsaved() {
        use malasdoh_core::edit::Stage;
        let unknown = |e: SaveError| NotSaved::of(&anyhow::Error::from(e)).unknown;
        assert!(unknown(SaveError::Unconfirmed { stage: Stage::Writing, error: "cut off".into(), backup: None }));
        assert!(unknown(SaveError::VerifyFailed { backup: None }));
        assert!(unknown(SaveError::RollbackFailed { rule: "nginx".into(), error: "x".into(), backup: None }));
        assert!(!unknown(SaveError::Conflict { current: Vec::new() }) && !unknown(SaveError::Deleted));
        assert!(!NotSaved::of(&anyhow::anyhow!("no route")).unknown);
    }

    #[test]
    fn a_preview_does_not_outlive_the_choice_of_servers() {
        let host = |name: &str| Host {
            id: ProfileId::new(),
            who: Who { name: name.into(), address: name.into(), env: None },
            check: Check::Waiting,
            saved: None,
        };
        let mut m = MultiEdit { hosts: vec![host("web-1"), host("web-3")], loading: true, ..Default::default() };
        m.picked_others();
        assert!(m.hosts.is_empty() && !m.busy());
        // What a save did stays on screen.
        m.hosts = vec![host("web-1")];
        m.hosts[0].saved = Some(Ok(SaveNote::created()));
        m.picked_others();
        assert_eq!(m.hosts.len(), 1);
    }

    #[test]
    fn carries_only_the_changed_lines() {
        let original = "user www;\nworker_processes 4;\npid /run/nginx.pid;\nevents {}\nhttp {\n  sendfile on;\n  server_name a.example;\n}\n";
        let edited = original.replace("worker_processes 4;", "worker_processes 8;");
        // Another server with its own name further down: kept.
        let other = original.replace("a.example", "b.example");
        let (got, loose) = carry_change(original, &edited, &other, "/etc/nginx/nginx.conf").unwrap();
        assert_eq!(got.unwrap(), other.replace("worker_processes 4;", "worker_processes 8;"));
        assert!(!loose);
        // Already changed: nothing to do.
        assert_eq!(carry_change(original, &edited, &edited, "/x").unwrap().0, None);
        // Differs right at the change: refused.
        let odd = original.replace("worker_processes 4;", "worker_processes auto;");
        assert!(carry_change(original, &edited, &odd, "/x").is_err());
    }

    #[test]
    fn differences_next_to_the_change_fall_back_to_unique_lines() {
        let original = "a\nworkers 4\ntimeout 30\nlog info\ncache on\n";
        let edited = original.replace("timeout 30", "timeout 60");
        // "cache off" is within the three lines of context.
        let other = original.replace("cache on", "cache off");
        let (got, loose) = carry_change(original, &edited, &other, "/x").unwrap();
        assert_eq!(got.unwrap(), other.replace("timeout 30", "timeout 60"));
        assert!(loose);
        // Both neighbours differ too: placed by the changed line alone...
        let both = original.replace("workers 4", "workers 8").replace("log info", "log debug");
        assert_eq!(carry_change(original, &edited, &both, "/x").unwrap().0.unwrap(), both.replace("30", "60"));
        // ...but only when it occurs once: not guessed.
        let twice = format!("{both}timeout 30\n");
        assert!(carry_change(original, &edited, &twice, "/x").is_err());
    }
}
