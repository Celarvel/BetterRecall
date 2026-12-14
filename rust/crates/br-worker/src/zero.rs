// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! E2: RAII wrapper that zeroizes sensitive worker buffers (frames, crops, tensors, PCM) on drop.

use std::ops::{Deref, DerefMut};

use zeroize::Zeroize;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ZeroOnDrop<T: Zeroize>(pub T);

impl<T: Zeroize> ZeroOnDrop<T> {
    pub fn new(inner: T) -> Self {
        Self(inner)
    }
}

// PRIVACY: ZeroOnDrop wipes sensitive frame, audio, and tensor buffers on every exit path, including errors and panics.
impl<T: Zeroize> Drop for ZeroOnDrop<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> Deref for ZeroOnDrop<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T: Zeroize> DerefMut for ZeroOnDrop<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::worker_loop::FrameRead;

    struct SliceZero<'a>(&'a mut [u8]);

    impl Zeroize for SliceZero<'_> {
        fn zeroize(&mut self) {
            self.0.zeroize();
        }
    }

    #[test]
    fn zero_on_drop_zeroes_buffer_on_drop_e2() {
        let _why = br_testwhy::why!("documented: PRIVACY (zero.rs) ZeroOnDrop must wipe sensitive frame, audio, and tensor buffers on drop (175c6aa)");
        let mut backing = [0xABu8; 64];
        {
            let _guard = ZeroOnDrop::new(SliceZero(&mut backing));
        }
        assert!(
            backing.iter().all(|&b| b == 0),
            "buffer was not zeroized on drop"
        );
    }

    #[test]
    fn frame_read_payload_is_zero_on_drop_e2() {
        let _why = br_testwhy::why!("documented: PRIVACY (agent_pipe.rs) FrameRead inbound headers and payloads must be wrapped in ZeroOnDrop (175c6aa)");
        let ctor: fn(ZeroOnDrop<Vec<u8>>, ZeroOnDrop<Vec<u8>>) -> FrameRead = FrameRead::Frame;
        let frame = ctor(
            ZeroOnDrop::new(b"{}".to_vec()),
            ZeroOnDrop::new(vec![1, 2, 3, 4]),
        );
        match frame {
            FrameRead::Frame(h, p) => {
                assert_eq!(&*h, b"{}");
                assert_eq!(&*p, &[1, 2, 3, 4]);
            }
            _ => panic!("expected Frame"),
        }
    }

    #[test]
    fn rgb_image_host_tensor_and_headers_zero_s5_5() {
        let _why = br_testwhy::why!("S5-5 (2086149): PRIVACY (inference/mod.rs, worker_loop.rs) RgbImage, HostTensor, and FrameRead headers must zeroize on drop");
        use crate::inference::HostTensor;
        use crate::models::image_pipeline::RgbImage;

        let mut img = RgbImage {
            width: 2,
            height: 2,
            rgb: vec![0xAB; 12],
        };
        img.zeroize();
        assert!(img.rgb.iter().all(|&b| b == 0));

        let mut tf = HostTensor::f("in", vec![1.5, -2.25, 3.0], &[1, 3]);
        tf.zeroize();
        assert!(tf.floats.as_ref().unwrap().iter().all(|&v| v == 0.0));

        let mut tl = HostTensor::l("ids", vec![42, 99], &[1, 2]);
        tl.zeroize();
        assert!(tl.longs.as_ref().unwrap().iter().all(|&v| v == 0));

        let ctor: fn(ZeroOnDrop<Vec<u8>>, ZeroOnDrop<Vec<u8>>) -> FrameRead = FrameRead::Frame;
        let _ = ctor(
            ZeroOnDrop::new(b"{\"text\":\"secret\"}".to_vec()),
            ZeroOnDrop::new(vec![9u8; 4]),
        );
    }
}
