// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: ML-DSA-65 (FIPS 204) half of hybrid release and root signatures.

use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, ExpandedSigningKey, MlDsa65, Signature, VerifyingKey,
};

use crate::{TrustError, base64};

pub const CONTEXT: &[u8] = b"BetterRecall release trust";
pub const PUBLIC_LEN: usize = 1952;
pub const SIGNATURE_LEN: usize = 3309;
pub const SEED_LEN: usize = 32;

fn signing_key(seed: &[u8; SEED_LEN]) -> ExpandedSigningKey<MlDsa65> {
    ExpandedSigningKey::<MlDsa65>::from_seed(&(*seed).into())
}

pub fn public_from_seed(seed: &[u8; SEED_LEN]) -> String {
    base64::encode(signing_key(seed).verifying_key().encode().as_slice())
}

pub fn sign(bytes: &[u8], seed: &[u8; SEED_LEN]) -> Result<String, TrustError> {
    let sig = signing_key(seed)
        .sign_deterministic(bytes, CONTEXT)
        .map_err(|_| TrustError::BadFormat("ML-DSA signing failed".to_string()))?;
    Ok(base64::encode(sig.encode().as_slice()))
}

pub fn check_public(public_b64: &str) -> Result<(), TrustError> {
    decode_public(public_b64).map(|_| ())
}

fn decode_public(public_b64: &str) -> Result<VerifyingKey<MlDsa65>, TrustError> {
    let raw = base64::decode(public_b64)
        .map_err(|_| TrustError::BadFormat("invalid ML-DSA-65 public key encoding".to_string()))?;
    let enc = EncodedVerifyingKey::<MlDsa65>::try_from(raw.as_slice()).map_err(|_| {
        TrustError::BadFormat(format!(
            "ML-DSA-65 public key must be {PUBLIC_LEN} bytes, got {}",
            raw.len()
        ))
    })?;
    Ok(VerifyingKey::<MlDsa65>::decode(&enc))
}

pub fn verify(bytes: &[u8], sig_b64: &str, public_b64: &str) -> Result<(), TrustError> {
    let vk = decode_public(public_b64).map_err(|_| TrustError::BadSignature)?;
    let raw = base64::decode(sig_b64).map_err(|_| TrustError::BadSignature)?;
    let enc =
        EncodedSignature::<MlDsa65>::try_from(raw.as_slice()).map_err(|_| TrustError::BadSignature)?;
    let sig = Signature::<MlDsa65>::decode(&enc).ok_or(TrustError::BadSignature)?;
    if vk.verify_with_context(bytes, CONTEXT, &sig) {
        Ok(())
    } else {
        Err(TrustError::BadSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_and_sizes() {
        let _why = br_testwhy::why!("d0ff35b: ML-DSA-65 hybrid signatures use deterministic 32-byte seed, 1952 B pubkey, 3309 B sig, and fixed context string (agents.md 3.14)");
        let seed = [7u8; 32];
        let public = public_from_seed(&seed);
        assert_eq!(base64::decode(&public).unwrap().len(), PUBLIC_LEN);
        let sig = sign(b"hello", &seed).unwrap();
        assert_eq!(base64::decode(&sig).unwrap().len(), SIGNATURE_LEN);
        assert_eq!(sig, sign(b"hello", &seed).unwrap(), "deterministic");
        verify(b"hello", &sig, &public).unwrap();
        assert_eq!(verify(b"hellp", &sig, &public), Err(TrustError::BadSignature));
        let other = public_from_seed(&[8u8; 32]);
        assert_eq!(verify(b"hello", &sig, &other), Err(TrustError::BadSignature));
        assert!(check_public("AAAA").is_err());
        let mut raw = base64::decode(&sig).unwrap();
        raw[100] ^= 1;
        assert_eq!(
            verify(b"hello", &base64::encode(&raw), &public),
            Err(TrustError::BadSignature)
        );
    }
}
