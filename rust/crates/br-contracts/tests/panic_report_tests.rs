// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Tests for the panic log line: redaction, path shortening and the installed hook.

use std::sync::Mutex;

use br_contracts::panic_report::{self, MAX_MESSAGE_CHARS};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn collect(line: &str) {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).push(line.to_string());
}

#[test]
fn double_quoted_text_is_redacted() {
    let msg = "called `Result::unwrap()` on an `Err` value: Os { code: 5, message: \"C:\\Users\\me\\secret.txt\" }";
    let out = panic_report::redact(msg);
    assert!(!out.contains("secret"));
    assert!(out.contains("Result::unwrap()"));
    assert!(out.contains("code: 5"));
    assert!(out.contains("\"...\""));
}

#[test]
fn unclosed_quote_hides_the_rest() {
    let out = panic_report::redact("bad title \"Bank login - Chrome");
    assert_eq!(out, "bad title \"...\"");
}

#[test]
fn numbers_and_newlines_survive_as_one_line() {
    let out = panic_report::redact("index out of bounds: the len is 3\nbut the index is 5");
    assert_eq!(out, "index out of bounds: the len is 3 but the index is 5");
}

#[test]
fn long_messages_are_clipped() {
    let out = panic_report::redact(&"x".repeat(MAX_MESSAGE_CHARS * 2));
    assert_eq!(out.chars().count(), MAX_MESSAGE_CHARS + 3);
    assert!(out.ends_with("..."));
}

#[test]
fn paths_keep_crate_and_drop_machine_prefix() {
    assert_eq!(
        panic_report::short_path(r"C:\Users\dev\.cargo\registry\src\index.crates.io-1\gpui-0.2.2\src\window.rs"),
        "gpui-0.2.2/src/window.rs"
    );
    assert_eq!(
        panic_report::short_path(r"crates\br-ui\src\views\home.rs"),
        "br-ui/src/views/home.rs"
    );
    assert_eq!(
        panic_report::short_path("/rustc/abc/library/core/src/slice/index.rs"),
        "core/src/slice/index.rs"
    );
    assert_eq!(panic_report::short_path("build.rs"), "build.rs");
}

#[test]
fn installed_hook_writes_one_line_per_panic() {
    panic_report::install(collect);
    panic_report::install(collect);
    let r = std::thread::Builder::new()
        .name("probe".to_string())
        .spawn(|| {
            let v: Vec<u8> = Vec::new();
            let i = v.len() + 4;
            v[i]
        })
        .expect("spawn")
        .join();
    assert!(r.is_err());
    let lines = LINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let panics: Vec<&String> = lines.iter().filter(|l| l.starts_with("panic on thread 'probe' at ")).collect();
    assert_eq!(panics.len(), 1, "{lines:?}");
    assert!(panics[0].contains("panic_report_tests.rs:"), "{}", panics[0]);
    assert!(panics[0].contains("index out of bounds"), "{}", panics[0]);
    assert!(panics[0].contains(" | stack: "), "{}", panics[0]);
}

#[test]
fn stack_names_modules_with_offsets() {
    let s = panic_report::stack(0);
    assert!(s.contains(".exe+0x"), "{s}");
    assert!(!s.contains('\\'), "{s}");
}

unsafe extern "C" {
    fn raise(sig: i32) -> i32;
}

#[test]
fn sigabrt_is_logged_with_a_stack() {
    panic_report::install(collect);
    // SAFETY: the installed SIGABRT handler only logs and returns, so raise() returns normally.
    let rc = unsafe { raise(22) };
    assert_eq!(rc, 0);
    let lines = LINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(lines.iter().any(|l| l.starts_with("abort() called on thread ") && l.contains("| stack: ")), "{lines:?}");
}
