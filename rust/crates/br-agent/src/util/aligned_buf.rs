// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Zeroed byte storage for C structs that the code fills by offset (S1-5).

#[derive(Clone, Copy)]
#[repr(C, align(16))]
pub struct AlignedBuf<const N: usize>([u8; N]);

impl<const N: usize> AlignedBuf<N> {
    pub const fn new() -> Self {
        Self([0u8; N])
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    pub fn fill(&mut self, v: u8) {
        self.0.fill(v);
    }
}

impl<const N: usize> Default for AlignedBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::AlignedBuf;

    #[test]
    fn buffer_is_16_byte_aligned_and_zeroed() {
        let _why = br_testwhy::why!("S1-5 (6626b98) / SAFETY: align-1 byte arrays passed as C structs risked UB in AVIF/JXL/oneVPL setup; AlignedBuf must be 16-byte aligned and zeroed");
        let b = AlignedBuf::<40>::new();
        assert_eq!(0, b.as_ptr() as usize % 16);
        // SAFETY: b owns a zero-initialized 40-byte array, so b.as_ptr() is valid for 40 byte reads.
        assert!(unsafe { std::slice::from_raw_parts(b.as_ptr(), 40) }.iter().all(|&x| x == 0));
    }
}
