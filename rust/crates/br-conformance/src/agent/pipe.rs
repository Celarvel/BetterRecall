// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Line client for the agent's public, UI and MCP pipes (`PipeClient.cs`), on `br_core::PipeClient`:
//! the same connect and server trust check the shipped clients use.

use std::path::Path;
use std::time::Duration;

use br_core::{CancelToken, PipeConnectResult};

/// Reads and writes give up after this long, so a hung agent fails the test instead of the run.
const IO_TIMEOUT: Duration = Duration::from_secs(15);

pub struct PipeClient {
    inner: br_core::PipeClient,
}

impl PipeClient {
    /// Connects to `pipe_name` and checks the server is `expected_server_image` in this session.
    pub fn connect(
        pipe_name: &str,
        expected_server_image: &Path,
        timeout_ms: u32,
    ) -> (PipeConnectResult, Option<Self>) {
        let (res, client) = br_core::PipeClient::connect(
            pipe_name,
            &expected_server_image.to_string_lossy(),
            timeout_ms,
            &CancelToken::none(),
        );
        (res, client.map(|inner| Self { inner }))
    }

    pub fn server_pid(&self) -> i32 {
        self.inner.server_pid()
    }

    /// Sends one request line and reads one response line. `None` when the server closed the pipe.
    pub fn request(&mut self, line: &str) -> Option<String> {
        let clean = line.replace(['\r', '\n'], " ");
        match self.inner.request_timeout(&clean, IO_TIMEOUT, &CancelToken::none()) {
            Ok(r) => r,
            Err(br_contracts::LineError::Io(e)) if is_closed(&e) => None,
            Err(e) => panic!("pipe request '{}' failed: {e}", short(line)),
        }
    }

    /// Reads one line. `None` when the server closed the pipe.
    pub fn read_line(&mut self) -> Option<String> {
        match self.inner.read_line_timeout(IO_TIMEOUT, &CancelToken::none()) {
            Ok(r) => r,
            Err(br_contracts::LineError::Io(e)) if is_closed(&e) => None,
            Err(e) => panic!("pipe read failed: {e}"),
        }
    }
}

impl Drop for PipeClient {
    fn drop(&mut self) {
        self.inner.close();
    }
}

/// A write to a pipe the server already closed fails (no data), which the C# client also read as EOF.
fn is_closed(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::NotConnected
    ) || matches!(e.raw_os_error(), Some(109 | 232 | 233))
}

fn short(line: &str) -> &str {
    let end = line.char_indices().nth(80).map_or(line.len(), |(i, _)| i);
    &line[..end]
}
