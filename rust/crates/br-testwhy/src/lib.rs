// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Test-only guard that prints why a test exists when that test fails.

pub struct Why(pub &'static str);

impl Drop for Why {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("\nwhy this test exists: {}\n", self.0);
        }
    }
}

#[macro_export]
macro_rules! why {
    ($reason:expr) => {
        $crate::Why($reason)
    };
}
