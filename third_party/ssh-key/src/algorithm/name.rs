use alloc::string::String;
use core::str::{self, FromStr};
use encoding::LabelError;

/// The suffix added to the `name` in a `name@domainname` algorithm string identifier.
const CERT_STR_SUFFIX: &str = "-cert-v01";

/// According to [RFC4251 § 6], algorithm names are ASCII strings that are at most 64
/// characters long.
///
/// [RFC4251 § 6]: https://www.rfc-editor.org/rfc/rfc4251.html#section-6
const MAX_ALGORITHM_NAME_LEN: usize = 64;

/// The suffix OpenSSH 10.6 adds to a name without a domain (`ssh-mldsa44-ed25519-cert`).
const CERT_SUFFIX_NO_DOMAIN: &str = "-cert";

/// The maximum length of the certificate string identifier is [`MAX_ALGORITHM_NAME_LEN`] +
/// `"-cert-v01".len()` (the certificate identifier is obtained by inserting `"-cert-v01"` in the
/// algorithm name).
const MAX_CERT_STR_LEN: usize = MAX_ALGORITHM_NAME_LEN + CERT_STR_SUFFIX.len();

/// A string representing an additional algorithm name, either in the `name@domainname` format
/// or a plain name such as `ssh-mldsa44-ed25519` (see [RFC4251 § 6]).
///
/// Additional algorithm names must be non-empty printable ASCII strings no longer than 64
/// characters.
///
/// This also provides the string identifier for the corresponding OpenSSH certificate format:
/// `name-cert-v01@domainname` for `name@domainname`, and `name-cert` for a plain name (as
/// OpenSSH 10.6 names `ssh-mldsa44-ed25519-cert`).
///
/// NOTE: RFC4251 specifies additional validation criteria for algorithm names, but we do not
/// implement all of them here.
///
/// [RFC4251 § 6]: https://www.rfc-editor.org/rfc/rfc4251.html#section-6
#[derive(Clone, Debug, Eq, Hash, PartialEq, PartialOrd, Ord)]
pub struct AlgorithmName {
    /// The string identifier which corresponds to this algorithm.
    id: String,
}

impl AlgorithmName {
    /// Create a new algorithm identifier.
    ///
    /// # Errors
    /// Returns [`LabelError`] in the event the identifier is invalid.
    pub fn new(id: impl Into<String>) -> Result<Self, LabelError> {
        let id = id.into();
        validate_algorithm_id(&id, MAX_ALGORITHM_NAME_LEN)?;
        split_algorithm_id(&id)?;
        Ok(Self { id })
    }

    /// Get the string identifier which corresponds to this algorithm name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.id
    }

    /// Get the string identifier which corresponds to the OpenSSH certificate format.
    #[must_use]
    #[allow(clippy::missing_panics_doc, reason = "should not panic")]
    pub fn certificate_type(&self) -> String {
        match split_algorithm_id(&self.id).expect("format checked in constructor") {
            (name, Some(domain)) => format!("{name}{CERT_STR_SUFFIX}@{domain}"),
            (name, None) => format!("{name}{CERT_SUFFIX_NO_DOMAIN}"),
        }
    }

    /// Create a new [`AlgorithmName`] from an OpenSSH certificate format string identifier.
    ///
    /// # Errors
    /// Returns [`LabelError`] in the event the identifier is invalid.
    pub fn from_certificate_type(id: &str) -> Result<Self, LabelError> {
        validate_algorithm_id(id, MAX_CERT_STR_LEN)?;

        // Derive the algorithm name from the certificate format string identifier:
        let id = match split_algorithm_id(id)? {
            (name, Some(domain)) => {
                let name = name
                    .strip_suffix(CERT_STR_SUFFIX)
                    .ok_or_else(|| LabelError::new(id))?;
                format!("{name}@{domain}")
            }
            (name, None) => name
                .strip_suffix(CERT_SUFFIX_NO_DOMAIN)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| LabelError::new(id))?
                .into(),
        };
        Ok(Self { id })
    }
}

impl FromStr for AlgorithmName {
    type Err = LabelError;

    fn from_str(id: &str) -> Result<Self, LabelError> {
        Self::new(id)
    }
}

/// Check if the length of `id` is at most `n`, and that `id` only consists of ASCII characters.
fn validate_algorithm_id(id: &str, n: usize) -> Result<(), LabelError> {
    if id.len() > n || !id.is_ascii() {
        return Err(LabelError::new(id));
    }

    Ok(())
}

/// Split an algorithm string identifier into its name and, for `name@domainname`, its domain.
///
/// Per RFC4251 § 6 a name is printable ASCII (no spaces, no commas), and a name without a domain
/// is one of the IETF's, such as OpenSSH 10.6's `ssh-mldsa44-ed25519`.
fn split_algorithm_id(id: &str) -> Result<(&str, Option<&str>), LabelError> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_graphic() && b != b',') {
        return Err(LabelError::new(id));
    }
    let Some((name, domain)) = id.split_once('@') else {
        return Ok((id, None));
    };

    // TODO: validate name and domain_name according to the criteria from RFC4251
    if name.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(LabelError::new(id));
    }

    Ok((name, Some(domain)))
}
