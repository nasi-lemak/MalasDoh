//! One running copy for each data folder: two would overwrite each other's
//! connections, settings and drafts. A second one brings the first to the
//! front and ends.

use std::fs::{File, TryLockError};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Held for as long as the app runs; the system lets go of it if it crashes.
pub struct Instance {
    _lock: Option<File>,
    listener: Option<TcpListener>,
    secret: String,
}

pub enum Start {
    First(Instance),
    /// Another runs already. Whether it has come to the front.
    Second {
        shown: bool,
    },
}

fn door(dir: &Path) -> PathBuf {
    dir.join("running")
}

pub fn start(dir: &Path) -> Start {
    let _ = malasdoh_core::paths::create_private_dir(dir);
    let lock = File::options().create(true).truncate(false).write(true).open(dir.join("lock"));
    match lock.as_ref().map(File::try_lock) {
        Ok(Err(TryLockError::WouldBlock)) => return Start::Second { shown: knock(dir) },
        // A file system without locks: as before there was one.
        Ok(Err(TryLockError::Error(e))) => tracing::warn!("no lock in {}: {e}", dir.display()),
        Err(e) => tracing::warn!("no lock in {}: {e}", dir.display()),
        Ok(Ok(())) => {}
    }
    // Where to knock, readable by this user only. All a knock does is show
    // the window.
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok();
    if let Some(port) = listener.as_ref().and_then(|l| l.local_addr().ok()).map(|a| a.port()) {
        let _ = malasdoh_core::paths::write_private(&door(dir), format!("{port}\n{secret}\n").as_bytes());
    }
    Start::First(Instance { _lock: lock.ok(), listener, secret })
}

/// Ask the running copy to show itself.
fn knock(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(door(dir)) else { return false };
    let mut lines = text.lines();
    let (Some(Ok(port)), Some(secret)) = (lines.next().map(str::parse::<u16>), lines.next()) else { return false };
    let address = (Ipv4Addr::LOCALHOST, port).into();
    let Ok(mut s) = TcpStream::connect_timeout(&address, Duration::from_secs(2)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut answer = [0u8; 2];
    s.write_all(secret.as_bytes()).is_ok() && s.read_exact(&mut answer).is_ok() && &answer == b"ok"
}

impl Instance {
    /// Call `show` whenever another copy is started.
    pub fn listen(&mut self, show: impl Fn() + Send + 'static) {
        let (Some(listener), secret) = (self.listener.take(), self.secret.clone()) else { return };
        let _ = std::thread::Builder::new().name("malasdoh-instance".into()).spawn(move || {
            for mut s in listener.incoming().flatten() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
                let mut said = vec![0u8; secret.len()];
                if s.read_exact(&mut said).is_ok() && said == secret.as_bytes() {
                    show();
                    let _ = s.write_all(b"ok");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_copy_shows_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let Start::First(mut first) = start(dir.path()) else { panic!("nothing runs yet") };
        let (tx, rx) = std::sync::mpsc::channel();
        first.listen(move || tx.send(()).unwrap());
        assert!(matches!(start(dir.path()), Start::Second { shown: true }));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // Someone else knocking is not answered.
        let port = std::fs::read_to_string(door(dir.path())).unwrap().lines().next().unwrap().parse::<u16>().unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.write_all(&[b'x'; 32]).unwrap();
        assert!(s.read_exact(&mut [0u8; 2]).is_err() && rx.try_recv().is_err());
        // Another data folder is another matter, and so is after it ended.
        assert!(matches!(start(tempfile::tempdir().unwrap().path()), Start::First(_)));
        drop(first);
        assert!(matches!(start(dir.path()), Start::First(_)));
    }
}
