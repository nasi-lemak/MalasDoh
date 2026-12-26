//! Folder sync and transfers where they could lose somebody's files: links,
//! folders that are deleted, transfers stopped over an existing file, files
//! that turn up meanwhile. Against a throwaway `sshd`, like `sshd.rs`.

#![cfg(unix)]

mod common;

use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use malasdoh_core::sftp::{Progress, RemoteFs};
use malasdoh_core::ssh::Connection;
use malasdoh_core::sync::{self, Action, Direction, Plan, SyncOptions};
use malasdoh_core::transfer::{self, Checker, Ended, Job, TransferOptions};

struct Rig {
    env: Env,
    conn: Arc<Connection>,
    fs: RemoteFs,
    checker: Checker,
    here: tempfile::TempDir,
    there: String,
}

impl Rig {
    async fn new() -> Option<Self> {
        let env = Env::new()?;
        let conn = env.connect().await;
        let fs = conn.open_sftp().await.unwrap();
        let checker = Checker::new(conn.clone(), None);
        let there = format!("{}/site", env.scratch());
        std::fs::create_dir_all(&there).unwrap();
        Some(Self { env, conn, fs, checker, here: tempfile::tempdir().unwrap(), there })
    }

    /// A file on this computer / on the server, with its folders.
    fn put(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn local(&self, rel: &str, text: &str) {
        Self::put(self.here.path(), rel, text);
    }

    fn remote(&self, rel: &str, text: &str) {
        Self::put(Path::new(&self.there), rel, text);
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(format!("{}/{rel}", self.there)).unwrap_or_else(|_| "(gone)".into())
    }

    async fn plan(&self, direction: Direction) -> Plan {
        let opts = SyncOptions { direction, delete_extra: true, ..Default::default() };
        sync::plan(&self.fs, self.here.path(), &self.there, &opts, Some(&self.checker)).await.unwrap()
    }

    async fn execute(&self, plan: &Plan, backups: &Path) -> sync::SyncReport {
        let (p, t) = (Progress::default(), TransferOptions::default());
        sync::execute(&self.fs, self.here.path(), &self.there, plan, &p, &t, Some(&self.checker), Some(backups))
            .await
            .unwrap()
    }

    async fn upload(&self, job: &mut Job, progress: &Progress) -> Ended {
        let opts = TransferOptions::default();
        transfer::run(&self.fs, job, &opts, progress, opts.limit(), Some(&self.checker)).await.unwrap()
    }
}

fn actions(p: &Plan) -> Vec<(&str, Action)> {
    let mut v: Vec<_> = p.items.iter().map(|i| (i.rel.as_str(), i.action.clone())).collect();
    v.sort_by_key(|(r, _)| r.to_string());
    v
}

/// A link on either side is not "no file here": nothing is written through
/// it, and what is in its place on the other side is not deleted.
#[tokio::test]
async fn sync_leaves_links_and_what_faces_them_alone() {
    let Some(r) = Rig::new().await else { return };
    r.remote("available/shop.conf", "production");
    std::fs::create_dir_all(format!("{}/enabled", r.there)).unwrap();
    symlink("../available/shop.conf", format!("{}/enabled/shop.conf", r.there)).unwrap();
    r.local("enabled/shop.conf", "stale");
    r.local("available/shop.conf", "production");
    // The other way round: links here, real files there.
    r.local("config.dev.php", "dev");
    symlink("config.dev.php", r.here.path().join("config.php")).unwrap();
    symlink("available", r.here.path().join("data")).unwrap();
    r.remote("config.php", "real");
    r.remote("data/customer.db", "real");

    let up = r.plan(Direction::Upload).await;
    assert_eq!(
        actions(&up).into_iter().filter(|(p, _)| *p != "available/shop.conf").collect::<Vec<_>>(),
        [("config.dev.php", Action::Upload { size: 3 })]
    );
    for p in ["enabled/shop.conf", "config.php", "data"] {
        assert_eq!(up.skipped.iter().filter(|s| *s == p).count(), 1, "{p} is named once: {:?}", up.skipped);
    }
    r.execute(&up, r.env.sshd.dir.path()).await;
    assert_eq!(r.read("available/shop.conf"), "production");
    assert_eq!((r.read("config.php"), r.read("data/customer.db")), ("real".into(), "real".into()));

    let down = r.plan(Direction::Download).await;
    assert!(
        actions(&down).iter().all(|(p, _)| !p.contains("shop.conf") && !p.starts_with("data") && *p != "config.php")
    );
    r.execute(&down, r.env.sshd.dir.path()).await;
    assert_eq!(std::fs::read_to_string(r.here.path().join("enabled/shop.conf")).unwrap(), "stale");
    assert!(r.here.path().join("config.php").is_symlink());
}

/// Every file of a deleted folder is in the plan and has a backup, and the
/// folder stays if it holds anything that was not in the plan.
#[tokio::test]
async fn sync_deletes_only_what_it_showed_and_backed_up() {
    let Some(r) = Rig::new().await else { return };
    r.remote("old/uploads/customer.db", "customers");
    r.remote("old/index.html", "x");
    r.remote("busy/a.txt", "a");
    r.remote("repo/.git/HEAD", "ref");
    r.remote("repo/readme", "x");
    let plan = r.plan(Direction::Upload).await;
    let gone = |d| Action::DeleteRemote { dir: d };
    assert_eq!(
        actions(&plan),
        [
            ("busy", gone(true)),
            ("busy/a.txt", gone(false)),
            ("old", gone(true)),
            ("old/index.html", gone(false)),
            ("old/uploads", gone(true)),
            ("old/uploads/customer.db", gone(false)),
            ("repo/readme", gone(false)),
        ],
        "repo holds an excluded folder, so it stays"
    );
    // Somebody adds a file after the preview.
    r.remote("busy/new.txt", "theirs");
    let backups = tempfile::tempdir().unwrap();
    let report = r.execute(&plan, backups.path()).await;
    assert_eq!(r.read("old/uploads/customer.db"), "(gone)");
    assert!(!Path::new(&format!("{}/old", r.there)).exists());
    assert_eq!((r.read("busy/new.txt"), r.read("repo/.git/HEAD")), ("theirs".into(), "ref".into()));
    assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
    assert!(report.failed[0].1.contains("not empty"), "{:?}", report.failed);
    let db = report.backups.iter().find(|(rel, ..)| rel == "old/uploads/customer.db").expect("backed up");
    assert_eq!(std::fs::read_to_string(&db.1).unwrap(), "customers");
    assert_eq!(report.backups.len(), 4);
}

fn big(seed: u8) -> Vec<u8> {
    (0..30_000_000u32).map(|i| (i.wrapping_mul(31) >> 7) as u8 ^ seed).collect()
}

/// Stopping an upload over an existing file leaves that file as it was; the
/// finished one keeps its owner and permissions.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_upload_leaves_the_old_file_whole() {
    let Some(r) = Rig::new().await else { return };
    let (old, new) = (big(1), big(2));
    let dest = format!("{}/release.iso", r.there);
    std::fs::write(&dest, &old).unwrap();
    set_mode(&dest, 0o640);
    std::fs::write(r.here.path().join("release.iso"), &new).unwrap();
    let plan = || transfer::plan_upload(&[r.here.path().join("release.iso")], &r.there, &Default::default()).unwrap();

    let stop_midway = |pause: bool| {
        let p = Arc::new(Progress::default());
        let q = p.clone();
        tokio::spawn(async move {
            while q.done_bytes.load(Ordering::Relaxed) < 2_000_000 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            q.pause.store(pause, Ordering::Relaxed);
            q.cancel.store(true, Ordering::Relaxed);
        });
        p
    };
    let mut job = plan();
    assert_eq!(r.upload(&mut job, &stop_midway(false)).await, Ended::Cancelled);
    assert!(std::fs::read(&dest).unwrap() == old, "the old file was touched");
    assert!(job.incomplete_on_server().is_empty());
    assert_eq!(std::fs::read_dir(&r.there).unwrap().count(), 1, "nothing left behind");

    let mut job = plan();
    assert_eq!(r.upload(&mut job, &stop_midway(true)).await, Ended::Paused);
    assert!(std::fs::read(&dest).unwrap() == old, "the old file was touched");
    let p = Progress::default();
    assert_eq!(r.upload(&mut job, &p).await, Ended::Finished);
    assert!(job.is_finished(), "{:?}", job.failures());
    assert!(p.resumed_bytes.load(Ordering::Relaxed) > 0, "continued");
    assert!(std::fs::read(&dest).unwrap() == new);
    assert_eq!((mode_of(&dest), job.verified()), (0o640, 1));
    assert_eq!(std::fs::read_dir(&r.there).unwrap().count(), 1);
}

/// The connection goes away in the middle of many files that replace others:
/// after reconnecting, those not begun yet still replace theirs.
#[tokio::test(flavor = "multi_thread")]
async fn replacing_many_files_continues_after_a_lost_connection() {
    let Some(mut r) = Rig::new().await else { return };
    let mut files = Vec::new();
    // The later ones take longer: some are left when it is cut.
    let new = |i: usize| format!("new {i} ").repeat(if i < 20 { 20_000 } else { 400_000 });
    for i in 0..30 {
        let name = format!("f{i}.bin");
        r.remote(&name, "old");
        r.local(&name, &new(i));
        files.push(r.here.path().join(name));
    }
    let mut job = transfer::plan_upload(&files, &r.there, &Default::default()).unwrap();
    let (p, conn) = (Arc::new(Progress::default()), r.conn.clone());
    let q = p.clone();
    tokio::spawn(async move {
        while q.done_files.load(Ordering::Relaxed) < 5 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        conn.disconnect().await;
    });
    r.upload(&mut job, &p).await;
    assert!(!job.is_finished(), "it was cut");
    // What the server was putting in place just then, it finishes by itself.
    let whole = |i: usize| {
        let now = r.read(&format!("f{i}.bin"));
        now == "old" || now == new(i)
    };
    let busy = || {
        let mut names = std::fs::read_dir(&r.there).unwrap().map(|e| e.unwrap().file_name());
        names.any(|n| n.to_string_lossy().ends_with(".lock"))
    };
    for _ in 0..200 {
        if !busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for i in 0..30 {
        assert!(whole(i), "f{i}: {} bytes", r.read(&format!("f{i}.bin")).len());
    }

    r.conn = r.env.connect().await;
    r.fs = r.conn.open_sftp().await.unwrap();
    r.checker = Checker::new(r.conn.clone(), None);
    r.upload(&mut job, &Progress::default()).await;
    assert!(job.is_finished(), "{:?}", job.failures());
    let left: Vec<_> = std::fs::read_dir(&r.there).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left.len(), 30, "temporary files left: {left:?}");
}

/// Somebody puts a file there after the user was told it would be new.
#[tokio::test]
async fn a_file_that_appears_meanwhile_is_not_replaced() {
    let Some(r) = Rig::new().await else { return };
    r.local("a.txt", "mine");
    let mut job = transfer::plan_upload(&[r.here.path().join("a.txt")], &r.there, &Default::default()).unwrap();
    job.set_replaces(&[]);
    r.remote("a.txt", "theirs");
    r.upload(&mut job, &Progress::default()).await;
    assert!(job.failures()[0].1.contains("appeared"), "{:?}", job.failures());
    assert_eq!(r.read("a.txt"), "theirs");

    r.remote("b.txt", "b");
    let mut down = transfer::plan_download(&r.fs, &[format!("{}/b.txt", r.there)], r.here.path(), &Default::default())
        .await
        .unwrap();
    down.set_replaces(&[]);
    r.local("b.txt", "mine");
    r.upload(&mut down, &Progress::default()).await;
    assert_eq!(std::fs::read_to_string(r.here.path().join("b.txt")).unwrap(), "mine");
}

/// A private key copied from one server to another stays private.
#[tokio::test]
async fn a_copy_between_servers_keeps_permissions() {
    let Some(r) = Rig::new().await else { return };
    r.remote("app/tls.key", "secret");
    r.remote("app/run.sh", "#!/bin/sh");
    set_mode(&format!("{}/app/tls.key", r.there), 0o600);
    set_mode(&format!("{}/app/run.sh", r.there), 0o755);
    symlink("run.sh", format!("{}/app/link", r.there)).unwrap();
    let mut down = transfer::plan_download(&r.fs, &[format!("{}/app", r.there)], r.here.path(), &Default::default())
        .await
        .unwrap();
    r.upload(&mut down, &Progress::default()).await;
    assert_eq!(down.skipped.len(), 1, "the link is reported");
    let dest = format!("{}/other", r.there);
    std::fs::create_dir(&dest).unwrap();
    let mut up = transfer::relay(&down, r.here.path(), &dest);
    r.upload(&mut up, &Progress::default()).await;
    assert!(up.is_finished(), "{:?}", up.failures());
    assert_eq!(mode_of(&format!("{dest}/app/tls.key")), 0o600);
    assert_eq!(mode_of(&format!("{dest}/app/run.sh")), 0o755);
}
