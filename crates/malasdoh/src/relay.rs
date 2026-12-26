//! A copy from one server to another, through a private folder on this
//! computer, so the servers need not reach each other.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use malasdoh_core::replace;
use malasdoh_core::sftp::{Progress, RemoteFs, file_name, join};
use malasdoh_core::transfer::{self, Checker, Ended, Job, TransferOptions};
use tokio::sync::Semaphore;

use crate::dlg::count;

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
        if self.opts.backup {
            let differ: Vec<_> = replaced.iter().filter(|r| r.same != Some(true)).cloned().collect();
            let b = replace::back_up(dst, &up, &differ, &self.backups).await;
            if let Some((i, e)) = b.failed.first() {
                bail!("Not copied: {} could not be backed up first ({e})", up.files[*i].remote);
            }
            unsaved = b.too_big.len();
        }
        self.step(dst, &mut up, progress, dst_check).await?;

        let mut s = format!("Copied to {target}: {}", count(up.files.len(), "file"));
        if up.verified() == up.files.len() && !up.files.is_empty() {
            s.push_str(", checksums match");
        }
        if unsaved > 0 {
            s.push_str(&format!(". {} replaced without a backup, being too big", count(unsaved, "file")));
        }
        if !down.skipped.is_empty() {
            let names: Vec<&str> = down.skipped.iter().map(String::as_str).collect();
            s.push_str(&format!(". Left out: {}", crate::identity::several(&names, 5)));
        }
        Ok(s)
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
