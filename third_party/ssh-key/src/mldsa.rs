//! The hybrid post-quantum signature OpenSSH 10.6 enables as `ssh-mldsa44-ed25519`:
//! ML-DSA-44 (FIPS 204) and Ed25519 sign the same message, and both must verify.
//!
//! This follows OpenSSH's `ssh-mldsa-eddsa.c`, which implements
//! draft-miller-sshm-mldsa44-ed25519-composite-sigs on top of the composite
//! scheme of draft-ietf-lamps-pq-composite-sigs (MLDSA44-Ed25519-SHA512):
//!
//! - public key: ML-DSA-44 public key (1312 bytes) || Ed25519 public key (32);
//! - private key: ML-DSA-44 seed (32) || Ed25519 seed (32);
//! - signature: ML-DSA-44 signature (2420) || Ed25519 signature (64), both over
//!   `M' = Prefix || Label || len(ctx) || ctx || SHA-512(message)`, ML-DSA with
//!   the label as its context string. SSH signs with an empty `ctx`.

use alloc::vec::Vec;
use ed25519_dalek::Verifier as _;
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa44, B32};
use sha2::{Digest, Sha512};

/// Size of the composite public key.
pub const PUBLIC_KEY_SIZE: usize = MLDSA44_PUBLIC_KEY_SIZE + 32;
/// Size of the composite private key: the two seeds.
pub const PRIVATE_KEY_SIZE: usize = 64;
/// Size of the composite signature.
pub const SIGNATURE_SIZE: usize = MLDSA44_SIGNATURE_SIZE + 64;

const MLDSA44_PUBLIC_KEY_SIZE: usize = 1312;
const MLDSA44_SIGNATURE_SIZE: usize = 2420;

const PREFIX: &[u8] = b"CompositeAlgorithmSignatures2025";
const LABEL: &[u8] = b"COMPSIG-MLDSA44-Ed25519-SHA512";

/// The message both component algorithms sign.
fn m_prime(message: &[u8], ctx: &[u8]) -> Option<Vec<u8>> {
    let ctx_len = u8::try_from(ctx.len()).ok()?;
    let mut m = Vec::with_capacity(PREFIX.len() + LABEL.len() + 1 + ctx.len() + 64);
    m.extend_from_slice(PREFIX);
    m.extend_from_slice(LABEL);
    m.push(ctx_len);
    m.extend_from_slice(ctx);
    m.extend_from_slice(&Sha512::digest(message));
    Some(m)
}

fn mldsa_key(seeds: &[u8; PRIVATE_KEY_SIZE]) -> ml_dsa::ExpandedSigningKey<MlDsa44> {
    let mut seed = B32::default();
    seed.copy_from_slice(&seeds[..32]);
    let key = ml_dsa::ExpandedSigningKey::<MlDsa44>::from_seed(&seed);
    zeroize::Zeroize::zeroize(seed.as_mut_slice());
    key
}

fn ed25519_key(seeds: &[u8; PRIVATE_KEY_SIZE]) -> ed25519_dalek::SigningKey {
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&seeds[32..]);
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    zeroize::Zeroize::zeroize(&mut seed);
    key
}

/// The public key for a private key (the two seeds).
#[must_use]
pub fn public_key(seeds: &[u8; PRIVATE_KEY_SIZE]) -> [u8; PUBLIC_KEY_SIZE] {
    let mut public = [0u8; PUBLIC_KEY_SIZE];
    public[..MLDSA44_PUBLIC_KEY_SIZE].copy_from_slice(&mldsa_key(seeds).verifying_key().encode());
    public[MLDSA44_PUBLIC_KEY_SIZE..].copy_from_slice(ed25519_key(seeds).verifying_key().as_bytes());
    public
}

/// Sign, with the given randomness for ML-DSA's hedged signing.
#[must_use]
pub fn sign_with(
    seeds: &[u8; PRIVATE_KEY_SIZE],
    message: &[u8],
    ctx: &[u8],
    rnd: &[u8; 32],
) -> Option<[u8; SIGNATURE_SIZE]> {
    let m = m_prime(message, ctx)?;
    let label_len = u8::try_from(LABEL.len()).ok()?;
    let mut rnd_arr = B32::default();
    rnd_arr.copy_from_slice(rnd);
    // ML-DSA.Sign (FIPS 204 algorithm 2) with context string LABEL: the
    // internal message is 0 || len(LABEL) || LABEL || M'.
    let mldsa = mldsa_key(seeds).sign_internal(&[&[0, label_len], LABEL, &m], &rnd_arr);
    zeroize::Zeroize::zeroize(rnd_arr.as_mut_slice());
    let ed = ed25519_dalek::Signer::sign(&ed25519_key(seeds), &m);
    let mut sig = [0u8; SIGNATURE_SIZE];
    sig[..MLDSA44_SIGNATURE_SIZE].copy_from_slice(&mldsa.encode());
    sig[MLDSA44_SIGNATURE_SIZE..].copy_from_slice(&ed.to_bytes());
    Some(sig)
}

/// Sign, with fresh randomness from the operating system.
///
/// # Errors
/// [`crate::Error::Crypto`] when the operating system has no randomness to give.
pub fn sign(seeds: &[u8; PRIVATE_KEY_SIZE], message: &[u8]) -> crate::Result<[u8; SIGNATURE_SIZE]> {
    let mut rnd = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(rnd.as_mut_slice()).map_err(|_| crate::Error::Crypto)?;
    sign_with(seeds, message, b"", &rnd).ok_or(crate::Error::Crypto)
}

/// Whether `sig` is a valid signature of `message` (with context `ctx`) by `public`:
/// both components must verify.
#[must_use]
pub fn verify(public: &[u8; PUBLIC_KEY_SIZE], message: &[u8], ctx: &[u8], sig: &[u8]) -> bool {
    if sig.len() != SIGNATURE_SIZE {
        return false;
    }
    let Some(m) = m_prime(message, ctx) else {
        return false;
    };
    let (mldsa_pk, ed_pk) = public.split_at(MLDSA44_PUBLIC_KEY_SIZE);
    let (mldsa_sig, ed_sig) = sig.split_at(MLDSA44_SIGNATURE_SIZE);

    let Ok(enc_pk) = EncodedVerifyingKey::<MlDsa44>::try_from(mldsa_pk) else {
        return false;
    };
    let Ok(enc_sig) = EncodedSignature::<MlDsa44>::try_from(mldsa_sig) else {
        return false;
    };
    let Some(mldsa_sig) = ml_dsa::Signature::<MlDsa44>::decode(&enc_sig) else {
        return false;
    };
    let mldsa_ok = ml_dsa::VerifyingKey::<MlDsa44>::decode(&enc_pk).verify_with_context(&m, LABEL, &mldsa_sig);

    let Ok(ed_pk) = <[u8; 32]>::try_from(ed_pk) else {
        return false;
    };
    let Ok(ed_pk) = ed25519_dalek::VerifyingKey::from_bytes(&ed_pk) else {
        return false;
    };
    let Ok(ed_sig) = ed25519_dalek::Signature::from_slice(ed_sig) else {
        return false;
    };
    let ed_ok = ed_pk.verify(&m, &ed_sig).is_ok();

    mldsa_ok && ed_ok
}
