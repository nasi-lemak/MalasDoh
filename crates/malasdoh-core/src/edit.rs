//! Editing a remote file safely.
//!
//! The rules, in order:
//! 1. Never overwrite a change you have not seen. Before saving, the file is
//!    read again and compared with what was opened; if someone (or something,
//!    like a config-management run) changed it, the save stops and shows both.
//! 2. Always keep the original. Every save first stores the previous contents
//!    on this machine, and optionally next to the file on the server.
//! 3. Change only the contents. The file is rewritten in place, so its owner,
//!    group, mode, hard links and ACLs are untouched, and line endings, BOM and
//!    final newline stay as they were (see [`crate::text`]). The server does
//!    the writing, from a copy sent beforehand, and puts the old contents back
//!    if it fails (see [`crate::guarded`]).
//! 4. Check the result. After writing, the file is read back and must match.
//!
//! Files only root can write are edited through `sudo` ([`Access::Sudo`]): read
//! with `sudo cat`, written by uploading to a private temp file and having
//! `sudo` copy it into place. The password goes to sudo's stdin and nowhere else.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::guarded::ReplaceError;
use crate::sftp::{RemoteFs, file_name, join, parent};
use crate::ssh::{Connection, shell_quote};
use crate::text::{self, Encoding, TextFormat};
use crate::validate::{CheckOutcome, CheckWhen, ValidationRule, builtin_check, command_for};

/// Files bigger than this are not opened in the editor.
pub const MAX_EDIT_SIZE: u64 = 20 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Sftp,
    /// Through `sudo`. `password` is `None` when sudo needs none (NOPASSWD).
    Sudo {
        password: Option<String>,
    },
}

impl Access {
    pub fn is_sudo(&self) -> bool {
        matches!(self, Access::Sudo { .. })
    }
}

/// How the editor reaches the server. Cheap to clone into background tasks.
#[derive(Clone)]
pub struct RemoteIo {
    pub fs: RemoteFs,
    pub conn: Arc<Connection>,
    pub access: Access,
}

#[derive(Debug, Error)]
pub enum SaveError {
    #[error("the file changed on the server since you opened it")]
    Conflict { current: Vec<u8> },
    #[error("the file was deleted on the server since you opened it")]
    Deleted,
    /// The config check failed. With `rolled_back`, the original is back on the
    /// server; otherwise nothing was written.
    #[error("{rule} check failed{}:\n{output}", if *.rolled_back { "; the original was put back" } else { "; nothing was written" })]
    ValidationFailed { rule: String, output: String, rolled_back: bool },
    #[error("{rule} check failed and putting the original back ALSO failed: {error}. A local backup is at {}", .backup.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "—".into()))]
    RollbackFailed { rule: String, error: String, backup: Option<PathBuf> },
    #[error("the file on the server does not match what was written (a local backup was kept at {})", .backup.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "—".into()))]
    VerifyFailed { backup: Option<PathBuf> },
    /// The save was cut short after writing began (the connection dropped, the
    /// disk filled up): the server has the new version, part of it, or the
    /// original, and only looking again ([`RemoteIo::settle`]) can tell.
    #[error("{stage}: {error}")]
    Unconfirmed { stage: Stage, error: String, backup: Option<PathBuf> },
}

/// How far an unconfirmed save got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Writing,
    /// Written; not read back.
    ReadingBack,
    /// Written, and read back as sent; its config check did not finish.
    Checking,
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Stage::Writing => "interrupted while the file was being written",
            Stage::ReadingBack => "the file was written, but could not be read back to verify it",
            Stage::Checking => "the file was written and verified, but its check did not finish",
        })
    }
}

/// What an unconfirmed save turned out to have left on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// The new version, whole.
    Written,
    /// The version from before the save.
    Original,
    /// Something else: part of the new version, or someone else's edit.
    Other(Vec<u8>),
    Missing,
}

#[derive(Debug, Error)]
pub enum SudoError {
    #[error("sudo needs a password")]
    PasswordRequired,
    #[error("sudo: {0}")]
    Failed(String),
}

/// An open remote file.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EditSession {
    pub path: String,
    pub format: TextFormat,
    /// The text as opened (or as last saved), `\n` line endings.
    pub base_text: String,
    pub(crate) base_hash: [u8; 32],
    pub size: u64,
    /// Its permissions when opened, in case it has to be made again.
    #[serde(default)]
    pub mode: Option<u32>,
}

impl EditSession {
    /// `path` with the contents it was opened with.
    pub fn new(path: &str, bytes: &[u8]) -> Result<Self> {
        Self::new_as(path, bytes, Encoding::Utf8)
    }

    fn new_as(path: &str, bytes: &[u8], encoding: Encoding) -> Result<Self> {
        let (text, format) = text::decode_as(bytes, encoding).with_context(|| format!("cannot edit {path}"))?;
        Ok(Self {
            path: path.to_string(),
            format,
            base_text: text,
            base_hash: sha256(bytes),
            size: bytes.len() as u64,
            mode: None,
        })
    }

    /// Treat `current` (the server's bytes now) as what was opened, e.g. after
    /// merging the user's edits onto someone else's newer version. Fails if it
    /// is not editable text.
    pub fn rebase(&mut self, current: &[u8]) -> Result<()> {
        let (text, format) = self.decode(current)?;
        self.base_text = text;
        self.format = format;
        self.base_hash = sha256(current);
        self.size = current.len() as u64;
        Ok(())
    }

    /// Another version of this file, read the way this one was.
    pub fn decode(&self, bytes: &[u8]) -> Result<(String, TextFormat), text::NotText> {
        text::decode_as(bytes, self.format.encoding)
    }

    /// The bytes that saving `text` puts on the server.
    pub fn encode(&self, text: &str) -> Result<Vec<u8>, text::Unmappable> {
        text::encode(text, &self.format)
    }

    /// Does `text` differ from what is on the server (as far as we know)?
    pub fn is_modified(&self, text: &str) -> bool {
        text != self.base_text
    }
}

#[derive(Debug, Clone, Default)]
pub struct SaveOptions {
    /// Directory for local backups (normally `AppPaths::backups_dir()` plus the
    /// host). `None` skips local backups; the app always passes one.
    pub local_backup_dir: Option<PathBuf>,
    /// Also copy the original to `<file>.bak-<timestamp>` on the server.
    pub remote_backup: bool,
    /// Save although the file is not the version that was opened.
    pub over: Over,
    /// Check the config as part of saving (see [`crate::validate`]).
    pub validation: Option<ValidationRule>,
}

/// What a save may replace, besides the version that was opened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Over {
    #[default]
    Nothing,
    /// This newer version, which the user has seen. If it changed yet again,
    /// the save stops and shows that one.
    Seen(Vec<u8>),
    /// Nothing: the file was deleted, and is made again.
    Deleted,
}

#[derive(Debug, Clone)]
pub struct SaveReport {
    pub bytes: usize,
    pub local_backup: Option<PathBuf>,
    pub remote_backup: Option<String>,
    pub check: Option<CheckReport>,
    /// The text that was replaced (what the server had just before), for the
    /// change journal. Lossy if it was not valid text.
    pub previous: String,
}

#[derive(Debug, Clone)]
pub struct CheckReport {
    pub rule: String,
    pub outcome: CheckOutcome,
    /// The reload command's success and output, if one ran.
    pub reload: Option<(bool, String)>,
    /// What a self-explaining check said when it passed or could not run
    /// (e.g. "needs a restart: shared_buffers").
    pub note: Option<String>,
}

pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn timestamp() -> String {
    let fmt = time::macros::format_description!("[year][month][day]-[hour][minute][second]Z");
    time::OffsetDateTime::now_utc().format(&fmt).unwrap_or_else(|_| "unknown-time".into())
}

impl RemoteIo {
    /// Read a file's raw bytes. Returns `None` if it does not exist.
    pub async fn read_bytes(&self, path: &str) -> Result<Option<Vec<u8>>> {
        match &self.access {
            Access::Sftp => {
                if !self.fs.exists(path).await? {
                    return Ok(None);
                }
                Ok(Some(self.fs.read(path, MAX_EDIT_SIZE).await?))
            }
            Access::Sudo { password } => {
                let q = shell_quote(path);
                // Print a marker for "missing" so a deleted file is not confused
                // with a permission problem.
                let cmd = format!(
                    "sudo -S -p '' -- sh -c 'if [ -e \"$1\" ]; then exec cat -- \"$1\"; else echo MALASDOH-MISSING >&2; exit 3; fi' sh {q}"
                );
                let out = self.sudo(&cmd, password.as_deref()).await?;
                if out.status == Some(3) && out.stderr_text().contains("MALASDOH-MISSING") {
                    return Ok(None);
                }
                if !out.success() {
                    return Err(sudo_error(&out).into());
                }
                if out.stdout.len() as u64 > MAX_EDIT_SIZE {
                    bail!("{path} is larger than the editor's size limit");
                }
                Ok(Some(out.stdout))
            }
        }
    }

    pub(crate) async fn sudo(&self, cmd: &str, password: Option<&str>) -> Result<crate::ssh::ExecOutput> {
        // `-S` reads the password from stdin. When sudo needs no password the
        // line is simply never read, because the command reads files, not stdin.
        let stdin = password.map(|p| format!("{p}\n").into_bytes()).unwrap_or_default();
        self.conn.exec(cmd, Some(&stdin)).await
    }

    pub(crate) async fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        match &self.access {
            Access::Sftp => self.fs.overwrite(path, data).await,
            Access::Sudo { password } => {
                let tmp = self.private_temp_path().await?;
                self.fs.create_new(&tmp, data, Some(0o600)).await?;
                let cmd = format!(
                    "sudo -S -p '' -- sh -c 'cat -- \"$1\" > \"$2\"' sh {} {}",
                    shell_quote(&tmp),
                    shell_quote(path)
                );
                let result = self.sudo(&cmd, password.as_deref()).await;
                let _ = self.fs.remove(&tmp).await;
                let out = result?;
                if !out.success() {
                    return Err(sudo_error(&out).into());
                }
                Ok(())
            }
        }
    }

    /// Create a file that must not exist yet, as this access's user.
    /// [`Self::create_new`], then reads it back: what is said to be there is.
    /// An error says when a part of it may be there.
    pub async fn create_checked(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        let made = self.create_new(path, data, mode).await;
        match (made, self.read_bytes(path).await) {
            (_, Ok(Some(now))) if now == data => Ok(()),
            (Ok(()), Ok(_)) => bail!("{path} was written, but does not read back the same: look at it before using it"),
            (Ok(()), Err(e)) => Err(e.context(format!("{path} was written, but could not be read back to check it"))),
            (Err(e), Ok(None)) => Err(e),
            (Err(e), Ok(Some(now))) if !data.starts_with(&now) => Err(e),
            (Err(e), _) => {
                Err(e.context(format!("a part of {path} may have been written: look at it before using it")))
            }
        }
    }

    pub async fn create_new(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        match &self.access {
            Access::Sftp => self.fs.create_new(path, data, Some(mode)).await,
            Access::Sudo { password } => {
                let tmp = self.private_temp_path().await?;
                self.fs.create_new(&tmp, data, Some(0o600)).await?;
                // noclobber: the redirect fails if the file appeared meanwhile.
                let cmd = format!(
                    "sudo -S -p '' -- sh -c 'set -C; cat -- \"$1\" > \"$2\" && chmod {mode:o} \"$2\"' sh {} {}",
                    shell_quote(&tmp),
                    shell_quote(path)
                );
                let result = self.sudo(&cmd, password.as_deref()).await;
                let _ = self.fs.remove(&tmp).await;
                let out = result?;
                if !out.success() {
                    return Err(sudo_error(&out).into());
                }
                Ok(())
            }
        }
    }

    async fn private_temp_path(&self) -> Result<String> {
        let home = self.fs.home().await?;
        Ok(join(&home, &format!(".malasdoh-upload-{}", uuid::Uuid::new_v4().simple())))
    }

    async fn remote_backup(&self, path: &str, original: &[u8]) -> Result<String> {
        let backup = join(&parent(path), &format!("{}.bak-{}", file_name(path), timestamp()));
        match &self.access {
            Access::Sftp => {
                let mode = self.fs.stat(path).await.ok().and_then(|m| m.permissions).map(|p| p & 0o7777);
                self.fs.create_new(&backup, original, mode).await?;
            }
            Access::Sudo { password } => {
                let cmd = format!("sudo -S -p '' -- cp -p -- {} {}", shell_quote(path), shell_quote(&backup));
                let out = self.sudo(&cmd, password.as_deref()).await?;
                if !out.success() {
                    return Err(sudo_error(&out).into());
                }
            }
        }
        Ok(backup)
    }

    /// Check that sudo works with the given password (or without one).
    pub async fn check_sudo(conn: &Connection, password: Option<&str>) -> Result<()> {
        let stdin = password.map(|p| format!("{p}\n").into_bytes()).unwrap_or_default();
        let out = conn.exec("sudo -S -p '' -- true", Some(&stdin)).await?;
        if out.success() { Ok(()) } else { Err(sudo_error(&out).into()) }
    }

    /// Open a file for editing.
    pub async fn open(&self, path: &str) -> Result<EditSession> {
        self.open_as(path, Encoding::Utf8).await
    }

    /// Open a file that is not Unicode as what the user says it is.
    pub async fn open_as(&self, path: &str, encoding: Encoding) -> Result<EditSession> {
        let bytes = self.read_bytes(path).await?.with_context(|| format!("{path} does not exist"))?;
        let mut s = EditSession::new_as(path, &bytes, encoding)?;
        s.mode = self.fs.stat(path).await.ok().and_then(|m| m.permissions).map(|p| p & 0o7777);
        Ok(s)
    }

    /// What is on the server now, compared with what was opened.
    pub async fn remote_state(&self, s: &EditSession) -> Result<RemoteState> {
        Ok(match self.read_bytes(&s.path).await? {
            None => RemoteState::Deleted,
            Some(b) if sha256(&b) == s.base_hash => RemoteState::Unchanged,
            Some(b) => RemoteState::Changed(b),
        })
    }

    /// Save `new_text`. On success the session's base becomes the new text.
    pub async fn save(&self, s: &mut EditSession, new_text: &str, opts: &SaveOptions) -> Result<SaveReport> {
        let new_bytes = s.encode(new_text)?;
        let mut there = false;
        let original = match (self.remote_state(s).await?, &opts.over) {
            (RemoteState::Unchanged, _) => s.encode(&s.base_text)?,
            (RemoteState::Changed(current), Over::Seen(seen)) if current == *seen => current,
            // An earlier save that was cut short did get there.
            (RemoteState::Changed(current), _) if current == new_bytes => {
                there = true;
                s.encode(&s.base_text)?
            }
            (RemoteState::Changed(current), _) => return Err(SaveError::Conflict { current }.into()),
            (RemoteState::Deleted, Over::Deleted) => return self.save_again(s, new_text, new_bytes, opts).await,
            (RemoteState::Deleted, _) => return Err(SaveError::Deleted.into()),
        };

        let local_backup = match &opts.local_backup_dir {
            Some(dir) => Some(write_local_backup(dir, &s.path, &original)?),
            None => None,
        };
        let remote_backup = if opts.remote_backup { Some(self.remote_backup(&s.path, &original).await?) } else { None };

        let rule = opts.validation.as_ref();
        let mut outcome = None;
        if let Some(r) = rule.filter(|r| r.when == CheckWhen::BeforeWrite) {
            outcome = Some(self.check_before(r, &s.path, &new_bytes).await?);
        }

        let unconfirmed = |stage, e: anyhow::Error| SaveError::Unconfirmed {
            stage,
            error: format!("{e:#}"),
            backup: local_backup.clone(),
        };
        let written = if there { Ok(()) } else { self.replace_contents(&s.path, &original, &new_bytes).await };
        match written {
            Ok(()) => {}
            // Changed since it was read above, while the check or the backup
            // ran: nobody has seen that version yet.
            Err(ReplaceError::Changed) => {
                return Err(match self.read_bytes(&s.path).await? {
                    Some(current) => SaveError::Conflict { current }.into(),
                    None => SaveError::Deleted.into(),
                });
            }
            Err(ReplaceError::Untouched(e)) => return Err(e),
            Err(ReplaceError::Restored(e)) => {
                return Err(e.context("writing failed part way, and the original was put back"));
            }
            Err(ReplaceError::Damaged { error, kept }) => {
                let error = match kept {
                    Some(k) => error.context(format!("the original could not be put back; it is on the server as {k}")),
                    None => error,
                };
                return Err(unconfirmed(Stage::Writing, error).into());
            }
            // It may have been written all the same.
            Err(ReplaceError::Unknown(e)) => match self.read_bytes(&s.path).await {
                Ok(Some(now)) if now == new_bytes => {}
                _ => return Err(unconfirmed(Stage::Writing, e).into()),
            },
        }

        let written = match self.read_bytes(&s.path).await {
            Ok(b) => b.unwrap_or_default(),
            Err(e) => return Err(unconfirmed(Stage::ReadingBack, e).into()),
        };
        if sha256(&written) != sha256(&new_bytes) {
            return Err(SaveError::VerifyFailed { backup: local_backup }.into());
        }

        if let Some(r) = rule.filter(|r| r.when == CheckWhen::AfterWrite) {
            let out = match self.check_after(r, &s.path).await {
                Ok(out) => out,
                Err(e) => return Err(unconfirmed(Stage::Checking, e).into()),
            };
            match classify(&out) {
                Ok(o) => outcome = Some(o),
                Err(output) => {
                    // Put the original back, and make sure it really is back.
                    // If somebody changed the file while the check ran, that
                    // is theirs to keep.
                    let restored = async {
                        self.replace_contents(&s.path, &new_bytes, &original).await.map_err(why)?;
                        let now = self.read_bytes(&s.path).await?.unwrap_or_default();
                        if sha256(&now) != sha256(&original) {
                            bail!("the restored file does not match the original");
                        }
                        anyhow::Ok(())
                    }
                    .await;
                    if let Err(e) = restored {
                        return Err(SaveError::RollbackFailed {
                            rule: r.name.clone(),
                            error: format!("{e:#}"),
                            backup: local_backup,
                        }
                        .into());
                    }
                    // The server has `original` again; if that is not what the
                    // editor was based on (a forced save), rebase onto it.
                    let _ = s.rebase(&original);
                    return Err(SaveError::ValidationFailed { rule: r.name.clone(), output, rolled_back: true }.into());
                }
            }
        }

        let check = match (rule, outcome) {
            (Some(r), Some(outcome)) => {
                let reload = if r.reload.trim().is_empty() || matches!(outcome, CheckOutcome::Unavailable { .. }) {
                    None
                } else {
                    // The file is saved and checked by now, whatever this says.
                    Some(match self.run(&command_for(&r.reload, &s.path)).await {
                        Ok(out) => (out.success(), combined(&out)),
                        Err(e) => (false, format!("{e:#}")),
                    })
                };
                let note = match &outcome {
                    CheckOutcome::Passed { output } | CheckOutcome::Unavailable { output }
                        if crate::validate::speaks_for_itself(&r.check) && !output.trim().is_empty() =>
                    {
                        Some(output.trim().to_string())
                    }
                    _ => None,
                };
                Some(CheckReport { rule: r.name.clone(), outcome, reload, note })
            }
            _ => None,
        };

        s.base_text = s.decode(&new_bytes).map(|(t, _)| t).unwrap_or_else(|_| new_text.to_string());
        s.base_hash = sha256(&new_bytes);
        s.size = new_bytes.len() as u64;
        let previous =
            s.decode(&original).map(|(t, _)| t).unwrap_or_else(|_| String::from_utf8_lossy(&original).into());
        Ok(SaveReport { bytes: new_bytes.len(), local_backup, remote_backup, check, previous })
    }

    /// Run the check on the file just written. A connection lost meanwhile
    /// is an error, not a failed check.
    async fn check_after(&self, r: &ValidationRule, path: &str) -> Result<crate::ssh::ExecOutput> {
        let out = self.run(&command_for(&r.check, path)).await?;
        if out.status.is_none() && self.conn.is_closed() {
            bail!("the connection was lost");
        }
        Ok(out)
    }

    /// Write a file that was deleted since it was opened, as a new one (its
    /// owner and permissions went with it).
    async fn save_again(
        &self,
        s: &mut EditSession,
        new_text: &str,
        new_bytes: Vec<u8>,
        opts: &SaveOptions,
    ) -> Result<SaveReport> {
        let rule = opts.validation.as_ref();
        let before = rule.filter(|r| r.when == CheckWhen::BeforeWrite);
        let outcome = match before {
            Some(r) => Some(self.check_before(r, &s.path, &new_bytes).await?),
            None => None,
        };
        let unconfirmed =
            |stage, e: anyhow::Error| SaveError::Unconfirmed { stage, error: format!("{e:#}"), backup: None };
        if let Err(e) = self.create_new(&s.path, &new_bytes, s.mode.unwrap_or(0o644)).await {
            match self.read_bytes(&s.path).await {
                Ok(None) => return Err(e),
                Ok(Some(now)) if now == new_bytes => {}
                // Made by someone else just now, or cut short.
                Ok(Some(now)) if !new_bytes.starts_with(&now) => {
                    return Err(SaveError::Conflict { current: now }.into());
                }
                _ => return Err(unconfirmed(Stage::Writing, e).into()),
            }
        }
        match self.read_bytes(&s.path).await {
            Ok(Some(b)) if b == new_bytes => {}
            Ok(_) => return Err(SaveError::VerifyFailed { backup: None }.into()),
            Err(e) => return Err(unconfirmed(Stage::ReadingBack, e).into()),
        }
        let after = rule.filter(|r| r.when == CheckWhen::AfterWrite);
        let outcome = match after {
            None => outcome,
            Some(r) => match self.check_after(r, &s.path).await {
                Err(e) => return Err(unconfirmed(Stage::Checking, e).into()),
                Ok(out) => match classify(&out) {
                    Ok(o) => Some(o),
                    // As it was before: no file.
                    Err(output) => {
                        if self.read_bytes(&s.path).await?.is_some_and(|now| now != new_bytes) {
                            let error = "somebody changed it meanwhile, so it was not removed".into();
                            return Err(SaveError::RollbackFailed { rule: r.name.clone(), error, backup: None }.into());
                        }
                        let gone = self.run(&format!("rm -f -- {}", shell_quote(&s.path))).await;
                        if !gone.as_ref().is_ok_and(|o| o.success()) {
                            let error = gone.map(|o| o.stderr_text()).unwrap_or_else(|e| format!("{e:#}"));
                            return Err(SaveError::RollbackFailed { rule: r.name.clone(), error, backup: None }.into());
                        }
                        return Err(
                            SaveError::ValidationFailed { rule: r.name.clone(), output, rolled_back: true }.into()
                        );
                    }
                },
            },
        };
        let check = rule.zip(outcome).map(|(r, outcome)| CheckReport {
            rule: r.name.clone(),
            outcome,
            reload: None,
            note: (!r.reload.trim().is_empty()).then(|| "The file is new, so nothing was reloaded.".into()),
        });
        let _ = s.rebase(&new_bytes);
        s.base_text = new_text.to_string();
        Ok(SaveReport {
            bytes: new_bytes.len(),
            local_backup: None,
            remote_backup: None,
            check,
            previous: String::new(),
        })
    }

    /// Write `original` (a backup's bytes) back over whatever the file holds
    /// now, after a save that went wrong, and check it is there. What it
    /// replaces is kept in `backups` first. The session is then based on it.
    pub async fn put_back(&self, s: &mut EditSession, original: &[u8], backups: &Path) -> Result<Option<PathBuf>> {
        let now = self.read_bytes(&s.path).await?;
        let kept = match &now {
            Some(b) if b != original => Some(write_local_backup(backups, &s.path, b)?),
            _ => None,
        };
        match &now {
            None => self.create_new(&s.path, original, s.mode.unwrap_or(0o644)).await?,
            Some(b) if b == original => {}
            Some(b) => self.replace_contents(&s.path, b, original).await.map_err(why)?,
        }
        if self.read_bytes(&s.path).await?.as_deref() != Some(original) {
            bail!("{} was written, but reading it back did not match", s.path);
        }
        s.rebase(original)?;
        Ok(kept)
    }

    /// After [`SaveError::Unconfirmed`]: what is on the server now? `text` is
    /// what was being saved. When it is there whole, the session's base
    /// becomes it, as after a save.
    pub async fn settle(&self, s: &mut EditSession, text: &str) -> Result<Settled> {
        let new_bytes = s.encode(text)?;
        Ok(match self.read_bytes(&s.path).await? {
            None => Settled::Missing,
            Some(b) if b == new_bytes => {
                s.rebase(&b)?;
                Settled::Written
            }
            Some(b) if sha256(&b) == s.base_hash => Settled::Original,
            Some(b) => Settled::Other(b),
        })
    }

    /// Run a shell command on the server, through sudo when editing as root.
    pub async fn run(&self, command: &str) -> Result<crate::ssh::ExecOutput> {
        match &self.access {
            Access::Sftp => self.conn.exec(command, None).await,
            Access::Sudo { password } => {
                self.sudo(&format!("sudo -S -p '' -- sh -c {}", shell_quote(command)), password.as_deref()).await
            }
        }
    }

    /// Check new contents without touching the real file.
    async fn check_before(&self, r: &ValidationRule, path: &str, new_bytes: &[u8]) -> Result<CheckOutcome> {
        let fail = |output: String| SaveError::ValidationFailed { rule: r.name.clone(), output, rolled_back: false };
        if let Some(result) = builtin_check(r.check.trim(), &String::from_utf8_lossy(new_bytes)) {
            return match result {
                Ok(()) => Ok(CheckOutcome::Passed { output: "syntax OK".into() }),
                Err(e) => Err(fail(e).into()),
            };
        }
        // Same file name, so tools that care about the extension still work.
        let tmp = join(
            &self.fs.home().await?,
            &format!(".malasdoh-check-{}-{}", uuid::Uuid::new_v4().simple(), file_name(path)),
        );
        self.fs.create_new(&tmp, new_bytes, Some(0o600)).await?;
        let out = self.run(&command_for(&r.check, &tmp)).await;
        let _ = self.fs.remove(&tmp).await;
        // Tools print the temp name; show the real one instead.
        classify(&out?).map_err(|o| fail(o.replace(&tmp, path)).into())
    }
}

/// A write that failed, in words, where the caller does not tell them apart.
fn why(e: ReplaceError) -> anyhow::Error {
    match e {
        ReplaceError::Changed => {
            anyhow::anyhow!("the file was changed by someone else meanwhile; it was left as it is")
        }
        ReplaceError::Untouched(e) => e,
        ReplaceError::Restored(e) => e.context("writing failed part way; the file is as it was before that"),
        ReplaceError::Damaged { error, kept: Some(k) } => {
            error.context(format!("the file may be incomplete; what it held before is on the server as {k}"))
        }
        ReplaceError::Damaged { error, kept: None } => error.context("the file may be incomplete"),
        ReplaceError::Unknown(e) => e.context("the file may or may not have been written"),
    }
}

fn combined(out: &crate::ssh::ExecOutput) -> String {
    let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = out.stderr_text();
    if !err.is_empty() {
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str(&err);
    }
    s
}

/// Pass, "not installed", or the failure output.
fn classify(out: &crate::ssh::ExecOutput) -> std::result::Result<CheckOutcome, String> {
    let output = combined(out);
    match out.status {
        Some(0) => Ok(CheckOutcome::Passed { output }),
        Some(127) => Ok(CheckOutcome::Unavailable { output }),
        Some(s) => Err(if output.is_empty() { format!("exit status {s}") } else { output }),
        None => Err(if output.is_empty() { "the check was killed".into() } else { output }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteState {
    Unchanged,
    Changed(Vec<u8>),
    Deleted,
}

pub(crate) fn sudo_error(out: &crate::ssh::ExecOutput) -> SudoError {
    let msg = out.stderr_text();
    let lower = msg.to_lowercase();
    if lower.contains("password is required") || lower.contains("incorrect password") || lower.contains("try again") {
        SudoError::PasswordRequired
    } else if msg.is_empty() {
        SudoError::Failed(format!(
            "command exited with status {}",
            out.status.map(|s| s.to_string()).unwrap_or_else(|| "unknown".into())
        ))
    } else {
        SudoError::Failed(msg)
    }
}

/// Where local backups of `remote_path` live under a host's backup directory.
pub fn backup_dir_for(host_dir: &Path, remote_path: &str) -> PathBuf {
    let mut dir = host_dir.to_path_buf();
    for part in parent(remote_path).split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..") {
        dir.push(sanitize(part));
    }
    dir
}

/// Directory name for a host's backups: `host` or `host_2222`.
///
/// The same private address behind two jump hosts or proxies is two servers:
/// `route` (empty when reached directly) keeps their backups apart.
pub fn route_backup_dir(backups_root: &Path, host: &str, port: u16, route: &str) -> PathBuf {
    let dir = host_backup_dir(backups_root, host, port);
    if route.is_empty() {
        return dir;
    }
    let hash = hex::encode(&Sha256::digest(route.as_bytes())[..4]);
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(format!("{ROUTE}{hash}"));
    dir.with_file_name(name)
}

/// Between a host's name and its route's: no host name has it.
const ROUTE: &str = "~";

pub fn host_backup_dir(backups_root: &Path, host: &str, port: u16) -> PathBuf {
    let name = if port == 22 { sanitize(host) } else { format!("{}_{port}", sanitize(host)) };
    backups_root.join(name)
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\') || c.is_control() { '_' } else { c })
        .collect()
}

/// Keeps `original` (the contents of `remote_path`) under `host_dir`,
/// named after the file and the time.
pub fn write_local_backup(host_dir: &Path, remote_path: &str, original: &[u8]) -> Result<PathBuf> {
    let dir = backup_dir_for(host_dir, remote_path);
    crate::paths::create_private_dir(&dir).with_context(|| format!("creating backup folder {}", dir.display()))?;
    let stem = format!("{}.{}", sanitize(file_name(remote_path)), timestamp());
    let mut path = dir.join(&stem);
    // Two saves in the same second must not overwrite each other's backup.
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}"));
        n += 1;
    }
    crate::paths::write_private(&path, original).with_context(|| format!("writing backup {}", path.display()))?;
    Ok(path)
}

/// When a backup was made (seconds since the epoch), from its name.
pub fn backup_time(backup: &Path) -> Option<i64> {
    let name = backup.file_name()?.to_str()?;
    parse_stamp(&name.rsplit('.').next()?.split('-').take(2).collect::<Vec<_>>().join("-"))
}

fn parse_stamp(stamp: &str) -> Option<i64> {
    let fmt = time::macros::format_description!("[year][month][day]-[hour][minute][second]Z");
    Some(time::PrimitiveDateTime::parse(stamp, &fmt).ok()?.assume_utc().unix_timestamp())
}

/// The backups on this computer.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StoredBackups {
    pub files: usize,
    pub bytes: u64,
    /// Those made before the time asked for, except each file's newest: with
    /// their sizes.
    pub old: Vec<(PathBuf, u64)>,
}

/// What backups there are under `backups_root`, and which were made before
/// `before` (seconds since the epoch). Anything that is not named like a
/// backup is left out, and links are not followed.
pub fn stored_backups(backups_root: &Path, before: i64) -> StoredBackups {
    let mut out = StoredBackups::default();
    let mut dirs = vec![backups_root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let mut files: std::collections::BTreeMap<String, Vec<(i64, PathBuf, u64)>> = Default::default();
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(meta) = e.metadata() else { continue };
            let path = e.path();
            if meta.is_dir() {
                dirs.push(path);
            } else if meta.is_file()
                && let Some(at) = backup_time(&path)
                && let Some((name, _)) = e.file_name().to_str().and_then(|n| n.rsplit_once('.'))
            {
                files.entry(name.to_string()).or_default().push((at, path, meta.len()));
            }
        }
        for mut list in files.into_values() {
            list.sort();
            out.files += list.len();
            out.bytes += list.iter().map(|(_, _, n)| n).sum::<u64>();
            list.pop();
            out.old.extend(list.into_iter().filter(|(at, ..)| *at < before).map(|(_, p, n)| (p, n)));
        }
    }
    out
}

/// Local backups of a file, newest first.
pub fn list_local_backups(host_dir: &Path, remote_path: &str) -> Vec<PathBuf> {
    let dir = backup_dir_for(host_dir, remote_path);
    let prefix = format!("{}.", sanitize(file_name(remote_path)));
    // The rest must be the time and nothing else: ".env.production" has its
    // backups in the same folder, and is another file than ".env".
    let when = |p: &PathBuf| {
        let name = p.file_name()?.to_str()?;
        let (stamp, n) = match name.strip_prefix(&prefix)?.split_once("Z-") {
            Some((s, n)) => (format!("{s}Z"), n.parse::<u32>().ok()?),
            None => (name.strip_prefix(&prefix)?.to_string(), 0),
        };
        Some((parse_stamp(&stamp)?, n))
    };
    let read = |dir: &Path| -> Vec<((i64, u32), PathBuf)> {
        let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
        rd.flatten().map(|e| e.path()).filter_map(|p| Some((when(&p)?, p))).collect()
    };
    let mut found = read(&dir);
    // Those from before routes were told apart.
    if let Some((host, _)) = host_dir.file_name().and_then(|n| n.to_str()).and_then(|n| n.split_once(ROUTE)) {
        found.extend(read(&backup_dir_for(&host_dir.with_file_name(host), remote_path)));
    }
    found.sort();
    found.into_iter().rev().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_backups_leave_each_files_newest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("web/etc");
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str| std::fs::write(dir.join(name), b"12345").unwrap();
        put("a.conf.20200101-000000Z");
        put("a.conf.20210101-000000Z");
        put("a.conf.20210101-000000Z-1");
        put("b.conf.20200101-000000Z");
        put("notes.txt");
        let s = stored_backups(tmp.path(), parse_stamp("20220101-000000Z").unwrap());
        assert_eq!((s.files, s.bytes), (4, 20));
        let mut old: Vec<_> = s.old.iter().map(|(p, _)| file_name(p.to_str().unwrap())).collect();
        old.sort();
        assert_eq!(old, ["a.conf.20200101-000000Z", "a.conf.20210101-000000Z"]);
        assert_eq!(stored_backups(tmp.path(), 0).old, []);
    }

    #[test]
    fn backup_paths_mirror_the_remote_tree() {
        let root = Path::new("/b");
        let host = host_backup_dir(root, "web:1", 2222);
        assert_eq!(host, Path::new("/b/web_1_2222"));
        assert_eq!(backup_dir_for(&host, "/etc/nginx/nginx.conf"), Path::new("/b/web_1_2222/etc/nginx"));
        assert_eq!(backup_dir_for(&host, "../../x"), Path::new("/b/web_1_2222"));

        // The same address by two ways; what was kept before is still found.
        let tmp = tempfile::tempdir().unwrap();
        let by = |route: &str| route_backup_dir(tmp.path(), "10.0.0.5", 22, route);
        assert_eq!(by(""), host_backup_dir(tmp.path(), "10.0.0.5", 22));
        assert_ne!(by("a"), by("b"));
        let old = write_local_backup(&by(""), "/etc/x", b"0").unwrap();
        let new = write_local_backup(&by("a"), "/etc/x", b"1").unwrap();
        let list = list_local_backups(&by("a"), "/etc/x");
        assert!(list.contains(&old) && list.contains(&new) && list.len() == 2);
        assert_eq!(list_local_backups(&by("b"), "/etc/x"), [old]);
    }

    #[test]
    fn local_backups_are_listed_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_local_backup(dir.path(), "/etc/hosts", b"one").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let b = write_local_backup(dir.path(), "/etc/hosts", b"two").unwrap();
        write_local_backup(dir.path(), "/etc/hostname", b"other").unwrap();
        // Not a backup of "hosts", though it starts the same.
        write_local_backup(dir.path(), "/etc/hosts.allow", b"other").unwrap();
        assert_eq!(list_local_backups(dir.path(), "/etc/hosts"), vec![b.clone(), a]);
        let age = time::OffsetDateTime::now_utc().unix_timestamp() - backup_time(&b).unwrap();
        assert!((0..60).contains(&age), "{age}");
        assert_eq!(backup_time(Path::new("/b/x.conf.20261225-053650Z-1")), Some(1_798_177_010));
        assert_eq!(backup_time(Path::new("/b/x.conf")), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Backups hold config files and secrets: owner-only.
            assert_eq!(std::fs::metadata(&b).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(b.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }
}
