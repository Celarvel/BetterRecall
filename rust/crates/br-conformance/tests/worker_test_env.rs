// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of tests/BetterRecall.Worker.Tests/TestEnvTests.cs (the scratch-folder helper itself).

use std::fs;

use br_conformance::layout::skip_or_fail;
use br_conformance::worker::{is_test_dir_name, scoped};

#[test]
fn only_new_dir_folders_are_swept() {
    let _why = br_testwhy::why!("5816252: conformance scratch sweeper must match only generated test dirs so venv and other folders on K: are never deleted");
    for (name, swept) in [
        ("e2ereal-7ef397a4f7f2", true),
        ("agree-032fc91001a7", true),
        ("venv", false),
        ("venv-whisper", false),
        ("e2e-exe", false),
        ("e2e-7EF397A4F7F2", false),
    ] {
        assert_eq!(swept, is_test_dir_name(name), "{name}");
    }
}

#[test]
fn missing_layout_fails_when_a_layout_is_required() {
    let _why = br_testwhy::why!("s20 D39: on CI every agent and worker conformance test passed without a layout; BR_REQUIRE_LAYOUT=1 turns the skip into a failure");
    let refused = std::panic::catch_unwind(|| skip_or_fail(true, "no built layout"));
    assert!(refused.is_err());
}

#[test]
fn scoped_dir_is_deleted_on_dispose() {
    let _why = br_testwhy::why!("5816252: end-to-end tests copied ~500 MB per run and filled K:; Scoped scratch folders must delete themselves on drop");
    let d = {
        let s = scoped("cleanup");
        let d = s.path().to_path_buf();
        fs::write(d.join("x.txt"), "x").expect("write file");
        let name = d
            .file_name()
            .expect("dir name")
            .to_string_lossy()
            .into_owned();
        assert!(is_test_dir_name(&name), "{name}");
        d
    };
    assert!(!d.exists());
}
