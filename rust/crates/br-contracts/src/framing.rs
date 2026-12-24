// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::json::to_json_string;

#[derive(Debug, Error)]
pub enum LineError {
    #[error("Line exceeds {0} bytes.")]
    TooLong(usize),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

pub struct LineProtocol;

impl LineProtocol {
    pub const MAX_REQUEST_BYTES: usize = 4096;
    pub const MAX_UI_REQUEST_BYTES: usize = 64 * 1024;
    pub const MAX_GATE_REQUEST_BYTES: usize = 128 * 1024;
    pub const TOO_LONG_ERROR: &'static str = "Line exceeds 4096 bytes.";
    pub const TOO_LONG_UI_ERROR: &'static str = "Line exceeds 65536 bytes.";

    pub fn request_limit(line_start: &[u8]) -> usize {
        let line = line_start.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line_start);
        let verb = line
            .trim_ascii_start()
            .split(u8::is_ascii_whitespace)
            .next()
            .unwrap_or_default();
        if verb.eq_ignore_ascii_case(b"gate") || verb.eq_ignore_ascii_case(b"tool") {
            Self::MAX_GATE_REQUEST_BYTES
        } else {
            Self::MAX_REQUEST_BYTES
        }
    }

    pub fn write_line<W: Write>(stream: &mut W, line: &str) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        stream.write_all(&bytes)?;
        stream.flush()
    }
}

pub struct LineBuffer {
    buf: Vec<u8>,
    start: usize,
    end: usize,
    partial: Vec<u8>,
}

impl LineBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: vec![0u8; capacity.max(1)],
            start: 0,
            end: 0,
            partial: Vec::new(),
        }
    }

    pub fn read_line(
        &mut self,
        max_bytes: impl Fn(&[u8]) -> usize,
        mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    ) -> Result<Option<String>, LineError> {
        let mut acc = std::mem::take(&mut self.partial);
        loop {
            if self.start == self.end {
                self.start = 0;
                self.end = 0;
                self.end = match read(&mut self.buf) {
                    Ok(n) => n,
                    Err(e) => {
                        self.partial = acc;
                        return Err(e.into());
                    }
                };
                if self.end == 0 {
                    return Ok((!acc.is_empty()).then(|| decode_line(&acc)));
                }
            }
            let slice = &self.buf[self.start..self.end];
            let nl = slice.iter().position(|&b| b == b'\n');
            let take = nl.unwrap_or(slice.len());
            acc.extend_from_slice(&slice[..take]);
            let max = max_bytes(&acc);
            if acc.len() > max {
                return Err(LineError::TooLong(max));
            }
            self.start += take;
            if nl.is_some() {
                self.start += 1;
                return Ok(Some(decode_line(&acc)));
            }
        }
    }
}

fn decode_line(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let trimmed = s.strip_prefix('\u{FEFF}').unwrap_or(&s);
    trimmed.replace('\r', "")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorReply {
    pub ok: bool,
    pub error: String,
}

impl ErrorReply {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipeEnvelope<T = Value> {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct Envelope;

impl Envelope {
    pub fn ok_raw(data_json: &str) -> String {
        format!("{{\"ok\":true,\"data\":{data_json}}}")
    }

    pub fn ok<T: Serialize>(data: &T) -> serde_json::Result<String> {
        Ok(Self::ok_raw(&to_json_string(data)?))
    }

    pub fn error(message: &str) -> String {
        let encoded = to_json_string(&message).expect("string serialization cannot fail");
        format!("{{\"ok\":false,\"error\":{encoded}}}")
    }

    pub fn error_code(code: &str, message: &str) -> String {
        let [code, message] = [code, message]
            .map(|s| to_json_string(&s).expect("string serialization cannot fail"));
        format!("{{\"ok\":false,\"error\":{code},\"message\":{message}}}")
    }

    pub fn parse(line: &str) -> serde_json::Result<(bool, Option<Value>, Option<String>)> {
        let v: Value = serde_json::from_str(line)?;
        let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let data = v.get("data").cloned();
        let error = v.get("error").and_then(Value::as_str).map(String::from);
        Ok((ok, data, error))
    }

    pub fn parse_raw(line: &str) -> serde_json::Result<(bool, Option<String>, Option<String>)> {
        let map: std::collections::HashMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_str(line)?;
        let ok = map
            .get("ok")
            .and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let data = map.get("data").map(|r| r.get().to_string());
        let error = map
            .get("error")
            .and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
            .and_then(|v| v.as_str().map(String::from));
        Ok((ok, data, error))
    }
}

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("Frame header too large.")]
    HeaderTooLarge,
    #[error("Frame payload too large.")]
    PayloadTooLarge,
    #[error("Pipe closed mid-frame.")]
    UnexpectedEof,
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

pub type Frame = (Vec<u8>, Vec<u8>);

pub struct BinaryFrame;

impl BinaryFrame {
    pub const MAX_HEADER_BYTES: usize = 4 * 1024 * 1024;
    pub const MAX_PAYLOAD_BYTES: usize = 67_108_864;

    pub fn build_head(header: &[u8], payload_len: usize) -> Result<Vec<u8>, FrameError> {
        if header.len() > Self::MAX_HEADER_BYTES {
            return Err(FrameError::HeaderTooLarge);
        }
        if payload_len > Self::MAX_PAYLOAD_BYTES {
            return Err(FrameError::PayloadTooLarge);
        }
        let mut head = Vec::with_capacity(8 + header.len());
        head.extend_from_slice(&(header.len() as u32).to_le_bytes());
        head.extend_from_slice(header);
        head.extend_from_slice(&(payload_len as u32).to_le_bytes());
        Ok(head)
    }

    pub fn validate_header_len(len: u32) -> Result<usize, FrameError> {
        let n = len as usize;
        if n > Self::MAX_HEADER_BYTES {
            return Err(FrameError::HeaderTooLarge);
        }
        Ok(n)
    }

    pub fn validate_payload_len(len: u32) -> Result<usize, FrameError> {
        let n = len as usize;
        if n > Self::MAX_PAYLOAD_BYTES {
            return Err(FrameError::PayloadTooLarge);
        }
        Ok(n)
    }

    pub fn write<W: Write>(
        stream: &mut W,
        header: &[u8],
        payload: &[u8],
    ) -> Result<(), FrameError> {
        let head = Self::build_head(header, payload.len())?;
        stream.write_all(&head)?;
        if !payload.is_empty() {
            stream.write_all(payload)?;
        }
        stream.flush()?;
        Ok(())
    }

    pub fn read<R: Read>(stream: &mut R) -> Result<Option<Frame>, FrameError> {
        let mut len_buf = [0u8; 4];
        let first = read_at_least_one_or_eof(stream, &mut len_buf)?;
        if first == 0 {
            return Ok(None);
        }
        if first < 4 {
            fill_exact(stream, &mut len_buf[first..])?;
        }
        let header_len = Self::validate_header_len(u32::from_le_bytes(len_buf))?;
        let mut header = vec![0u8; header_len];
        fill_exact(stream, &mut header)?;
        fill_exact(stream, &mut len_buf)?;
        let payload_len = Self::validate_payload_len(u32::from_le_bytes(len_buf))?;
        let mut payload = vec![0u8; payload_len];
        fill_exact(stream, &mut payload)?;
        Ok(Some((header, payload)))
    }

    pub fn floats_to_bytes(v: &[f32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(v.len() * 4);
        for &x in v {
            bytes.extend_from_slice(&x.to_le_bytes());
        }
        bytes
    }

    pub fn bytes_to_floats(bytes: &[u8]) -> Vec<f32> {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect()
    }
}

fn read_at_least_one_or_eof<R: Read>(stream: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match stream.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn fill_exact<R: Read>(stream: &mut R, mut buf: &mut [u8]) -> Result<(), FrameError> {
    while !buf.is_empty() {
        match stream.read(buf) {
            Ok(0) => return Err(FrameError::UnexpectedEof),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_gate_and_tool_lines_may_be_long() {
        let _why = br_testwhy::why!("s20 C12: the public and MCP pipes cut every line at 4 KB although gate payloads and rules may be 60 KB; gate and tool lines get 128 KB, every other line keeps 4096 bytes");
        for line in ["gate run x {", " GATE emit m", "tool {\"name\"", "\u{FEFF}gate list"] {
            assert_eq!(LineProtocol::MAX_GATE_REQUEST_BYTES, LineProtocol::request_limit(line.as_bytes()), "{line}");
        }
        for line in ["", "search {", "gatex run", "tools", "status gate"] {
            assert_eq!(LineProtocol::MAX_REQUEST_BYTES, LineProtocol::request_limit(line.as_bytes()), "{line}");
        }
    }

    #[test]
    fn a_failed_read_does_not_repeat_the_last_line() {
        let _why = br_testwhy::why!("0.8.0 L15: after a read that timed out, the next read of a pipe line returned the previous reply again; the buffer is empty before every read");
        let mut lines = LineBuffer::new(64);
        let mut read = |r: io::Result<&[u8]>| {
            lines.read_line(|_| 64, |buf| r.as_ref().map(|b| b.len()).map_err(|e| e.kind().into()).inspect(|n| buf[..*n].copy_from_slice(r.as_ref().unwrap())))
        };
        assert_eq!(Some("one".to_string()), read(Ok(b"one\n")).unwrap());
        assert!(read(Err(io::ErrorKind::TimedOut.into())).is_err());
        assert_eq!(Some("two".to_string()), read(Ok(b"two\n")).unwrap());
    }

    #[test]
    fn a_failed_read_keeps_the_half_line() {
        let _why = br_testwhy::why!("0.8.0 L15 review R1: a read error dropped the bytes of a line that had already arrived, so the next line came out cut");
        let mut lines = LineBuffer::new(64);
        let mut input = [Some(&b"part-"[..]), None, Some(&b"rest\nnext\n"[..])].into_iter();
        let mut read = || {
            lines.read_line(
                |_| 64,
                |buf| match input.next().flatten() {
                    Some(b) => {
                        buf[..b.len()].copy_from_slice(b);
                        Ok(b.len())
                    }
                    None => Err(io::ErrorKind::TimedOut.into()),
                },
            )
        };
        assert!(read().is_err());
        assert_eq!(Some("part-rest".to_string()), read().unwrap());
        assert_eq!(Some("next".to_string()), read().unwrap());
    }
}
