//! Zeroed byte storage for C structs that the code fills by offset (S1-5).
//!
//! A plain `[u8; N]` has alignment 1, so typed writes through `cast::<c_int>()` and passing it
//! to a DLL as a struct pointer are undefined behaviour. This wrapper is 16-byte aligned, which
//! covers every C struct used this way (avifRGBImage, JxlBasicInfo, JxlColorEncoding,
//! mfxVideoParam).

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
        let b = AlignedBuf::<40>::new();
        assert_eq!(0, b.as_ptr() as usize % 16);
        assert!(unsafe { std::slice::from_raw_parts(b.as_ptr(), 40) }.iter().all(|&x| x == 0));
    }
}
