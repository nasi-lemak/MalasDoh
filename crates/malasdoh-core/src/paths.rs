//! Where MalasDoh keeps its files.
//!
//! Normal installs use the platform's config/data directories. A portable install
//! (a `malasdoh.portable` file next to the executable) keeps everything in a
//! `data` folder beside it, so the whole thing can live on a USB stick.
//! `MALASDOH_HOME` overrides both, which is also what the tests use.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl AppPaths {
    pub fn detect() -> Result<Self> {
        if let Some(home) = std::env::var_os("MALASDOH_HOME") {
            return Ok(Self::rooted(PathBuf::from(home)));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
            && dir.join("malasdoh.portable").exists()
        {
            return Ok(Self::rooted(dir.join("data")));
        }
        let dirs = directories::ProjectDirs::from("", "", "MalasDoh")
            .context("could not determine a home directory for MalasDoh's settings")?;
        Ok(Self { config_dir: dirs.config_dir().to_path_buf(), data_dir: dirs.data_dir().to_path_buf() })
    }

    /// Everything under one directory (portable mode, tests).
    pub fn rooted(root: PathBuf) -> Self {
        Self { config_dir: root.clone(), data_dir: root }
    }

    pub fn profiles_file(&self) -> PathBuf {
        self.config_dir.join("profiles.toml")
    }

    /// Themes of your own, one `.toml` file each.
    pub fn themes_dir(&self) -> PathBuf {
        self.config_dir.join("themes")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    /// Host keys the user accepted inside MalasDoh. `~/.ssh/known_hosts` is also
    /// consulted, but never written to.
    pub fn known_hosts_file(&self) -> PathBuf {
        self.data_dir.join("known_hosts")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// Unsaved edits, kept while a file is modified so a crash loses nothing.
    pub fn drafts_dir(&self) -> PathBuf {
        self.data_dir.join("drafts")
    }

    /// The change journal: every save, with its patch.
    /// Teleport logins: a folder per cluster with its key and certificate,
    /// and the host CA lines for its servers.
    pub fn teleport_dir(&self) -> PathBuf {
        self.data_dir.join("teleport")
    }

    /// WireGuard configurations, without their private keys (those are in
    /// the system keychain).
    pub fn ssh_keys_file(&self) -> PathBuf {
        self.config_dir.join("ssh_keys.toml")
    }

    pub fn wireguard_file(&self) -> PathBuf {
        self.config_dir.join("wireguard.toml")
    }

    pub fn teleport_file(&self) -> PathBuf {
        self.config_dir.join("teleport.toml")
    }

    pub fn journal_file(&self) -> PathBuf {
        self.data_dir.join("journal.jsonl")
    }

    pub fn edit_cache_dir(&self) -> PathBuf {
        self.data_dir.join("edit")
    }

    /// Whether MalasDoh has been used here before: it has kept something of
    /// the user's. `settings.toml` alone does not
    /// tell, as versions before 0.2 only wrote it when a setting was changed.
    pub fn used_before(&self) -> bool {
        let files = [
            self.settings_file(),
            self.profiles_file(),
            self.known_hosts_file(),
            self.journal_file(),
            self.wireguard_file(),
            self.ssh_keys_file(),
            self.teleport_file(),
            self.config_dir.join("snippets.toml"),
            self.config_dir.join("session.toml"),
        ];
        files.iter().any(|f| f.exists())
    }
}

/// The user's `~/.ssh` directory, if there is a home directory.
pub fn user_ssh_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().join(".ssh"))
}

/// Expand a leading `~` the way ssh does.
pub fn expand_tilde(path: &str) -> PathBuf {
    if (path == "~" || path.starts_with("~/") || path.starts_with("~\\"))
        && let Some(base) = directories::BaseDirs::new()
    {
        let rest = path[1..].trim_start_matches(['/', '\\']);
        return base.home_dir().join(rest);
    }
    PathBuf::from(path)
}

/// Write a file by writing a sibling temp file and renaming it over the target,
/// so a crash never leaves a half-written settings file behind.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // Settings kept elsewhere (a dotfiles folder) and linked here stay there.
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path = real.as_path();
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let write = || {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        // Where you connect, and as whom, is nobody else's business; a file
        // you have opened to others stays so.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            opts.mode(std::fs::metadata(path).map_or(0o600, |m| m.permissions().mode() & 0o777));
        }
        let mut f = opts.open(&tmp)?;
        // On the disk before the old one is gone: a crash or power cut leaves
        // one of the two, not an empty file.
        f.write_all(contents)?;
        f.sync_all()
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", tmp.display()));
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Like [`write_atomic`], but the file is readable only by the current user
/// (drafts of edited files can hold secrets).
pub fn write_private_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent directory")?;
    create_private_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    write_private(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// A panic's message without what it quotes: with older compilers, slicing
/// text at a wrong place prints the text, which can be a line of someone's
/// file.
pub fn without_quotes(message: &str) -> String {
    match (message.find('`'), message.rfind('`')) {
        (Some(a), Some(b)) if a < b => format!("{}`…`{}", &message[..a], &message[b + 1..]),
        _ => message.to_string(),
    }
}

/// Create a directory (and parents) readable only by the current user. Backups
/// and edit copies of remote files can contain passwords and keys.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // An existing directory keeps its mode under DirBuilder; tighten it.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        // On Windows the per-user profile directory is already private.
        std::fs::create_dir_all(dir)
    }
}

/// Write a new file readable only by the current user.
pub fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    // Half a file would pass for a whole one later; a backup only counts once
    // it is on the disk.
    let written = f.write_all(contents).and_then(|()| f.sync_all());
    if written.is_err() {
        drop(f);
        let _ = std::fs::remove_file(path);
    }
    written
}

/// Delete entries directly inside `dir` not modified for `age`. Used to clean
/// up copies made for external editing. Errors are ignored: this is tidying.
pub fn remove_older_than(dir: &Path, age: std::time::Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|d| d > age);
        if old {
            let p = e.path();
            let ok = if p.is_dir() { std::fs::remove_dir_all(&p).is_ok() } else { std::fs::remove_file(&p).is_ok() };
            removed += ok as usize;
        }
    }
    removed
}

#[cfg(test)]
mod private_tests {
    use super::*;

    #[test]
    fn a_crash_report_quotes_nobodys_file() {
        // As older compilers word it; later ones leave the text out.
        let message = "byte index 10 is not a char boundary; it is inside 'é' (bytes 9..11) of `password=é`x`hunter2`";
        let kept = without_quotes(message);
        assert!(kept.starts_with("byte index 10") && !kept.contains("hunter2") && !kept.contains("password"), "{kept}");
        assert_eq!(without_quotes("index out of bounds: the len is 3"), "index out of bounds: the len is 3");
    }

    #[cfg(unix)]
    #[test]
    fn settings_are_private_until_opened_up() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.toml");
        let mode = || std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        write_atomic(&path, b"a").unwrap();
        assert_eq!(mode(), 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&path, b"b").unwrap();
        assert_eq!(mode(), 0o644);
    }
}
