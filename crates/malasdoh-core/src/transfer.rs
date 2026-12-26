//! Copying files and folder trees between this computer and a server, the
//! way a transfer queue needs it:
//!
//! - several files at once, within a limit shared by everything running on
//!   the connection (SFTP waits for a round trip per request, so one file at
//!   a time leaves the link idle);
//! - an interrupted file continues where it stopped on the next run, after
//!   checking that what is already there matches the source at its start
//!   and end;
//! - nobody sees half a file: downloads and new uploads are written under a
//!   temporary name (`name.malasdoh-part`, `.name.malasdoh-part` on the
//!   server) and renamed when complete. A file that already exists on the
//!   server is not replaced by the new one but gets its contents, copied by
//!   the server once all of them are there, so its owner, group, permissions
//!   and hard links stay as they are (the same choice as the editor) and
//!   stopping halfway leaves it alone. Only a server without a shell gets
//!   them written straight into the file;
//! - modification times are kept both ways;
//! - finished files are compared by SHA-256, computed on the server with
//!   `sha256sum` (or `shasum`), so nothing is read back over the network.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, Semaphore};

use crate::sftp::{EntryKind, Progress, RemoteFs, file_name, join, local_name, parent};
use crate::ssh::{Connection, shell_quote};

/// Suffix of a file still being copied.
pub const PART: &str = ".malasdoh-part";

/// How much of each end of a partial file is compared before continuing it.
const PROBE: u64 = 64 * 1024;

/// Files hashed per command on the server.
const HASH_BATCH: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransferOptions {
    /// Files copied at the same time, per connection.
    pub parallel: usize,
    /// Compare SHA-256 on both ends after copying.
    pub verify: bool,
    /// Left out of folder transfers: names like `node_modules`, `*.tmp`, or
    /// paths with `/`. What you select yourself is always copied.
    pub skip: Vec<String>,
    /// Keep a copy of each file on the server an upload replaces, with
    /// the editor's backups.
    pub backup: bool,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self { parallel: 4, verify: true, skip: Vec::new(), backup: true }
    }
}

impl TransferOptions {
    pub fn limit(&self) -> Arc<Semaphore> {
        Arc::new(Semaphore::new(self.parallel.clamp(1, 16)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Way {
    #[default]
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Done,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct FileTask {
    pub local: PathBuf,
    pub remote: String,
    /// The source's size and modification time when the job was planned.
    pub size: u64,
    pub mtime: Option<u64>,
    /// The source's permission bits, for files created by uploading.
    pub mode: Option<u32>,
    pub status: Status,
    /// A previous run left part of this file: continue it if it checks out.
    pub resume: bool,
    /// Whether something was at the destination when the user was asked
    /// about replacing it. What turns up there later is left alone.
    pub replaces: Option<bool>,
    how: How,
    /// The server may have stopped half way while putting the upload over the
    /// file it is for: that file is not to be trusted, and the upload is the
    /// only whole copy there.
    broken: bool,
    verified: bool,
}

/// How an upload gets to its place, decided when it is first tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum How {
    #[default]
    Undecided,
    /// A new file: sent under a temporary name, then renamed.
    New,
    /// Over a file already there: sent under a temporary name, then copied
    /// into it by the server.
    Over,
    /// Over a file already there, straight into it: until it is finished,
    /// that file is part old, part new.
    InPlace,
}

impl FileTask {
    fn new(local: PathBuf, remote: String, size: u64, mtime: Option<u64>, mode: Option<u32>) -> Self {
        Self {
            local,
            remote,
            size,
            mtime,
            mode,
            status: Status::Waiting,
            resume: false,
            replaces: None,
            how: How::Undecided,
            broken: false,
            verified: false,
        }
    }
}

/// One queued transfer: the folders to create and the files to copy.
#[derive(Debug, Clone, Default)]
pub struct Job {
    pub way: Way,
    pub remote_dirs: Vec<String>,
    pub local_dirs: Vec<PathBuf>,
    pub files: Vec<FileTask>,
    /// Left out (symlinks, special files, unsafe names, skip patterns).
    pub skipped: Vec<String>,
    /// Folders that could not be read, and why: nothing in them is copied.
    pub unreadable: Vec<String>,
    /// Why files were not compared by checksum, if they were not.
    pub unverified: Option<String>,
}

impl Job {
    /// The files at these indexes replace something, and the user has been
    /// asked; the others are new.
    pub fn set_replaces(&mut self, replaced: &[crate::replace::Replaced]) {
        for (i, f) in self.files.iter_mut().enumerate() {
            f.replaces = Some(replaced.iter().any(|r| r.index == i));
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn done(&self) -> usize {
        self.files.iter().filter(|f| f.status == Status::Done).count()
    }

    pub fn verified(&self) -> usize {
        self.files.iter().filter(|f| f.verified).count()
    }

    pub fn failures(&self) -> Vec<(String, String)> {
        self.files
            .iter()
            .filter_map(|f| match &f.status {
                Status::Failed(e) => Some((self.shown(f), e.clone())),
                _ => None,
            })
            .collect()
    }

    /// Files written straight into and not finished, or whose replacing broke
    /// off: what the server has is incomplete until the job is resumed.
    pub fn incomplete_on_server(&self) -> Vec<String> {
        if self.way != Way::Up {
            return Vec::new();
        }
        self.files
            .iter()
            .filter(|f| f.status != Status::Done && (f.broken || f.resume && f.how == How::InPlace))
            .map(|f| f.remote.clone())
            .collect()
    }

    fn shown(&self, f: &FileTask) -> String {
        match self.way {
            Way::Up => f.remote.clone(),
            Way::Down => f.local.display().to_string(),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.files.iter().all(|f| f.status == Status::Done)
    }
}

fn skip(opts: &TransferOptions, rel: &str) -> bool {
    opts.skip.iter().any(|p| crate::validate::matches_path(p, rel))
}

fn local_mtime(m: &std::fs::Metadata) -> Option<u64> {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs())
}

#[cfg(unix)]
fn local_mode(m: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(m.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn local_mode(_: &std::fs::Metadata) -> Option<u32> {
    None
}

// ---------------------------------------------------------------------------
// Planning

/// A job for files whose paths are already known (folder sync), and whether
/// each replaces one.
pub fn job_of(way: Way, files: Vec<(PathBuf, String, u64, bool)>) -> Job {
    let files = files
        .into_iter()
        .map(|(local, remote, size, replaces)| {
            let mode = match way {
                Way::Up => std::fs::metadata(&local).ok().and_then(|m| local_mode(&m)),
                Way::Down => None,
            };
            FileTask { replaces: Some(replaces), ..FileTask::new(local, remote, size, None, mode) }
        })
        .collect();
    Job { way, files, ..Default::default() }
}

/// Upload `locals` (files or folders) into `remote_dir`.
pub fn plan_upload(locals: &[PathBuf], remote_dir: &str, opts: &TransferOptions) -> Result<Job> {
    let mut job = Job { way: Way::Up, ..Default::default() };
    for l in locals {
        let name = l.file_name().context("cannot upload a path without a file name")?.to_string_lossy().to_string();
        walk_local(l, &join(remote_dir, &name), &name, opts, &mut job, true)?;
    }
    Ok(job)
}

fn walk_local(local: &Path, remote: &str, rel: &str, opts: &TransferOptions, job: &mut Job, top: bool) -> Result<()> {
    let m = std::fs::symlink_metadata(local).with_context(|| format!("reading {}", local.display()))?;
    if !top && skip(opts, rel) {
        job.skipped.push(rel.to_string());
        return Ok(());
    }
    if m.is_dir() {
        job.remote_dirs.push(remote.to_string());
        let mut entries: Vec<_> = match std::fs::read_dir(local).and_then(|d| d.collect::<std::io::Result<_>>()) {
            Ok(entries) => entries,
            Err(e) if !top => {
                job.unreadable.push(format!("{rel}: {e}"));
                return Ok(());
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", local.display())),
        };
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().to_string();
            walk_local(&e.path(), &join(remote, &name), &format!("{rel}/{name}"), opts, job, false)?;
        }
    } else if m.is_file() {
        job.files.push(FileTask::new(
            local.to_path_buf(),
            remote.to_string(),
            m.len(),
            local_mtime(&m),
            local_mode(&m),
        ));
    } else {
        job.skipped.push(format!("{rel} (not a regular file)"));
    }
    Ok(())
}

/// Download `remotes` (files or folders) into `local_dir`. Symlinks inside
/// folders are left out (following them can loop); a selected symlink is
/// followed.
pub async fn plan_download(fs: &RemoteFs, remotes: &[String], local_dir: &Path, opts: &TransferOptions) -> Result<Job> {
    let mut job = Job { way: Way::Down, ..Default::default() };
    for r in remotes {
        let name = file_name(r).to_string();
        let dest = local_dir.join(local_name(&name)?);
        let m = fs.stat(r).await?;
        if m.is_dir() {
            walk_remote(fs, r, &dest, &name, opts, &mut job).await?;
        } else {
            job.files.push(FileTask::new(
                dest,
                r.clone(),
                m.size.unwrap_or(0),
                m.mtime.map(u64::from),
                m.permissions.map(|p| p & 0o7777),
            ));
        }
    }
    leave_out_twins(&mut job, cfg!(any(windows, target_os = "macos")));
    Ok(job)
}

/// `README` and `readme` are two files on the server, but one on Windows and
/// on most Macs: copying both would leave one of them, or a mix. The first is
/// copied and the others named.
fn leave_out_twins(job: &mut Job, one_case: bool) {
    if !one_case {
        return;
    }
    let mut seen = std::collections::HashMap::new();
    let mut left = Vec::new();
    job.files.retain(|f| {
        let first = seen.entry(f.local.to_string_lossy().to_lowercase()).or_insert_with(|| f.remote.clone());
        if *first != f.remote {
            left.push(format!("{} (this computer cannot keep it next to {})", f.remote, file_name(first)));
        }
        *first == f.remote
    });
    job.skipped.append(&mut left);
}

/// The second half of a copy between servers: what `down` brought into the
/// folder `from`, on its way into `dest`, with the permissions it had.
pub fn relay(down: &Job, from: &Path, dest: &str) -> Job {
    let place = |p: &Path| {
        let rel = p.strip_prefix(from).unwrap_or(p);
        rel.components().fold(dest.to_string(), |d, c| join(&d, &c.as_os_str().to_string_lossy()))
    };
    Job {
        way: Way::Up,
        remote_dirs: down.local_dirs.iter().map(|d| place(d)).collect(),
        files: down
            .files
            .iter()
            .filter(|f| f.status == Status::Done)
            .map(|f| FileTask::new(f.local.clone(), place(&f.local), f.size, f.mtime, f.mode))
            .collect(),
        ..Default::default()
    }
}

async fn walk_remote(
    fs: &RemoteFs,
    remote: &str,
    local: &Path,
    rel: &str,
    opts: &TransferOptions,
    job: &mut Job,
) -> Result<()> {
    let entries = match fs.list(remote).await {
        Ok(entries) => entries,
        // One folder inside that is not for us; without a connection, the
        // one it is in cannot be looked at either.
        Err(e) if rel.contains('/') && fs.stat(&parent(remote)).await.is_ok() => {
            job.unreadable.push(format!("{rel}: {e:#}"));
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    job.local_dirs.push(local.to_path_buf());
    for e in entries {
        let r = format!("{rel}/{}", e.name);
        if skip(opts, &r) {
            job.skipped.push(r);
            continue;
        }
        let Ok(name) = local_name(&e.name) else {
            job.skipped.push(format!("{r} (a name this computer cannot use)"));
            continue;
        };
        let dest = local.join(name);
        match e.kind {
            EntryKind::Dir => Box::pin(walk_remote(fs, &e.path, &dest, &r, opts, job)).await?,
            EntryKind::File => {
                job.files.push(FileTask::new(dest, e.path.clone(), e.size, e.mtime.map(u64::from), e.mode))
            }
            EntryKind::Symlink { .. } => job.skipped.push(format!("{r} (symlink)")),
            EntryKind::Other => job.skipped.push(format!("{r} (not a regular file)")),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Running

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Every file was tried; see each file's status.
    Finished,
    /// Stopped with [`Progress::pause`]: partial files are kept to continue.
    Paused,
    /// Stopped with [`Progress::cancel`] alone: partial copies were removed.
    Cancelled,
}

/// Copy the job's files that are not done yet. Several run at once, each
/// holding a permit of `limit` while it copies. A file that fails is marked
/// and the others continue; the run fails as a whole only if a folder
/// cannot be created.
pub async fn run(
    fs: &RemoteFs,
    job: &mut Job,
    opts: &TransferOptions,
    progress: &Progress,
    limit: Arc<Semaphore>,
    checker: Option<&Checker>,
) -> Result<Ended> {
    let todo: Vec<usize> = (0..job.files.len()).filter(|&i| job.files[i].status != Status::Done).collect();
    // Added to, so one progress can follow several jobs (sync runs two).
    progress.total_bytes.fetch_add(todo.iter().map(|&i| job.files[i].size).sum(), Ordering::Relaxed);
    progress.total_files.fetch_add(todo.len() as u64, Ordering::Relaxed);

    let mut created = std::collections::HashSet::new();
    for d in &job.remote_dirs {
        if !fs.exists(d).await? {
            fs.mkdir(d).await?;
            created.insert(d.clone());
        }
    }
    for d in &job.local_dirs {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }

    // Which files are already on the server, from one listing per folder
    // rather than a lookup per file.
    let mut present: std::collections::HashMap<String, Option<std::collections::HashSet<String>>> = Default::default();
    if job.way == Way::Up && !fs.is_shell() {
        for &i in &todo {
            let dir = parent(&job.files[i].remote);
            if let std::collections::hash_map::Entry::Vacant(slot) = present.entry(dir) {
                let names = if created.contains(slot.key()) {
                    Some(Default::default())
                } else {
                    fs.list(slot.key()).await.ok().map(|l| l.into_iter().map(|e| e.name).collect())
                };
                slot.insert(names);
            }
        }
    }
    let present = &present;

    let way = job.way;
    // Built up front (not lazily in the stream) so the future stays Send.
    let mut futs = Vec::with_capacity(todo.len());
    for &i in &todo {
        let mut task = job.files[i].clone();
        let limit = limit.clone();
        futs.push(async move {
            let r = async {
                let permit = limit.acquire_owned().await?;
                progress.check_cancel()?;
                match way {
                    Way::Down => download(fs, &mut task, progress).await,
                    Way::Up => {
                        let known = present
                            .get(&parent(&task.remote))
                            .and_then(|names| names.as_ref())
                            .map(|names| names.contains(file_name(&task.remote)));
                        upload(fs, &mut task, known, checker, progress, permit).await
                    }
                }
            }
            .await;
            (i, task, r)
        });
    }
    let results: Vec<(usize, FileTask, Result<()>)> = futures::stream::iter(futs).buffer_unordered(64).collect().await;

    let mut stopped = false;
    for (i, task, r) in results {
        job.files[i] = task;
        let f = &mut job.files[i];
        match r {
            Ok(()) => {
                f.status = Status::Done;
                f.resume = false;
                f.verified = false;
            }
            Err(e) if e.is::<crate::ssh::Cancelled>() => {
                stopped = true;
                f.status = Status::Waiting;
            }
            Err(e) => {
                f.status = Status::Failed(format!("{e:#}"));
            }
        }
    }
    if stopped {
        if progress.pause.load(Ordering::Relaxed) {
            return Ok(Ended::Paused);
        }
        discard_partials(fs, job).await;
        return Ok(Ended::Cancelled);
    }
    if opts.verify {
        verify(job, progress, checker).await;
    }
    Ok(Ended::Finished)
}

/// Remove what unfinished files left behind (not files written in place,
/// which are the user's own files: those can still be finished, nor an
/// upload whose place on the server was left half written).
pub async fn discard_partials(fs: &RemoteFs, job: &mut Job) {
    for f in job.files.iter_mut().filter(|f| f.status != Status::Done && f.resume) {
        match job.way {
            Way::Down => {
                let _ = std::fs::remove_file(local_part(&f.local));
            }
            Way::Up if f.how == How::InPlace || f.broken => continue,
            Way::Up if !fs.is_shell() => {
                let _ = fs.remove_file(&remote_part(&f.remote)).await;
            }
            Way::Up => {}
        }
        f.resume = false;
    }
}

fn local_part(dest: &Path) -> PathBuf {
    dest.with_file_name(format!("{}{PART}", dest.file_name().unwrap_or_default().to_string_lossy()))
}

fn remote_part(dest: &str) -> String {
    join(&parent(dest), &format!(".{}{PART}", file_name(dest)))
}

fn set_local_mtime(path: &Path, mtime: Option<u64>) -> Result<()> {
    if let Some(t) = mtime {
        let f = std::fs::File::options().write(true).open(path)?;
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(t))?;
    }
    Ok(())
}

fn read_local_range(path: &Path, offset: u64, len: u64) -> Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0; len as usize];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Whether the first `len` bytes of `local` and `remote` look the same: the
/// first and last [`PROBE`] bytes are compared.
async fn prefix_matches(fs: &RemoteFs, local: &Path, remote: &str, len: u64) -> Result<bool> {
    if len == 0 {
        return Ok(true);
    }
    let head = len.min(PROBE);
    let tail_at = len.saturating_sub(PROBE).max(head);
    for (at, n) in [(0, head), (tail_at, len - tail_at)] {
        if n == 0 {
            continue;
        }
        if read_local_range(local, at, n)? != fs.read_range(remote, at, n).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The source changed since the job was planned: start that file over.
fn changed(task: &mut FileTask, size: u64, mtime: Option<u64>) {
    if task.size != size || task.mtime != mtime {
        task.size = size;
        task.mtime = mtime;
        task.resume = false;
    }
}

async fn download(fs: &RemoteFs, task: &mut FileTask, progress: &Progress) -> Result<()> {
    progress.set_current(&task.remote);
    // The plan's listing is fresh on a first try; before continuing a
    // partial, check the file has not changed since.
    if task.resume || task.mtime.is_none() {
        let m = fs.stat(&task.remote).await?;
        if m.is_dir() {
            bail!("{} is now a folder", task.remote);
        }
        changed(task, m.size.unwrap_or(0), m.mtime.map(u64::from));
    }
    let part = local_part(&task.local);
    let mut start = 0;
    if task.resume
        && !fs.is_shell()
        && let Ok(pm) = std::fs::metadata(&part)
        && pm.len() <= task.size
        && prefix_matches(fs, &part, &task.remote, pm.len()).await?
    {
        start = pm.len();
    }
    let mut out = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(start == 0)
        .open(&part)
        .with_context(|| format!("creating {}", part.display()))?;
    out.set_len(start)?;
    out.seek(SeekFrom::Start(start))?;
    progress.done_bytes.fetch_add(start, Ordering::Relaxed);
    progress.resumed_bytes.fetch_add(start, Ordering::Relaxed);
    task.resume = true;
    let mut out = tokio::fs::File::from_std(out);
    fs.read_into(&task.remote, start, &mut out, progress)
        .await
        .with_context(|| format!("downloading {}", task.remote))?;
    use tokio::io::AsyncWriteExt;
    out.flush().await?;
    drop(out);
    let size = std::fs::metadata(&part)?.len();
    if size != task.size {
        bail!("{} changed while it was being downloaded ({} bytes, expected {})", task.remote, size, task.size);
    }
    set_local_mtime(&part, task.mtime)?;
    if task.replaces == Some(false) && task.local.symlink_metadata().is_ok() {
        bail!("{} appeared meanwhile, so it was not replaced", task.local.display());
    }
    std::fs::rename(&part, &task.local).with_context(|| format!("saving {}", task.local.display()))?;
    progress.done_files.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// `known`: whether the file is on the server, if a folder listing said so.
async fn upload(
    fs: &RemoteFs,
    task: &mut FileTask,
    known: Option<bool>,
    checker: Option<&Checker>,
    progress: &Progress,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<()> {
    progress.set_current(&task.remote);
    let m = std::fs::metadata(&task.local).with_context(|| format!("reading {}", task.local.display()))?;
    changed(task, m.len(), local_mtime(&m));
    if fs.is_shell() {
        // Through shell commands: one stream per file, no continuing.
        let mut src = tokio::fs::File::open(&task.local).await?;
        fs.write_stream(&task.remote, &mut src, task.mode, progress).await?;
        set_remote_mtime(fs, &task.remote, task.mtime).await;
        progress.done_files.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    let existing = match known {
        Some(false) if !task.resume => None,
        _ => match fs.stat(&task.remote).await {
            Ok(m) if m.is_dir() => bail!("{} is a folder on the server", task.remote),
            Ok(m) => Some(m.size.unwrap_or(0)),
            Err(_) => None,
        },
    };
    // Decided on the first try; a resumed file carries on the same way,
    // unless the file it goes over went away, or came.
    task.how = match (task.how, existing) {
        (How::InPlace, None) => {
            task.resume = false;
            How::New
        }
        (_, None) => How::New,
        (How::InPlace, Some(_)) if task.resume => How::InPlace,
        (How::New | How::Undecided, Some(_)) if task.resume || task.replaces == Some(false) => {
            // Or it is this very file, put there just as the connection went.
            let there = match checker {
                Some(c) => tokio::select! {
                    h = c.sha256(std::slice::from_ref(&task.remote)) => h.ok().and_then(|mut h| h.pop()).flatten(),
                    _ = progress.stopped(Duration::ZERO) => bail!(crate::ssh::Cancelled),
                },
                None => None,
            };
            if there.is_none() || there != Some(local_sha256(&task.local).await?) {
                bail!("{} appeared on the server meanwhile, so it was not replaced", task.remote);
            }
            task.resume = false;
            progress.done_bytes.fetch_add(task.size, Ordering::Relaxed);
            progress.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        (_, Some(_)) => match checker {
            Some(c) if c.tool().await.is_some() => How::Over,
            _ => How::InPlace,
        },
    };
    let part = remote_part(&task.remote);
    let _mine = match checker {
        Some(c) => Some(Sending::start(format!("{} {part}", c.conn.profile.destination()))?),
        None => None,
    };
    if task.broken
        && let Some(c) = checker
    {
        progress.set_current(&format!("Looking at {}…", task.remote));
        let whole = tokio::select! {
            r = c.settled(&part, &task.remote, &task.local) => r?,
            _ = progress.stopped(Duration::ZERO) => bail!(crate::ssh::Cancelled),
        };
        if whole {
            (task.broken, task.resume) = (false, false);
            let _ = fs.remove_file(&part).await;
            progress.done_bytes.fetch_add(task.size, Ordering::Relaxed);
            progress.done_files.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
    }
    if task.how != How::InPlace {
        let start = match task.resume {
            true => fs.stat(&part).await.ok().and_then(|m| m.size).unwrap_or(0),
            false => 0,
        };
        // Readable by others only once it is in its place.
        let mode = if task.how == How::Over { Some(0o600) } else { task.mode };
        match send(fs, task, &part, start, mode, progress).await {
            Ok(()) => {}
            // No new files in that folder, but the file itself may be
            // writable all the same.
            Err(e) if task.how == How::Over && !task.resume && refused(&e) => {
                task.how = How::InPlace;
            }
            Err(e) => return Err(e),
        }
    }
    match (task.how, checker) {
        // The time set on the temporary file goes with it.
        (How::New, _) => fs.rename(&part, &task.remote).await.with_context(|| {
            format!("{} appeared on the server meanwhile; the upload is kept as {part}", task.remote)
        })?,
        (How::Over, Some(c)) => {
            progress.set_current(&format!("Replacing {}…", task.remote));
            // All of it is there: another file can be sent meanwhile.
            drop(permit);
            let placed = tokio::select! {
                r = c.copy_over(&part, &task.remote, task.size) => r,
                // Not given to the server yet: then it is as if not begun.
                _ = async {
                    progress.stopped(Duration::ZERO).await;
                    if !c.withdraw(&part) {
                        std::future::pending::<()>().await;
                    }
                } => Err(crate::ssh::Cancelled.into()),
                // Usually done in a moment. If not, the server does not stop
                // half way, and this need not wait for it.
                _ = progress.stopped(Duration::from_secs(3)) => Err(Broken(format!(
                    "stopped while the server was still replacing {}, which it goes on with by itself; Retry makes \
                     sure of it",
                    task.remote
                ))
                .into()),
            };
            // Once broken off, only a try that went well makes it whole.
            task.broken = match &placed {
                Ok(()) => false,
                Err(e) => task.broken || e.is::<Broken>(),
            };
            placed?;
        }
        _ => {
            let start = if task.resume { existing.unwrap_or(0) } else { 0 };
            let target = task.remote.clone();
            send(fs, task, &target, start, None, progress).await?;
        }
    }
    task.resume = false;
    progress.done_files.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// A file on its way to a server. Two transfers of it at once would write to
/// the same temporary file, and neither would arrive.
struct Sending(String);

static SENDING: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

impl Sending {
    fn start(what: String) -> Result<Self> {
        if !SENDING.lock().unwrap_or_else(|e| e.into_inner()).insert(what.clone()) {
            bail!("another transfer is sending this file right now; Retry once it is done");
        }
        Ok(Self(what))
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        SENDING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// The server said no, rather than nothing.
fn refused(e: &anyhow::Error) -> bool {
    use russh_sftp::client::error::Error;
    use russh_sftp::protocol::StatusCode;
    e.chain().any(|c| match c.downcast_ref::<Error>() {
        Some(Error::Status(s)) => matches!(s.status_code, StatusCode::PermissionDenied | StatusCode::Failure),
        _ => false,
    })
}

/// Send the file to `target`, continuing after the `have` bytes that are
/// there if they are the same.
async fn send(
    fs: &RemoteFs,
    task: &mut FileTask,
    target: &str,
    have: u64,
    mode: Option<u32>,
    progress: &Progress,
) -> Result<()> {
    let mut start = 0;
    if have > 0 && have <= task.size && prefix_matches(fs, &task.local, target, have).await? {
        start = have;
    }
    progress.done_bytes.fetch_add(start, Ordering::Relaxed);
    progress.resumed_bytes.fetch_add(start, Ordering::Relaxed);
    let mut src = std::fs::File::open(&task.local)?;
    src.seek(SeekFrom::Start(start))?;
    let mut src = tokio::fs::File::from_std(src);
    let mtime = task.mtime.map(|t| t as u32);
    // Something to continue exists from the moment the target is open.
    let written = fs
        .write_from_offset(target, start, &mut src, mode, mtime, &mut task.resume, progress)
        .await
        .with_context(|| format!("uploading {}", task.remote))?;
    if start + written != task.size {
        bail!("{} changed while it was being uploaded", task.local.display());
    }
    Ok(())
}

/// Best effort: some servers do not allow setting times (and on files
/// written in place, someone else may own the file).
async fn set_remote_mtime(fs: &RemoteFs, path: &str, mtime: Option<u64>) {
    if let Some(t) = mtime {
        let _ = fs.set_mtime(path, t as u32).await;
    }
}

// ---------------------------------------------------------------------------
// Checksums

/// Copies finished uploads into the existing files they are for, and removes
/// them; goes on by itself if the connection goes. Says of each a status and
/// errors, followed by `end`, which no file name can hold as it is made up
/// each time. An upload goes with its size.
///
/// One at a time for each upload: another try may come while the first
/// command still copies, the connection it was started from being gone. So
/// each upload is first taken under a name of its own, where nobody writes
/// to it any more, and a link next to it says which process has it.
fn place_command(pairs: &[(String, String, u64)], end: &str) -> String {
    // The old file is touched only once the new one was read (40), looks to
    // fit (41) and the old one can be written (42). Then first what makes it
    // longer, behind its end: with that there is room for all of it, and
    // without, it is cut to what it was. The rest goes over what is there.
    const SCRIPT: &str = concat!(
        r#"s() { wc -c < "$1"; }; "#,
        r#"crop() { dd if=/dev/null of="$1" bs=1 seek="$2" count=0 2>/dev/null; }; "#,
        r#"take() { while [ $# -gt 2 ]; do if ln -s "$me" "$1.lock" 2>/dev/null; then "#,
        r#"if mv -f -- "$1" "$1.now" 2>/dev/null; then mine="$mine $#"; else rm -f -- "$1.lock"; fi; fi; shift 3; done; }; "#,
        // $4: how many were left when it was taken, which names it.
        r#"one() { f="$1.now"; case "$mine " in *" $4 "*) l=;; *) l=1;; esac; if [ -n "$l" ]; then lock "$1" || return 46; "#,
        r#"mv -f -- "$1" "$f" 2>/dev/null || f=$1; fi; put "$f" "$2" "$3"; r=$?; "#,
        // Back under the name another try looks for, unless that sent anew.
        r#"[ "$r" = 0 ] && { rm -f -- "$f" "$1.lock"; return 0; }; "#,
        r#"if [ "$f" != "$1" ] && [ -e "$f" ]; then if [ -e "$1" ]; then rm -f -- "$f"; else mv -f -- "$f" "$1"; fi; fi; "#,
        r#"rm -f -- "$1.lock"; return "$r"; }; "#,
        r#"put() { n=$(s "$1") && o=$(s "$2") || return 40; n=$(($n)); o=$(($o)); "#,
        r#"[ "$n" = "$3" ] || { echo "it has $n bytes, not $3"; return 40; }; "#,
        r#"if [ "$n" -gt 1048576 ]; then "#,
        r#"a=$(df -Pk -- "$2" 2>/dev/null | awk "NR==2{print \$4}"); "#,
        // What the old one really takes: less than its size with holes in it.
        r#"u=$(du -kL -- "$2" 2>/dev/null | awk "NR==1{print \$1}"); "#,
        r#"if [ -n "$a" ] && [ "$((n/1024))" -gt "$((a+${u:-0}))" ]; then return 41; fi; fi; "#,
        // The way it is written later: one that can only be added to is refused.
        r#"true <> "$2" || return 42; "#,
        r#"if [ "$n" -gt "$o" ]; then tail -c "+$((o+1))" < "$1" >> "$2"; z=$(s "$2") && [ "$(($z))" = "$n" ] || { "#,
        r#"crop "$2" "$o"; z=$(s "$2") && [ "$(($z))" = "$o" ] && return 41; return 43; }; fi; "#,
        r#"[ "$o" = 0 ] || d=$(dd if="$1" of="$2" bs=1048576 count="$(((o+1048575)/1048576))" conv=notrunc 2>&1) || "#,
        r#"{ echo "$d" | grep -v records; return 43; }; "#,
        r#"if [ "$n" -lt "$o" ]; then crop "$2" "$n"; z=$(s "$2") && [ "$(($z))" = "$n" ] || return 43; fi; "#,
        r#"touch -r "$1" -- "$2" 2>/dev/null; return 0; }; "#,
        r#"end=$1; shift; mine=; take "$@"; "#,
        r#"while [ $# -gt 2 ]; do e=$(one "$1" "$2" "$3" "$#" 2>&1); printf "%s %s%s" "$?" "$e" "$end"; shift 3; done; "#,
        r#"exit 0"#,
    );
    let mut cmd = format!("sh -c {} sh {end}", shell_quote(&format!("{LOCK}{SCRIPT}")));
    for (part, target, size) in pairs {
        cmd.push_str(&format!(" {} {} {size}", shell_quote(part), shell_quote(target)));
    }
    cmd
}

/// For the scripts that handle an upload: whose it is, and waiting for it.
/// The link names the process and when it started, for its number may be
/// another's by now. One left by a process that is gone is taken away.
const LOCK: &str = concat!(
    r#"LC_ALL=C; export LC_ALL; trap "" HUP PIPE; "#,
    r#"born() { t=$(sed "s/.*) //" "/proc/$1/stat" 2>/dev/null | cut -d" " -f20); "#,
    r#"[ -n "$t" ] || t=$(ps -o lstart= -p "$1" 2>/dev/null | tr -s " " _); echo "$1:$t"; }; me=$(born $$); "#,
    r#"alive() { p=${1%%:*}; case "$p" in ""|*[!0-9]*) return 1;; esac; "#,
    r#"[ "$(born "$p")" = "$1" ] || return 1; [ "$1" != "$p:" ] || kill -0 "$p" 2>/dev/null; }; "#,
    r#"owner() { [ -L "$1.lock" ] || return; readlink "$1.lock" 2>/dev/null || ls -l "$1.lock" | sed "s/.* -> //"; }; "#,
    r#"lock() { w=0; q=0; until ln -s "$me" "$1.lock" 2>/dev/null; do if alive "$(owner "$1")"; then "#,
    r#"w=$((w+1)); [ "$w" -gt 900 ] && return 1; sleep 1; "#,
    // Where no link can be made, it goes without.
    r#"else rm -f -- "$1.lock"; q=$((q+1)); [ "$q" -gt 5 ] && return 0; fi; done; return 0; }; "#,
);

/// Waits until no command has the upload `part` any more. If the last one
/// was ended half way, the upload is put back under its name.
fn settle_command(part: &str) -> String {
    const SCRIPT: &str = concat!(
        r#"lock "$1" || exit 46; [ -e "$1" ] || [ ! -e "$1.now" ] || mv -f -- "$1.now" "$1"; "#,
        r#"rm -f -- "$1.now" "$1.lock"; exit 0"#
    );
    format!("sh -c {} sh {}", shell_quote(&format!("{LOCK}{SCRIPT}")), shell_quote(part))
}

/// What [`place_command`] said of each, in order; nothing for one whose
/// answer is missing or cut off.
fn place_answers<'a>(text: &'a str, end: &'a str) -> impl Iterator<Item = Option<(u32, String)>> + 'a {
    let whole = text.rfind(end).map_or("", |at| &text[..at]);
    whole.split(end).map(|a| {
        let (status, why) = a.split_once(' ')?;
        Some((status.trim().parse().ok()?, why.trim().to_string()))
    })
}

/// Computes SHA-256 of files on the server with its own tools.
pub struct Checker {
    conn: Arc<Connection>,
    /// As root through sudo (with this password, if it needs one).
    sudo: Option<Option<String>>,
    tool: OnceCell<Option<&'static str>>,
    /// Finished uploads to be put in their places, and who hears of it.
    waiting: std::sync::Mutex<std::collections::VecDeque<Waiting>>,
    /// How many commands do that at a time.
    runners: Arc<Semaphore>,
}

/// The upload, its place, its size, and where its status and errors go.
type Waiting = (String, String, u64, tokio::sync::oneshot::Sender<Placed>);

/// The status and errors of putting one in place.
enum Placed {
    Said(u32, String),
    /// The command did not run at all.
    NotTried(String),
    /// Nobody knows, and why.
    Unknown(String),
}

/// An upload was not put in its place in full, or nobody knows.
#[derive(Debug)]
struct Broken(String);

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Broken {}

/// Run a command, as root with sudo's password if there is one.
async fn exec_as(conn: &Connection, sudo: &Option<Option<String>>, command: &str) -> Result<crate::ssh::ExecOutput> {
    match sudo {
        None => conn.exec(command, None).await,
        Some(pw) => {
            let stdin = format!("{}\n", pw.as_deref().unwrap_or(""));
            conn.exec(&format!("sudo -S -p '' -- {command}"), Some(stdin.as_bytes())).await
        }
    }
}

/// Tell each of `batch` what the command `done` said of its upload.
fn tell(batch: Vec<tokio::sync::oneshot::Sender<Placed>>, done: Result<crate::ssh::ExecOutput>, end: &str) {
    let (text, tried, why) = match done {
        Ok(r) => {
            let text = String::from_utf8_lossy(&r.stdout).into_owned();
            // The script itself always ends well: this is sudo, or a
            // server that runs no commands.
            let tried = !r.refused && (!text.is_empty() || matches!(r.status, None | Some(0)));
            let why = match r.stderr_text() {
                e if !e.is_empty() => e,
                _ if r.refused => "the server does not run commands".into(),
                _ => "it broke off".into(),
            };
            (text, tried, why)
        }
        Err(e) => (String::new(), true, format!("{e:#}")),
    };
    let mut answers = place_answers(&text, end);
    for tx in batch {
        let _ = tx.send(match answers.next().flatten() {
            Some((status, why)) => Placed::Said(status, why),
            None if tried => Placed::Unknown(why.clone()),
            None => Placed::NotTried(why.clone()),
        });
    }
}

/// How many files one command puts in place.
const AT_ONCE: usize = 32;

impl Checker {
    pub fn new(conn: Arc<Connection>, sudo: Option<Option<String>>) -> Self {
        Self { conn, sudo, tool: OnceCell::new(), waiting: Default::default(), runners: Arc::new(Semaphore::new(3)) }
    }

    async fn tool(&self) -> Option<&'static str> {
        *self
            .tool
            .get_or_init(|| async {
                let out = self.conn.exec("sh -c 'command -v sha256sum || command -v shasum'", None).await.ok()?;
                let found = String::from_utf8_lossy(&out.stdout).to_string();
                if found.contains("sha256sum") {
                    Some("sha256sum")
                } else if found.contains("shasum") {
                    Some("shasum -a 256")
                } else {
                    None
                }
            })
            .await
    }

    /// Copy the finished upload `part` into the existing file `target` and
    /// remove it. The server does it, and carries on if the connection goes.
    async fn copy_over(&self, part: &str, target: &str, size: u64) -> Result<()> {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        self.waiting.lock().unwrap().push_back((part.to_string(), target.to_string(), size, tx));
        // Whoever gets to run one takes along what waits by then, so many
        // small files do not need a command each.
        let answer = loop {
            tokio::select! {
                biased;
                r = &mut rx => break r.unwrap_or_else(|_| Placed::Unknown("stopped".into())),
                p = self.runners.clone().acquire_owned() => self.copy_waiting(p?).await,
            }
        };
        let (status, why) = match answer {
            Placed::Said(status, why) => (status, why),
            Placed::NotTried(why) => bail!("this try did not touch {target}: {why}"),
            Placed::Unknown(why) => {
                return Err(Broken(format!(
                    "no answer from the server while it was replacing {target} ({why}); Retry finishes it"
                ))
                .into());
            }
        };
        match status {
            0 => Ok(()),
            46 => Err(Broken(format!(
                "the server is still replacing {target} from an earlier try; Retry makes sure of it"
            ))
            .into()),
            41 => bail!("not enough space on the server; this try did not touch {target}"),
            40 => bail!("the upload was not put in the place of {target}, which this try did not touch: {why}"),
            42 => bail!("{target} cannot be written, and this try did not touch it: {why}"),
            43 => Err(Broken(format!(
                "{target} is incomplete: the server could not write all of it ({why}). The whole new version is \
                 there as {part}; Retry puts it in place"
            ))
            .into()),
            n => Err(Broken(format!("replacing {target} stopped ({n} {why}); Retry finishes it")).into()),
        }
    }

    /// Take back the upload `part`, if no command was given for it yet.
    fn withdraw(&self, part: &str) -> bool {
        let mut waiting = self.waiting.lock().unwrap();
        let before = waiting.len();
        waiting.retain(|w| w.0 != part);
        waiting.len() < before
    }

    /// After a try whose end is not known: wait until the server is done with
    /// it. Whether `target` is then the same as `local`.
    async fn settled(&self, part: &str, target: &str, local: &Path) -> Result<bool> {
        let r = self.exec(&settle_command(part)).await?;
        if r.status == Some(46) {
            return Err(Broken(format!("the server is still replacing {target}; Retry makes sure of it")).into());
        }
        let theirs = self.sha256(&[target.to_string()]).await.ok().and_then(|mut h| h.pop()).flatten();
        Ok(theirs.is_some() && theirs == Some(local_sha256(local).await?))
    }

    /// Put up to [`AT_ONCE`] finished uploads in their places with one
    /// command. It goes on by itself if the connection goes. Each one's
    /// status and errors go to who waits for them, also if the one who asks
    /// here stops waiting.
    async fn copy_waiting(&self, permit: tokio::sync::OwnedSemaphorePermit) {
        let mut batch = Vec::new();
        let mut pairs = Vec::new();
        {
            let mut waiting = self.waiting.lock().unwrap();
            let mut length = 0;
            while batch.len() < AT_ONCE && length < 16_000 {
                let Some((part, target, size, tx)) = waiting.pop_front() else { break };
                length += part.len() + target.len();
                pairs.push((part, target, size));
                batch.push(tx);
            }
        }
        if batch.is_empty() {
            return;
        }
        let end = uuid::Uuid::new_v4().simple().to_string();
        let (conn, sudo) = (self.conn.clone(), self.sudo.clone());
        let run = async move {
            let _permit = permit;
            let done = exec_as(&conn, &sudo, &place_command(&pairs, &end)).await;
            tell(batch, done, &end);
        };
        let _ = tokio::spawn(run).await;
    }

    /// Run a command, as root if this checks as root.
    async fn exec(&self, command: &str) -> Result<crate::ssh::ExecOutput> {
        exec_as(&self.conn, &self.sudo, command).await
    }

    /// The SHA-256 of each path, in order, or `None` for a file that could
    /// not be read. Fails when the server has no tool for it.
    pub async fn sha256(&self, paths: &[String]) -> Result<Vec<Option<String>>> {
        let Some(tool) = self.tool().await else { bail!("the server has neither sha256sum nor shasum") };
        let mut out = Vec::with_capacity(paths.len());
        for batch in paths.chunks(HASH_BATCH) {
            let script = format!(
                "for f do if h=$({tool} < \"$f\" 2>/dev/null); then echo \"${{h%% *}}\"; else echo -; fi; done"
            );
            let args: Vec<String> = batch.iter().map(|p| shell_quote(p)).collect();
            let r = self.exec(&format!("sh -c {} sh {}", shell_quote(&script), args.join(" "))).await?;
            let lines: Vec<String> = String::from_utf8_lossy(&r.stdout).lines().map(str::to_string).collect();
            if lines.len() != batch.len() {
                bail!("hashing on the server failed: {}", String::from_utf8_lossy(&r.stderr).trim());
            }
            out.extend(lines.into_iter().map(|l| {
                let l = l.trim().to_lowercase();
                (l.len() == 64 && l.bytes().all(|b| b.is_ascii_hexdigit())).then_some(l)
            }));
        }
        Ok(out)
    }
}

/// SHA-256 of a file on this computer.
pub async fn local_sha256(path: &Path) -> Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut f = std::fs::File::open(&path).with_context(|| format!("reading {}", path.display()))?;
        let mut h = Sha256::new();
        let mut buf = vec![0; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(hex::encode(h.finalize()))
    })
    .await?
}

async fn verify(job: &mut Job, progress: &Progress, checker: Option<&Checker>) {
    let idx: Vec<usize> =
        (0..job.files.len()).filter(|&i| job.files[i].status == Status::Done && !job.files[i].verified).collect();
    if idx.is_empty() {
        return;
    }
    let Some(checker) = checker else {
        job.unverified = Some("checksums need a shell on the server".into());
        return;
    };
    progress.set_current(&format!("Comparing checksums of {} files…", idx.len()));
    let paths: Vec<String> = idx.iter().map(|&i| job.files[i].remote.clone()).collect();
    let remote = tokio::select! {
        r = checker.sha256(&paths) => r,
        _ = progress.stopped(Duration::ZERO) => Err(anyhow::anyhow!("stopped before the checksums were compared")),
    };
    let remote = match remote {
        Ok(h) => h,
        Err(e) => {
            job.unverified = Some(format!("{e:#}"));
            return;
        }
    };
    job.unverified = None;
    let mut unreadable = 0;
    for (&i, theirs) in idx.iter().zip(remote) {
        let f = &mut job.files[i];
        let Some(theirs) = theirs else {
            unreadable += 1;
            continue;
        };
        match local_sha256(&f.local).await {
            Ok(ours) if ours == theirs => f.verified = true,
            Ok(_) => {
                f.status =
                    Status::Failed("the copy's checksum differs from the original; Retry copies it again".into());
                f.resume = false;
                f.broken = true;
                // What is there now is this copy: it may be replaced.
                f.how = How::Undecided;
                f.replaces = Some(true);
            }
            Err(e) => {
                f.status = Status::Failed(format!("{e:#}"));
                f.resume = false;
            }
        }
    }
    if unreadable > 0 {
        job.unverified = Some(match unreadable {
            1 => "1 file could not be read on the server to compare".into(),
            n => format!("{n} files could not be read on the server to compare"),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_left_half_written_is_told() {
        let mut f = FileTask::new("/x/a".into(), "/srv/a".into(), 1, None, None);
        (f.how, f.resume) = (How::Over, true);
        f.status = Status::Failed("no answer".into());
        let mut job = Job { files: vec![f], ..Default::default() };
        // The old one is whole...
        assert!(job.incomplete_on_server().is_empty());
        // ...unless putting the new one over it broke off.
        job.files[0].broken = true;
        assert_eq!(job.incomplete_on_server(), ["/srv/a"]);
    }

    #[cfg(unix)]
    #[test]
    fn uploads_are_put_in_place_each_for_itself() {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n).display().to_string();
        let read = |n: &str| std::fs::read_to_string(p(n)).ok();
        let odd = "it's 100% \u{1e}0 $(x)\n.conf";
        for (name, text) in
            [("a.part", "new a"), ("a", "old a, longer"), ("b", "old b"), ("c.part", "new c"), (odd, "old")]
        {
            std::fs::write(p(name), text).unwrap();
        }
        std::fs::create_dir(p("dir")).unwrap();
        let pairs = [
            (p("a.part"), p("a"), 5),
            // The upload is gone, or not all there: what is there must stay.
            (p("missing.part"), p("b"), 5),
            (p("c.part"), p("b"), 6),
            (p("c.part"), p("dir"), 5),
            (p("c.part"), p(odd), 5),
        ];
        let out = std::process::Command::new("sh").arg("-c").arg(place_command(&pairs, "END")).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let answers: Vec<_> = place_answers(&text, "END").collect();
        let status: Vec<_> = answers.iter().map(|a| a.as_ref().unwrap().0).collect();
        assert_eq!(status, [0, 40, 40, 40, 0], "{text}");
        assert_eq!((read("a").as_deref(), read("a.part")), (Some("new a"), None));
        assert_eq!(read("b").as_deref(), Some("old b"));
        assert_eq!(read(odd).as_deref(), Some("new c"));
        // No room for all of it: the old one is as it was, to the byte. (A
        // limit on the size of files stands in for a full disk.)
        std::fs::write(p("e.part"), "n".repeat(60_000)).unwrap();
        std::fs::write(p("e"), "old e").unwrap();
        let limited = format!("trap '' XFSZ; ulimit -f 40; {}", place_command(&[(p("e.part"), p("e"), 60_000)], "END"));
        let out = std::process::Command::new("sh").arg("-c").arg(limited).output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        assert_eq!(place_answers(&said, "END").next().flatten().unwrap().0, 41, "{said}");
        assert_eq!((read("e").as_deref(), read("e.part").map(|t| t.len())), (Some("old e"), Some(60_000)));
        // Longer, shorter, empty, and over more than a block.
        for (old, new) in [(5, 3_000_000), (3_000_000, 7), (2_500_000, 2_600_000), (9, 0), (0, 9), (4, 4u64)] {
            let text: String = (0..new).map(|i| char::from(b'a' + (i % 23) as u8)).collect();
            std::fs::write(p("f"), "#".repeat(old)).unwrap();
            std::fs::write(p("f.part"), &text).unwrap();
            let cmd = place_command(&[(p("f.part"), p("f"), new)], "END");
            let out = std::process::Command::new("sh").arg("-c").arg(cmd).output().unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            assert_eq!(place_answers(&said, "END").next().flatten().unwrap().0, 0, "{old} {new} {said}");
            assert!(read("f").as_deref() == Some(&*text) && read("f.part").is_none(), "{old} {new}");
        }
        // Through a link, the file it leads to is what is replaced.
        std::os::unix::fs::symlink(p("f"), p("link")).unwrap();
        std::fs::write(p("link.part"), "by link").unwrap();
        let cmd = place_command(&[(p("link.part"), p("link"), 7)], "END");
        assert!(std::process::Command::new("sh").arg("-c").arg(cmd).status().unwrap().success());
        assert_eq!(read("f").as_deref(), Some("by link"));
        assert!(std::fs::symlink_metadata(p("link")).unwrap().is_symlink());
        // Not writable: said so, with nothing written. Root can write
        // anything, so it asks as nobody.
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            use std::os::unix::process::CommandExt;
            let mode = |path: &str, m| std::fs::set_permissions(path, std::fs::Permissions::from_mode(m)).unwrap();
            std::fs::write(p("d.part"), "new d").unwrap();
            mode(&dir.path().display().to_string(), 0o755);
            mode(&p("d.part"), 0o644);
            mode(&p("b"), 0o444);
            let mut sh = std::process::Command::new("sh");
            if std::fs::metadata(p("b")).unwrap().uid() == 0 {
                sh.uid(65534);
            }
            let out = sh.arg("-c").arg(place_command(&[(p("d.part"), p("b"), 5)], "END")).output().unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            assert_eq!(place_answers(&said, "END").next().flatten().unwrap().0, 42, "{said}");
            assert_eq!((read("d.part").as_deref(), read("b").as_deref()), (Some("new d"), Some("old b")));
        }
        // Cut off: only whole answers count.
        let cut = &text[..text.len() - 1];
        assert_eq!(place_answers(cut, "END").count(), 4);
        let left = |e: std::io::Result<std::fs::DirEntry>| e.unwrap().path().extension().is_some_and(|x| x != "part");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().filter_map(|e| left(e).then_some(())).count(),
            1,
            "only .conf"
        );
        assert_eq!(place_answers("0 EN", "END").next(), Some(None));
    }

    /// Another try comes while the first command still copies.
    #[cfg(unix)]
    #[test]
    fn an_upload_is_put_in_place_once_at_a_time() {
        use std::process::{Command, Stdio};
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n).display().to_string();
        let read = |n: &str| std::fs::read_to_string(p(n)).ok();
        let sh = |cmd: String| {
            let mut c = Command::new("sh");
            c.arg("-c").arg(cmd).stdout(Stdio::piped());
            c
        };
        let said = |out: std::process::Output| {
            place_answers(&String::from_utf8(out.stdout).unwrap(), "END").next().flatten().unwrap().0
        };
        let place = |size| sh(place_command(&[(p("a.part"), p("a"), size)], "END"));
        // A dd that takes its time stands in for a slow disk.
        std::fs::create_dir(p("bin")).unwrap();
        let slow =
            "#!/bin/sh\ncase \"$*\" in *bs=1048576*) sleep 2;; esac\nexec /usr/bin/env PATH=/usr/bin:/bin dd \"$@\"\n";
        std::fs::write(p("bin/dd"), slow).unwrap();
        std::fs::set_permissions(p("bin/dd"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", p("bin"), std::env::var("PATH").unwrap());

        std::fs::write(p("a.part"), "first").unwrap();
        std::fs::write(p("a"), "older").unwrap();
        let first = place(5).env("PATH", &path).spawn().unwrap();
        while std::fs::exists(p("a.part")).unwrap() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // What is sent now is none of the first one's business.
        std::fs::write(p("a.part"), "2nd").unwrap();
        let second = place(3).spawn().unwrap();
        assert_eq!(said(first.wait_with_output().unwrap()), 0);
        assert_eq!(said(second.wait_with_output().unwrap()), 0);
        assert_eq!((read("a").as_deref(), read("a.part")), (Some("2nd"), None));

        // To know how it ended, one waits for the other.
        std::fs::write(p("a.part"), "third").unwrap();
        let mut third = place(5).env("PATH", &path).spawn().unwrap();
        while std::fs::exists(p("a.part")).unwrap() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(sh(settle_command(&p("a.part"))).status().unwrap().success());
        assert_eq!(read("a").as_deref(), Some("third"), "it did not wait");
        third.wait().unwrap();

        // Left over from one that is gone, whose number another has now.
        // Its upload is found again.
        let link = |to: String| std::os::unix::fs::symlink(to, p("a.part.lock")).unwrap();
        let start = std::time::Instant::now();
        link(format!("{}:1", std::process::id()));
        std::fs::write(p("a.part.now"), "4th").unwrap();
        assert!(sh(settle_command(&p("a.part"))).status().unwrap().success());
        assert_eq!(read("a.part").as_deref(), Some("4th"));
        link(format!("{}:1", std::process::id()));
        assert_eq!(said(place(3).output().unwrap()), 0);
        assert!(start.elapsed().as_secs() < 5, "held up by nobody");
        assert_eq!(read("a").as_deref(), Some("4th"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "only the file, and bin");
    }

    #[test]
    fn the_same_file_is_sent_once_at_a_time() {
        let first = Sending::start("me@h /x/.a.part".into()).unwrap();
        assert!(Sending::start("me@h /x/.a.part".into()).is_err());
        let _other = Sending::start("me@h /x/.b.part".into()).unwrap();
        drop(first);
        assert!(Sending::start("me@h /x/.a.part".into()).is_ok());
    }

    #[test]
    fn names_that_differ_in_case_only() {
        let f = |n: &str| FileTask::new(Path::new("/d").join(n), format!("/srv/{n}"), 1, None, None);
        let mut job = Job { files: vec![f("README"), f("readme"), f("other")], ..Default::default() };
        leave_out_twins(&mut job, false);
        assert_eq!(job.files.len(), 3);
        leave_out_twins(&mut job, true);
        assert_eq!(job.files.iter().map(|f| f.remote.as_str()).collect::<Vec<_>>(), ["/srv/README", "/srv/other"]);
        assert_eq!(job.skipped, ["/srv/readme (this computer cannot keep it next to README)"]);
    }

    #[test]
    fn relayed_files_keep_their_permissions() {
        let mut key = FileTask::new("/tmp/x/app/tls.key".into(), "/srv/app/tls.key".into(), 3, Some(7), Some(0o600));
        key.status = Status::Done;
        let mut failed = key.clone();
        failed.status = Status::Failed("no".into());
        let down = Job { local_dirs: vec!["/tmp/x/app".into()], files: vec![key, failed], ..Default::default() };
        let up = relay(&down, Path::new("/tmp/x"), "/opt");
        assert_eq!((up.remote_dirs, up.files.len()), (vec!["/opt/app".to_string()], 1));
        assert_eq!((up.files[0].remote.as_str(), up.files[0].mode), ("/opt/app/tls.key", Some(0o600)));
    }
}
