//! Uploads and downloads of a connection, and what they leave in the
//! change journal.

use super::*;

impl Session {
    /// Download into a local folder; files it would replace are reviewed
    /// first.
    pub fn download_to(&mut self, paths: Vec<String>, dir: PathBuf, shared: &Shared) {
        self.start_download(paths, dir, shared);
    }

    /// Queue an upload of `files` (files or folders) into `dir`. Once the
    /// files are known, those already on the server are reviewed first.
    pub(super) fn start_upload(&mut self, files: Vec<PathBuf>, dir: String, shared: &Shared) {
        let Some(fs) = self.fs.clone() else { return };
        if files.is_empty() {
            return;
        }
        let what = match files.as_slice() {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            many => format!("{} items", many.len()),
        };
        let id = self.browser.transfers.add(format!("Upload {what} to {}:{dir}", self.profile.display_name()), None);
        let opts = shared.transfer.read().unwrap().clone();
        let (events, sid) = (shared.events.clone(), self.id);
        let checker = self.conn.clone().map(|c| transfer::Checker::new(c, self.checker_sudo()));
        let place = format!("{dir} on {}", self.profile.display_name());
        shared.rt.spawn(async move {
            let planned = {
                let dir = dir.clone();
                tokio::task::spawn_blocking(move || transfer::plan_upload(&files, &dir, &opts)).await
            };
            let job = match planned {
                Ok(j) => j.map_err(|e| format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            let replaced = match &job {
                Ok(j) => malasdoh_core::replace::find(&fs, j, &dir, checker.as_ref()).await,
                Err(_) => Vec::new(),
            };
            let job = job.map(|mut j| {
                j.set_replaces(&replaced);
                j
            });
            events.session(sid, SessionMsg::JobPlanned { id, job, replaced, place });
        });
    }

    /// Queue a download of `paths` (files or folders) into `dir`.
    pub(super) fn start_download(&mut self, paths: Vec<String>, dir: PathBuf, shared: &Shared) {
        let Some(fs) = self.fs.clone() else { return };
        if paths.is_empty() {
            return;
        }
        let what = match paths.as_slice() {
            [one] => sftp::file_name(one).to_string(),
            many => format!("{} items", many.len()),
        };
        let id = self
            .browser
            .transfers
            .add(format!("Download {what} from {} to {}", self.profile.display_name(), dir.display()), None);
        let opts = shared.transfer.read().unwrap().clone();
        let (events, sid) = (shared.events.clone(), self.id);
        let checker = self.conn.clone().map(|c| transfer::Checker::new(c, self.checker_sudo()));
        let place = dir.display().to_string();
        shared.rt.spawn(async move {
            let job = transfer::plan_download(&fs, &paths, &dir, &opts).await.map_err(|e| format!("{e:#}"));
            let replaced = match &job {
                Ok(j) => malasdoh_core::replace::find(&fs, j, &dir.to_string_lossy(), checker.as_ref()).await,
                Err(_) => Vec::new(),
            };
            let job = job.map(|mut j| {
                j.set_replaces(&replaced);
                j
            });
            events.session(sid, SessionMsg::JobPlanned { id, job, replaced, place });
        });
    }

    /// The limit on files copied at once, shared by this connection's transfers.
    pub fn transfer_limit(&mut self, parallel: usize) -> Arc<tokio::sync::Semaphore> {
        let n = parallel.clamp(1, 16);
        match &self.transfer_limit {
            Some((have, sem)) if *have == n => sem.clone(),
            _ => {
                let sem = Arc::new(tokio::sync::Semaphore::new(n));
                self.transfer_limit = Some((n, sem.clone()));
                sem
            }
        }
    }

    /// Start (or continue) a queued transfer.
    pub(super) fn run_job(&mut self, id: u64, shared: &Shared) {
        let (Some(fs), Some(conn)) = (self.fs.clone(), self.conn.clone()) else {
            if let Some(t) = self.browser.transfers.get_mut(id) {
                t.state = crate::queue::State::Interrupted;
            }
            return;
        };
        let opts = shared.transfer.read().unwrap().clone();
        let limit = self.transfer_limit(opts.parallel);
        let Some((progress, mut job)) = self.browser.transfers.started(id) else { return };
        let sudo = self.checker_sudo();
        let (events, sid) = (shared.events.clone(), self.id);
        shared.rt.spawn(async move {
            let checker = transfer::Checker::new(conn, sudo);
            let ended = transfer::run(&fs, &mut job, &opts, &progress, limit, Some(&checker))
                .await
                .map_err(|e| format!("{e:#}"));
            events.session(sid, SessionMsg::JobRan { id, job, ended });
        });
    }

    /// Checksums are computed as root while browsing as root, so the files
    /// can be read.
    pub fn checker_sudo(&self) -> Option<Option<String>> {
        match (&self.sudo, self.browser.root) {
            (Some(Access::Sudo { password }), true) => Some(password.clone()),
            _ => None,
        }
    }

    pub(super) fn queue_control(&mut self, c: crate::queue::Control, shared: &Shared) {
        use crate::queue::{Control, State};
        match c {
            Control::Resume(id) => self.run_job(id, shared),
            Control::Clear => {
                let mut jobs = self.browser.transfers.clear_finished();
                jobs.retain(|j| !j.is_finished());
                let Some(fs) = self.fs.clone().filter(|_| !jobs.is_empty()) else { return };
                shared.rt.spawn(async move {
                    for mut job in jobs {
                        transfer::discard_partials(&fs, &mut job).await;
                    }
                });
            }
            Control::Dismiss(id) => self.browser.transfers.items.retain(|t| t.id != id || t.is_unfinished()),
            Control::Pause(id) => {
                if let Some(t) = self.browser.transfers.get_mut(id) {
                    t.progress.pause.store(true, Ordering::Relaxed);
                    t.progress.cancel.store(true, Ordering::Relaxed);
                    t.state = State::Stopping;
                }
            }
            Control::Cancel(id) => {
                let fs = self.fs.clone();
                let Some(t) = self.browser.transfers.get_mut(id) else { return };
                if t.is_active() {
                    t.progress.pause.store(false, Ordering::Relaxed);
                    t.progress.cancel.store(true, Ordering::Relaxed);
                    t.state = State::Stopping;
                    return;
                }
                // Paused or waiting: remove what it left behind.
                let Some(mut job) = t.job.take() else { return };
                t.state = State::Stopping;
                let (events, sid) = (shared.events.clone(), self.id);
                shared.rt.spawn(async move {
                    if let Some(fs) = fs {
                        transfer::discard_partials(&fs, &mut job).await;
                    } else if job.way == transfer::Way::Down {
                        // Local partials can go even while disconnected.
                        for f in &job.files {
                            let _ = std::fs::remove_file(format!("{}{}", f.local.display(), transfer::PART));
                        }
                    }
                    events.session(sid, SessionMsg::JobRan { id, job, ended: Ok(Ended::Cancelled) });
                });
            }
        }
    }

    /// Compares files by checksum on this server, as root when browsing so.
    pub fn checker(&self) -> Option<Arc<transfer::Checker>> {
        self.conn.clone().map(|c| Arc::new(transfer::Checker::new(c, self.checker_sudo())))
    }

    /// A transfer run by someone else (a copy between servers), shown in this
    /// session's list; finish it with `SessionMsg::TransferDone { id, .. }`.
    pub fn add_transfer(&mut self, label: String) -> (u64, Arc<Progress>) {
        self.browser.transfers.add_external(label)
    }

    /// "Replace files?" for the first transfer waiting for it.
    pub(super) fn reviews_ui(&mut self, ctx: &egui::Context, shared: &Shared) {
        use crate::replace_ui::ReviewAction;
        let who = Who::of(&self.profile);
        let Some(r) = self.reviews.first_mut() else { return };
        let Some(action) = r.ui(ctx, &who, egui::Id::new(("replace-files", self.id, r.id))) else { return };
        match action {
            ReviewAction::Load(i, slot) => {
                let Some(fs) = self.fs.clone() else {
                    *slot.lock().unwrap() = Some(Err("not connected".into()));
                    return;
                };
                let (way, file) = (r.job.way, r.job.files[r.replaced[i].index].clone());
                let ctx = ctx.clone();
                shared.rt.spawn(async move {
                    let got = malasdoh_core::replace::texts(&fs, way, &file)
                        .await
                        .map(|t| {
                            let d = malasdoh_core::diff::diff(&t.old, &t.new, 3);
                            (t, d)
                        })
                        .map_err(|e| format!("{e:#}"));
                    *slot.lock().unwrap() = Some(got);
                    ctx.request_repaint();
                });
            }
            ReviewAction::Cancel => {
                let r = self.reviews.remove(0);
                self.browser.transfers.dropped(r.id);
            }
            ReviewAction::Go => {
                let r = self.reviews.remove(0);
                let (keep, drop) = r.choice();
                let (id, mut job) = (r.id, r.job);
                let fs = self.fs.clone();
                match fs {
                    Some(fs) if r.backup && !keep.is_empty() => {
                        let host_dir = self.profile.backup_dir(&shared.paths.backups_dir());
                        let (events, sid) = (shared.events.clone(), self.id);
                        shared.rt.spawn(async move {
                            let b = malasdoh_core::replace::back_up(&fs, &job, &keep, &host_dir).await;
                            let mut drop = drop;
                            for (i, e) in &b.failed {
                                drop.push((
                                    *i,
                                    format!(
                                        "kept as it was: its copy on the server could not be backed up first ({e})"
                                    ),
                                ));
                            }
                            let saved = b
                                .saved
                                .iter()
                                .map(|(i, p)| (job.files[*i].remote.clone(), job.files[*i].local.clone(), p.clone()))
                                .collect();
                            malasdoh_core::replace::leave_out(&mut job, &drop);
                            let (too_big, failed) = (b.too_big.len(), b.failed.len());
                            events.session(sid, SessionMsg::JobReady { id, job, saved, too_big, failed });
                        });
                    }
                    _ => {
                        malasdoh_core::replace::leave_out(&mut job, &drop);
                        self.browser.transfers.planned(id, Ok(job));
                        self.run_job(id, shared);
                    }
                }
            }
        }
    }

    /// Server files a folder sync replaced (and backed up first) go into
    /// the change journal, like uploads.
    pub(super) fn journal_synced(
        &self,
        report: &malasdoh_core::sync::SyncReport,
        local: &std::path::Path,
        remote: &str,
        shared: &Shared,
    ) {
        let failed: std::collections::HashSet<&str> = report.failed.iter().map(|(r, _)| r.as_str()).collect();
        let bases: Vec<_> = report
            .backups
            .iter()
            .filter(|(rel, ..)| !failed.contains(rel.as_str()))
            .map(|(rel, backup, upload)| {
                let path = sftp::join(remote, rel);
                let local = rel.split('/').fold(local.to_path_buf(), |p, c| p.join(c));
                let base = Self::journal_entry(&self.profile, &path, self.browser.root);
                (base, upload.then_some(local), backup.clone())
            })
            .collect();
        if bases.is_empty() {
            return;
        }
        let journal = Journal::new(shared.paths.journal_file());
        shared.rt.spawn_blocking(move || {
            for (base, local, backup) in bases {
                let entry = match local {
                    Some(local) => malasdoh_core::replace::journal_entry(base, &backup, &local),
                    None => malasdoh_core::replace::journal_deleted(base, &backup),
                };
                if let Err(e) = journal.append(&entry) {
                    tracing::warn!("could not write the change journal: {e:#}");
                }
            }
        });
    }

    /// Replaced server files that were backed up go into the change
    /// journal once their upload is done, with what changed for text.
    pub(super) fn journal_uploads(&mut self, id: u64, job: &Job, ended: &Result<Ended, String>, shared: &Shared) {
        let Some(list) = self.upload_backups.remove(&id) else { return };
        let done: std::collections::HashSet<&str> =
            job.files.iter().filter(|f| f.status == transfer::Status::Done).map(|f| f.remote.as_str()).collect();
        let (now, mut later): (Vec<_>, Vec<_>) =
            list.into_iter().partition(|(remote, ..)| done.contains(remote.as_str()));
        // Cancelled: only what is part old, part new can still be finished.
        if matches!(ended, Ok(Ended::Cancelled)) {
            let half = job.incomplete_on_server();
            later.retain(|(remote, ..)| half.contains(remote));
        }
        if !later.is_empty() {
            self.upload_backups.insert(id, later);
        }
        if now.is_empty() {
            return;
        }
        let journal = Journal::new(shared.paths.journal_file());
        let bases: Vec<_> = now
            .into_iter()
            .map(|(remote, local, backup)| {
                (Self::journal_entry(&self.profile, &remote, self.browser.root), local, backup)
            })
            .collect();
        shared.rt.spawn_blocking(move || {
            for (base, local, backup) in bases {
                let entry = malasdoh_core::replace::journal_entry(base, &backup, &local);
                if let Err(e) = journal.append(&entry) {
                    tracing::warn!("could not write the change journal: {e:#}");
                }
            }
        });
    }
}
