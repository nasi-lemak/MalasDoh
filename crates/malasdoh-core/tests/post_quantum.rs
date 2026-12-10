//! OpenSSH 10.6's post-quantum `ssh-mldsa44-ed25519`, end to end, through
//! MalasDoh's own connect: as the server's host key, as the CA of a host
//! certificate, as the user's key, and as the CA of a user certificate.
//!
//! The server is russh's, in this process, so the tests need nothing
//! installed. (The key formats themselves are checked against OpenSSH 10.6's
//! own test data in `third_party/ssh-key`.)

use std::path::Path;
use std::sync::{Arc, Mutex};

use malasdoh_core::keys::{self, KeyKind};
use malasdoh_core::known_hosts::KnownHosts;
use malasdoh_core::profile::{AuthMethod, Profile};
use malasdoh_core::secrets::MemoryStore;
use malasdoh_core::ssh::{self, ConnectContext, HostKeyPrompt, KbdPrompt, Prompter, SecretAnswer, SecretPrompt};
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::ssh_key::{Algorithm, Certificate, Fingerprint, HashAlg, PrivateKey, PublicKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId};

/// Accepts one public key, and certificates signed by one CA.
#[derive(Clone)]
struct Server {
    user_key: Option<PublicKey>,
    user_ca: Option<Fingerprint>,
}

impl russh::server::Handler for Server {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, _: &str, key: &PublicKey) -> Result<Auth, Self::Error> {
        let ok = self.user_key.as_ref().is_some_and(|k| k.key_data() == key.key_data());
        Ok(if ok { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_openssh_certificate(&mut self, _: &str, cert: &Certificate) -> Result<Auth, Self::Error> {
        let ok = self.user_ca.as_ref().is_some_and(|ca| {
            cert.cert_type() == CertType::User && cert.validate([ca]).is_ok() && cert.valid_principals() == ["tester"]
        });
        Ok(if ok { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let reply = format!("ran {}\n", String::from_utf8_lossy(data));
        session.data(channel, reply.into_bytes())?;
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

/// Serve SSH on a free localhost port, with these host keys and certificates.
async fn serve(host_keys: Vec<PrivateKey>, host_certs: Vec<Certificate>, handler: Server) -> u16 {
    let mut preferred = russh::Preferred::default();
    preferred.key = std::iter::once(Algorithm::MlDsa44Ed25519).chain(preferred.key.iter().cloned()).collect();
    let config = Arc::new(russh::server::Config {
        keys: host_keys,
        certificates: host_certs,
        preferred,
        auth_rejection_time: std::time::Duration::ZERO,
        auth_rejection_time_initial: Some(std::time::Duration::ZERO),
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (config, handler) = (config.clone(), handler.clone());
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(config, stream, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

#[derive(Default)]
struct TestPrompter {
    hosts: Mutex<Vec<String>>,
}

impl Prompter for TestPrompter {
    async fn confirm_host_key(&self, p: HostKeyPrompt) -> bool {
        self.hosts.lock().unwrap().push(p.fingerprint);
        true
    }

    async fn ask_secret(&self, _: SecretPrompt) -> Option<SecretAnswer> {
        None
    }

    async fn keyboard_interactive(&self, _: KbdPrompt) -> Option<Vec<String>> {
        None
    }
}

fn profile(port: u16, key: &Path) -> Profile {
    Profile {
        name: "pq".into(),
        host: "127.0.0.1".into(),
        port,
        user: "tester".into(),
        auth: AuthMethod::Key { path: key.display().to_string() },
        ..Default::default()
    }
}

fn context(known_hosts: &Path) -> ConnectContext<TestPrompter> {
    let mut ctx = ConnectContext::new(
        KnownHosts::new(known_hosts.to_path_buf(), vec![]),
        Arc::new(MemoryStore::default()),
        Arc::new(TestPrompter::default()),
    );
    ctx.default_keys = vec![];
    ctx
}

async fn run(conn: &ssh::Connection) -> String {
    let out = conn.exec("uptime", None).await.unwrap();
    assert!(out.success());
    String::from_utf8(out.stdout).unwrap()
}

fn random(algorithm: Algorithm) -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), algorithm).unwrap()
}

/// A user certificate for `key`, for the user "tester", signed by `ca`.
fn user_cert(ca: &PrivateKey, key: &PublicKey) -> Certificate {
    let mut b = Builder::new([1; 16], key.key_data().clone(), 0, u64::MAX).unwrap();
    b.cert_type(CertType::User).unwrap().key_id("pq test").unwrap().valid_principal("tester").unwrap();
    b.sign(ca).unwrap()
}

#[tokio::test]
async fn post_quantum_host_key_and_user_key() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("id_mldsa44_ed25519");
    let line = keys::generate_kind(&key, "pq@test", "", KeyKind::MlDsa44Ed25519).unwrap();
    assert!(line.starts_with("ssh-mldsa44-ed25519 "), "{line}");
    let user_key = PublicKey::from_openssh(&line).unwrap();
    let host = random(Algorithm::MlDsa44Ed25519);
    // The server also has an Ed25519 host key: the post-quantum one is preferred.
    let port = serve(
        vec![random(Algorithm::Ed25519), host.clone()],
        vec![],
        Server { user_key: Some(user_key), user_ca: None },
    )
    .await;

    let known = dir.path().join("known_hosts");
    let ctx = context(&known);
    let conn = ssh::connect(vec![profile(port, &key)], &ctx).await.expect("connect");
    assert_eq!(run(&conn).await, "ran uptime\n");
    let asked = ctx.prompter.hosts.lock().unwrap().clone();
    assert_eq!(asked, [host.public_key().fingerprint(HashAlg::Sha256).to_string()]);
    let saved = std::fs::read_to_string(&known).unwrap();
    assert!(saved.contains(" ssh-mldsa44-ed25519 "), "{saved}");

    // The second time, the host is known and not asked about.
    let ctx = context(&known);
    let conn = ssh::connect(vec![profile(port, &key)], &ctx).await.expect("connect again");
    assert_eq!(run(&conn).await, "ran uptime\n");
    assert!(ctx.prompter.hosts.lock().unwrap().is_empty());

    // A different key is refused.
    let other = dir.path().join("other");
    keys::generate_kind(&other, "other", "", KeyKind::MlDsa44Ed25519).unwrap();
    assert!(ssh::connect(vec![profile(port, &other)], &context(&known)).await.is_err());
}

#[tokio::test]
async fn certificates_signed_by_post_quantum_cas() {
    let dir = tempfile::tempdir().unwrap();

    // The user: an ordinary Ed25519 key, with a certificate from a
    // post-quantum CA beside it (`id_ed25519-cert.pub`).
    let user_ca = random(Algorithm::MlDsa44Ed25519);
    let key = dir.path().join("id_ed25519");
    let line = keys::generate(&key, "me", "").unwrap();
    let cert = user_cert(&user_ca, &PublicKey::from_openssh(&line).unwrap());
    std::fs::write(dir.path().join("id_ed25519-cert.pub"), cert.to_openssh().unwrap()).unwrap();

    // The server: a host certificate from another post-quantum CA, which
    // known_hosts trusts with @cert-authority.
    let host_ca = random(Algorithm::MlDsa44Ed25519);
    let host = random(Algorithm::Ed25519);
    let mut b = Builder::new([2; 16], host.public_key().key_data().clone(), 0, u64::MAX).unwrap();
    b.cert_type(CertType::Host).unwrap().key_id("pq host").unwrap().valid_principal("127.0.0.1").unwrap();
    let host_cert = b.sign(&host_ca).unwrap();
    let port = serve(
        vec![host],
        vec![host_cert],
        Server { user_key: None, user_ca: Some(user_ca.public_key().fingerprint(HashAlg::Sha256)) },
    )
    .await;

    let known = dir.path().join("known_hosts");
    std::fs::write(&known, format!("@cert-authority * {}\n", host_ca.public_key().to_openssh().unwrap())).unwrap();
    let ctx = context(&known);
    let conn = ssh::connect(vec![profile(port, &key)], &ctx).await.expect("connect with certificates");
    assert_eq!(run(&conn).await, "ran uptime\n");
    assert!(ctx.prompter.hosts.lock().unwrap().is_empty(), "the CA vouched for the host");

    // Without the user certificate the server says no.
    std::fs::remove_file(dir.path().join("id_ed25519-cert.pub")).unwrap();
    assert!(ssh::connect(vec![profile(port, &key)], &context(&known)).await.is_err());
}

#[tokio::test]
async fn post_quantum_user_certificate() {
    // A post-quantum key with a certificate (`ssh-mldsa44-ed25519-cert`).
    let dir = tempfile::tempdir().unwrap();
    let ca = random(Algorithm::Ed25519);
    let key = dir.path().join("id_mldsa44_ed25519");
    let line = keys::generate_kind(&key, "pq", "", KeyKind::MlDsa44Ed25519).unwrap();
    let cert = user_cert(&ca, &PublicKey::from_openssh(&line).unwrap());
    let text = cert.to_openssh().unwrap();
    assert!(text.starts_with("ssh-mldsa44-ed25519-cert "), "{text}");
    std::fs::write(dir.path().join("id_mldsa44_ed25519-cert.pub"), text).unwrap();
    let port = serve(
        vec![random(Algorithm::Ed25519)],
        vec![],
        Server { user_key: None, user_ca: Some(ca.public_key().fingerprint(HashAlg::Sha256)) },
    )
    .await;
    let known = dir.path().join("known_hosts");
    let conn = ssh::connect(vec![profile(port, &key)], &context(&known)).await.expect("connect");
    assert_eq!(run(&conn).await, "ran uptime\n");
}
