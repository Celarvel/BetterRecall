// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod blob_cipher;
pub mod hello_interop;
pub mod key_vault;
pub mod secure_key;
pub mod tpm_seal;
pub mod unlock_password;

use std::io;

use thiserror::Error;

pub use blob_cipher::{BlobCipher, BlobReader, BlobWriter};
pub use hello_interop::{HelloInterop, HelloVerifyResult};
pub use key_vault::{
    DpapiProvider, HelloProvider, KeyVault, TpmProvider, Win32DpapiProvider, Win32HelloProvider,
    Win32TpmProvider,
};
pub use secure_key::SecureKey;
pub use unlock_password::{PasswordCheck, UnlockPassword};

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("{0}")]
    KeyLost(String),
    #[error("{0}")]
    Cryptographic(String),
    #[error("{0}")]
    InvalidArgument(String),
    #[error("{0}")]
    InvalidState(String),
    #[error("The recovery code belongs to an earlier data key.")]
    EarlierKey,
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}
