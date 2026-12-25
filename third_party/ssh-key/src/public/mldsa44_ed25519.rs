//! `ssh-mldsa44-ed25519` public keys: ML-DSA-44 and Ed25519 together, as OpenSSH 10.6 uses
//! them (see `crate::mldsa`).

use crate::{Error, Result};
use alloc::boxed::Box;
use core::fmt;
use encoding::{CheckedSum, Decode, Encode, Reader, Writer};

/// `ssh-mldsa44-ed25519` public key: the ML-DSA-44 public key (1312 bytes) followed by the
/// Ed25519 public key (32 bytes), encoded as one SSH string.
#[derive(Clone, Eq, Hash, PartialEq, PartialOrd, Ord)]
pub struct MlDsa44Ed25519PublicKey(pub Box<[u8; Self::BYTE_SIZE]>);

impl MlDsa44Ed25519PublicKey {
    /// Size of the public key in bytes.
    pub const BYTE_SIZE: usize = 1344;

    /// The ML-DSA-44 part.
    #[must_use]
    pub fn mldsa44(&self) -> &[u8] {
        &self.0[..1312]
    }

    /// The Ed25519 part.
    #[must_use]
    pub fn ed25519(&self) -> &[u8] {
        &self.0[1312..]
    }
}

impl AsRef<[u8; Self::BYTE_SIZE]> for MlDsa44Ed25519PublicKey {
    fn as_ref(&self) -> &[u8; Self::BYTE_SIZE] {
        &self.0
    }
}

impl Decode for MlDsa44Ed25519PublicKey {
    type Error = Error;

    fn decode(reader: &mut impl Reader) -> Result<Self> {
        let mut bytes = Box::new([0u8; Self::BYTE_SIZE]);
        reader.read_prefixed(|reader| reader.read(bytes.as_mut_slice()))?;
        Ok(Self(bytes))
    }
}

impl Encode for MlDsa44Ed25519PublicKey {
    fn encoded_len(&self) -> encoding::Result<usize> {
        [4, Self::BYTE_SIZE].checked_sum()
    }

    fn encode(&self, writer: &mut impl Writer) -> encoding::Result<()> {
        self.0.as_slice().encode(writer)?;
        Ok(())
    }
}

impl TryFrom<&[u8]> for MlDsa44Ed25519PublicKey {
    type Error = Error;

    fn try_from(bytes: &[u8]) -> Result<Self> {
        let bytes: [u8; Self::BYTE_SIZE] = bytes.try_into()?;
        Ok(Self(Box::new(bytes)))
    }
}

impl fmt::Debug for MlDsa44Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MlDsa44Ed25519PublicKey(")?;
        for byte in &self.0[..8] {
            write!(f, "{byte:02x}")?;
        }
        write!(f, "…)")
    }
}
