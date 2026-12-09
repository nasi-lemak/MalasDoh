//! `ssh-mldsa44-ed25519` key pairs, as OpenSSH 10.6 stores them (see `crate::mldsa`).

use crate::{Error, Result, public::MlDsa44Ed25519PublicKey};
use core::fmt;
use ctutils::{Choice, CtEq};
use encoding::{CheckedSum, Decode, Encode, Reader, Writer};
use zeroize::Zeroizing;

#[cfg(all(feature = "mldsa", feature = "rand_core"))]
use rand_core::CryptoRng;

/// `ssh-mldsa44-ed25519` key pair.
///
/// The private key is the 32-byte ML-DSA-44 seed followed by the 32-byte Ed25519 seed. In an
/// OpenSSH private key it follows the public key, each as an SSH string.
#[derive(Clone)]
pub struct MlDsa44Ed25519Keypair {
    /// Public key.
    pub public: MlDsa44Ed25519PublicKey,

    /// The two seeds.
    seeds: Zeroizing<[u8; Self::PRIVATE_SIZE]>,
}

impl MlDsa44Ed25519Keypair {
    /// Size of the private key (the two seeds) in bytes.
    pub const PRIVATE_SIZE: usize = 64;

    /// Make the key pair from its two seeds (ML-DSA-44's, then Ed25519's).
    #[cfg(feature = "mldsa")]
    #[must_use]
    pub fn from_seeds(seeds: &[u8; Self::PRIVATE_SIZE]) -> Self {
        Self {
            public: MlDsa44Ed25519PublicKey(alloc::boxed::Box::new(crate::mldsa::public_key(seeds))),
            seeds: Zeroizing::new(*seeds),
        }
    }

    /// Generate a random key pair.
    #[cfg(all(feature = "mldsa", feature = "rand_core"))]
    pub fn random<R: CryptoRng + ?Sized>(rng: &mut R) -> Self {
        let mut seeds = Zeroizing::new([0u8; Self::PRIVATE_SIZE]);
        rng.fill_bytes(seeds.as_mut_slice());
        Self::from_seeds(&seeds)
    }

    /// The private key: the two seeds.
    #[must_use]
    pub fn seeds(&self) -> &[u8; Self::PRIVATE_SIZE] {
        &self.seeds
    }
}

impl CtEq for MlDsa44Ed25519Keypair {
    fn ct_eq(&self, other: &Self) -> Choice {
        Choice::from(u8::from(self.public == other.public)) & self.seeds.ct_eq(&other.seeds)
    }
}

impl Eq for MlDsa44Ed25519Keypair {}

impl PartialEq for MlDsa44Ed25519Keypair {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other).into()
    }
}

impl Decode for MlDsa44Ed25519Keypair {
    type Error = Error;

    fn decode(reader: &mut impl Reader) -> Result<Self> {
        let public = MlDsa44Ed25519PublicKey::decode(reader)?;
        let mut seeds = Zeroizing::new([0u8; Self::PRIVATE_SIZE]);
        reader.read_prefixed(|reader| reader.read(seeds.as_mut_slice()))?;

        // The public key must be the one the seeds make.
        #[cfg(feature = "mldsa")]
        if crate::mldsa::public_key(&seeds) != *public.0 {
            return Err(Error::Crypto);
        }

        Ok(Self { public, seeds })
    }
}

impl Encode for MlDsa44Ed25519Keypair {
    fn encoded_len(&self) -> encoding::Result<usize> {
        [self.public.encoded_len()?, 4, Self::PRIVATE_SIZE].checked_sum()
    }

    fn encode(&self, writer: &mut impl Writer) -> encoding::Result<()> {
        self.public.encode(writer)?;
        self.seeds.as_slice().encode(writer)?;
        Ok(())
    }
}

impl From<&MlDsa44Ed25519Keypair> for MlDsa44Ed25519PublicKey {
    fn from(keypair: &MlDsa44Ed25519Keypair) -> MlDsa44Ed25519PublicKey {
        keypair.public.clone()
    }
}

impl fmt::Debug for MlDsa44Ed25519Keypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MlDsa44Ed25519Keypair")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}
