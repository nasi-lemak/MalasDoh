//! A copy from one server to another, through a private folder on this
//! computer, so the servers need not reach each other.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use malasdoh_core::journal::{Entry, Journal};
use malasdoh_core::replace;
use malasdoh_core::sftp::{Progress, RemoteFs, file_name, join};
use malasdoh_core::transfer::{self, Checker, Ended, Job, TransferOptions};
use tokio::sync::Semaphore;

use crate::dlg::count;

/// What an error says when a file on the destination is not whole.
pub const INCOMPLETE: &str = "left INCOMPLETE";

pub struct Relay {
    pub src: (RemoteFs, Arc<Checker>),
    pub dst: (RemoteFs, Arc<Checker>),
    pub dest: String,
    /// Replace what is already there.
    pub replace: bool,
    pub tmp: PathBuf,
    pub backups: PathBuf,
    pub opts: TransferOptions,
    pub limit: Arc<Semaphore>,
    pub journal: Journal,
    /// The journal's entry for a file on the destination.
    pub entry: Box<dyn Fn(&str) -> Entry + Send + Sync>,
}

impl Relay {
    /// Copy `path` (a file or folder); says what was done.
    pub async fn run(&self, path: &str, progress: &Progress) -> Result<String> {
        let r = self.copy(path, progress).await;
        let _ = std::fs::remove_dir_all(&self.tmp);
        r
    }

    async fn copy(&self, path: &str, progress: &Progress) -> Result<String> {
        let target = join(&self.dest, file_name(path));
        let (dst, dst_check) = (&self.dst.0, &*self.dst.1);
        if !self.replace && dst.exists(&target).await? {
            bail!(
                "Not copied: {target} already exists. To overwrite it, copy again with \"Replace items that already \
                 exist there\"."
            );
        }
        malasdoh_core::paths::create_private_dir(&self.tmp)?;
        let mut down = transfer::plan_download(&self.src.0, &[path.to_string()], &self.tmp, &self.opts).await?;
        self.step(&self.src.0, &mut down, progress, &self.src.1).await?;

        let mut up = transfer::relay(&down, &self.tmp, &self.dest);
        let replaced = replace::find(dst, &up, &self.dest, Some(dst_check)).await;
        up.set_replaces(&replaced);
        let mut unsaved = 0;
        let mut saved = Vec::new();
        if self.opts.backup {
            let differ: Vec<_> = replaced.iter().filter(|r| r.same != Some(true)).cloned().collect();
            let b = replace::back_up(dst, &up, &differ, &self.backups).await;
            if let Some((i, e)) = b.failed.first() {
                bail!("Not copied: {} could not be backed up first ({e})", up.files[*i].remote);
            }
            unsaved = b.too_big.len();
            saved = b.saved;
        }
        let stepped = self.step(dst, &mut up, progress, dst_check).await;
        self.note_replaced(&up, saved);
        if let Err(e) = stepped {
            let (done, all) = (up.done(), up.files.len());
            let half = up.incomplete_on_server();
            if !half.is_empty() {
                let names: Vec<&str> = half.iter().map(String::as_str).collect();
                return Err(e.context(format!(
                    "{} on the server {INCOMPLETE} (the old version is in Backups… if it was backed up)",
                    crate::identity::several(&names, 3)
                )));
            }
            return Err(e.context(match done {
                0 => "nothing was changed on the server".to_string(),
                _ => format!("{done} of {} were copied before that and stay there", count(all, "file")),
            }));
        }

        let mut s = format!("Copied to {target}: {}", count(up.files.len(), "file"));
        if up.verified() == up.files.len() && !up.files.is_empty() {
            s.push_str(", checksums match");
        }
        if unsaved > 0 {
            s.push_str(&format!(". {} replaced without a backup, being too big", count(unsaved, "file")));
        }
        if !down.skipped.is_empty() || !down.unreadable.is_empty() {
            let names: Vec<&str> = down.unreadable.iter().chain(&down.skipped).map(String::as_str).collect();
            s.push_str(&format!(". Left out: {}", crate::identity::several(&names, 5)));
        }
        Ok(s)
    }

    /// What was replaced, and has a backup, goes into the change journal.
    fn note_replaced(&self, up: &Job, saved: Vec<(usize, PathBuf)>) {
        let half = up.incomplete_on_server();
        for (i, backup) in saved {
            let f = &up.files[i];
            let mut entry = (self.entry)(&f.remote);
            if f.status == transfer::Status::Done {
                entry = replace::journal_entry(entry, &backup, &f.local);
            } else if half.contains(&f.remote) {
                entry = Entry {
                    time: malasdoh_core::journal::now(),
                    outcome: malasdoh_core::journal::Outcome::Uploaded,
                    local_backup: Some(backup),
                    patch: "(it broke off: the file on the server may be part old, part new)".into(),
                    ..entry
                };
            } else {
                continue;
            }
            if let Err(e) = self.journal.append(&entry) {
                tracing::warn!("could not write the change journal: {e:#}");
            }
        }
    }

    async fn step(&self, fs: &RemoteFs, job: &mut Job, progress: &Progress, checker: &Checker) -> Result<()> {
        let ended = transfer::run(fs, job, &self.opts, progress, self.limit.clone(), Some(checker)).await?;
        if ended != Ended::Finished {
            bail!("cancelled");
        }
        let failed = job.failures();
        if let Some((path, e)) = failed.first() {
            bail!("{} not copied, the first being {path}: {e}", count(failed.len(), "file"));
        }
        Ok(())
    }
}
