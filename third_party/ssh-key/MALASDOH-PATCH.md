# ssh-key 0.7.0-rc.11, patched for MalasDoh

This is ssh-key 0.7.0-rc.11 from crates.io (Apache-2.0 OR MIT, see
`LICENSE-APACHE` and `LICENSE-MIT`), the version russh 0.64 uses, put in its
place through `[patch.crates-io]` in the workspace's `Cargo.toml`.

It adds OpenSSH 10.6's post-quantum signature, `ssh-mldsa44-ed25519`:
ML-DSA-44 (FIPS 204, through RustCrypto's `ml-dsa`) and Ed25519 sign the same
message and both must verify, as OpenSSH's `ssh-mldsa-eddsa.c` does it
(draft-miller-sshm-mldsa44-ed25519-composite-sigs, on the composite scheme of
draft-ietf-lamps-pq-composite-sigs). With the new `mldsa` feature:

- `src/mldsa.rs`: the composite signature itself;
- `src/public/mldsa44_ed25519.rs`, `src/private/mldsa44_ed25519.rs`: the
  public key and the key pair, in OpenSSH's encoding (keys, private key
  files, certificates, agent messages);
- `Algorithm::MlDsa44Ed25519`, `KeyData::MlDsa44Ed25519` and
  `KeypairData::MlDsa44Ed25519`, signing and verifying for them, and the
  certificate type `ssh-mldsa44-ed25519-cert` (OpenSSH 10.6 dropped the
  usual `-v01@openssh.com`).

Also, `AlgorithmName` accepts names without `@domain`, which RFC 4251 allows
and OpenSSH 10.6 uses. Before, a certificate signed by such a CA could not be
read at all; now one signed by a CA this library does not know (OpenSSH's
coming `ssh-mldsa87-p384`, say) can still be read and passed to the server.

`tests/mldsa44_ed25519.rs` checks all this against OpenSSH 10.6p2's own test
data (`regress/unittests`, copied into `tests/examples/openssh-10.6`): its
key files, one encrypted with a passphrase, a certificate, a signature made
by `ssh-keygen -Y sign`, and the draft's test vectors it tests with.

Left out of the copy: upstream's `tests/examples/id_ed25519.64cols` and its
test (`decode_ed25519_openssh_64cols`), because GitHub's push protection
takes that test key for a leaked one.

Drop this copy once an ssh-key release that russh uses has the algorithm.
