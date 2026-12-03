// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5: the data key as a TPM 2.0 sealed data object under the Windows storage root key
//! (persistent handle `0x81000001`), through TBS. The object's private part is protected inside
//! the TPM by the storage key's symmetric key, so no asymmetric step guards the data key (safe
//! against a future quantum computer, unlike the RSA-OAEP wrap of key file mode 1).
//!
//! Blob kept in the key file: `TPM2B_PRIVATE || TPM2B_PUBLIC` exactly as `TPM2_Create` returns
//! them. Errors are HRESULT-style `i32`: a TPM response code `rc` becomes `0x80280000 | rc`
//! (the `TPM_20_E_*` values `win32::tpm_transient` already knows); TBS failures keep their code.

/// Windows storage root key (SRK), created by Windows when it takes ownership of the TPM.
pub const SRK_HANDLE: u32 = 0x8100_0001;

const TPM_ST_NO_SESSIONS: u16 = 0x8001;
const TPM_ST_SESSIONS: u16 = 0x8002;
const TPM_CC_CREATE: u32 = 0x0153;
const TPM_CC_LOAD: u32 = 0x0157;
const TPM_CC_UNSEAL: u32 = 0x015E;
const TPM_CC_FLUSH_CONTEXT: u32 = 0x0165;
const TPM_CC_READ_PUBLIC: u32 = 0x0173;
const TPM_RS_PW: u32 = 0x4000_0009;
const TPM_ALG_KEYEDHASH: u16 = 0x0008;
const TPM_ALG_SHA256: u16 = 0x000B;
const TPM_ALG_NULL: u16 = 0x0010;
/// fixedTPM | fixedParent | userWithAuth | noDA.
pub const SEALED_ATTRIBUTES: u32 = 0x0000_0002 | 0x0000_0010 | 0x0000_0040 | 0x0000_0400;
/// Largest sealed blob accepted from a key file (TPM2B_PRIVATE + TPM2B_PUBLIC of a 32-byte seal).
pub const MAX_BLOB: usize = 1024;
/// HRESULT for a malformed response or blob (`TPM_E_PCP_UNSUPPORTED_PSS_SALT` is unrelated; this
/// is `E_UNEXPECTED`).
pub const E_UNEXPECTED: i32 = 0x8000_FFFF_u32 as i32;

/// HRESULT for TPM response code `rc` (Windows `TPM_20_E_*` mapping).
pub fn rc_to_hr(rc: u32) -> i32 {
    (0x8028_0000_u32 | (rc & 0xFFFF)) as i32
}

fn tpm2b(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

fn header(tag: u16, code: u32, body: &[u8]) -> Vec<u8> {
    let mut c = Vec::with_capacity(10 + body.len());
    c.extend_from_slice(&tag.to_be_bytes());
    c.extend_from_slice(&((10 + body.len()) as u32).to_be_bytes());
    c.extend_from_slice(&code.to_be_bytes());
    c.extend_from_slice(body);
    c
}

/// Authorization area with one empty password session.
fn pw_auth() -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&TPM_RS_PW.to_be_bytes());
    tpm2b(&mut s, &[]); // nonce
    s.push(0); // session attributes
    tpm2b(&mut s, &[]); // hmac (empty password)
    let mut a = (s.len() as u32).to_be_bytes().to_vec();
    a.extend_from_slice(&s);
    a
}

fn with_session(code: u32, handle: u32, params: &[u8]) -> Vec<u8> {
    let mut body = handle.to_be_bytes().to_vec();
    body.extend_from_slice(&pw_auth());
    body.extend_from_slice(params);
    header(TPM_ST_SESSIONS, code, &body)
}

/// `TPM2_ReadPublic(SRK)`: used to check the storage key is there before sealing.
pub fn cmd_read_public(handle: u32) -> Vec<u8> {
    header(TPM_ST_NO_SESSIONS, TPM_CC_READ_PUBLIC, &handle.to_be_bytes())
}

/// `TPM2_Create` of a sealed data object holding `secret` under `parent`.
pub fn cmd_create_sealed(parent: u32, secret: &[u8]) -> Vec<u8> {
    let mut sensitive = Vec::new();
    tpm2b(&mut sensitive, &[]); // userAuth
    tpm2b(&mut sensitive, secret); // data
    let mut public = Vec::new();
    public.extend_from_slice(&TPM_ALG_KEYEDHASH.to_be_bytes());
    public.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
    public.extend_from_slice(&SEALED_ATTRIBUTES.to_be_bytes());
    tpm2b(&mut public, &[]); // authPolicy
    public.extend_from_slice(&TPM_ALG_NULL.to_be_bytes()); // keyedHash scheme
    tpm2b(&mut public, &[]); // unique
    let mut params = Vec::new();
    tpm2b(&mut params, &sensitive);
    tpm2b(&mut params, &public);
    tpm2b(&mut params, &[]); // outsideInfo
    params.extend_from_slice(&0u32.to_be_bytes()); // creationPCR: no PCR selection
    with_session(TPM_CC_CREATE, parent, &params)
}

/// `TPM2_Load` of a sealed blob (`TPM2B_PRIVATE || TPM2B_PUBLIC`) under `parent`.
pub fn cmd_load(parent: u32, blob: &[u8]) -> Vec<u8> {
    with_session(TPM_CC_LOAD, parent, blob)
}

pub fn cmd_unseal(handle: u32) -> Vec<u8> {
    with_session(TPM_CC_UNSEAL, handle, &[])
}

pub fn cmd_flush(handle: u32) -> Vec<u8> {
    header(TPM_ST_NO_SESSIONS, TPM_CC_FLUSH_CONTEXT, &handle.to_be_bytes())
}

/// Response code of a TPM response, or `E_UNEXPECTED` when the header is malformed.
pub fn response_rc(resp: &[u8]) -> Result<u32, i32> {
    if resp.len() < 10 {
        return Err(E_UNEXPECTED);
    }
    let size = u32::from_be_bytes(resp[2..6].try_into().unwrap()) as usize;
    if size != resp.len() {
        return Err(E_UNEXPECTED);
    }
    Ok(u32::from_be_bytes(resp[6..10].try_into().unwrap()))
}

fn ok_body(resp: &[u8]) -> Result<&[u8], i32> {
    match response_rc(resp)? {
        0 => Ok(&resp[10..]),
        rc => Err(rc_to_hr(rc)),
    }
}

/// Reads one `TPM2B` at the start of `p`: (contents, rest).
fn take_2b(p: &[u8]) -> Result<(&[u8], &[u8]), i32> {
    if p.len() < 2 {
        return Err(E_UNEXPECTED);
    }
    let n = u16::from_be_bytes([p[0], p[1]]) as usize;
    if p.len() < 2 + n {
        return Err(E_UNEXPECTED);
    }
    Ok((&p[2..2 + n], &p[2 + n..]))
}

/// From a `TPM2_Create` response: the sealed blob `TPM2B_PRIVATE || TPM2B_PUBLIC`.
pub fn parse_create(resp: &[u8]) -> Result<Vec<u8>, i32> {
    let body = ok_body(resp)?;
    if body.len() < 4 {
        return Err(E_UNEXPECTED);
    }
    let params = &body[4..]; // parameterSize
    let (private, rest) = take_2b(params)?;
    let (public, _) = take_2b(rest)?;
    let mut blob = Vec::with_capacity(4 + private.len() + public.len());
    tpm2b(&mut blob, private);
    tpm2b(&mut blob, public);
    Ok(blob)
}

/// Checks a stored blob is exactly `TPM2B_PRIVATE || TPM2B_PUBLIC` of a sealed data object
/// with the expected attributes.
pub fn blob_valid(blob: &[u8]) -> bool {
    if blob.is_empty() || blob.len() > MAX_BLOB {
        return false;
    }
    let Ok((private, rest)) = take_2b(blob) else {
        return false;
    };
    let Ok((public, tail)) = take_2b(rest) else {
        return false;
    };
    !private.is_empty()
        && tail.is_empty()
        && public.len() >= 8
        && u16::from_be_bytes([public[0], public[1]]) == TPM_ALG_KEYEDHASH
        && u32::from_be_bytes(public[4..8].try_into().unwrap()) == SEALED_ATTRIBUTES
}

/// From a `TPM2_Load` response: the transient object handle.
pub fn parse_load(resp: &[u8]) -> Result<u32, i32> {
    let body = ok_body(resp)?;
    if body.len() < 4 {
        return Err(E_UNEXPECTED);
    }
    Ok(u32::from_be_bytes(body[0..4].try_into().unwrap()))
}

/// From a `TPM2_Unseal` response: the sealed data.
pub fn parse_unseal(resp: &[u8]) -> Result<Vec<u8>, i32> {
    let body = ok_body(resp)?;
    if body.len() < 4 {
        return Err(E_UNEXPECTED);
    }
    let (data, _) = take_2b(&body[4..])?;
    Ok(data.to_vec())
}

/// Real TPM access through TBS.
pub mod tbs {
    use super::*;
    use windows::Win32::System::TpmBaseServices::{
        TBS_COMMAND_LOCALITY_ZERO, TBS_COMMAND_PRIORITY_NORMAL, TBS_CONTEXT_PARAMS,
        TBS_CONTEXT_PARAMS2, TBS_CONTEXT_VERSION_TWO, Tbsi_Context_Create, Tbsip_Context_Close,
        Tbsip_Submit_Command,
    };
    use zeroize::Zeroize;

    /// TBS context, closed on drop.
    struct Context(*mut core::ffi::c_void);

    impl Drop for Context {
        fn drop(&mut self) {
            // SAFETY: handle from Tbsi_Context_Create, closed once.
            unsafe {
                Tbsip_Context_Close(self.0);
            }
        }
    }

    fn open() -> Result<Context, i32> {
        let mut p = TBS_CONTEXT_PARAMS2 { version: TBS_CONTEXT_VERSION_TWO, ..Default::default() };
        // includeTpm20 (bit 2): TPM 2.0 only.
        p.Anonymous.Anonymous._bitfield = 1 << 2;
        let mut h: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: TBS_CONTEXT_PARAMS2 starts with the version field TBS reads first; out pointer valid.
        let r = unsafe {
            Tbsi_Context_Create(&p as *const TBS_CONTEXT_PARAMS2 as *const TBS_CONTEXT_PARAMS, &mut h)
        };
        if r != 0 {
            return Err(r as i32);
        }
        Ok(Context(h))
    }

    fn submit(ctx: &Context, cmd: &[u8]) -> Result<Vec<u8>, i32> {
        let mut out = vec![0u8; 4096];
        let mut n = out.len() as u32;
        // SAFETY: valid context, command slice and output buffer of n bytes.
        let r = unsafe {
            Tbsip_Submit_Command(
                ctx.0,
                TBS_COMMAND_LOCALITY_ZERO,
                TBS_COMMAND_PRIORITY_NORMAL,
                cmd,
                out.as_mut_ptr(),
                &mut n,
            )
        };
        if r != 0 {
            return Err(r as i32);
        }
        out.truncate(n as usize);
        Ok(out)
    }

    /// True when TBS opens and the Windows storage root key answers.
    pub fn available() -> bool {
        let Ok(ctx) = open() else {
            return false;
        };
        matches!(submit(&ctx, &cmd_read_public(SRK_HANDLE)).map(|r| response_rc(&r)), Ok(Ok(0)))
    }

    /// Seals `secret` under the storage root key; returns the blob for the key file.
    pub fn seal(secret: &[u8]) -> Result<Vec<u8>, i32> {
        let ctx = open()?;
        let mut cmd = cmd_create_sealed(SRK_HANDLE, secret);
        let resp = submit(&ctx, &cmd);
        cmd.zeroize();
        parse_create(&resp?)
    }

    /// Loads and unseals a blob from the key file; the transient object is always flushed.
    pub fn unseal(blob: &[u8]) -> Result<Vec<u8>, i32> {
        if !blob_valid(blob) {
            return Err(E_UNEXPECTED);
        }
        let ctx = open()?;
        let handle = parse_load(&submit(&ctx, &cmd_load(SRK_HANDLE, blob))?)?;
        let result = submit(&ctx, &cmd_unseal(handle)).and_then(|mut r| {
            let data = parse_unseal(&r);
            r.zeroize();
            data
        });
        let _ = submit(&ctx, &cmd_flush(handle));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(rc: u32, body: &[u8]) -> Vec<u8> {
        let mut r = Vec::new();
        r.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        r.extend_from_slice(&((10 + body.len()) as u32).to_be_bytes());
        r.extend_from_slice(&rc.to_be_bytes());
        r.extend_from_slice(body);
        r
    }

    fn sealed_public() -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&TPM_ALG_KEYEDHASH.to_be_bytes());
        p.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        p.extend_from_slice(&SEALED_ATTRIBUTES.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 0x10, 0, 32]);
        p.extend_from_slice(&[7u8; 32]);
        p
    }

    #[test]
    fn create_command_layout() {
        let c = cmd_create_sealed(SRK_HANDLE, &[0xAB; 32]);
        assert_eq!(&c[0..2], &TPM_ST_SESSIONS.to_be_bytes());
        assert_eq!(u32::from_be_bytes(c[2..6].try_into().unwrap()) as usize, c.len());
        assert_eq!(u32::from_be_bytes(c[6..10].try_into().unwrap()), TPM_CC_CREATE);
        assert_eq!(u32::from_be_bytes(c[10..14].try_into().unwrap()), SRK_HANDLE);
        // auth area: size 9, TPM_RS_PW, empty nonce, attrs 0, empty hmac
        assert_eq!(&c[14..18], &9u32.to_be_bytes());
        assert_eq!(&c[18..22], &TPM_RS_PW.to_be_bytes());
        // sensitive: size 36 = 2 (empty auth) + 2 + 32 data
        assert_eq!(&c[27..29], &36u16.to_be_bytes());
        assert_eq!(&c[31..33], &32u16.to_be_bytes());
        assert!(c[33..65].iter().all(|b| *b == 0xAB));
        // public: keyedhash, sha256, sealed attributes
        assert_eq!(&c[67..69], &TPM_ALG_KEYEDHASH.to_be_bytes());
        assert_eq!(&c[69..71], &TPM_ALG_SHA256.to_be_bytes());
        assert_eq!(&c[71..75], &SEALED_ATTRIBUTES.to_be_bytes());
        // ends with empty outsideInfo and an empty PCR selection
        assert_eq!(&c[c.len() - 6..], &[0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn create_response_gives_blob_that_validates() {
        let private = vec![9u8; 120];
        let public = sealed_public();
        let mut params = Vec::new();
        tpm2b(&mut params, &private);
        tpm2b(&mut params, &public);
        params.extend_from_slice(&[0, 0, 0, 0]); // creation data etc. (ignored)
        let mut body = (params.len() as u32).to_be_bytes().to_vec();
        body.extend_from_slice(&params);
        let blob = parse_create(&resp(0, &body)).unwrap();
        assert_eq!(blob.len(), 4 + private.len() + public.len());
        assert!(blob_valid(&blob));
        // trailing bytes, wrong attributes, empty private: rejected
        let mut extra = blob.clone();
        extra.push(0);
        assert!(!blob_valid(&extra));
        let mut attrs = blob.clone();
        let at = 2 + private.len() + 2 + 4;
        attrs[at + 3] ^= 0x40;
        assert!(!blob_valid(&attrs));
        assert!(!blob_valid(&[0, 0, 0, 0]));
    }

    #[test]
    fn error_codes_map_to_tpm20_hresults() {
        assert_eq!(parse_load(&resp(0x922, &[])), Err(0x8028_0922_u32 as i32));
        assert!(crate::win32::tpm_transient(rc_to_hr(0x922)));
        assert_eq!(response_rc(&[0; 4]), Err(E_UNEXPECTED));
        let mut bad = resp(0, &[0, 0, 0, 1]);
        bad[5] = 99; // size mismatch
        assert_eq!(response_rc(&bad), Err(E_UNEXPECTED));
    }

    #[test]
    fn unseal_and_load_responses() {
        let mut body = 0x8000_0001_u32.to_be_bytes().to_vec();
        body.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(parse_load(&resp(0, &body)), Ok(0x8000_0001));
        let mut ub = 34u32.to_be_bytes().to_vec();
        tpm2b(&mut ub, &[5u8; 32]);
        assert_eq!(parse_unseal(&resp(0, &ub)).unwrap(), vec![5u8; 32]);
        assert_eq!(cmd_flush(0x8000_0001).len(), 14);
    }
}
