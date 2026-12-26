//! Remote file operations: browsing, transfers and the primitives the editor
//! builds on. Over SFTP normally, or through shell commands on servers that
//! have no SFTP subsystem (see [`crate::shellfs`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use futures::StreamExt as _;
use russh_sftp::client::SftpSession;
use russh_sftp::client::fs::Metadata;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::shellfs::{ShellFs, WriteMode};

const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// A symlink; `to_dir` says whether following it lands in a directory.
    Symlink {
        to_dir: bool,
    },
    Other,
}

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    /// Seconds since the epoch.
    pub mtime: Option<u32>,
    /// Permission bits (`0o644`), without the file type.
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

impl RemoteEntry {
    pub fn is_dir_like(&self) -> bool {
        matches!(self.kind, EntryKind::Dir | EntryKind::Symlink { to_dir: true })
    }
}

/// Shared progress for a running transfer. The UI reads it; the transfer task
/// writes it and checks `cancel` between chunks.
#[derive(Debug, Default)]
pub struct Progress {
    pub done_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub done_files: AtomicU64,
    pub total_files: AtomicU64,
    pub cancel: AtomicBool,
    /// With `cancel`: stop but keep partial files, to continue later.
    pub pause: AtomicBool,
    /// Bytes not copied again because a partial file was continued.
    pub resumed_bytes: AtomicU64,
    pub current: Mutex<String>,
}

impl Progress {
    /// How much is done (0..=1): by bytes, or by files when they are all empty.
    pub fn fraction(&self) -> f32 {
        let part = |done: &AtomicU64, total: &AtomicU64| match total.load(Ordering::Relaxed) {
            0 => None,
            n => Some((done.load(Ordering::Relaxed) as f64 / n as f64).min(1.0) as f32),
        };
        part(&self.done_bytes, &self.total_bytes).or_else(|| part(&self.done_files, &self.total_files)).unwrap_or(0.0)
    }

    pub(crate) fn check_cancel(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            bail!(crate::ssh::Cancelled);
        }
        Ok(())
    }

    /// Returns once the user has stopped this and `grace` has gone by.
    pub(crate) async fn stopped(&self, grace: std::time::Duration) {
        while self.check_cancel().is_ok() {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tokio::time::sleep(grace).await;
    }

    pub(crate) fn set_current(&self, s: &str) {
        *self.current.lock().unwrap() = s.to_string();
    }
}

#[derive(Clone)]
pub struct RemoteFs {
    b: Backend,
}

#[derive(Clone)]
enum Backend {
    Sftp(Arc<SftpSession>),
    Shell(Arc<ShellFs>),
}

/// Join remote (always `/`-separated) paths.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir == "." {
        name.to_string()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The parent of a remote path; `/` is its own parent.
pub fn parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => ".".to_string(),
    }
}

pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// `rwxr-xr-x` style.
pub fn mode_string(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

fn kind_of(m: &Metadata) -> EntryKind {
    if m.is_dir() {
        EntryKind::Dir
    } else if m.is_symlink() {
        EntryKind::Symlink { to_dir: false }
    } else if m.is_regular() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

impl RemoteFs {
    pub fn new(session: SftpSession) -> Self {
        Self { b: Backend::Sftp(Arc::new(session)) }
    }

    pub(crate) fn shell(conn: Arc<crate::ssh::Connection>) -> Self {
        Self { b: Backend::Shell(Arc::new(ShellFs::new(conn))) }
    }

    /// True when working through shell commands because SFTP is unavailable.
    pub fn is_shell(&self) -> bool {
        matches!(self.b, Backend::Shell(_))
    }

    pub async fn canonicalize(&self, path: &str) -> Result<String> {
        match &self.b {
            Backend::Sftp(s) => s.canonicalize(path).await.with_context(|| format!("resolving {path}")),
            Backend::Shell(sh) => sh.canonicalize(path).await,
        }
    }

    pub async fn home(&self) -> Result<String> {
        self.canonicalize(".").await
    }

    pub async fn stat(&self, path: &str) -> Result<Metadata> {
        match &self.b {
            Backend::Sftp(s) => s.metadata(path).await.with_context(|| format!("stat {path}")),
            Backend::Shell(sh) => sh.stat(path, true).await,
        }
    }

    async fn lstat(&self, path: &str) -> Result<Metadata> {
        match &self.b {
            Backend::Sftp(s) => s.symlink_metadata(path).await.with_context(|| format!("stat {path}")),
            Backend::Shell(sh) => sh.stat(path, false).await,
        }
    }

    pub async fn exists(&self, path: &str) -> Result<bool> {
        match &self.b {
            Backend::Sftp(s) => Ok(s.try_exists(path).await?),
            Backend::Shell(sh) => sh.exists(path).await,
        }
    }

    /// Directory listing, directories first, then by name.
    pub async fn list(&self, dir: &str) -> Result<Vec<RemoteEntry>> {
        let mut out = match &self.b {
            Backend::Sftp(s) => Self::list_sftp(s, dir).await?,
            Backend::Shell(sh) => sh.list(dir).await?,
        };
        out.sort_by(|a, b| {
            b.is_dir_like().cmp(&a.is_dir_like()).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    async fn list_sftp(s: &SftpSession, dir: &str) -> Result<Vec<RemoteEntry>> {
        let rd = s.read_dir(dir).await.with_context(|| format!("listing {dir}"))?;
        let mut out: Vec<RemoteEntry> = Vec::new();
        for e in rd {
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let path = join(dir, &name);
            let m = e.metadata();
            let kind = kind_of(&m);
            out.push(RemoteEntry {
                name,
                path,
                kind,
                size: m.size.unwrap_or(0),
                mtime: m.mtime,
                mode: m.permissions.map(|p| p & 0o7777),
                uid: m.uid,
                gid: m.gid,
            });
        }
        // Follow links once so those to directories can be opened; many at a
        // time, as each takes a round trip.
        let links: Vec<(usize, String)> = out
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e.kind, EntryKind::Symlink { .. }))
            .map(|(i, e)| (i, e.path.clone()))
            .collect();
        let dirs: Vec<(usize, bool)> = futures::stream::iter(links)
            .map(|(i, path)| async move { (i, s.metadata(path).await.is_ok_and(|t| t.is_dir())) })
            .buffer_unordered(32)
            .collect()
            .await;
        for (i, to_dir) in dirs {
            out[i].kind = EntryKind::Symlink { to_dir };
        }
        Ok(out)
    }

    /// Read a whole file, refusing anything larger than `max` bytes.
    pub async fn read(&self, path: &str, max: u64) -> Result<Vec<u8>> {
        let meta = self.stat(path).await?;
        if meta.is_dir() {
            bail!("{path} is a directory");
        }
        if let Some(size) = meta.size
            && size > max
        {
            bail!("{path} is {} — larger than the {} limit for this operation", human_size(size), human_size(max));
        }
        let mut buf = Vec::with_capacity(meta.size.unwrap_or(0) as usize);
        match &self.b {
            Backend::Sftp(s) => {
                let mut f = s.open(path).await.with_context(|| format!("opening {path}"))?;
                f.read_to_end(&mut buf).await.with_context(|| format!("reading {path}"))?;
            }
            Backend::Shell(sh) => {
                sh.read_to(path, &mut buf, None, max).await?;
            }
        }
        if buf.len() as u64 > max {
            bail!("{path} grew past the size limit while being read");
        }
        Ok(buf)
    }

    /// `len` bytes of a file starting at `offset`.
    pub async fn read_range(&self, path: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        let Backend::Sftp(s) = &self.b else { bail!("reading part of a file needs SFTP") };
        let mut f = s.open(path).await.with_context(|| format!("opening {path}"))?;
        tokio::io::AsyncSeekExt::seek(&mut f, std::io::SeekFrom::Start(offset)).await?;
        let mut buf = vec![0; len as usize];
        f.read_exact(&mut buf).await.with_context(|| format!("reading {path}"))?;
        Ok(buf)
    }

    /// Stream a file from `offset` on into `w`, counting into `progress`.
    pub(crate) async fn read_into(
        &self,
        path: &str,
        offset: u64,
        w: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
        progress: &Progress,
    ) -> Result<()> {
        let s = match &self.b {
            Backend::Sftp(s) => s,
            Backend::Shell(sh) => {
                if offset > 0 {
                    bail!("continuing a download needs SFTP");
                }
                sh.read_to(path, w, Some(progress), u64::MAX).await?;
                return Ok(());
            }
        };
        let mut src = s.open(path).await.with_context(|| format!("opening {path}"))?;
        if offset > 0 {
            tokio::io::AsyncSeekExt::seek(&mut src, std::io::SeekFrom::Start(offset)).await?;
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            progress.check_cancel()?;
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n]).await?;
            progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Write `r` into `path` from `offset` on (creating it with `mode` if it
    /// is missing), and set its modification time to `mtime` as it is
    /// closed. From 0 the file is truncated first; from further on, what
    /// follows `offset` is replaced. Returns the bytes written.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn write_from_offset(
        &self,
        path: &str,
        offset: u64,
        r: &mut (dyn tokio::io::AsyncRead + Unpin + Send),
        mode: Option<u32>,
        mtime: Option<u32>,
        began: &mut bool,
        progress: &Progress,
    ) -> Result<u64> {
        let Backend::Sftp(s) = &self.b else { bail!("writing part of a file needs SFTP") };
        let mut flags = OpenFlags::WRITE | OpenFlags::CREATE;
        if offset == 0 {
            flags |= OpenFlags::TRUNCATE;
        }
        let mut attrs = FileAttributes::empty();
        attrs.permissions = mode;
        let mut f = s
            .open_with_flags_and_attributes(path, flags, attrs)
            .await
            .with_context(|| format!("opening {path} for writing"))?;
        *began = true;
        if offset > 0 {
            tokio::io::AsyncSeekExt::seek(&mut f, std::io::SeekFrom::Start(offset)).await?;
        }
        let mut buf = vec![0u8; CHUNK];
        let mut written = 0;
        loop {
            progress.check_cancel()?;
            let n = r.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n]).await.with_context(|| format!("writing {path}"))?;
            progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            written += n as u64;
        }
        // Closing waits for every write to be acknowledged. The time is set
        // in the same round trip (requests are handled in order); a server
        // that refuses it (a file someone else owns) still gets the data.
        let mut times = FileAttributes::empty();
        times.mtime = mtime;
        times.atime = mtime;
        let (closed, _) = futures::join!(f.shutdown(), async {
            if mtime.is_some() {
                let _ = s.set_metadata(path, times).await;
            }
        });
        closed.with_context(|| format!("writing {path}"))?;
        Ok(written)
    }

    /// Shell backend: stream `r` into `path` (created with `mode` if new).
    pub(crate) async fn write_stream(
        &self,
        path: &str,
        r: &mut (dyn tokio::io::AsyncRead + Unpin + Send),
        mode: Option<u32>,
        progress: &Progress,
    ) -> Result<()> {
        match &self.b {
            Backend::Shell(sh) => sh.write_from(path, r, WriteMode::Upload(mode), Some(progress)).await,
            Backend::Sftp(_) => self.write_from_offset(path, 0, r, mode, None, &mut false, progress).await.map(drop),
        }
    }

    /// Overwrite an existing file's contents without replacing the file, so its
    /// owner, group, permissions, hard links and ACLs stay as they are.
    pub async fn overwrite(&self, path: &str, data: &[u8]) -> Result<()> {
        let s = match &self.b {
            Backend::Sftp(s) => s,
            Backend::Shell(sh) => return sh.write_from(path, &mut &data[..], WriteMode::Overwrite, None).await,
        };
        let mut f = s
            .open_with_flags(path, OpenFlags::WRITE | OpenFlags::TRUNCATE)
            .await
            .with_context(|| format!("opening {path} for writing"))?;
        f.write_all(data).await.with_context(|| format!("writing {path}"))?;
        f.flush().await?;
        let _ = f.sync_all().await; // fsync@openssh.com when the server has it
        f.shutdown().await?;
        Ok(())
    }

    /// Create a new file; fails if it exists. `mode` sets its permissions.
    pub async fn create_new(&self, path: &str, data: &[u8], mode: Option<u32>) -> Result<()> {
        let s = match &self.b {
            Backend::Sftp(s) => s,
            Backend::Shell(sh) => return sh.write_from(path, &mut &data[..], WriteMode::CreateNew(mode), None).await,
        };
        let mut attrs = FileAttributes::empty();
        attrs.permissions = mode;
        let mut f = s
            .open_with_flags_and_attributes(path, OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE, attrs)
            .await
            .with_context(|| format!("creating {path}"))?;
        f.write_all(data).await.with_context(|| format!("writing {path}"))?;
        f.flush().await?;
        f.shutdown().await?;
        Ok(())
    }

    pub async fn mkdir(&self, path: &str) -> Result<()> {
        match &self.b {
            Backend::Sftp(s) => s.create_dir(path).await.with_context(|| format!("creating directory {path}")),
            Backend::Shell(sh) => sh.mkdir(path).await,
        }
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<()> {
        match &self.b {
            Backend::Sftp(s) => s.rename(from, to).await.with_context(|| format!("renaming {from} to {to}")),
            Backend::Shell(sh) => sh.rename(from, to).await,
        }
    }

    /// Set a file's modification (and access) time, in seconds since the epoch.
    pub async fn set_mtime(&self, path: &str, mtime: u32) -> Result<()> {
        let mut attrs = FileAttributes::empty();
        attrs.mtime = Some(mtime);
        attrs.atime = Some(mtime);
        match &self.b {
            Backend::Sftp(s) => {
                s.set_metadata(path, attrs).await.with_context(|| format!("setting the time of {path}"))
            }
            Backend::Shell(sh) => sh.set_mtime(path, mtime).await,
        }
    }

    pub async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode & 0o7777);
        match &self.b {
            Backend::Sftp(s) => {
                s.set_metadata(path, attrs).await.with_context(|| format!("changing permissions of {path}"))
            }
            Backend::Shell(sh) => sh.chmod(path, mode).await,
        }
    }

    /// Delete one file or symlink; a folder is refused.
    pub async fn remove_file(&self, path: &str) -> Result<()> {
        match &self.b {
            Backend::Sftp(s) => s.remove_file(path).await.with_context(|| format!("removing {path}")),
            Backend::Shell(sh) => sh.remove_file(path).await,
        }
    }

    /// Delete an empty folder; one with anything in it is refused.
    pub async fn remove_empty_dir(&self, path: &str) -> Result<()> {
        match &self.b {
            Backend::Sftp(s) => s.remove_dir(path).await.with_context(|| format!("removing directory {path}")),
            Backend::Shell(sh) => sh.remove_empty_dir(path).await,
        }
    }

    /// Delete a file, symlink, or directory tree. Symlinks are removed, never
    /// followed.
    pub async fn remove(&self, path: &str) -> Result<()> {
        let s = match &self.b {
            Backend::Sftp(s) => s,
            Backend::Shell(sh) => return sh.remove(path).await,
        };
        let m = self.lstat(path).await?;
        if m.is_dir() {
            for e in self.list(path).await? {
                Box::pin(self.remove(&e.path)).await?;
            }
            s.remove_dir(path).await.with_context(|| format!("removing directory {path}"))?;
        } else {
            s.remove_file(path).await.with_context(|| format!("removing {path}"))?;
        }
        Ok(())
    }

    /// Total size and file count of a remote tree, for progress bars.
    async fn measure(&self, path: &str) -> Result<(u64, u64)> {
        let m = self.stat(path).await?;
        if !m.is_dir() {
            return Ok((m.size.unwrap_or(0), 1));
        }
        let (mut bytes, mut files) = (0, 0);
        for e in self.list(path).await? {
            if e.kind == EntryKind::Dir {
                let (b, f) = Box::pin(self.measure(&e.path)).await?;
                bytes += b;
                files += f;
            } else if e.kind == EntryKind::File {
                bytes += e.size;
                files += 1;
            }
        }
        Ok((bytes, files))
    }

    /// Download a file or directory tree into `local_dir`. Symlinks inside
    /// trees are skipped (following them can loop).
    pub async fn download(&self, remote: &str, local_dir: &Path, progress: &Progress) -> Result<PathBuf> {
        let (bytes, _) = self.measure(remote).await?;
        progress.total_bytes.fetch_add(bytes, Ordering::Relaxed);
        let dest = local_dir.join(local_name(file_name(remote))?);
        self.download_inner(remote, &dest, progress).await?;
        Ok(dest)
    }

    pub(crate) async fn download_inner(&self, remote: &str, dest: &Path, progress: &Progress) -> Result<()> {
        progress.check_cancel()?;
        let m = self.stat(remote).await?;
        if m.is_dir() {
            tokio::fs::create_dir_all(dest).await.with_context(|| format!("creating {}", dest.display()))?;
            for e in self.list(remote).await? {
                if matches!(e.kind, EntryKind::Dir | EntryKind::File) {
                    Box::pin(self.download_inner(&e.path, &dest.join(local_name(&e.name)?), progress)).await?;
                }
            }
            return Ok(());
        }
        progress.set_current(remote);
        let part = dest.with_file_name(format!("{}.part", dest.file_name().unwrap_or_default().to_string_lossy()));
        let mut out = tokio::fs::File::create(&part).await.with_context(|| format!("creating {}", part.display()))?;
        let mut buf = vec![0u8; CHUNK];
        let result: Result<()> = async {
            let s = match &self.b {
                Backend::Sftp(s) => s,
                Backend::Shell(sh) => {
                    sh.read_to(remote, &mut out, Some(progress), u64::MAX).await?;
                    return Ok(());
                }
            };
            let mut src = s.open(remote).await.with_context(|| format!("opening {remote}"))?;
            loop {
                progress.check_cancel()?;
                let n = src.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).await?;
                progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            out.flush().await?;
            Ok(())
        }
        .await;
        drop(out);
        if let Err(e) = result {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e.context(format!("downloading {remote}")));
        }
        tokio::fs::rename(&part, dest).await.with_context(|| format!("saving {}", dest.display()))?;
        progress.done_files.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Upload a local file or directory into `remote_dir`. Existing files are
    /// overwritten in place (keeping their permissions); new ones get the local
    /// file's permissions on Unix and the server default elsewhere.
    pub async fn upload(&self, local: &Path, remote_dir: &str, progress: &Progress) -> Result<String> {
        progress.total_bytes.fetch_add(local_size(local)?, Ordering::Relaxed);
        let name = local.file_name().context("cannot upload a path without a file name")?.to_string_lossy().to_string();
        let dest = join(remote_dir, &name);
        self.upload_inner(local, &dest, progress).await?;
        Ok(dest)
    }

    pub(crate) async fn upload_inner(&self, local: &Path, dest: &str, progress: &Progress) -> Result<()> {
        progress.check_cancel()?;
        let meta = tokio::fs::symlink_metadata(local).await?;
        if meta.is_dir() {
            if !self.exists(dest).await? {
                self.mkdir(dest).await?;
            }
            let mut rd = tokio::fs::read_dir(local).await?;
            while let Some(e) = rd.next_entry().await? {
                let ft = e.file_type().await?;
                if ft.is_dir() || ft.is_file() {
                    let name = e.file_name().to_string_lossy().to_string();
                    Box::pin(self.upload_inner(&e.path(), &join(dest, &name), progress)).await?;
                }
            }
            return Ok(());
        }
        progress.set_current(dest);
        let s = match &self.b {
            Backend::Sftp(s) => s,
            Backend::Shell(sh) => {
                let mut src =
                    tokio::fs::File::open(local).await.with_context(|| format!("opening {}", local.display()))?;
                sh.write_from(dest, &mut src, WriteMode::Upload(local_mode(&meta)), Some(progress)).await?;
                progress.done_files.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        };
        let exists = self.exists(dest).await?;
        let mut f = if exists {
            s.open_with_flags(dest, OpenFlags::WRITE | OpenFlags::TRUNCATE).await
        } else {
            let mut attrs = FileAttributes::empty();
            attrs.permissions = local_mode(&meta);
            s.open_with_flags_and_attributes(dest, OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE, attrs)
                .await
        }
        .with_context(|| format!("opening {dest} for writing"))?;
        let mut src = tokio::fs::File::open(local).await.with_context(|| format!("opening {}", local.display()))?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            progress.check_cancel()?;
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n]).await.with_context(|| format!("writing {dest}"))?;
            progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        f.flush().await?;
        f.shutdown().await?;
        progress.done_files.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// A remote file name that is safe to use as one local path component. The
/// name comes from the server, so a hostile one like `../../.bashrc` must not
/// be able to write outside the download folder.
pub fn local_name(name: &str) -> Result<&str> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
        || (cfg!(windows) && (name.contains([':', '<', '>', '"', '|', '?', '*']) || name.ends_with([' ', '.'])));
    if bad {
        bail!("refusing to save a file with the unsafe name {name:?} on this computer");
    }
    Ok(name)
}

fn local_size(path: &Path) -> Result<u64> {
    let m = std::fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if m.is_dir() {
        let mut total = 0;
        for e in std::fs::read_dir(path)? {
            total += local_size(&e?.path())?;
        }
        Ok(total)
    } else if m.is_file() {
        Ok(m.len())
    } else {
        Ok(0)
    }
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

pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_counts_files_when_they_are_empty() {
        let p = Progress::default();
        assert_eq!(p.fraction(), 0.0);
        p.total_files.store(4, Ordering::Relaxed);
        p.done_files.store(1, Ordering::Relaxed);
        assert_eq!(p.fraction(), 0.25);
        p.total_bytes.store(10, Ordering::Relaxed);
        p.done_bytes.store(5, Ordering::Relaxed);
        assert_eq!(p.fraction(), 0.5);
    }

    #[test]
    fn path_helpers() {
        assert_eq!(join("/etc", "hosts"), "/etc/hosts");
        assert_eq!(join("/", "etc"), "/etc");
        assert_eq!(parent("/etc/nginx/"), "/etc");
        assert_eq!(parent("/etc"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(file_name("/etc/nginx/nginx.conf"), "nginx.conf");
    }

    #[test]
    fn hostile_names_are_refused() {
        for bad in ["..", ".", "", "../../.bashrc", "a/b", "a\\b", "nul\0byte"] {
            assert!(local_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(local_name("nginx.conf").unwrap(), "nginx.conf");
        assert_eq!(local_name("..hidden").unwrap(), "..hidden");
    }

    #[test]
    fn formatting() {
        assert_eq!(mode_string(0o754), "rwxr-xr--");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
    }
}
