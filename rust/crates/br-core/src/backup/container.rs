// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The .brarchive container: salt, masked header, AES-256-GCM chunks (docs/system/brarchive-format.md).

use super::target::TargetFile;
use std::io::{self, Read, Seek, SeekFrom, Write};

use aes_gcm::aead::AeadInPlace;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce, Tag};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::BackupError;
use crate::crypto::secure_key::hkdf_sha256;
use crate::settings_guard::ct_eq;
use crate::win32;

pub const EXTENSION: &str = "brarchive";
pub const SALT_BYTES: usize = 32;
pub const CHUNK_BYTES: usize = 1 << 20;
const HEADER_BYTES: usize = 128;
const CHECKSUM_AT: usize = 96;
const PAYLOAD_AT: u64 = (SALT_BYTES + HEADER_BYTES) as u64;
const FILE_RANDOM_BYTES: usize = 32;
const HEAD_BYTES: usize = 256;
const TAG_BYTES: usize = 16;
const MARKER: &[u8; 8] = b"BRARCHIV";
const FORMAT: u16 = 1;
const MASK_KEY: &[u8] = b"betterrecall brarchive header";
const KEY_INFO: &[u8] = b"betterrecall brarchive v1";
const MAX_INDEX_BYTES: u64 = 16 << 20;
const MAX_ENTRIES: usize = 200_000;
const MAX_BODY_BYTES: u64 = 1 << 46;
pub const MAX_SMALL_BYTES: u64 = 32 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    pub mem_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl KdfParams {
    pub const CURRENT: Self = Self { mem_kib: 256 * 1024, passes: 4, lanes: 1 };

    // PRIVACY: the settings of a file are used before its password is known to be right, so a hostile file cannot ask for much memory or time.
    fn check(&self) -> Result<(), BackupError> {
        if !(8 * 1024..=1024 * 1024).contains(&self.mem_kib) || !(1..=10).contains(&self.passes) || !(1..=4).contains(&self.lanes) {
            return Err(BackupError::AsksTooMuch);
        }
        if win32::free_memory_bytes().is_some_and(|free| u64::from(self.mem_kib) * 1024 > free / 2) {
            return Err(BackupError::LowMemory);
        }
        Ok(())
    }
}

pub struct MasterKey {
    pub salt: [u8; SALT_BYTES],
    pub kdf: KdfParams,
    pub key: Zeroizing<Vec<u8>>,
}

impl MasterKey {
    pub fn new(password: &str) -> Result<Self, BackupError> {
        let mut salt = [0u8; SALT_BYTES];
        win32::fill_random(&mut salt);
        Self::derive(password, salt, KdfParams::CURRENT)
    }

    pub fn opens_with(&self, password: &str) -> Result<bool, BackupError> {
        Ok(ct_eq(&Self::derive(password, self.salt, self.kdf)?.key, &self.key))
    }

    fn derive(password: &str, salt: [u8; SALT_BYTES], kdf: KdfParams) -> Result<Self, BackupError> {
        let fail = |e: argon2::Error| BackupError::Internal(format!("Argon2id: {e}"));
        kdf.check()?;
        let params = Params::new(kdf.mem_kib, kdf.passes, kdf.lanes, Some(32)).map_err(fail)?;
        let password = Zeroizing::new(win32::composed_form(password));
        let mut key = Zeroizing::new(vec![0u8; 32]);
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_bytes(), &salt, &mut key)
            .map_err(fail)?;
        Ok(Self { salt, kdf, key })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Packing {
    None,
    Deflate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub packing: Packing,
    pub stored: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    pub app_version: String,
    pub created_ms: i64,
    pub automatic: bool,
    pub schema: i32,
    #[serde(default = "first_index_version")]
    pub index_version: i32,
    pub captures: i64,
    #[serde(default)]
    pub oldest_ms: Option<i64>,
    #[serde(default)]
    pub newest_ms: Option<i64>,
    #[serde(default)]
    pub months_left_out: Vec<String>,
    pub entries: Vec<Entry>,
}

fn first_index_version() -> i32 {
    1
}

impl Index {
    pub fn size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    format: u16,
    min_reader: u16,
    kdf: KdfParams,
    payload: u64,
    hash: [u8; 32],
}

impl Header {
    fn plain(&self) -> [u8; HEADER_BYTES] {
        let mut h = [0u8; HEADER_BYTES];
        h[..8].copy_from_slice(MARKER);
        h[8..10].copy_from_slice(&self.format.to_le_bytes());
        h[10..12].copy_from_slice(&self.min_reader.to_le_bytes());
        h[12..16].copy_from_slice(&self.kdf.mem_kib.to_le_bytes());
        h[16..20].copy_from_slice(&self.kdf.passes.to_le_bytes());
        h[20..24].copy_from_slice(&self.kdf.lanes.to_le_bytes());
        h[24..32].copy_from_slice(&self.payload.to_le_bytes());
        h[32..64].copy_from_slice(&self.hash);
        let sum = Sha256::digest(&h[..CHECKSUM_AT]);
        h[CHECKSUM_AT..].copy_from_slice(&sum);
        h
    }

    // PRIVACY: this only keeps the header from standing out in a hex editor. The mask comes from a constant in the public source, so anyone can take it off; nothing personal is in the header.
    fn mask(salt: &[u8; SALT_BYTES], h: &mut [u8; HEADER_BYTES]) {
        for (b, m) in h.iter_mut().zip(hkdf_sha256(MASK_KEY, salt, b"mask", HEADER_BYTES)) {
            *b ^= m;
        }
    }

    fn sealed(&self, salt: &[u8; SALT_BYTES]) -> [u8; HEADER_BYTES] {
        let mut h = self.plain();
        Self::mask(salt, &mut h);
        h
    }

    fn read(file: &mut TargetFile) -> Result<(Self, [u8; SALT_BYTES]), BackupError> {
        let length = file.metadata()?.len();
        if length < PAYLOAD_AT {
            return Err(BackupError::NotABackup);
        }
        let (mut salt, mut h) = ([0u8; SALT_BYTES], [0u8; HEADER_BYTES]);
        file.read_exact(&mut salt)?;
        file.read_exact(&mut h)?;
        Self::mask(&salt, &mut h);
        if h[..8] != *MARKER || Sha256::digest(&h[..CHECKSUM_AT])[..] != h[CHECKSUM_AT..] {
            return Err(BackupError::NotABackup);
        }
        let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().expect("4 bytes"));
        let header = Self {
            format: u16::from_le_bytes([h[8], h[9]]),
            min_reader: u16::from_le_bytes([h[10], h[11]]),
            kdf: KdfParams { mem_kib: u32_at(12), passes: u32_at(16), lanes: u32_at(20) },
            payload: u64::from_le_bytes(h[24..32].try_into().expect("8 bytes")),
            hash: h[32..64].try_into().expect("32 bytes"),
        };
        if header.min_reader > FORMAT {
            return Err(BackupError::Newer);
        }
        if length - PAYLOAD_AT != header.payload {
            return Err(BackupError::Incomplete);
        }
        if header.payload < payload_length(1) {
            return Err(BackupError::Damaged);
        }
        header.kdf.check()?;
        Ok((header, salt))
    }

    // PRIVACY: everything in the header except the hash, which is not known yet when the first chunk is written.
    fn bound(&self, salt: &[u8; SALT_BYTES]) -> Vec<u8> {
        let mut out = salt.to_vec();
        out.extend_from_slice(&Self { hash: [0; 32], ..*self }.plain()[..CHECKSUM_AT]);
        out
    }
}

struct Cipher {
    gcm: Aes256Gcm,
    prefix: [u8; 7],
}

impl Cipher {
    // PRIVACY: every file has its own random value, so no key and nonce pair is ever used twice, also when automatic backups share the master key.
    fn new(master: &[u8], file_random: &[u8]) -> Result<Self, BackupError> {
        let okm = Zeroizing::new(hkdf_sha256(master, file_random, KEY_INFO, 39));
        let mut prefix = [0u8; 7];
        prefix.copy_from_slice(&okm[32..39]);
        let gcm = Aes256Gcm::new_from_slice(&okm[..32])
            .map_err(|_| BackupError::Internal("archive key".to_string()))?;
        Ok(Self { gcm, prefix })
    }

    // PRIVACY: the counter and the last-chunk mark are part of the nonce, so a cut, swapped, repeated or joined chunk fails the check.
    fn nonce(&self, index: u32, last: bool) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[..7].copy_from_slice(&self.prefix);
        n[7..11].copy_from_slice(&index.to_be_bytes());
        n[11] = u8::from(last);
        n
    }

    fn seal(&self, index: u32, last: bool, aad: &[u8], buf: &mut [u8]) -> Result<[u8; TAG_BYTES], BackupError> {
        let tag = self
            .gcm
            .encrypt_in_place_detached(Nonce::from_slice(&self.nonce(index, last)), aad, buf)
            .map_err(|_| BackupError::Internal("archive chunk".to_string()))?;
        Ok(tag.into())
    }

    fn open(&self, index: u32, last: bool, aad: &[u8], buf: &mut [u8], tag: &[u8]) -> bool {
        self.gcm
            .decrypt_in_place_detached(Nonce::from_slice(&self.nonce(index, last)), aad, buf, Tag::from_slice(tag))
            .is_ok()
    }
}

// PRIVACY: sizes are rounded up (Padme, at most 12 %, about 1 % for large files), so the length of the file says little about the history.
fn padded(len: u64) -> u64 {
    let len = len.max(1 << 16);
    let e = u64::from(len.ilog2());
    let s = u64::from(e.ilog2()) + 1;
    let mask = (1u64 << (e - s)) - 1;
    (len + mask) & !mask
}

fn chunks(body: u64) -> u64 {
    body.div_ceil(CHUNK_BYTES as u64)
}

fn payload_length(body: u64) -> u64 {
    (FILE_RANDOM_BYTES + HEAD_BYTES + TAG_BYTES) as u64 + body + chunks(body) * TAG_BYTES as u64
}

pub struct ArchiveWriter {
    out: TargetFile,
    hash: Sha256,
    header: Header,
    salt: [u8; SALT_BYTES],
    cipher: Cipher,
    buf: Zeroizing<Vec<u8>>,
    next: u32,
    left: u64,
    body: u64,
    written: u64,
}

impl ArchiveWriter {
    pub fn length_for(index: &Index) -> Result<u64, BackupError> {
        let json = Zeroizing::new(serde_json::to_vec(index).map_err(|e| BackupError::Internal(e.to_string()))?);
        Ok(PAYLOAD_AT + payload_length(padded(json.len() as u64 + index.entries.iter().map(|e| e.stored).sum::<u64>())))
    }

    pub fn create(out: impl Into<TargetFile>, master: &MasterKey, data_key: &[u8], index: &Index) -> Result<Self, BackupError> {
        let mut out = out.into();
        let json = Zeroizing::new(serde_json::to_vec(index).map_err(|e| BackupError::Internal(e.to_string()))?);
        let content = json.len() as u64 + index.entries.iter().map(|e| e.stored).sum::<u64>();
        let body = padded(content);
        if data_key.len() != 32 || json.len() as u64 > MAX_INDEX_BYTES || body > MAX_BODY_BYTES || index.entries.len() > MAX_ENTRIES {
            return Err(BackupError::Internal("the history is too large for this format".to_string()));
        }
        let mut random = [0u8; FILE_RANDOM_BYTES];
        win32::fill_random(&mut random);
        let cipher = Cipher::new(&master.key, &random)?;
        let header = Header {
            format: FORMAT,
            min_reader: FORMAT,
            kdf: master.kdf,
            payload: payload_length(body),
            hash: [0; 32],
        };

        let mut head = Zeroizing::new([0u8; HEAD_BYTES]);
        head[..4].copy_from_slice(&(json.len() as u32).to_le_bytes());
        head[8..16].copy_from_slice(&content.to_le_bytes());
        head[16..24].copy_from_slice(&body.to_le_bytes());
        head[32..64].copy_from_slice(data_key);
        let tag = cipher.seal(0, false, &header.bound(&master.salt), &mut head[..])?;
        out.write_all(&master.salt)?;
        out.write_all(&header.sealed(&master.salt))?;

        let mut w = Self {
            out,
            hash: Sha256::new(),
            header,
            salt: master.salt,
            cipher,
            buf: Zeroizing::new(Vec::with_capacity(CHUNK_BYTES)),
            next: 1,
            left: content,
            body,
            written: 0,
        };
        w.emit(&random)?;
        w.emit(&head[..])?;
        w.emit(&tag)?;
        w.write(&json)?;
        Ok(w)
    }

    fn emit(&mut self, data: &[u8]) -> Result<(), BackupError> {
        self.hash.update(data);
        self.out.write_all(data)?;
        Ok(())
    }

    pub fn write(&mut self, data: &[u8]) -> Result<(), BackupError> {
        self.left = self
            .left
            .checked_sub(data.len() as u64)
            .ok_or_else(|| BackupError::Internal("more data than the index says".to_string()))?;
        self.put(data)
    }

    fn put(&mut self, mut data: &[u8]) -> Result<(), BackupError> {
        while !data.is_empty() {
            let n = data.len().min(CHUNK_BYTES - self.buf.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() == CHUNK_BYTES {
                self.flush_chunk()?;
            }
        }
        Ok(())
    }

    fn flush_chunk(&mut self) -> Result<(), BackupError> {
        self.written += self.buf.len() as u64;
        let last = self.written == self.body;
        let tag = self.cipher.seal(self.next, last, b"", &mut self.buf)?;
        self.next += 1;
        self.hash.update(&self.buf);
        self.out.write_all(&self.buf)?;
        self.emit(&tag)?;
        self.buf.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<TargetFile, BackupError> {
        if self.left != 0 {
            return Err(BackupError::Internal("less data than the index says".to_string()));
        }
        let zeros = vec![0u8; CHUNK_BYTES];
        loop {
            let left = self.body - self.written - self.buf.len() as u64;
            if left == 0 {
                break;
            }
            self.put(&zeros[..left.min(zeros.len() as u64) as usize])?;
        }
        if !self.buf.is_empty() {
            self.flush_chunk()?;
        }
        self.header.hash = self.hash.finalize_reset().into();
        self.out.seek(SeekFrom::Start(SALT_BYTES as u64))?;
        self.out.write_all(&self.header.sealed(&self.salt))?;
        self.out.sync_all()?;
        Ok(self.out)
    }
}

pub enum Secret<'a> {
    Password(&'a str),
    Master(&'a MasterKey),
}

pub struct ArchiveReader {
    file: TargetFile,
    hash: Sha256,
    expected: [u8; 32],
    cipher: Cipher,
    pub index: Index,
    pub data_key: Zeroizing<Vec<u8>>,
    buf: Zeroizing<Vec<u8>>,
    at: usize,
    next: u32,
    chunk_left: u64,
    content_left: u64,
}

impl ArchiveReader {
    // PRIVACY: everything read here may come from a hostile file, so each size is checked against the real length of the file before memory is taken.
    pub fn open(file: impl Into<TargetFile>, secret: &Secret<'_>, stop: &dyn Fn() -> bool) -> Result<Self, BackupError> {
        let mut file = file.into();
        let (header, salt) = Header::read(&mut file)?;
        let master = match secret {
            Secret::Master(m) if m.salt != salt || m.kdf != header.kdf => return Err(BackupError::Damaged),
            Secret::Master(m) => m.key.clone(),
            Secret::Password(pw) => MasterKey::derive(pw, salt, header.kdf)?.key,
        };
        let mut first = [0u8; FILE_RANDOM_BYTES + HEAD_BYTES + TAG_BYTES];
        file.read_exact(&mut first)?;
        let (random, sealed) = first.split_at(FILE_RANDOM_BYTES);
        let cipher = Cipher::new(&master, random)?;
        drop(master);
        let mut head = Zeroizing::new([0u8; HEAD_BYTES]);
        head.copy_from_slice(&sealed[..HEAD_BYTES]);
        let mut hash = Sha256::new();
        hash.update(first);
        if !cipher.open(0, false, &header.bound(&salt), &mut head[..], &sealed[HEAD_BYTES..]) {
            return Err(if payload_matches(&mut file, hash, &header.hash, stop)? && matches!(secret, Secret::Password(_)) {
                BackupError::WrongPassword
            } else {
                BackupError::Damaged
            });
        }

        let u64_at = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().expect("8 bytes"));
        let json_len = u64::from(u32::from_le_bytes(head[..4].try_into().expect("4 bytes")));
        let (content, body) = (u64_at(8), u64_at(16));
        if body == 0
            || body > MAX_BODY_BYTES
            || content > body
            || json_len > content.min(MAX_INDEX_BYTES)
            || payload_length(body) != header.payload
        {
            return Err(BackupError::Damaged);
        }
        let mut r = Self {
            file,
            hash,
            expected: header.hash,
            cipher,
            index: Index {
                app_version: String::new(),
                created_ms: 0,
                automatic: false,
                schema: 0,
                index_version: 1,
                captures: 0,
                oldest_ms: None,
                newest_ms: None,
                months_left_out: Vec::new(),
                entries: Vec::new(),
            },
            data_key: Zeroizing::new(head[32..64].to_vec()),
            buf: Zeroizing::new(Vec::new()),
            at: 0,
            next: 1,
            chunk_left: body,
            content_left: content,
        };
        let mut json = Zeroizing::new(vec![0u8; json_len as usize]);
        r.read_exact(&mut json)?;
        r.index = serde_json::from_slice(&json).map_err(|_| BackupError::Damaged)?;
        let mut stored = json_len;
        for e in &r.index.entries {
            stored = stored.checked_add(e.stored).ok_or(BackupError::Damaged)?;
            let fits = match e.packing {
                Packing::None => e.size == e.stored,
                Packing::Deflate => e.size <= MAX_SMALL_BYTES && e.stored <= MAX_SMALL_BYTES,
            };
            if !fits {
                return Err(BackupError::Damaged);
            }
        }
        if stored != content || r.index.entries.len() > MAX_ENTRIES {
            return Err(BackupError::Damaged);
        }
        Ok(r)
    }

    fn next_chunk(&mut self) -> Result<(), BackupError> {
        let n = self.chunk_left.min(CHUNK_BYTES as u64) as usize;
        self.buf.resize(n, 0);
        let mut tag = [0u8; TAG_BYTES];
        self.file.read_exact(&mut self.buf).and_then(|()| self.file.read_exact(&mut tag)).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof { BackupError::Damaged } else { BackupError::Io(e) }
        })?;
        self.hash.update(&self.buf);
        self.hash.update(tag);
        self.chunk_left -= n as u64;
        if !self.cipher.open(self.next, self.chunk_left == 0, b"", &mut self.buf, &tag) {
            self.buf.clear();
            return Err(BackupError::Damaged);
        }
        self.next += 1;
        self.at = 0;
        Ok(())
    }

    pub fn read_exact(&mut self, mut out: &mut [u8]) -> Result<(), BackupError> {
        self.content_left = self.content_left.checked_sub(out.len() as u64).ok_or(BackupError::Damaged)?;
        while !out.is_empty() {
            if self.at == self.buf.len() {
                self.next_chunk()?;
            }
            let n = out.len().min(self.buf.len() - self.at);
            out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
            self.at += n;
            out = &mut out[n..];
        }
        Ok(())
    }

    // PRIVACY: a file counts as whole only when every chunk up to the marked last one was read and passed its check.
    pub fn finish(mut self) -> Result<(), BackupError> {
        if self.content_left != 0 {
            return Err(BackupError::Damaged);
        }
        while self.chunk_left > 0 {
            self.next_chunk()?;
        }
        if self.hash.finalize_reset()[..] != self.expected {
            return Err(BackupError::Damaged);
        }
        Ok(())
    }
}

// PRIVACY: tells a wrong password from a damaged file. It reads the whole file, so it runs only after the password did not open it.
fn payload_matches(file: &mut TargetFile, mut hash: Sha256, expected: &[u8; 32], stop: &dyn Fn() -> bool) -> Result<bool, BackupError> {
    let mut buf = vec![0u8; CHUNK_BYTES];
    loop {
        if stop() {
            return Err(BackupError::Cancelled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hash.finalize()[..] == *expected);
        }
        hash.update(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::PathBuf;

    use super::*;

    const QUICK: KdfParams = KdfParams { mem_kib: 8 * 1024, passes: 1, lanes: 1 };
    const PASSWORD: &str = "right password";
    const MIB: usize = 1 << 20;

    struct Sample {
        path: PathBuf,
        bytes: Vec<u8>,
        data: Vec<u8>,
    }

    impl Drop for Sample {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn index(size: u64) -> Index {
        Index {
            app_version: "0.8.0".to_string(),
            created_ms: 1_700_000_000_000,
            automatic: false,
            schema: 2,
            index_version: 1,
            captures: 5,
            oldest_ms: Some(1),
            newest_ms: Some(2),
            months_left_out: Vec::new(),
            entries: vec![Entry { name: "store.db".to_string(), packing: Packing::None, stored: size, size }],
        }
    }

    fn sample(tag: &str, size: usize) -> Sample {
        let base = std::env::var_os("BR_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("br-arch-{tag}-{}", std::process::id()));
        let data: Vec<u8> = (0..size).map(|i| (i / 4096) as u8).collect();
        let mut salt = [0u8; SALT_BYTES];
        win32::fill_random(&mut salt);
        let master = MasterKey::derive(PASSWORD, salt, QUICK).unwrap();
        let mut w = ArchiveWriter::create(File::create(&path).unwrap(), &master, &[7; 32], &index(size as u64)).unwrap();
        w.write(&data).unwrap();
        w.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        Sample { path, bytes, data }
    }

    impl Sample {
        fn read(&self, bytes: &[u8], password: &str) -> Result<Vec<u8>, BackupError> {
            std::fs::write(&self.path, bytes).unwrap();
            let mut r = ArchiveReader::open(File::open(&self.path)?, &Secret::Password(password), &|| false)?;
            assert_eq!(r.data_key[..], [7; 32]);
            let mut out = vec![0u8; r.index.entries[0].size as usize];
            r.read_exact(&mut out)?;
            r.finish()?;
            Ok(out)
        }

        fn error(&self, bytes: &[u8]) -> String {
            self.read(bytes, PASSWORD).unwrap_err().to_string()
        }

        fn salt(&self) -> [u8; SALT_BYTES] {
            self.bytes[..SALT_BYTES].try_into().unwrap()
        }

        fn with_header(&self, bytes: &[u8], edit: impl FnOnce(&mut Header)) -> Vec<u8> {
            let mut out = bytes.to_vec();
            let mut h: [u8; HEADER_BYTES] = out[SALT_BYTES..PAYLOAD_AT as usize].try_into().unwrap();
            Header::mask(&self.salt(), &mut h);
            let at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
            let mut header = Header {
                format: u16::from_le_bytes([h[8], h[9]]),
                min_reader: u16::from_le_bytes([h[10], h[11]]),
                kdf: KdfParams { mem_kib: at(12), passes: at(16), lanes: at(20) },
                payload: (out.len() as u64) - PAYLOAD_AT,
                hash: Sha256::digest(&out[PAYLOAD_AT as usize..]).into(),
            };
            edit(&mut header);
            out[SALT_BYTES..PAYLOAD_AT as usize].copy_from_slice(&header.sealed(&self.salt()));
            out
        }
    }

    fn flipped(bytes: &[u8], at: usize) -> Vec<u8> {
        let mut b = bytes.to_vec();
        b[at] ^= 1;
        b
    }

    #[test]
    fn each_fault_of_a_file_has_its_own_message() {
        let _why = br_testwhy::why!("F4 a restore could not say whether the password was wrong or the file was cut, damaged, foreign or newer; the header and its hash tell them apart");
        let s = sample("faults", 3 * MIB + 5000);
        assert!(s.read(&s.bytes, PASSWORD).unwrap() == s.data);
        assert_eq!(s.read(&s.bytes, "wrong password").unwrap_err().to_string(), "The password is wrong.");
        let foreign = "This is not a BetterRecall backup, or its first part is damaged.";
        for at in [0, 31, 32, 40, 42, 60, 70, 159] {
            assert_eq!(s.error(&flipped(&s.bytes, at)), foreign, "byte {at}");
        }
        assert_eq!(s.error(b"PK\x03\x04 some zip"), foreign);
        assert_eq!(s.error(&[]), foreign);
        assert_eq!(s.error(&vec![0x55; 300_000]), foreign);
        for at in [160, 200, 500, MIB, 2 * MIB, s.bytes.len() - 1] {
            assert_eq!(s.error(&flipped(&s.bytes, at)), "This backup is damaged.", "byte {at}");
        }
        for cut in [161, 1000, MIB, s.bytes.len() - 1] {
            assert_eq!(s.error(&s.bytes[..cut]), "This backup is incomplete.", "cut at {cut}");
        }
        let newer = s.with_header(&s.bytes, |h| (h.format, h.min_reader) = (2, 2));
        assert_eq!(s.error(&newer), "This backup was made by a newer version of BetterRecall. Update first.");
    }

    #[test]
    fn a_changed_file_with_a_new_hash_is_still_found() {
        let _why = br_testwhy::why!("F4 anyone can calculate the SHA-256 in the header again; the encryption checks the header and the place of every chunk");
        let s = sample("forged", 4 * MIB + 5000);
        let damaged = |b: &[u8], what: &str| assert!(
            matches!(s.read(b, PASSWORD), Err(BackupError::Damaged | BackupError::WrongPassword)),
            "{what}"
        );
        assert!(s.read(&s.with_header(&s.bytes, |_| {}), PASSWORD).is_ok(), "an unchanged header passes");
        damaged(&s.with_header(&s.bytes, |h| h.format = 0), "format");
        damaged(&s.with_header(&s.bytes, |h| h.min_reader = 0), "smallest reader");
        damaged(&s.with_header(&s.bytes, |h| h.kdf.passes = 2), "passes");

        let first = PAYLOAD_AT as usize + FILE_RANDOM_BYTES + HEAD_BYTES + TAG_BYTES;
        let chunk = CHUNK_BYTES + TAG_BYTES;
        let mut swapped = s.bytes.clone();
        let (a, b) = swapped[first..].split_at_mut(chunk);
        a.swap_with_slice(&mut b[..chunk]);
        assert_eq!(s.error(&s.with_header(&swapped, |_| {})), "This backup is damaged.");
        let mut repeated = s.bytes.clone();
        repeated.copy_within(first..first + chunk, first + chunk);
        assert_eq!(s.error(&s.with_header(&repeated, |_| {})), "This backup is damaged.");
        let short = &s.bytes[..first + 2 * chunk];
        damaged(&s.with_header(short, |_| {}), "whole chunks cut off");
        for at in [200, first + 10, s.bytes.len() - 3] {
            let forged = flipped(&s.bytes, at);
            damaged(&s.with_header(&forged, |_| {}), "flipped byte with a new hash");
        }
    }

    #[test]
    fn a_file_cannot_ask_for_much_memory() {
        let _why = br_testwhy::why!("F4 the Argon2id settings of a file are used before its password is checked; too high ones are refused before memory is taken");
        let s = sample("greedy", 1000);
        for kdf in [
            KdfParams { mem_kib: u32::MAX, ..QUICK },
            KdfParams { mem_kib: 1024 * 1024 + 1, ..QUICK },
            KdfParams { passes: 11, ..QUICK },
            KdfParams { lanes: 5, ..QUICK },
        ] {
            let at = std::time::Instant::now();
            assert_eq!(s.error(&s.with_header(&s.bytes, |h| h.kdf = kdf)), "This backup asks for more than BetterRecall allows.");
            assert!(at.elapsed().as_millis() < 100);
        }
    }

    #[test]
    fn nothing_in_a_file_stands_out() {
        let _why = br_testwhy::why!("F4 the user wants no part of a backup to be recognisable in a hex editor, its first bytes included");
        let (a, b) = (sample("plain-a", 2 * MIB), sample("plain-b", 2 * MIB));
        let same = a.bytes.iter().zip(&b.bytes).take(4096).filter(|(x, y)| x == y).count();
        assert!(same < 60, "{same} of the first 4096 bytes are the same in two files");
        for s in [&a, &b] {
            for text in [&MARKER[..], b"store.db", b"0.8.0", b"captures", &[0u8; 8]] {
                assert!(!s.bytes.windows(text.len()).any(|w| w == text), "{}", String::from_utf8_lossy(text));
            }
            let mut counts = [0usize; 256];
            s.bytes.iter().for_each(|b| counts[*b as usize] += 1);
            let even = s.bytes.len() / 256;
            assert!(counts.iter().all(|c| c.abs_diff(even) < even / 10));
        }
    }
}
