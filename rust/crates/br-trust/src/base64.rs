// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Minimal strict RFC 4648 standard Base64 encoder/decoder for 64-byte ECDSA signatures.

const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rest) = input.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        out.push(TABLE[(b2 & 0x3F) as usize] as char);
    }
    match rest {
        [] => {}
        [b0] => {
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[((b0 & 0x03) << 4) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [b0, b1] => {
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(TABLE[((b1 & 0x0F) << 2) as usize] as char);
            out.push('=');
        }
        _ => unreachable!(),
    }
    out
}

pub(crate) fn decode(input: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 length must be a multiple of 4");
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let block_count = bytes.len() / 4;
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == block_count;
        let [c0, c1, c2, c3] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let v0 = decode_val(c0).ok_or("invalid base64 character")?;
        let v1 = decode_val(c1).ok_or("invalid base64 character")?;

        if c2 == b'=' {
            if !is_last || c3 != b'=' {
                return Err("invalid base64 padding");
            }
            if (v1 & 0x0F) != 0 {
                return Err("non-canonical base64 trailing bits");
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if c3 == b'=' {
            if !is_last {
                return Err("invalid base64 padding");
            }
            let v2 = decode_val(c2).ok_or("invalid base64 character")?;
            if (v2 & 0x03) != 0 {
                return Err("non-canonical base64 trailing bits");
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = decode_val(c2).ok_or("invalid base64 character")?;
            let v3 = decode_val(c3).ok_or("invalid base64 character")?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

fn decode_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors_round_trip() {
        let _why = br_testwhy::why!("documented: signature base64 codec handles all RFC 4648 padding cases for 64 B P1363 and ML-DSA-65 blobs (agents.md 3.14)");
        let cases: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (raw, expected) in cases {
            assert_eq!(encode(raw), *expected);
            assert_eq!(decode(expected).unwrap(), *raw);
        }
    }

    #[test]
    fn p1363_64_byte_round_trip() {
        let _why = br_testwhy::why!("documented: 64-byte P1363 ECDSA signatures round-trip to 88-char padded base64 in *.sig.json (agents.md 3.14)");
        let raw: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        let enc = encode(&raw);
        assert_eq!(enc.len(), 88);
        assert!(enc.ends_with("=="));
        assert_eq!(decode(&enc).unwrap(), raw);
    }

    #[test]
    fn rejects_malformed_inputs() {
        let _why = br_testwhy::why!("documented: strict base64 decoding rejects non-canonical trailing bits, bad padding, and whitespace in signatures (agents.md 3.14)");
        assert!(decode("abc").is_err());
        assert!(decode("Zg=a").is_err());
        assert!(decode("Zh==").is_err());
        assert!(decode("Zm9=").is_err());
        assert!(decode("Zm9v\n").is_err());
        assert!(decode("====").is_err());
        assert!(decode("Zg==Zg==").is_err());
    }
}
