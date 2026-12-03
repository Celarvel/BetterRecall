// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5: ML-DSA-65 halves of root and release keys. Each P-256 key file gets a sibling with
//! `.mldsa65` appended to its full name (`root.pem.mldsa65`, `root.pub.mldsa65`) (private: PKCS#8 holding the 32-byte seed, passphrase-encrypted
//! like the P-256 key; public: one base64 line). The seed uses the `seed [0]` choice of the
//! ML-DSA private key encoding (draft-ietf-lamps-dilithium-certificates).

use std::fs;
use std::path::{Path, PathBuf};

use p256::elliptic_curve::zeroize::Zeroizing;
use pkcs8::der::{Decode, Encode};
use pkcs8::{AlgorithmIdentifierRef, EncryptedPrivateKeyInfo, LineEnding, ObjectIdentifier, PrivateKeyInfo};
use rand_core::{OsRng, RngCore};

/// id-ml-dsa-65 (NIST CSOR, FIPS 204).
const OID_ML_DSA_65: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.3.18");
const SEED_TAG: [u8; 2] = [0x80, 0x20]; // [0] IMPLICIT OCTET STRING, 32 bytes

/// Path of the ML-DSA-65 half that belongs to the P-256 key file `p`.
pub fn pq_path(p: &Path) -> PathBuf {
    // Full name + suffix: `root.pem` and `root.pub` must not share a half.
    let mut s = p.as_os_str().to_os_string();
    s.push(".mldsa65");
    PathBuf::from(s)
}

/// Generates a seed and writes `pq_path(private)` (encrypted when `passphrase` is set) and
/// `pq_path(public)`; refuses to overwrite either.
pub fn generate(private: &Path, public: &Path, passphrase: Option<&str>) -> Result<String, String> {
    let (sp, pp) = (pq_path(private), pq_path(public));
    for p in [&sp, &pp] {
        if p.exists() {
            return Err(format!("refusing to overwrite existing ML-DSA key '{}'", p.display()));
        }
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let pem = encode_private(&seed, passphrase)?;
    let public_b64 = br_trust::pq::public_from_seed(&seed);
    write_new(&sp, pem.as_bytes())?;
    write_new(&pp, format!("{public_b64}\n").as_bytes())?;
    Ok(public_b64)
}

fn encode_private(seed: &[u8; 32], passphrase: Option<&str>) -> Result<Zeroizing<String>, String> {
    let mut key = Zeroizing::new(SEED_TAG.to_vec());
    key.extend_from_slice(seed);
    let info = PrivateKeyInfo::new(
        AlgorithmIdentifierRef { oid: OID_ML_DSA_65, parameters: None },
        &key,
    );
    match passphrase {
        Some(pw) => info
            .encrypt(&mut OsRng, pw.as_bytes())
            .map_err(|e| format!("encrypting ML-DSA key: {e}"))?
            .to_pem("ENCRYPTED PRIVATE KEY", LineEnding::LF)
            .map_err(|e| format!("encoding ML-DSA key PEM: {e}")),
        None => {
            let der = Zeroizing::new(info.to_der().map_err(|e| format!("encoding ML-DSA key: {e}"))?);
            pkcs8::der::pem::encode_string("PRIVATE KEY", LineEnding::LF, &der)
                .map(Zeroizing::new)
                .map_err(|e| format!("encoding ML-DSA key: {e}"))
        }
    }
}

/// Seed of the ML-DSA half of private key `private`, or `None` when there is no such file.
/// `passphrase` opens an encrypted file.
pub fn read_seed(private: &Path, passphrase: Option<&str>) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
    let p = pq_path(private);
    if !p.exists() {
        return Ok(None);
    }
    let text = Zeroizing::new(
        fs::read_to_string(&p).map_err(|e| format!("reading '{}': {e}", p.display()))?,
    );
    let (label, der) = pkcs8::der::pem::decode_vec(text.trim().as_bytes())
        .map_err(|e| format!("'{}' is not a PEM key: {e}", p.display()))?;
    let der = Zeroizing::new(der);
    let plain = match label {
        "ENCRYPTED PRIVATE KEY" => {
            let pw = passphrase.ok_or_else(|| format!("'{}' needs the key passphrase", p.display()))?;
            let enc = EncryptedPrivateKeyInfo::from_der(&der)
                .map_err(|e| format!("'{}' is damaged: {e}", p.display()))?;
            Zeroizing::new(
                enc.decrypt(pw.as_bytes())
                    .map_err(|_| format!("wrong passphrase or damaged key '{}'", p.display()))?
                    .as_bytes()
                    .to_vec(),
            )
        }
        "PRIVATE KEY" => der.clone(),
        other => return Err(format!("'{}' has an unexpected PEM label '{other}'", p.display())),
    };
    let info = PrivateKeyInfo::from_der(&plain).map_err(|e| format!("'{}' is damaged: {e}", p.display()))?;
    if info.algorithm.oid != OID_ML_DSA_65 {
        return Err(format!("'{}' is not an ML-DSA-65 key", p.display()));
    }
    let k = info.private_key;
    if k.len() != 34 || k[..2] != SEED_TAG {
        return Err(format!("'{}' does not hold an ML-DSA-65 seed", p.display()));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&k[2..]);
    Ok(Some(seed))
}

/// Base64 ML-DSA-65 public half of public key file `public`, or `None` when absent.
pub fn read_public(public: &Path) -> Result<Option<String>, String> {
    let p = pq_path(public);
    if !p.exists() {
        return Ok(None);
    }
    let b64 = fs::read_to_string(&p).map_err(|e| format!("reading '{}': {e}", p.display()))?;
    let b64 = b64.trim().to_string();
    br_trust::pq::check_public(&b64).map_err(|e| format!("'{}': {e}", p.display()))?;
    Ok(Some(b64))
}

fn write_new(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("creating '{}': {e}", parent.display()))?;
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, data))
        .map_err(|e| format!("writing '{}': {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_round_trips_plain_and_encrypted() {
        let base = std::env::var_os("BR_TEST_TMP")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"K:\scratch\br-rust\test-tmp"));
        let dir = base.join(format!("br-sign-pq-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (name, pw) in [("plain", None), ("enc", Some("correct horse battery"))] {
            let private = dir.join(format!("{name}.pem"));
            let public = dir.join(format!("{name}.pub"));
            let public_b64 = generate(&private, &public, pw).unwrap();
            assert_eq!(Some(public_b64.clone()), read_public(&public).unwrap());
            let seed = read_seed(&private, pw).unwrap().unwrap();
            assert_eq!(public_b64, br_trust::pq::public_from_seed(&seed));
            assert!(generate(&private, &public, pw).is_err(), "no overwrite");
            if pw.is_some() {
                assert!(read_seed(&private, Some("wrong passphrase")).is_err());
                assert!(read_seed(&private, None).is_err());
                let text = fs::read_to_string(pq_path(&private)).unwrap();
                assert!(text.contains("ENCRYPTED PRIVATE KEY"));
            }
        }
        assert_eq!(None, read_seed(&dir.join("missing.pem"), None).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
