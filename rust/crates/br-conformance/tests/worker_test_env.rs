// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Port of tests/BetterRecall.Worker.Tests/TestEnvTests.cs (the scratch-folder helper itself).

use std::fs;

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
