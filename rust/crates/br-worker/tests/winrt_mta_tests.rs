// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinRT MTA keep-alive and cached user profile languages tests.

use std::cell::RefCell;
use std::thread;

use br_worker::models::ocr::windows_ocr::{process_mta_init_called, user_profile_languages};
use br_worker::{run_with_mta_init, start_engine_with_mta};

#[test]
fn user_profile_languages_cached_across_threads() {
    let _why = br_testwhy::why!("9893ab5: WinRT apartment teardown across worker threads caused crashes; user_profile_languages must stay cached and safe across threads");
    let mut handles = Vec::new();
    for _ in 0..4 {
        handles.push(thread::spawn(|| {
            let mut results = Vec::with_capacity(50);
            for _ in 0..50 {
                results.push(user_profile_languages());
            }
            results
        }));
    }

    let mut all = Vec::with_capacity(200);
    for h in handles {
        all.extend(h.join().expect("thread must not panic or crash"));
    }

    let first = all.first().expect("expected 200 results");
    for res in &all[1..] {
        assert_eq!(
            res, first,
            "repeated user_profile_languages() calls across threads must return the same cached result"
        );
    }
}

#[test]
fn worker_start_initialises_mta_before_first_model_step() {
    let _why = br_testwhy::why!("9893ab5: worker leaked or dropped WinRT MTA apartment; MTA keep-alive must initialise before first model step");
    let order = RefCell::new(Vec::new());
    let out = run_with_mta_init(
        || order.borrow_mut().push("mta_keep_alive"),
        || {
            order.borrow_mut().push("first_model_step");
            42
        },
    );
    assert_eq!(out, 42);
    assert_eq!(order.into_inner(), vec!["mta_keep_alive", "first_model_step"]);

    let mta_ready_before_model = start_engine_with_mta(process_mta_init_called);
    assert!(
        mta_ready_before_model,
        "MTA keep-alive must have run before the first model step"
    );
}
