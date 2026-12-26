//! What a save leaves behind when things go wrong in the middle of it: the
//! connection cut at every point, disks that fill up, files that change or go
//! away. Runs against a throwaway `sshd`, like `sshd.rs`.
//!
//! The rules checked throughout: the file is the old or the new version, never
//! part of one; "saved" is only said when the new one is there; "not saved" is
//! only said when the old one is; and anything else says it does not know.

#![cfg(unix)]

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use common::*;
use futures::StreamExt;
use malasdoh_core::edit::{Access, Over, RemoteIo, SaveError, SaveOptions, Settled, Stage};
use malasdoh_core::ssh;
use malasdoh_core::validate::{CheckOutcome, CheckWhen};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn io_for(conn: Arc<ssh::Connection>) -> RemoteIo {
    RemoteIo { fs: conn.open_sftp().await.unwrap(), conn, access: Access::Sftp }
}

fn sh(script: &str) -> bool {
    Command::new("sh").args(["-c", script]).status().unwrap().success()
}

/// A way to the server that dies after so many more bytes from us.
struct Fuse {
    port: u16,
    left: Arc<AtomicI64>,
}

async fn fuse(to: u16) -> Fuse {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let left = Arc::new(AtomicI64::new(i64::MAX));
    let fuse = left.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            let s = tokio::net::TcpStream::connect(("127.0.0.1", to)).await.unwrap();
            let fuse = fuse.clone();
            tokio::spawn(async move {
                let ((mut cr, mut cw), (mut sr, mut sw)) = (c.into_split(), s.into_split());
                let up = async {
                    let mut b = [0u8; 512];
                    while let Ok(n @ 1..) = cr.read(&mut b).await {
                        if fuse.fetch_sub(n as i64, Ordering::SeqCst) < n as i64 || sw.write_all(&b[..n]).await.is_err()
                        {
                            break;
                        }
                    }
                };
                // Both ways end together, as when a cable is pulled.
                tokio::select! { _ = up => {}, _ = tokio::io::copy(&mut sr, &mut cw) => {} }
            });
        }
    });
    Fuse { port, left }
}

/// Every temporary file a save may use.
fn leftovers(dir: &Path, prefix: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_connection_cut_at_any_point_leaves_a_whole_file() {
    let Some(env) = Env::new() else { return };
    let old: String = (0..400).map(|i| format!("old line {i}\n")).collect();
    let new: String = (0..500).map(|i| format!("new line {i}\n")).collect();
    let backups = tempfile::tempdir().unwrap();
    // The whole save sends about 14 kB; small steps where the script goes out.
    let budgets: Vec<i64> = (0..9_000).step_by(1_500).chain((9_000..17_000).step_by(400)).collect();
    let said = futures::stream::iter(budgets)
        .map(|b| cut_after(&env, b, &old, &new, backups.path()))
        .buffer_unordered(4)
        .collect::<Vec<Said>>()
        .await;
    for s in [Said::Saved, Said::NotSaved, Said::Unknown] {
        assert!(said.contains(&s), "not cut everywhere: {said:?}");
    }
}

#[derive(Debug, PartialEq)]
enum Said {
    Saved,
    NotSaved,
    Unknown,
}

async fn cut_after(env: &Env, budget: i64, old: &str, new: &str, backups: &Path) -> Said {
    let fuse = fuse(env.sshd.port).await;
    let path = format!("{}/cut-{budget}.conf", env.scratch());
    std::fs::write(&path, old).unwrap();
    let profile = malasdoh_core::Profile { port: fuse.port, ..env.profile() };
    let conn = Arc::new(ssh::connect(vec![profile], &env.ctx(TestPrompter::accepting())).await.unwrap());
    let io = io_for(conn).await;
    let mut s = io.open(&path).await.unwrap();
    let opts = SaveOptions {
        local_backup_dir: Some(backups.into()),
        validation: Some(rule("sleep 0.05; true", CheckWhen::AfterWrite, "")),
        ..Default::default()
    };
    fuse.left.store(budget, Ordering::SeqCst);
    let r = tokio::time::timeout(Duration::from_secs(20), io.save(&mut s, new, &opts)).await.expect("hangs");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let now = std::fs::read_to_string(&path).unwrap();
    assert!(now == old || now == new, "{budget}: half a file ({} bytes)", now.len());
    let Err(e) = r else {
        assert!(now == new, "{budget}: said saved");
        return Said::Saved;
    };
    match e.downcast_ref::<SaveError>() {
        Some(SaveError::Unconfirmed { backup, .. }) => {
            assert_eq!(std::fs::read_to_string(backup.as_ref().unwrap()).unwrap(), old);
            let io = io_for(env.connect().await).await;
            let found = io.settle(&mut s, new).await.unwrap();
            assert_eq!(found, if now == new { Settled::Written } else { Settled::Original }, "{budget}");
            Said::Unknown
        }
        other => {
            assert!(now == old, "{budget}: said not saved, but it was: {other:?} {e:#}");
            Said::NotSaved
        }
    }
}

/// Ansible runs while the check does.
#[tokio::test]
async fn a_change_made_during_the_save_is_never_overwritten() {
    let Some(env) = Env::new() else { return };
    let io = io_for(env.connect().await).await;
    let path = format!("{}/raced.conf", env.scratch());
    let theirs = |p: &str| format!("printf 'theirs\\n' > {p}; true");

    // Before the write: a slow check of the copy.
    std::fs::write(&path, "one\n").unwrap();
    let mut s = io.open(&path).await.unwrap();
    let check = |when, script: String| SaveOptions { validation: Some(rule(&script, when, "")), ..Default::default() };
    let e = io.save(&mut s, "mine\n", &check(CheckWhen::BeforeWrite, theirs(&path))).await.unwrap_err();
    assert!(
        matches!(e.downcast_ref::<SaveError>(), Some(SaveError::Conflict { current }) if current == b"theirs\n"),
        "{e:#}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");

    // During the check after the write, which then fails: theirs stays.
    std::fs::write(&path, "one\n").unwrap();
    let mut s = io.open(&path).await.unwrap();
    let script = format!("{}; false", theirs(&path));
    let e = io.save(&mut s, "mine\n", &check(CheckWhen::AfterWrite, script)).await.unwrap_err();
    assert!(matches!(e.downcast_ref::<SaveError>(), Some(SaveError::RollbackFailed { .. })), "{e:#}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");

    // Between looking at a conflict and choosing "overwrite".
    let mut s2 = s.clone();
    std::fs::write(&path, "seen\n").unwrap();
    let e = io.save(&mut s2, "mine\n", &SaveOptions::default()).await.unwrap_err();
    let Some(SaveError::Conflict { current }) = e.downcast_ref::<SaveError>() else { panic!("{e:#}") };
    std::fs::write(&path, "not seen\n").unwrap();
    let over = SaveOptions { over: Over::Seen(current.clone()), ..Default::default() };
    let e = io.save(&mut s2, "mine\n", &over).await.unwrap_err();
    assert!(
        matches!(e.downcast_ref::<SaveError>(), Some(SaveError::Conflict { current }) if current == b"not seen\n"),
        "{e:#}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not seen\n");
}

/// An earlier save that was cut short did arrive: saving again is not a
/// conflict with oneself, and a failed check still goes back to the original.
#[tokio::test]
async fn saving_again_after_a_cut_does_not_conflict_with_itself() {
    let Some(env) = Env::new() else { return };
    let io = io_for(env.connect().await).await;
    let path = format!("{}/again.conf", env.scratch());
    std::fs::write(&path, "one\n").unwrap();
    let opened = io.open(&path).await.unwrap();
    std::fs::write(&path, "two\n").unwrap();
    let opts =
        |script: &str| SaveOptions { validation: Some(rule(script, CheckWhen::AfterWrite, "")), ..Default::default() };
    let e = io.save(&mut opened.clone(), "two\n", &opts("false")).await.unwrap_err();
    assert!(matches!(e.downcast_ref::<SaveError>(), Some(SaveError::ValidationFailed { rolled_back: true, .. })));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");

    std::fs::write(&path, "two\n").unwrap();
    let r = io.save(&mut opened.clone(), "two\n", &opts("true")).await.unwrap();
    assert!(matches!(r.check.unwrap().outcome, CheckOutcome::Passed { .. }));
    assert_eq!(r.previous, "one\n");
}

/// A tiny file system, if we may mount one (root, or sudo without password).
struct Tiny {
    dir: tempfile::TempDir,
}

impl Tiny {
    fn new(kb: u32) -> Option<Self> {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        let ok = sh(&format!("sudo -n mount -t tmpfs -o size={kb}k,mode=0777 malasdoh-test {d} 2>/dev/null"));
        if !ok {
            eprintln!("cannot mount a small file system here; skipping the full disk test");
        }
        ok.then_some(Self { dir })
    }
}

impl Drop for Tiny {
    fn drop(&mut self) {
        sh(&format!("sudo -n umount -l {}", self.dir.path().display()));
    }
}

#[tokio::test]
async fn a_full_disk_keeps_the_original() {
    let Some(env) = Env::new() else { return };
    let Some(tiny) = Tiny::new(64) else { return };
    let io = io_for(env.connect().await).await;
    let path = tiny.dir.path().join("full.conf").display().to_string();
    std::fs::write(&path, "small\n").unwrap();
    sh(&format!("head -c 60000 /dev/zero > {}/ballast", tiny.dir.path().display()));
    let mut s = io.open(&path).await.unwrap();
    let e = io.save(&mut s, &"far too long\n".repeat(3000), &SaveOptions::default()).await.unwrap_err();
    assert!(e.downcast_ref::<SaveError>().is_none(), "known to be as it was: {e:#}");
    assert!(format!("{e:#}").contains("put back"), "{e:#}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "small\n");
    // Something that fits can still be saved.
    io.save(&mut s, "tiny\n", &SaveOptions::default()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "tiny\n");
}

/// No room for the backup on this computer: nothing is sent.
#[tokio::test]
async fn no_local_backup_means_no_save() {
    let Some(env) = Env::new() else { return };
    let io = io_for(env.connect().await).await;
    let path = format!("{}/b.conf", env.scratch());
    let old = "old\n".repeat(5000);
    std::fs::write(&path, &old).unwrap();
    let mut s = io.open(&path).await.unwrap();
    // A file where the folder should go, and a disk without room.
    let not_a_dir = env.sshd.dir.path().join("client.pub");
    let opts = |d: &Path| SaveOptions { local_backup_dir: Some(d.into()), ..Default::default() };
    assert!(io.save(&mut s, "new\n", &opts(&not_a_dir)).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
    if let Some(tiny) = Tiny::new(16) {
        assert!(io.save(&mut s, "new\n", &opts(tiny.dir.path())).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        let half = malasdoh_core::edit::list_local_backups(tiny.dir.path(), &path);
        assert!(half.is_empty(), "half a backup is no backup: {half:?}");
    }
}

/// Permissions taken away, the file replaced or removed while it is open.
#[tokio::test]
async fn files_that_change_hands_while_open() {
    let Some(env) = Env::new() else { return };
    let io = io_for(env.connect().await).await;
    let path = format!("{}/hands.conf", env.scratch());
    std::fs::write(&path, "one\n").unwrap();
    set_mode(&path, 0o600);
    let mut s = io.open(&path).await.unwrap();

    // Replaced by a new file with the same contents (a package upgrade).
    let inode = std::fs::metadata(&path).unwrap().ino();
    std::fs::write(format!("{path}.new"), "one\n").unwrap();
    std::fs::rename(format!("{path}.new"), &path).unwrap();
    set_mode(&path, 0o640);
    assert_ne!(std::fs::metadata(&path).unwrap().ino(), inode);
    io.save(&mut s, "two\n", &SaveOptions::default()).await.unwrap();
    assert_eq!((mode_of(&path), std::fs::read_to_string(&path).unwrap().as_str()), (0o640, "two\n"));

    // Immutable: refused, said so, and not touched. (Not every file system
    // here can do that.)
    if sh(&format!("sudo -n chattr +i {path} 2>/dev/null")) {
        let r = io.save(&mut s, "three\n", &SaveOptions::default()).await;
        sh(&format!("sudo -n chattr -i {path}"));
        let e = r.unwrap_err();
        assert!(e.downcast_ref::<SaveError>().is_none(), "{e:#}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
    }

    // A folder took its place.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(io.save(&mut s, "three\n", &SaveOptions::default()).await.is_err());
    std::fs::remove_dir(&path).unwrap();

    // Deleted and made again on request: not more readable than it was.
    s.mode = Some(0o600);
    let again = SaveOptions { over: Over::Deleted, ..Default::default() };
    io.save(&mut s, "three\n", &again).await.unwrap();
    assert_eq!((mode_of(&path), std::fs::read_to_string(&path).unwrap().as_str()), (0o600, "three\n"));
}

/// Everything about a file except its contents.
#[tokio::test]
async fn metadata_and_links_survive() {
    let Some(env) = Env::new() else { return };
    let io = io_for(env.connect().await).await;
    let work = env.scratch();
    let (path, hard, soft) = (format!("{work}/m.conf"), format!("{work}/hard"), format!("{work}/soft"));
    std::fs::write(&path, "one\n").unwrap();
    std::fs::hard_link(&path, &hard).unwrap();
    std::os::unix::fs::symlink("m.conf", &soft).unwrap();
    set_mode(&path, 0o2640);
    // Only where it can still be opened after: by root.
    let owned = env.sshd.user == "root" && sh(&format!("chown 12:34 {path} && chmod 2640 {path}"));
    let acl = sh(&format!("setfacl -m u:7:rw {path} 2>/dev/null"));
    let xattr = sh(&format!("setfattr -n user.note -v kept {path} 2>/dev/null"));
    let look = || {
        let m = std::fs::metadata(&path).unwrap();
        let run = |c: &str| Command::new("sh").args(["-c", c]).output().unwrap().stdout;
        let extra = run(&format!("getfacl -cp {path} 2>/dev/null; getfattr -d -m - {path} 2>/dev/null"));
        (m.ino(), m.uid(), m.gid(), m.mode(), m.nlink(), extra)
    };
    let before = look();
    if owned {
        assert_eq!((before.1, before.2), (12, 34));
    }
    if acl || xattr {
        assert!(!before.5.is_empty());
    }
    let mut s = io.open(&soft).await.unwrap();
    io.save(&mut s, "two\n", &SaveOptions { remote_backup: true, ..Default::default() }).await.unwrap();
    assert_eq!(look(), before);
    assert_eq!(std::fs::read_to_string(&hard).unwrap(), "two\n");
    assert!(std::fs::symlink_metadata(&soft).unwrap().is_symlink());
}

/// SFTP-only accounts have no shell to run the script in.
#[tokio::test]
async fn without_a_shell_it_still_checks_and_writes() {
    let Some(sshd) = start_sshd_with(|_| "ForceCommand internal-sftp".into()) else { return };
    let env = Env::with(sshd).unwrap();
    let io = io_for(env.connect().await).await;
    let path = format!("{}/s.conf", env.scratch());
    std::fs::write(&path, "one\n").unwrap();
    let mut s = io.open(&path).await.unwrap();
    io.save(&mut s, "two\n", &SaveOptions::default()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
    std::fs::write(&path, "theirs\n").unwrap();
    assert!(io.save(&mut s, "three\n", &SaveOptions::default()).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");
}

/// Nothing of a save stays behind in the home folder.
#[tokio::test]
async fn temporary_files_are_cleaned_up() {
    let Some(sshd) = start_sshd_with(|d| {
        // A home of its own: other tests leave things in the real one.
        let home = d.join("home");
        std::fs::create_dir_all(&home).unwrap();
        format!(r#"ForceCommand cd {0} && HOME={0} exec sh -c "$SSH_ORIGINAL_COMMAND""#, home.display())
    }) else {
        return;
    };
    let env = Env::with(sshd).unwrap();
    let io = io_for(env.connect().await).await;
    let home = std::path::PathBuf::from(io.fs.home().await.unwrap());
    assert!(home.ends_with("home"), "{home:?}");
    let path = format!("{}/t.conf", env.scratch());
    std::fs::write(&path, "one\n").unwrap();
    let mut s = io.open(&path).await.unwrap();
    for (i, script) in ["true", "false"].iter().enumerate() {
        let opts = SaveOptions { validation: Some(rule(script, CheckWhen::AfterWrite, "")), ..Default::default() };
        assert_eq!(io.save(&mut s, &format!("{i}\n"), &opts).await.is_ok(), i == 0);
    }
    assert_eq!(leftovers(&home, ".malasdoh-").len(), 0);
}

/// The server's half of the connection dies while it checks the new version.
#[tokio::test]
async fn a_check_cut_short_is_not_a_failed_check() {
    let Some(env) = Env::new() else { return };
    let io = io_for(env.connect().await).await;
    let path = format!("{}/c.conf", env.scratch());
    std::fs::write(&path, "one\n").unwrap();
    let mut s = io.open(&path).await.unwrap();
    let opts = SaveOptions {
        validation: Some(rule("kill -9 $PPID; sleep 5", CheckWhen::AfterWrite, "")),
        ..Default::default()
    };
    let e = io.save(&mut s, "two\n", &opts).await.unwrap_err();
    assert!(
        matches!(e.downcast_ref::<SaveError>(), Some(SaveError::Unconfirmed { stage: Stage::Checking, .. })),
        "{e:#}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
}
