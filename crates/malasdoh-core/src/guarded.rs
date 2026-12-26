//! Replacing a file's contents in place, without the two ways that usually
//! goes wrong: writing over a change nobody has looked at, and leaving half a
//! file behind when the connection drops or the disk fills up.
//!
//! In-place writing keeps everything a rename would lose (owner, mode, hard
//! links, the target of a symlink, ACLs, extended attributes, SELinux labels),
//! but a file being streamed over the network is broken for as long as that
//! takes. So the new contents are sent to a private temporary file first, and
//! then one script on the server
//!
//! 1. keeps a copy of the file as it is,
//! 2. checks that copy is the version the caller compared with,
//! 3. copies the new contents over the file and checks the result, and
//! 4. puts the copy back if that did not work.
//!
//! The file is in between for as long as a local copy takes, and the script
//! ignores the connection going away, so it always finishes what it started.
//! What it cannot help is the server itself losing power in that moment: the
//! copy is then still in the home folder ([`KEPT`]).
//!
//! Servers that only speak SFTP, or have no SHA-256 tool, get
//! [`RemoteIo::write_directly`]: the same checks, made from here.

use anyhow::{Error, Result, anyhow};

use crate::edit::{Access, RemoteIo, sha256, sudo_error};
use crate::sftp::join;
use crate::ssh::shell_quote;

/// New contents on their way to a file.
pub const STAGED: &str = ".malasdoh-upload-";
/// The version being replaced; only left behind when it could not be put back.
pub const KEPT: &str = ".malasdoh-original-";

/// Why the contents were not replaced, and what the file holds now.
#[derive(Debug)]
pub enum ReplaceError {
    /// It is not the expected version (any more). Nothing was written.
    Changed,
    /// Nothing was written.
    Untouched(Error),
    /// Writing failed part way; the version from before is back, checked.
    Restored(Error),
    /// Writing failed part way and so did putting the original back. `kept`
    /// is the original on the server.
    Damaged { error: Error, kept: Option<String> },
    /// The connection was lost, or something else kept the answer from us.
    Unknown(Error),
}

/// `$1` the file, `$2` the new contents, `$3` where to keep the old ones,
/// `$4` and `$5` the SHA-256 of the old and the new. One line: csh cannot
/// have a line break in quotes.
const SCRIPT: &str = concat!(
    r#"LC_ALL=C; export LC_ALL; umask 077; trap "" HUP PIPE; echo malasdoh-guard; "#,
    r#"h() { if command -v sha256sum >/dev/null 2>&1; then set -- "$(sha256sum < "$1")"; "#,
    r#"elif command -v shasum >/dev/null 2>&1; then set -- "$(shasum -a 256 < "$1")"; "#,
    r#"elif command -v sha256 >/dev/null 2>&1; then set -- "$(sha256 -q < "$1")"; else set -- none; fi; "#,
    r#"printf %s "${1%% *}"; }; "#,
    r#"[ "$(h "$2")" = "$5" ] || exit 40; "#,
    r#"[ -f "$1" ] || exit 42; "#,
    r#"cat -- "$1" > "$3" || { rm -f -- "$3"; exit 41; }; "#,
    r#"[ "$(h "$3")" = "$4" ] || { rm -f -- "$3"; exit 42; }; "#,
    r#"cat -- "$2" > "$1"; n=$(h "$1"); "#,
    r#"if [ "$n" = "$5" ]; then sync -d -- "$1" 2>/dev/null; rm -f -- "$2" "$3"; "#,
    // New contents of saves that were cut off while being sent, long ago.
    r#"find "${2%/*}/" -maxdepth 1 -name ".malasdoh-upload-*" -type f -mmin +1440 -exec rm -f -- {} \; >/dev/null 2>&1; exit 0; fi; "#,
    r#"if [ "$n" = "$4" ]; then rm -f -- "$2" "$3"; exit 43; fi; "#,
    r#"cat -- "$3" > "$1"; "#,
    r#"if [ "$(h "$1")" = "$4" ]; then rm -f -- "$2" "$3"; exit 44; fi; "#,
    r#"rm -f -- "$2"; exit 45"#,
);

const MARK: &str = "malasdoh-guard";

impl RemoteIo {
    /// Replace the contents of `path`, which must still be `expect`, with
    /// `new`. The caller reads the file back afterwards all the same.
    pub(crate) async fn replace_contents(&self, path: &str, expect: &[u8], new: &[u8]) -> Result<(), ReplaceError> {
        // The home folder first; a full disk there must not stop someone from
        // fixing the log rotation that filled it.
        let mut dirs = vec!["/tmp".to_string()];
        if let Ok(home) = self.fs.home().await {
            dirs.insert(0, home);
        }
        for dir in dirs {
            let id = uuid::Uuid::new_v4().simple();
            let (staged, kept) = (join(&dir, &format!("{STAGED}{id}")), join(&dir, &format!("{KEPT}{id}")));
            if let Err(e) = self.fs.create_new(&staged, new, Some(0o600)).await {
                if self.conn.is_closed() {
                    return Err(ReplaceError::Untouched(e));
                }
                let _ = self.fs.remove(&staged).await;
                continue;
            }
            let args = [path, &staged, &kept, &hex::encode(sha256(expect)), &hex::encode(sha256(new))];
            let out = match self.guard(&args).await {
                Ok(out) => out,
                Err(e) => return Err(ReplaceError::Unknown(e)),
            };
            let started = String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == MARK);
            let error = |what: &str| match out.stderr_text() {
                e if e.is_empty() => anyhow!("{what}"),
                e => anyhow!("{e}"),
            };
            match (started, out.status) {
                (true, Some(0)) => return Ok(()),
                (true, Some(43)) => return Err(ReplaceError::Untouched(error("the server refused the write"))),
                (true, Some(44)) => return Err(ReplaceError::Restored(error("the file could not be written"))),
                (true, Some(45)) => {
                    return Err(ReplaceError::Damaged {
                        error: error("the file could not be written"),
                        kept: Some(kept),
                    });
                }
                (true, Some(42)) => {
                    let _ = self.fs.remove(&staged).await;
                    return Err(ReplaceError::Changed);
                }
                // Nothing was written: the script could not read or keep its
                // copies here, or the server has no tool to compare them.
                (true, Some(40 | 41)) => {
                    let _ = self.fs.remove(&staged).await;
                    continue;
                }
                // No answer: it may be writing still.
                (true, _) => return Err(ReplaceError::Unknown(error("the connection was lost"))),
                (false, None) if !out.refused => {
                    return Err(ReplaceError::Unknown(error("the connection was lost")));
                }
                (false, _) => {
                    let _ = self.fs.remove(&staged).await;
                    match &self.access {
                        Access::Sudo { .. } => return Err(ReplaceError::Untouched(sudo_error(&out).into())),
                        // No shell there: only SFTP.
                        Access::Sftp => break,
                    }
                }
            }
        }
        self.write_directly(path, expect, new).await
    }

    async fn guard(&self, args: &[&str]) -> Result<crate::ssh::ExecOutput> {
        let args = args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
        let script = format!("sh -c {} sh {args}", shell_quote(SCRIPT));
        match &self.access {
            Access::Sftp => self.conn.exec(&script, None).await,
            Access::Sudo { password } => self.sudo(&format!("sudo -S -p '' -- {script}"), password.as_deref()).await,
        }
    }

    /// The same without the script: every step goes over the network.
    async fn write_directly(&self, path: &str, expect: &[u8], new: &[u8]) -> Result<(), ReplaceError> {
        match self.read_bytes(path).await {
            Ok(Some(now)) if now == expect => {}
            Ok(_) => return Err(ReplaceError::Changed),
            Err(e) => return Err(ReplaceError::Untouched(e)),
        }
        let Err(e) = self.write_bytes(path, new).await else { return Ok(()) };
        match self.read_bytes(path).await {
            Ok(Some(now)) if now == new => Ok(()),
            // Refused before anything was written.
            Ok(Some(now)) if now == expect => Err(ReplaceError::Untouched(e)),
            Ok(_) => {
                let back = async {
                    self.write_bytes(path, expect).await?;
                    self.read_bytes(path).await
                };
                match back.await {
                    Ok(Some(now)) if now == expect => Err(ReplaceError::Restored(e)),
                    _ => Err(ReplaceError::Damaged { error: e, kept: None }),
                }
            }
            Err(_) => Err(ReplaceError::Unknown(e)),
        }
    }
}
