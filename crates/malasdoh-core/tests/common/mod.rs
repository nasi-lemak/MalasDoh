//! What the end-to-end tests share: a throwaway `sshd` and a way into it.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use malasdoh_core::known_hosts::KnownHosts;
use malasdoh_core::profile::{AuthMethod, Profile};
use malasdoh_core::secrets::MemoryStore;
use malasdoh_core::ssh::{self, ConnectContext, HostKeyPrompt, KbdPrompt, Prompter, SecretAnswer, SecretPrompt};
use malasdoh_core::validate::{CheckWhen, ValidationRule};

pub const PASSPHRASE: &str = "correct horse";

pub struct Sshd {
    pub child: Child,
    pub port: u16,
    pub dir: tempfile::TempDir,
    pub user: String,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn find_sshd() -> Option<PathBuf> {
    ["/usr/sbin/sshd", "/usr/local/sbin/sshd", "/opt/homebrew/sbin/sshd"].iter().map(PathBuf::from).find(|p| p.exists())
}

pub fn sftp_server() -> &'static str {
    ["/usr/lib/openssh/sftp-server", "/usr/libexec/openssh/sftp-server", "/usr/libexec/sftp-server"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("internal-sftp")
}

pub fn keygen(path: &Path, passphrase: &str) {
    let ok = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-C", "malasdoh-test", "-f"])
        .arg(path)
        .status()
        .expect("ssh-keygen")
        .success();
    assert!(ok, "ssh-keygen failed");
}

pub fn start_sshd() -> Option<Sshd> {
    start_sshd_with(|_| String::new())
}

/// `setup` runs after the keys are made (it may sign certificates or change
/// authorized_keys) and returns extra sshd_config lines.
pub fn start_sshd_with(setup: impl FnOnce(&Path) -> String) -> Option<Sshd> {
    let Some(sshd) = find_sshd() else {
        eprintln!("sshd not installed; skipping end-to-end test");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    keygen(&d.join("host_ed25519"), "");
    keygen(&d.join("client"), PASSPHRASE);
    std::fs::copy(d.join("client.pub"), d.join("authorized_keys")).unwrap();
    let extra = setup(d);
    // "#nosftp" in the extra config: run without an SFTP subsystem.
    let subsystem = if extra.contains("#nosftp") { String::new() } else { format!("Subsystem sftp {}", sftp_server()) };
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    std::fs::write(
        d.join("sshd_config"),
        format!(
            "{extra}\nPort {port}\nListenAddress 127.0.0.1\nHostKey {d}/host_ed25519\nPidFile {d}/sshd.pid\n\
             AuthorizedKeysFile {d}/authorized_keys\nStrictModes no\nUsePAM no\nPasswordAuthentication no\n\
             KbdInteractiveAuthentication no\nPubkeyAuthentication yes\nPermitRootLogin yes\nAllowTcpForwarding yes\n\
             {subsystem}\nLogLevel ERROR\n",
            d = d.display()
        ),
    )
    .unwrap();
    // Running as root, sshd insists on its privilege-separation directory.
    let _ = std::fs::create_dir_all("/run/sshd");
    let mut child = Command::new(sshd)
        .args(["-D", "-e", "-f"])
        .arg(d.join("sshd_config"))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("starting sshd");
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap().trim().to_string();
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(Sshd { child, port, dir, user });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("sshd did not start");
}

#[derive(Default)]
pub struct TestPrompter {
    pub accept_host: bool,
    pub passphrase: Option<String>,
    pub remember: bool,
    pub asked: Mutex<Vec<String>>,
}

impl Prompter for TestPrompter {
    async fn confirm_host_key(&self, p: HostKeyPrompt) -> bool {
        assert!(p.fingerprint.starts_with("SHA256:"));
        self.asked.lock().unwrap().push("host".into());
        self.accept_host
    }

    async fn ask_secret(&self, p: SecretPrompt) -> Option<SecretAnswer> {
        self.asked.lock().unwrap().push(match p {
            SecretPrompt::Password { .. } => "password".into(),
            SecretPrompt::Passphrase { retry, .. } => format!("passphrase retry={retry}"),
            SecretPrompt::ProxyPassword { .. } => "proxy".into(),
        });
        self.passphrase.clone().map(|secret| SecretAnswer { secret, remember: self.remember })
    }

    async fn keyboard_interactive(&self, _: KbdPrompt) -> Option<Vec<String>> {
        None
    }
}

impl TestPrompter {
    pub fn accepting() -> Self {
        Self { accept_host: true, passphrase: Some(PASSPHRASE.into()), ..Default::default() }
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

pub struct Env {
    pub sshd: Sshd,
    pub known_hosts: KnownHosts,
    pub secrets: Arc<MemoryStore>,
}

impl Env {
    pub fn new() -> Option<Self> {
        Self::with(start_sshd()?)
    }

    pub fn with(sshd: Sshd) -> Option<Self> {
        let known_hosts = KnownHosts::new(sshd.dir.path().join("app_known_hosts"), vec![]);
        Some(Self { sshd, known_hosts, secrets: Arc::new(MemoryStore::default()) })
    }

    pub fn profile(&self) -> Profile {
        Profile {
            name: "test".into(),
            host: "127.0.0.1".into(),
            port: self.sshd.port,
            user: self.sshd.user.clone(),
            auth: AuthMethod::Key { path: self.sshd.dir.path().join("client").display().to_string() },
            ..Default::default()
        }
    }

    pub fn ctx(&self, prompter: TestPrompter) -> ConnectContext<TestPrompter> {
        let mut ctx = ConnectContext::new(self.known_hosts.clone(), self.secrets.clone(), Arc::new(prompter));
        ctx.default_keys = vec![];
        ctx
    }

    pub async fn connect(&self) -> Arc<ssh::Connection> {
        Arc::new(ssh::connect(vec![self.profile()], &self.ctx(TestPrompter::accepting())).await.expect("connect"))
    }

    pub fn scratch(&self) -> String {
        let p = self.sshd.dir.path().join("work");
        std::fs::create_dir_all(&p).unwrap();
        p.display().to_string()
    }
}

pub fn rule(check: &str, when: CheckWhen, reload: &str) -> ValidationRule {
    ValidationRule {
        name: "test".into(),
        pattern: "*".into(),
        check: check.into(),
        when,
        reload: reload.into(),
        enabled: true,
    }
}

pub fn set_mode(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

pub fn mode_of(path: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}
