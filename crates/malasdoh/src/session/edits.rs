//! Files open in the editor: loading, saving, drafts, backups, patches and
//! the external editor.

use super::*;

impl Session {
    pub(super) fn open_file(&mut self, path: String, sudo: bool, shared: &Shared, settings: &Settings) {
        self.open_file_as(path, sudo, Encoding::Utf8, shared, settings);
    }

    pub(super) fn open_file_as(
        &mut self,
        path: String,
        sudo: bool,
        enc: Encoding,
        shared: &Shared,
        settings: &Settings,
    ) {
        if let Some(ed) = self.editors.iter().find(|e| e.session.path == path && e.access.is_sudo() == sudo) {
            self.active = Some(Pane::Editor(ed.id));
            return;
        }
        // With edits left from last time, the file opens with them: a new
        // draft would take the place of the old one.
        if let Some(i) = self.found_drafts.iter().position(|d| d.session.path == path && d.sudo == sudo) {
            let d = self.found_drafts.remove(i);
            return self.restore_draft(d, shared, settings);
        }
        if sudo && self.sudo.is_none() {
            self.ensure_sudo(AfterSudo::Open(path, enc), shared);
            return;
        }
        let access = if sudo { self.sudo.clone().unwrap() } else { Access::Sftp };
        let Some(io) = self.io(access.clone()) else { return };
        if !self.opening.insert((path.clone(), sudo)) {
            return;
        }
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = io.open_as(&path, enc).await.map(|s| (s, access));
            events.session(id, SessionMsg::Opened { path, sudo, result, reload: None, restore: None });
        });
    }

    /// Open `path` with a backup's contents in the editor, ready to review and save.
    pub fn restore_backup(&mut self, path: String, backup: PathBuf, shared: &Shared) {
        if self.found_drafts.iter().any(|d| d.session.path == path) {
            let name = sftp::file_name(&path);
            let msg = format!("There are unsaved edits of {name} from last time. Restore or discard those first.");
            return self.notify(msg, true);
        }
        let bytes = match std::fs::read(&backup) {
            Ok(b) => b,
            Err(e) => return self.notify(format!("Cannot read {}: {e}", backup.display()), true),
        };
        // As root when the file is open as root, or while browsing as root.
        let open = self.editors.iter().find(|e| e.session.path == path).map(|e| e.access.clone());
        let sudo = open.map_or(self.browser.root, |a| a.is_sudo());
        let enc =
            self.editors.iter().find(|e| e.session.path == path).map_or(Encoding::Utf8, |e| e.session.format.encoding);
        let then = AfterSudo::RestoreBackup { path: path.clone(), backup: backup.clone() };
        let Some(access) = self.access_for(sudo, then, shared) else { return };
        let Some(io) = self.io(access.clone()) else { return self.notify("Not connected", true) };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let mut enc = enc;
                // The file itself says how the backup is to be read.
                let session = match io.open_as(&path, enc).await {
                    Err(e) if enc == Encoding::Utf8 && e.is::<NotText>() => {
                        enc = Encoding::Windows1252;
                        io.open_as(&path, enc).await?
                    }
                    r => r?,
                };
                let text = session.decode(&bytes).map_err(|e| anyhow::anyhow!("{}: {e}", backup.display()))?.0;
                anyhow::Ok((session, text))
            }
            .await;
            let (result, restore) = match result {
                Ok((s, text)) => (Ok((s, access)), text),
                Err(e) => (Err(e), String::new()),
            };
            events.session(id, SessionMsg::Opened { path, sudo, result, reload: None, restore: Some(restore) });
        });
    }

    pub(super) fn reload_editor(&mut self, editor: u64, enc: Option<Encoding>, shared: &Shared) {
        let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
        let enc = enc.unwrap_or(ed.session.format.encoding);
        let (path, sudo) = (ed.session.path.clone(), ed.access.is_sudo());
        let Some(access) = self.access_for(sudo, AfterSudo::Reload(editor, enc), shared) else { return };
        let Some(io) = self.io(access.clone()) else { return self.editor_offline(editor) };
        self.editor_busy(editor, "Loading again…");
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = io.open_as(&path, enc).await.map(|s| (s, access));
            events.session(id, SessionMsg::Opened { path, sudo, result, reload: Some(editor), restore: None });
        });
    }

    pub(super) fn editor_busy(&mut self, editor: u64, what: &str) {
        if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
            ed.state = EditorState::Busy(what.into());
        }
    }

    /// Something needed the server, and it is not connected.
    pub(super) fn editor_offline(&mut self, editor: u64) {
        if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
            ed.state = EditorState::Ready;
            ed.message = Some(("Not connected. Reconnect, then try again. Your edits are kept here.".into(), true));
        }
    }

    /// Find out which version an unconfirmed save left on the server.
    pub(super) fn look_again(&mut self, editor: u64, shared: &Shared) {
        let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
        let mut session = ed.session.clone();
        let text = ed.trouble.as_ref().map_or_else(|| ed.text.clone(), |t| t.text.clone());
        let sudo = ed.access.is_sudo();
        let Some(access) = self.access_for(sudo, AfterSudo::LookAgain(editor), shared) else { return };
        let Some(io) = self.io(access) else { return self.editor_offline(editor) };
        self.editor_busy(editor, "Looking at the server…");
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let found = io.settle(&mut session, &text).await;
            let result = found.map(|f| (session, f)).map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::Settled { editor, result });
        });
    }

    /// Put the version from before a failed save back.
    pub(super) fn put_back(&mut self, editor: u64, shared: &Shared) {
        let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
        let Some(backup) = ed.trouble.as_ref().and_then(|t| t.backup.clone()) else { return };
        let mut session = ed.session.clone();
        let sudo = ed.access.is_sudo();
        let Some(access) = self.access_for(sudo, AfterSudo::PutBack(editor), shared) else { return };
        let Some(io) = self.io(access) else { return self.editor_offline(editor) };
        self.editor_busy(editor, "Putting the original back…");
        let root = self.profile.backup_dir(&shared.paths.backups_dir());
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let original = std::fs::read(&backup).map_err(|e| anyhow::anyhow!("{}: {e}", backup.display()))?;
                io.put_back(&mut session, &original, &root).await
            }
            .await;
            let result = result.map(|kept| (session, kept)).map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::PutBack { editor, result });
        });
    }

    /// A journal entry naming this connection and `path`, to be filled in.
    pub(crate) fn journal_entry(profile: &Profile, path: &str, sudo: bool) -> journal::Entry {
        journal::Entry {
            time: 0,
            connection: profile.display_name(),
            user: profile.user.clone(),
            host: profile.host.clone(),
            port: profile.port,
            path: path.to_string(),
            outcome: journal::Outcome::Saved,
            sudo,
            added: 0,
            removed: 0,
            check: None,
            local_backup: None,
            remote_backup: None,
            patch: String::new(),
            truncated: false,
        }
    }

    pub(super) fn save_editor(&mut self, editor: u64, over: Over, check: bool, shared: &Shared, _settings: &Settings) {
        let backup_root = self.profile.backup_dir(&shared.paths.backups_dir());
        let remote_backup = self.profile.remote_backup;
        let Some(sudo) = self.editors.iter().find(|e| e.id == editor).map(|e| e.access.is_sudo()) else { return };
        if self.conn.is_none() || self.fs.is_none() {
            return self.editor_offline(editor);
        }
        // The password is forgotten on disconnecting: asked again here.
        let Some(access) = self.access_for(sudo, AfterSudo::Save { editor, over: over.clone(), check }, shared) else {
            return self.editor_busy(editor, "Checking sudo…");
        };
        let Some(io) = self.io(access.clone()) else { return self.editor_offline(editor) };
        let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) else { return };
        ed.access = access;
        ed.state = EditorState::Busy(format!("Saving to {}…", self.profile.display_name()));
        let mut session = ed.session.clone();
        let text = ed.text.clone();
        let validation = if check && ed.check_enabled { ed.check.clone() } else { None };
        let opts = SaveOptions { local_backup_dir: Some(backup_root), remote_backup, over, validation };
        let (events, id) = (shared.events.clone(), self.id);
        let journal = Journal::new(shared.paths.journal_file());
        let entry = Self::journal_entry(&self.profile, &session.path, ed.access.is_sudo());
        ed.saving = true;
        // On disk that a save is under way, should MalasDoh not see its end.
        self.autosave_drafts(shared);
        shared.rt.spawn(async move {
            let saved = io.save(&mut session, &text, &opts).await;
            // Record what happened to the server's file, then report.
            if let Some(r) = journal::entry_for(entry, &saved, &session.base_text, &text)
                && let Err(e) = journal.append(&r)
            {
                tracing::warn!("could not write the change journal: {e:#}");
                let msg = format!(
                    "The change history could not be written ({e:#}); the save itself is reported in the editor."
                );
                events.session(id, SessionMsg::OpDone { result: Err(msg) });
            }
            let result = match saved {
                Ok(report) => Ok((session, report)),
                Err(e) => Err(match e.downcast_ref::<SaveError>() {
                    Some(SaveError::Conflict { current }) => SaveFailure::Conflict(current.clone()),
                    Some(SaveError::ValidationFailed { rule, output, rolled_back }) => SaveFailure::Check {
                        rule: rule.clone(),
                        output: output.clone(),
                        rolled_back: *rolled_back,
                        session: Box::new(session.clone()),
                    },
                    Some(SaveError::Deleted) => SaveFailure::Deleted,
                    Some(SaveError::RollbackFailed { rule, error, backup }) => SaveFailure::Trouble(Trouble {
                        kind: TroubleKind::RollbackFailed { rule: rule.clone() },
                        error: error.clone(),
                        backup: backup.clone(),
                        text: text.clone(),
                    }),
                    Some(SaveError::VerifyFailed { backup }) => SaveFailure::Trouble(Trouble {
                        kind: TroubleKind::VerifyFailed,
                        error: String::new(),
                        backup: backup.clone(),
                        text: text.clone(),
                    }),
                    Some(SaveError::Unconfirmed { stage, error, backup }) => SaveFailure::Trouble(Trouble {
                        kind: TroubleKind::Unconfirmed(*stage),
                        error: error.clone(),
                        backup: backup.clone(),
                        text: text.clone(),
                    }),
                    None => {
                        let msg = format!("{e:#}");
                        if msg.to_lowercase().contains("permission denied") {
                            SaveFailure::PermissionDenied(msg)
                        } else {
                            SaveFailure::Other(msg)
                        }
                    }
                }),
            };
            events.session(id, SessionMsg::Saved { editor, result });
        });
    }

    pub fn editor_action(&mut self, editor: u64, action: EditorAction, shared: &Shared, settings: &Settings) {
        match action {
            EditorAction::Save { over, check } => self.save_editor(editor, over, check, shared, settings),
            EditorAction::Reload => self.reload_editor(editor, None, shared),
            EditorAction::ReadAs(e) => self.reload_editor(editor, Some(e), shared),
            EditorAction::TypeInTerminal(cmd) => self.type_in_terminal(&cmd, shared, settings),
            EditorAction::LookAgain => self.look_again(editor, shared),
            EditorAction::PutBack => self.put_back(editor, shared),
            EditorAction::Reveal | EditorAction::Backups | EditorAction::History | EditorAction::Compare => {
                let Some(ed) = self.editors.iter().find(|e| e.id == editor) else { return };
                let path = ed.session.path.clone();
                match action {
                    EditorAction::Reveal => {
                        self.compact_view = CompactView::Files;
                        self.reveal(&path, shared);
                    }
                    EditorAction::Backups => self.browser_action(browser::Action::ShowBackups(path), shared, settings),
                    EditorAction::History => self.browser_action(browser::Action::History(path), shared, settings),
                    _ => self.browser_action(browser::Action::Compare(vec![path]), shared, settings),
                }
            }
            EditorAction::RetryWithSudo => {
                if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
                    ed.state = EditorState::Busy("Checking sudo…".into());
                }
                match self.sudo.clone() {
                    Some(access) => {
                        if let Some(ed) = self.editors.iter_mut().find(|e| e.id == editor) {
                            ed.access = access;
                        }
                        self.save_editor(editor, Over::Nothing, true, shared, settings);
                    }
                    None => self.ensure_sudo(AfterSudo::Save { editor, over: Over::Nothing, check: true }, shared),
                }
            }
        }
    }

    /// Files open in an external editor that were saved there. `shown`: this
    /// server's tab is in front. Returns what to say when it is not.
    pub fn poll_external(&mut self, shown: bool, shared: &Shared, settings: &Settings) -> Option<String> {
        if self.last_external_check.elapsed().as_millis() < 500 || self.externals.is_empty() {
            return None;
        }
        self.last_external_check = Instant::now();
        let mut changed = Vec::new();
        for x in &mut self.externals {
            let now = stamp_of(&x.local);
            let settled = std::mem::replace(&mut x.seen, now) == now;
            if now.is_some() && settled && now != x.taken {
                x.taken = now;
                changed.push((x.local.clone(), x.session.clone(), x.access.clone(), x.moved));
            }
        }
        let mut say = None;
        for (local, session, access, moved) in changed {
            let path = session.path.clone();
            let text = match std::fs::read(&local).map_err(anyhow::Error::from).and_then(|b| Ok(session.decode(&b)?.0))
            {
                Ok(t) => t,
                Err(e) => {
                    self.notify(format!("{path}, as saved in the external editor, was not taken: {e:#}"), true);
                    continue;
                }
            };
            let id = match self.editors.iter().position(|e| e.external.as_ref() == Some(&local)) {
                Some(i) => self.editors[i].id,
                None if !session.is_modified(&text) => continue,
                None => {
                    let id = self.next();
                    let check = find_rule(&settings.validation_rules, &path).cloned();
                    let mut ed = Editor::new(id, session, access, check);
                    ed.external = Some(local.clone());
                    ed.moved = moved;
                    self.editors.push(ed);
                    id
                }
            };
            let ed = self.editors.iter_mut().find(|e| e.id == id).unwrap();
            if ed.text == text {
                continue;
            }
            // Typed here since the last version from there: that is kept (the
            // editor offers it back), and nothing is saved without a look.
            let typed_here = ed.is_modified() && ed.external_text.as_ref() != Some(&ed.text);
            let busy = matches!(ed.state, EditorState::Busy(_));
            ed.external_text = Some(text.clone());
            ed.replace_text(text);
            ed.message = Some(if typed_here {
                ("Replaced by what was saved in the external editor.".into(), true)
            } else {
                ("Changed in the external editor.".into(), false)
            });
            if shown {
                self.active = Some(Pane::Editor(id));
            } else {
                say = Some(format!("{path} was changed in the external editor: its tab has the changes."));
            }
            // With review on this shows the diff first, as for any save.
            if !busy && !typed_here && ed.request_save(settings.review_before_save).is_some() {
                self.save_editor(id, Over::Nothing, true, shared, settings);
            }
        }
        say
    }

    /// Read every file the patch touches and try it in memory.
    pub(super) fn patch_check(&mut self, text: String, base: String, strip: usize, sudo: bool, shared: &Shared) {
        use crate::patch_ui::{FileCheck, Status, remote_path};
        use malasdoh_core::patch::{self, Applied};
        let then = AfterSudo::PatchCheck { text: text.clone(), base: base.clone(), strip };
        let Some(access) = self.access_for(sudo, then, shared) else { return };
        let Some(io) = self.io(access) else {
            self.patch.busy = false;
            return self.notify("Not connected", true);
        };
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let result = async {
                let files = patch::parse(&text)?;
                let mut out = Vec::new();
                for fp in files {
                    let remote = remote_path(&base, fp.path(), strip);
                    let status = if fp.is_deletion() {
                        Status::Skipped("deletes the file; not done here (delete it in the browser)".into())
                    } else {
                        match io.read_bytes(&remote).await {
                            Err(e) => Status::Failed(format!("{e:#}")),
                            Ok(None) if fp.is_new_file() => match patch::apply("", &fp) {
                                Ok(Applied::Changed(t)) => Status::New { text: t },
                                Ok(Applied::AlreadyApplied) => Status::Already,
                                Err(e) => Status::Failed(e.to_string()),
                            },
                            Ok(None) => Status::Failed("does not exist".into()),
                            // A new file that is already there with the same text: done.
                            Ok(Some(have)) if fp.is_new_file() => match patch::apply("", &fp) {
                                Ok(Applied::Changed(t)) if text::decode(&have).is_ok_and(|(h, _)| h == t) => {
                                    Status::Already
                                }
                                _ => Status::Failed("should be new, but already exists".into()),
                            },
                            Ok(Some(_)) => match io.open(&remote).await {
                                Err(e) => Status::Failed(format!("{e:#}")),
                                Ok(session) => match patch::apply(&session.base_text, &fp) {
                                    Ok(Applied::Changed(new_text)) => {
                                        let (added, removed) = fp.counts();
                                        Status::Ready { session: Box::new(session), new_text, added, removed }
                                    }
                                    Ok(Applied::AlreadyApplied) => Status::Already,
                                    Err(e) => Status::Failed(e.to_string()),
                                },
                            },
                        }
                    };
                    out.push(FileCheck { patch_path: fp.path().to_string(), remote, status });
                }
                anyhow::Ok(out)
            }
            .await
            .map_err(|e| format!("{e:#}"));
            events.session(id, SessionMsg::PatchChecked(result));
        });
    }

    /// Save the checked files one by one, stopping at the first failure.
    pub(super) fn patch_apply(&mut self, shared: &Shared, settings: &Settings) {
        use crate::patch_ui::Status;
        let Some(Ok(files)) = &self.patch.checked else { return };
        let sudo = self.patch.sudo;
        let jobs: Vec<(String, Option<EditSession>, String)> = files
            .iter()
            .filter_map(|f| match &f.status {
                Status::Ready { session, new_text, .. } => {
                    Some((f.remote.clone(), Some((**session).clone()), new_text.clone()))
                }
                Status::New { text } => Some((f.remote.clone(), None, text.clone())),
                _ => None,
            })
            .collect();
        let Some(access) = self.access_for(sudo, AfterSudo::PatchApply, shared) else { return };
        let Some(io) = self.io(access) else {
            self.patch.busy = false;
            return self.notify("Not connected", true);
        };
        let rules = settings.validation_rules.clone();
        let backup_root = self.profile.backup_dir(&shared.paths.backups_dir());
        let remote_backup = self.profile.remote_backup;
        let journal = Journal::new(shared.paths.journal_file());
        let entries: Vec<journal::Entry> =
            jobs.iter().map(|(p, _, _)| Self::journal_entry(&self.profile, p, sudo)).collect();
        let (events, id) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let mut results = Vec::new();
            for ((path, session, text), entry) in jobs.into_iter().zip(entries) {
                let server = entry.connection.clone();
                let outcome = match session {
                    Some(mut session) => {
                        let opts = SaveOptions {
                            local_backup_dir: Some(backup_root.clone()),
                            remote_backup,
                            over: Over::Nothing,
                            validation: find_rule(&rules, &path).cloned(),
                        };
                        let saved = io.save(&mut session, &text, &opts).await;
                        if let Some(r) = journal::entry_for(entry, &saved, &session.base_text, &text) {
                            let _ = journal.append(&r);
                        }
                        saved.map(|rep| SaveNote::new(rep, &server))
                    }
                    None => {
                        let bytes = text.as_bytes();
                        let made = io.create_checked(&path, bytes, 0o644).await;
                        if made.is_ok() {
                            let e = journal::Entry { time: journal::now(), ..entry }.with_change("", &text);
                            let _ = journal.append(&e);
                        }
                        made.map(|_| SaveNote::created())
                    }
                };
                let failed = outcome.is_err();
                results.push((path, outcome.map_err(|e| format!("{e:#}"))));
                if failed {
                    break;
                }
            }
            events.session(id, SessionMsg::PatchApplied(results));
        });
    }

    /// Write a draft of every modified file whose text changed since the
    /// last one, and remove drafts of files that are no longer modified.
    pub fn autosave_drafts(&mut self, shared: &Shared) {
        use std::hash::{Hash, Hasher};
        let profile = self.profile.id;
        for ed in &mut self.editors {
            if ed.is_modified() {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                let saving = ed.outcome_unknown();
                (&ed.text, saving).hash(&mut h);
                let h = h.finish();
                if ed.draft_saved != Some(h) {
                    let d = Draft {
                        profile,
                        sudo: ed.access.is_sudo(),
                        session: ed.session.clone(),
                        text: ed.text.clone(),
                        saved: journal::now(),
                        saving,
                    };
                    match shared.drafts.save(&d) {
                        Ok(()) => ed.draft_saved = Some(h),
                        Err(e) => tracing::warn!("{e:#}"),
                    }
                }
            } else if ed.draft_saved.take().is_some() {
                shared.drafts.remove(profile, &ed.session.path, ed.access.is_sudo());
            }
        }
    }

    /// Throw away the unsaved edits of every open file (closing on purpose).
    pub fn discard_drafts(&mut self, shared: &Shared) {
        for ed in &mut self.editors {
            if ed.draft_saved.take().is_some() || ed.is_modified() {
                shared.drafts.remove(self.profile.id, &ed.session.path, ed.access.is_sudo());
            }
        }
    }

    /// Reopen a draft: the editor gets the version it was based on, so a
    /// save notices if the server's copy changed and offers the merge.
    pub fn restore_draft(&mut self, d: Draft, shared: &Shared, settings: &Settings) {
        let access = if d.sudo {
            match &self.sudo {
                Some(a) => a.clone(),
                None => return self.ensure_sudo(AfterSudo::Restore(Box::new(d)), shared),
            }
        } else {
            Access::Sftp
        };
        let id = self.next();
        let check = find_rule(&settings.validation_rules, &d.session.path).cloned();
        let mut ed = Editor::new(id, d.session, access, check);
        ed.text = d.text;
        let when = journal::format_time(d.saved);
        if d.saving {
            let root = self.profile.backup_dir(&shared.paths.backups_dir());
            ed.trouble = Some(Trouble {
                kind: TroubleKind::Unconfirmed(Stage::Writing),
                error: format!("MalasDoh closed while this was being saved, {when}"),
                backup: edit::list_local_backups(&root, &ed.session.path).into_iter().next(),
                text: ed.text.clone(),
            });
        } else {
            ed.message = Some((
                format!("With your unsaved edits from {when}. File ⏷ Reload from the server… drops them."),
                false,
            ));
        }
        // In place of the file as it was reopened, unless that was edited too.
        self.editors.retain(|e| {
            e.is_modified() || e.session.path != ed.session.path || e.access.is_sudo() != ed.access.is_sudo()
        });
        self.editors.push(ed);
        self.active = Some(Pane::Editor(id));
        if d.saving {
            self.look_again(id, shared);
        }
    }

    /// Close a file, asking first if it has unsaved changes.
    pub fn close_file(&mut self, id: u64) {
        if self.editors.iter().any(|e| e.id == id && e.is_modified()) {
            self.active = Some(Pane::Editor(id));
            self.close_ask = Some(id);
        } else {
            self.close_editor(id);
        }
    }

    pub(super) fn close_editor(&mut self, id: u64) {
        self.leave(Pane::Editor(id));
        self.editors.retain(|e| e.id != id);
    }

    /// A file did not open, and there is another way.
    pub(super) fn not_opened_ui(&mut self, ctx: &egui::Context, shared: &Shared, settings: &Settings) {
        let Some(n) = &self.not_opened else { return };
        let name = sftp::file_name(&n.path);
        let mut again = None;
        let mut close = false;
        let r = crate::dlg::modal(ctx, egui::Id::new(("not-opened", self.id)), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 420.0));
            match &n.why {
                OpenWhy::Denied => {
                    ui.heading(format!("{name} is not readable by {}", self.profile.user));
                    ui.label("It can be opened as root, through sudo. Saving it is then done as root too.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(crate::look::primary(ui, "Open as root")).clicked() {
                            again = Some((true, Encoding::Utf8));
                        }
                        close |= ui.button("Cancel").clicked();
                    });
                }
                OpenWhy::Encoding(e) => {
                    ui.heading(format!("What is {name} written in?"));
                    ui.label("It is not Unicode text, and nothing in it says what it is. Pick one; if the characters look wrong, pick another in the line above the text. Nothing is changed by looking.")
                        .on_hover_text(e);
                    ui.add_space(6.0);
                    if let Some(e) = crate::editor::pick_encoding(ui, None) {
                        again = Some((n.sudo, e));
                    }
                    ui.add_space(8.0);
                    close |= ui.button("Cancel").clicked();
                }
            }
            close |= crate::dlg::escape(ui);
        });
        if let Some((sudo, enc)) = again {
            let path = n.path.clone();
            self.not_opened = None;
            self.open_file_as(path, sudo, enc, shared, settings);
        } else if close || r.should_close() {
            self.not_opened = None;
        }
    }

    pub(super) fn drafts_ui(&mut self, ui: &mut egui::Ui, shared: &Shared, settings: &Settings) {
        // The one whose "Discard" was clicked once: there is no undo.
        let key = egui::Id::new(("draft-discard", self.id));
        let asked: Option<String> = ui.data(|d| d.get_temp(key));
        let mut ask = None;
        if self.found_drafts.is_empty() {
            return;
        }
        let mut restore = None;
        let mut discard = None;
        egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).show(ui, |ui| {
            ui.label(RichText::new("Unsaved edits from last time").strong());
            for (i, d) in self.found_drafts.iter().enumerate() {
                // The path is cut to leave room for the buttons.
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let this = format!("{}{}", d.session.path, d.sudo);
                        if asked.as_ref() == Some(&this) {
                            if ui.button("Keep").clicked() {
                                ask = Some(None);
                            }
                            if ui.add(crate::look::danger(ui, "Discard for good")).clicked() {
                                discard = Some(i);
                            }
                        } else if ui.button("Discard…").on_hover_text("Delete these edits for good").clicked() {
                            ask = Some(Some(this));
                        }
                        if ui.button("Restore").on_hover_text("Open the file with these edits, not saved yet").clicked()
                        {
                            restore = Some(i);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let root = if d.sudo { " as root" } else { "" };
                            let when = journal::format_time(d.saved);
                            let name = sftp::file_name(&d.session.path);
                            ui.add(egui::Label::new(format!("{name}{root}, {when}")).truncate())
                                .on_hover_text(&d.session.path);
                        });
                    });
                });
            }
        });
        if ask.is_some() || discard.is_some() {
            ui.data_mut(|m| match ask.flatten() {
                Some(this) => {
                    m.insert_temp(key, this);
                }
                None => m.remove::<String>(key),
            });
        }
        if let Some(i) = restore {
            let d = self.found_drafts.remove(i);
            self.restore_draft(d, shared, settings);
        } else if let Some(i) = discard {
            let d = self.found_drafts.remove(i);
            shared.drafts.remove(d.profile, &d.session.path, d.sudo);
        }
    }

    pub(super) fn backups_ui(&mut self, ctx: &egui::Context) -> Option<(String, PathBuf)> {
        let (path, list) = self.backups_view.as_ref()?;
        let who = Who::of(&self.profile);
        let mut close = false;
        let mut restore = None;
        let mut compare = None;
        crate::dlg::modal(ctx, egui::Id::new(("backups", self.id)), |ui| {
            ui.set_max_width(crate::dlg::at_most(ui, 620.0));
            ui.heading(format!("Backups of {}", sftp::file_name(path)));
            who.line(ui);
            ui.monospace(path);
            ui.label(
                RichText::new(
                    "Kept on this computer each time MalasDoh saves the file: how it was just before. Restoring one \
                     opens it in the editor; nothing is written until you save.",
                )
                .weak(),
            );
            if list.is_empty() {
                ui.label("None yet.");
            }
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                egui::Grid::new("backup-list").num_columns(4).striped(true).show(ui, |ui| {
                    for b in list {
                        let when = edit::backup_time(b);
                        let age = when.map_or_else(
                            || b.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                            crate::dlg::ago,
                        );
                        ui.label(RichText::new(age).strong()).on_hover_text(b.display().to_string());
                        ui.label(RichText::new(when.map(journal::format_time).unwrap_or_default()).weak());
                        let size = std::fs::metadata(b).map(|m| sftp::human_size(m.len())).unwrap_or_default();
                        ui.label(RichText::new(size).weak());
                        ui.horizontal(|ui| {
                            if ui.small_button("Compare").on_hover_text("With the file on the server now").clicked() {
                                compare = Some(b.clone());
                            }
                            if ui
                                .small_button("Restore…")
                                .on_hover_text("Open it in the editor and review before saving")
                                .clicked()
                            {
                                restore = Some((path.clone(), b.clone()));
                            }
                            if ui.small_button("Copy path").clicked() {
                                ui.ctx().copy_text(b.display().to_string());
                            }
                        });
                        ui.end_row();
                    }
                });
            });
            if ui.button("Close").clicked() || crate::dlg::escape(ui) {
                close = true;
            }
        });
        if let Some(b) = compare {
            let current = Side::remote(self, path);
            self.compare = Some(CompareRequest::Pair(Side::Local(b), current));
            close = true;
        }
        if close || restore.is_some() {
            self.backups_view = None;
        }
        restore
    }
}
