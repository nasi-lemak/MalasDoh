//! `ssh-mldsa44-ed25519` (OpenSSH 10.6), checked against OpenSSH's own test data
//! (`regress/unittests` of openssh-10.6p2, in `examples/openssh-10.6`) and the
//! test vectors of draft-ietf-lamps-pq-composite-sigs that OpenSSH tests with.

#![cfg(all(feature = "mldsa", feature = "std"))]

use ssh_key::encoding::base64::{Base64, Encoding};
use ssh_key::{
    Algorithm, AlgorithmName, Certificate, HashAlg, PrivateKey, PublicKey, SshSig,
    certificate::{Builder, CertType},
    mldsa,
    private::MlDsa44Ed25519Keypair,
};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/examples/openssh-10.6/");

fn read(name: &str) -> String {
    std::fs::read_to_string(format!("{DIR}{name}")).unwrap()
}

/// One base64 field of the test-vector JSON file.
fn vector(name: &str) -> Vec<u8> {
    let json = read("draft-ietf-lamps-pq-composite-sigs.json");
    let key = format!("\"{name}\": \"");
    let start = json.find(&key).unwrap() + key.len();
    let end = start + json[start..].find('"').unwrap();
    Base64::decode_vec(&json[start..end]).unwrap()
}

#[test]
fn ietf_vectors() {
    let (m, ctx, pk, sk) = (vector("m"), vector("ctx"), vector("pk"), vector("sk"));
    let pk: [u8; mldsa::PUBLIC_KEY_SIZE] = pk.try_into().unwrap();
    let sk: [u8; mldsa::PRIVATE_KEY_SIZE] = sk.try_into().unwrap();

    // The public key follows from the two seeds.
    assert_eq!(mldsa::public_key(&sk), pk);

    // The published signatures verify, with and without a context.
    let s = vector("s");
    let s_ctx = vector("sWithContext");
    assert!(mldsa::verify(&pk, &m, b"", &s));
    assert!(mldsa::verify(&pk, &m, &ctx, &s_ctx));
    assert!(!mldsa::verify(&pk, &m, &ctx, &s));
    assert!(!mldsa::verify(&pk, &m, b"", &s_ctx));
    assert!(!mldsa::verify(&pk, b"another message", b"", &s));

    // Any flipped bit, in either half, makes it fail.
    for at in [0, 1000, 2419, 2420, 2483] {
        let mut bad = s.clone();
        bad[at] ^= 1;
        assert!(!mldsa::verify(&pk, &m, b"", &bad), "flipped byte {at}");
    }
    assert!(!mldsa::verify(&pk, &m, b"", &s[..s.len() - 1]));

    // Ours verify, with and without a context.
    let ours = mldsa::sign_with(&sk, &m, b"", &[7; 32]).unwrap();
    assert!(mldsa::verify(&pk, &m, b"", &ours));
    let ours = mldsa::sign_with(&sk, &m, &ctx, &[9; 32]).unwrap();
    assert!(mldsa::verify(&pk, &m, &ctx, &ours));
    let ours = mldsa::sign(&sk, &m).unwrap();
    assert!(mldsa::verify(&pk, &m, b"", &ours));
}

#[test]
fn openssh_key_files() {
    let public = PublicKey::from_openssh(&read("mldsa44_ed25519_1.pub")).unwrap();
    assert_eq!(public.algorithm(), Algorithm::MlDsa44Ed25519);
    assert_eq!(public.algorithm().as_str(), "ssh-mldsa44-ed25519");
    assert_eq!(public.comment().as_str_lossy(), "MLDSA44-ED25519 test key #1");
    assert_eq!(public.fingerprint(HashAlg::Sha256).to_string(), read("mldsa44_ed25519_1.fp").trim());
    assert_eq!(public.to_openssh().unwrap(), read("mldsa44_ed25519_1.pub").trim());

    // The private key's seeds make its public key, which loading checks.
    let private = PrivateKey::from_openssh(read("mldsa44_ed25519_1")).unwrap();
    assert_eq!(private.public_key().key_data(), public.key_data());
    assert_eq!(private.to_openssh(Default::default()).unwrap().as_str(), read("mldsa44_ed25519_1"));

    // The same key with a passphrase (bcrypt and aes256-ctr).
    let locked = PrivateKey::from_openssh(read("mldsa44_ed25519_1_pw")).unwrap();
    assert!(locked.is_encrypted());
    let unlocked = locked.decrypt(read("pw").trim()).unwrap();
    assert_eq!(unlocked.key_data(), private.key_data());

    // It signs, and its signatures verify.
    let sig = private.sign("file", HashAlg::Sha512, b"hello").unwrap();
    public.verify("file", b"hello", &sig).unwrap();
    assert!(public.verify("file", b"hullo", &sig).is_err());

    // A key whose public half does not match its seeds is refused.
    let mut bytes = Vec::new();
    let mut tampered = read("mldsa44_ed25519_1");
    let body: String = tampered.lines().filter(|l| !l.starts_with("-----")).collect();
    bytes.extend(Base64::decode_vec(&body).unwrap());
    // The second copy of the public key, inside the private section.
    let pk: &[u8] = &public.key_data().mldsa44_ed25519().unwrap().0[..];
    let first = bytes.windows(pk.len()).position(|w| w == pk).unwrap();
    let second = first + 1 + bytes[first + 1..].windows(pk.len()).position(|w| w == pk).unwrap();
    bytes[second + 5] ^= 1;
    let mut b64 = Base64::encode_string(&bytes);
    let mut wrapped = String::new();
    while !b64.is_empty() {
        let rest = b64.split_off(b64.len().min(70));
        wrapped.push_str(&b64);
        wrapped.push('\n');
        b64 = rest;
    }
    tampered = format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{wrapped}-----END OPENSSH PRIVATE KEY-----\n");
    assert!(PrivateKey::from_openssh(&tampered).is_err());
}

#[test]
fn openssh_signature() {
    // Made with `ssh-keygen -Y sign` from OpenSSH 10.6.
    let public = PublicKey::from_openssh(&read("mldsa44-ed25519.pub")).unwrap();
    let sig = SshSig::from_pem(read("mldsa44-ed25519.sig")).unwrap();
    assert_eq!(sig.algorithm(), Algorithm::MlDsa44Ed25519);
    let namespace = read("namespace");
    let data = read("signed-data");
    public.verify(namespace.trim(), data.as_bytes(), &sig).unwrap();
    assert!(public.verify(namespace.trim(), b"This is a test, this is only a tesT", &sig).is_err());
}

#[test]
fn openssh_certificate() {
    // OpenSSH 10.6's host certificate for the ML-DSA key, signed by an Ed25519 CA.
    let text = read("mldsa44_ed25519_1-cert.pub");
    let cert = Certificate::from_openssh(&text).unwrap();
    assert_eq!(cert.algorithm(), Algorithm::MlDsa44Ed25519);
    assert_eq!(cert.algorithm().to_certificate_type(), "ssh-mldsa44-ed25519-cert");
    assert_eq!(cert.cert_type(), CertType::Host);
    assert_eq!(cert.valid_principals(), ["host1", "host2"]);
    let public = PublicKey::from_openssh(&read("mldsa44_ed25519_1.pub")).unwrap();
    assert_eq!(cert.public_key(), public.key_data());
    assert_eq!(cert.signature_key().algorithm(), Algorithm::Ed25519);
    cert.verify_signature().unwrap();
    // Encoding it again gives back the same bytes.
    assert_eq!(cert.to_openssh().unwrap(), text.trim());
}

#[test]
fn certificates_signed_by_a_post_quantum_ca() {
    let mut rng = chacha20::ChaCha20Rng::from_seed([1; 32]);
    let ca = PrivateKey::random(&mut rng, Algorithm::MlDsa44Ed25519).unwrap();
    for algorithm in [Algorithm::Ed25519, Algorithm::MlDsa44Ed25519] {
        let user = PrivateKey::random(&mut rng, algorithm.clone()).unwrap();
        let mut builder = Builder::new([0; 32], user.public_key().key_data().clone(), 0, u64::MAX).unwrap();
        builder.serial(1).unwrap().key_id("pq").unwrap().valid_principal("root").unwrap();
        let cert = builder.sign(&ca).unwrap();
        let text = cert.to_openssh().unwrap();
        let back = Certificate::from_openssh(&text).unwrap();
        assert_eq!(back.signature_key().algorithm(), Algorithm::MlDsa44Ed25519);
        back.validate_at(1, [&ca.public_key().fingerprint(HashAlg::Sha256)]).unwrap();
        assert_eq!(back.to_openssh().unwrap(), text);
    }
}

#[test]
fn random_keys_round_trip() {
    let mut rng = chacha20::ChaCha20Rng::from_seed([2; 32]);
    let key = MlDsa44Ed25519Keypair::random(&mut rng);
    assert_eq!(MlDsa44Ed25519Keypair::from_seeds(key.seeds()), key);
    let private = PrivateKey::from(key);
    let text = private.to_openssh(Default::default()).unwrap();
    assert_eq!(PrivateKey::from_openssh(&*text).unwrap(), private);
}

#[test]
fn names_without_a_domain() {
    // Algorithms this library does not implement stay usable as names: a certificate signed
    // by such a CA can still be read and passed on.
    let name = AlgorithmName::new("ssh-mldsa87-p384").unwrap();
    assert_eq!(name.certificate_type(), "ssh-mldsa87-p384-cert");
    assert_eq!(AlgorithmName::from_certificate_type("ssh-mldsa87-p384-cert").unwrap(), name);
    assert_eq!(Algorithm::new("ssh-mldsa87-p384").unwrap(), Algorithm::Other(name));
    assert_eq!(Algorithm::new_certificate("ssh-mldsa44-ed25519-cert").unwrap(), Algorithm::MlDsa44Ed25519);
    for bad in ["", "two words", "a,b", "x@", "@x"] {
        assert!(AlgorithmName::new(bad).is_err(), "{bad:?}");
    }
}

use rand_core::SeedableRng as _;
