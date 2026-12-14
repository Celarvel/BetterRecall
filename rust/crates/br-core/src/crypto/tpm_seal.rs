// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! 0.4.5: the data key as a TPM 2.0 sealed data object under the Windows storage root key
//! (persistent handle `0x81000001`), through TBS.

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
// PRIVACY: Sets fixedTPM, fixedParent, sensitiveDataOrigin=0, and userWithAuth so the sealed key stays bound to this TPM.
pub const SEALED_ATTRIBUTES: u32 = 0x0000_0002 | 0x0000_0010 | 0x0000_0040 | 0x0000_0400;
pub const MAX_BLOB: usize = 1024;
pub const E_UNEXPECTED: i32 = 0x8000_FFFF_u32 as i32;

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

fn pw_auth() -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&TPM_RS_PW.to_be_bytes());
    tpm2b(&mut s, &[]);
    s.push(0);
    tpm2b(&mut s, &[]);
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

pub fn cmd_read_public(handle: u32) -> Vec<u8> {
    header(TPM_ST_NO_SESSIONS, TPM_CC_READ_PUBLIC, &handle.to_be_bytes())
}

pub fn cmd_create_sealed(parent: u32, secret: &[u8]) -> Vec<u8> {
    let mut sensitive = Vec::new();
    tpm2b(&mut sensitive, &[]);
    tpm2b(&mut sensitive, secret);
    let mut public = Vec::new();
    public.extend_from_slice(&TPM_ALG_KEYEDHASH.to_be_bytes());
    public.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
    public.extend_from_slice(&SEALED_ATTRIBUTES.to_be_bytes());
    tpm2b(&mut public, &[]);
    public.extend_from_slice(&TPM_ALG_NULL.to_be_bytes());
    tpm2b(&mut public, &[]);
    let mut params = Vec::new();
    tpm2b(&mut params, &sensitive);
    tpm2b(&mut params, &public);
    tpm2b(&mut params, &[]);
    params.extend_from_slice(&0u32.to_be_bytes());
    with_session(TPM_CC_CREATE, parent, &params)
}

pub fn cmd_load(parent: u32, blob: &[u8]) -> Vec<u8> {
    with_session(TPM_CC_LOAD, parent, blob)
}

pub fn cmd_unseal(handle: u32) -> Vec<u8> {
    with_session(TPM_CC_UNSEAL, handle, &[])
}

pub fn cmd_flush(handle: u32) -> Vec<u8> {
    header(TPM_ST_NO_SESSIONS, TPM_CC_FLUSH_CONTEXT, &handle.to_be_bytes())
}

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

pub fn parse_create(resp: &[u8]) -> Result<Vec<u8>, i32> {
    let body = ok_body(resp)?;
    if body.len() < 4 {
        return Err(E_UNEXPECTED);
    }
    let params = &body[4..];
    let (private, rest) = take_2b(params)?;
    let (public, _) = take_2b(rest)?;
    let mut blob = Vec::with_capacity(4 + private.len() + public.len());
    tpm2b(&mut blob, private);
    tpm2b(&mut blob, public);
    Ok(blob)
}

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

pub fn parse_load(resp: &[u8]) -> Result<u32, i32> {
    let body = ok_body(resp)?;
    if body.len() < 4 {
        return Err(E_UNEXPECTED);
    }
    Ok(u32::from_be_bytes(body[0..4].try_into().unwrap()))
}

pub fn parse_unseal(resp: &[u8]) -> Result<Vec<u8>, i32> {
    let body = ok_body(resp)?;
    if body.len() < 4 {
        return Err(E_UNEXPECTED);
    }
    let (data, _) = take_2b(&body[4..])?;
    Ok(data.to_vec())
}

pub mod tbs {
    use super::*;
    use windows::Win32::System::TpmBaseServices::{
        TBS_COMMAND_LOCALITY_ZERO, TBS_COMMAND_PRIORITY_NORMAL, TBS_CONTEXT_PARAMS,
        TBS_CONTEXT_PARAMS2, TBS_CONTEXT_VERSION_TWO, Tbsi_Context_Create, Tbsip_Context_Close,
        Tbsip_Submit_Command,
    };
    use zeroize::Zeroize;

    struct Context(*mut core::ffi::c_void);

    impl Drop for Context {
        fn drop(&mut self) {
            // SAFETY: self.0 is an owned TBS context handle returned by Tbsi_Context_Create and closed once on drop.
            unsafe {
                Tbsip_Context_Close(self.0);
            }
        }
    }

    fn open() -> Result<Context, i32> {
        let mut p = TBS_CONTEXT_PARAMS2 { version: TBS_CONTEXT_VERSION_TWO, ..Default::default() };
        p.Anonymous.Anonymous._bitfield = 1 << 2;
        let mut h: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: TBS_CONTEXT_PARAMS2 shares the version-prefixed layout expected for TBS_CONTEXT_VERSION_TWO,
        //  and &mut h is a valid out-pointer.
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
        // SAFETY: ctx.0 is a live TBS handle, cmd is a valid byte slice, and out has length n (4096) matching the buffer size parameter.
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

    pub fn available() -> bool {
        let Ok(ctx) = open() else {
            return false;
        };
        matches!(submit(&ctx, &cmd_read_public(SRK_HANDLE)).map(|r| response_rc(&r)), Ok(Ok(0)))
    }

    // PRIVACY: Zeroizes the TPM_CC_Create command buffer immediately after submission so the raw data key is wiped from RAM.
    pub fn seal(secret: &[u8]) -> Result<Vec<u8>, i32> {
        let ctx = open()?;
        let mut cmd = cmd_create_sealed(SRK_HANDLE, secret);
        let resp = submit(&ctx, &cmd);
        cmd.zeroize();
        parse_create(&resp?)
    }

    // PRIVACY: Validates the sealed blob before loading, zeroizes the unseal response buffer, and flushes the transient TPM handle.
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
        let _why = br_testwhy::why!("documented: TPM 2.0 TPM2_Create command format seals 32-byte key as TPM_ALG_KEYEDHASH SHA-256 under SRK 0x81000001 (agents.md 3.4)");
        let c = cmd_create_sealed(SRK_HANDLE, &[0xAB; 32]);
        assert_eq!(&c[0..2], &TPM_ST_SESSIONS.to_be_bytes());
        assert_eq!(u32::from_be_bytes(c[2..6].try_into().unwrap()) as usize, c.len());
        assert_eq!(u32::from_be_bytes(c[6..10].try_into().unwrap()), TPM_CC_CREATE);
        assert_eq!(u32::from_be_bytes(c[10..14].try_into().unwrap()), SRK_HANDLE);
        assert_eq!(&c[14..18], &9u32.to_be_bytes());
        assert_eq!(&c[18..22], &TPM_RS_PW.to_be_bytes());
        assert_eq!(&c[27..29], &36u16.to_be_bytes());
        assert_eq!(&c[31..33], &32u16.to_be_bytes());
        assert!(c[33..65].iter().all(|b| *b == 0xAB));
        assert_eq!(&c[67..69], &TPM_ALG_KEYEDHASH.to_be_bytes());
        assert_eq!(&c[69..71], &TPM_ALG_SHA256.to_be_bytes());
        assert_eq!(&c[71..75], &SEALED_ATTRIBUTES.to_be_bytes());
        assert_eq!(&c[c.len() - 6..], &[0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn create_response_gives_blob_that_validates() {
        let _why = br_testwhy::why!("documented: TPM sealed key blob format is TPM2B_PRIVATE+TPM2B_PUBLIC and rejects trailing bytes or altered attributes (agents.md 3.4)");
        let private = vec![9u8; 120];
        let public = sealed_public();
        let mut params = Vec::new();
        tpm2b(&mut params, &private);
        tpm2b(&mut params, &public);
        params.extend_from_slice(&[0, 0, 0, 0]);
        let mut body = (params.len() as u32).to_be_bytes().to_vec();
        body.extend_from_slice(&params);
        let blob = parse_create(&resp(0, &body)).unwrap();
        assert_eq!(blob.len(), 4 + private.len() + public.len());
        assert!(blob_valid(&blob));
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
        let _why = br_testwhy::why!("documented: TPM response codes map to 0x80280000|rc so transient TPM errors are retried and truncated frames fail (agents.md 3.4)");
        assert_eq!(parse_load(&resp(0x922, &[])), Err(0x8028_0922_u32 as i32));
        assert!(crate::win32::tpm_transient(rc_to_hr(0x922)));
        assert_eq!(response_rc(&[0; 4]), Err(E_UNEXPECTED));
        let mut bad = resp(0, &[0, 0, 0, 1]);
        bad[5] = 99;
        assert_eq!(response_rc(&bad), Err(E_UNEXPECTED));
    }

    #[test]
    fn unseal_and_load_responses() {
        let _why = br_testwhy::why!("documented: TPM2_Load, TPM2_Unseal and TPM2_FlushContext wire framing extracts handle and 32-byte unsealed key (agents.md 3.4)");
        let mut body = 0x8000_0001_u32.to_be_bytes().to_vec();
        body.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(parse_load(&resp(0, &body)), Ok(0x8000_0001));
        let mut ub = 34u32.to_be_bytes().to_vec();
        tpm2b(&mut ub, &[5u8; 32]);
        assert_eq!(parse_unseal(&resp(0, &ub)).unwrap(), vec![5u8; 32]);
        assert_eq!(cmd_flush(0x8000_0001).len(), 14);
    }
}
