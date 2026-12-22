// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Allows one open or save dialog at a time.

use std::cell::Cell;
use std::marker::PhantomData;

thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
}

pub struct FileDialogHold(PhantomData<*const ()>);

impl Drop for FileDialogHold {
    fn drop(&mut self) {
        OPEN.set(false);
    }
}

pub fn claim_file_dialog() -> Option<FileDialogHold> {
    if OPEN.replace(true) {
        return None;
    }
    Some(FileDialogHold(PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_file_dialog_waits_for_the_first() {
        let _why = br_testwhy::why!("H2: every click or key repeat opened one more file dialog; claim_file_dialog refuses while one is open and allows it again after it closed");
        let first = claim_file_dialog().expect("no dialog is open");
        assert!(claim_file_dialog().is_none());
        assert!(claim_file_dialog().is_none());
        drop(first);
        assert!(claim_file_dialog().is_some());
    }
}
