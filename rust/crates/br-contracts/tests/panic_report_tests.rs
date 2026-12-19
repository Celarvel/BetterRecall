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
    let _why = br_testwhy::why!("documented: crash log redaction replaces double-quoted strings with \"...\" to keep user paths/text out of logs (System Capabilities)");
    let msg = "called `Result::unwrap()` on an `Err` value: Os { code: 5, message: \"C:\\Users\\me\\secret.txt\" }";
    let out = panic_report::redact(msg);
    assert!(!out.contains("secret"));
    assert!(out.contains("Result::unwrap()"));
    assert!(out.contains("code: 5"));
    assert!(out.contains("\"...\""));
}

#[test]
fn unclosed_quote_hides_the_rest() {
    let _why = br_testwhy::why!("documented: unclosed double quote in panic message fails closed and redacts the remainder of the line (System Capabilities)");
    let out = panic_report::redact("bad title \"Bank login - Chrome");
    assert_eq!(out, "bad title \"...\"");
}

#[test]
fn escaped_quotes_inside_debug_strings_stay_hidden() {
    let _why = br_testwhy::why!("S17-6-02 (bcd1132): crash line leaked text between escaped quotes; redact() must honour backslash escapes inside double-quoted strings");
    let msg = format!("failed on {:?}", "Bank \"MySecret123\" Login");
    assert_eq!(msg, r#"failed on "Bank \"MySecret123\" Login""#);
    let out = panic_report::redact(&msg);
    assert_eq!(out, r#"failed on "...""#);
    assert!(!out.contains("MySecret123"));

    let out = panic_report::redact(r#"path "C:\\Users\\me\\" then "Đức \"x\"" end"#);
    assert_eq!(out, r#"path "..." then "..." end"#);

    let out = panic_report::redact(r#"dangling "secret \"#);
    assert_eq!(out, r#"dangling "...""#);
}

#[test]
fn display_path_ending_in_backslash_keeps_next_quote_hidden() {
    let _why = br_testwhy::why!("S18-4-04: a Display path ending in \\ inside quotes swallowed the closing quote and the next quoted text printed raw; an escape-vs-raw close mismatch now redacts to the last quote");
    let out = panic_report::redact(r#"dir "C:\Users\Alice\" token "my-secret" end"#);
    assert!(!out.contains("my-secret"), "{out}");
    assert!(!out.contains("Alice"), "{out}");
    assert_eq!(out, r#"dir "..." end"#);
}

#[test]
fn numbers_and_newlines_survive_as_one_line() {
    let _why = br_testwhy::why!("documented: panic log line collapses newlines into one ERR line while preserving numeric diagnostics (System Capabilities)");
    let out = panic_report::redact("index out of bounds: the len is 3\nbut the index is 5");
    assert_eq!(out, "index out of bounds: the len is 3 but the index is 5");
}

#[test]
fn long_messages_are_clipped() {
    let _why = br_testwhy::why!("documented: panic log lines clip redacted messages to the 300-char MAX_MESSAGE_CHARS cap (System Capabilities)");
    let out = panic_report::redact(&"x".repeat(MAX_MESSAGE_CHARS * 2));
    assert_eq!(out.chars().count(), MAX_MESSAGE_CHARS + 3);
    assert!(out.ends_with("..."));
}

#[test]
fn paths_keep_crate_and_drop_machine_prefix() {
    let _why = br_testwhy::why!("documented: panic log paths drop local machine/user prefixes and keep only crate/src relative path (System Capabilities)");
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
    let _why = br_testwhy::why!("documented: panic_report::install is idempotent and logs one ERR line with thread, crate path and stack per panic (System Capabilities)");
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
    let _why = br_testwhy::why!("SAFETY tag (panic_report.rs): crash stack frames format as Module+0xOFFSET without local directory paths (System Capabilities)");
    let s = panic_report::stack(0);
    assert!(s.contains(".exe+0x"), "{s}");
    assert!(!s.contains('\\'), "{s}");
}

unsafe extern "C" {
    fn raise(sig: i32) -> i32;
}

#[test]
fn sigabrt_is_logged_with_a_stack() {
    let _why = br_testwhy::why!("SAFETY tag (panic_report.rs): sole test exercising the installed CRT SIGABRT handler logging with stack trace (System Capabilities)");
    panic_report::install(collect);
    // SAFETY: the installed SIGABRT handler only logs and returns, so raise() returns normally.
    let rc = unsafe { raise(22) };
    assert_eq!(rc, 0);
    let lines = LINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(lines.iter().any(|l| l.starts_with("abort() called on thread ") && l.contains("| stack: ")), "{lines:?}");
}

#[test]
fn access_violation_names_module_and_kind() {
    let _why = br_testwhy::why!("dabd578: documented crash line format for access violation (0xC0000005) logs module+offset, kind and address (System Capabilities)");
    let here = access_violation_names_module_and_kind as fn() as usize;
    let out = panic_report::exception_text(0xC000_0005, here, &[1, 0x10]);
    assert!(out.starts_with("0xC0000005 at "), "{out}");
    assert!(out.contains(".exe+0x"), "{out}");
    assert!(out.ends_with("| write of 0x10"), "{out}");
}

#[test]
fn unknown_address_and_bad_cpp_info_stay_readable() {
    let _why = br_testwhy::why!("SAFETY tag (panic_report.rs): guards PE/ThrowInfo pointer bounds in exception_text so unmapped or corrupt addresses never fault");
    let out = panic_report::exception_text(0xE06D_7363, 0x10, &[0x1993_0520, 0, 0x20, 0x30]);
    assert!(out.starts_with("0xE06D7363 at 0x10 | C++ throw from 0x30"), "{out}");
    assert!(!out.contains(" type "), "{out}");
}

static CPP_PARAMS: Mutex<Option<Vec<usize>>> = Mutex::new(None);

unsafe extern "system" fn grab(info: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes valid EXCEPTION_POINTERS to a vectored handler.
    if let Some(r) = unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) }
        && r.ExceptionCode.0 as u32 == 0xE06D_7363
    {
        let n = (r.NumberParameters as usize).min(15);
        let mut slot = CPP_PARAMS.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(r.ExceptionInformation[..n].to_vec());
        }
    }
    0
}

#[test]
fn cpp_throw_names_throwing_module_and_type() {
    let _why = br_testwhy::why!("SAFETY tag (panic_report.rs): exercises MSVC C++ 0xE06D7363 ThrowInfo PE parsing to log throwing module and type (System Capabilities)");
    use windows::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, RemoveVectoredExceptionHandler};
    // SAFETY: `grab` only reads the exception record and returns EXCEPTION_CONTINUE_SEARCH.
    let h = unsafe { AddVectoredExceptionHandler(1, Some(grab)) };
    let _ = std::panic::catch_unwind(|| std::panic::resume_unwind(Box::new(7u8)));
    // SAFETY: `h` was returned by AddVectoredExceptionHandler above.
    unsafe { RemoveVectoredExceptionHandler(h) };
    let params = CPP_PARAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("Rust panic is a C++ exception on MSVC");
    let out = panic_report::exception_text(0xE06D_7363, 0, &params);
    assert!(out.contains("| C++ throw from ") && out.contains(".exe"), "{out}");
    assert!(out.ends_with(" type rust_panic"), "{out}");
}

#[test]
fn backtick_text_is_redacted_unless_it_names_code() {
    let _why = br_testwhy::why!("fd2b8b9: panic messages leaked user text in backticks and char literals; redact must hide backtick text (except code names) and single chars");
    let out = panic_report::redact("byte index 4 is not a char boundary; it is inside 'ő' (bytes 2..5) of `DE89 3704 0044 secret`[...]");
    assert!(!out.contains("secret"));
    assert!(!out.contains("3704"));
    assert!(!out.contains('ő'));
    assert!(out.contains("`...`"));
    assert!(out.contains("'...'"));
    assert!(out.contains("byte index 4 is not a char boundary"));
    let api = panic_report::redact("called `Option::unwrap()` on a `None` value");
    assert_eq!(api, "called `Option::unwrap()` on a `None` value");
    assert_eq!(panic_report::redact("bad `password123`"), "bad `...`");
    assert_eq!(panic_report::redact("open `C:\\Users\\me"), "open `...`");
}

#[test]
fn apostrophes_in_words_stay() {
    let _why = br_testwhy::why!("fd2b8b9: single-quoted char redaction must preserve apostrophes inside ordinary words in crash messages");
    assert_eq!(
        panic_report::redact("can't open the store; it's locked"),
        "can't open the store; it's locked"
    );
}
