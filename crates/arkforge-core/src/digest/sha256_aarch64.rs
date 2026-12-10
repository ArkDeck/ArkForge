//! Audited ARMv8 Cryptography Extension (`sha2`) SHA-256 block compression.
//!
//! Authorized by AFD-0001 Amendment (2026-12-10). Every `unsafe` operation is
//! confined to this single module:
//! - runtime CPU capability detection via `std::arch::is_aarch64_feature_detected!("sha2")`;
//! - fixed-offset 16-byte loads from statically-sized `[u8; 64]` blocks and
//!   `[u32; 8]` / `[u32; 64]` constant tables (every offset is compile-time in-bounds);
//! - callers always retain the pure-safe scalar implementation as fallback and
//!   differential test oracle.

#![allow(unsafe_code)]

use core::arch::aarch64::{
    uint32x4_t, vaddq_u32, vld1q_u8, vld1q_u32, vreinterpretq_u32_u8, vrev32q_u8, vsha256h2q_u32,
    vsha256hq_u32, vsha256su0q_u32, vsha256su1q_u32, vst1q_u32,
};

use super::sha256::K;

/// Attempts hardware-accelerated compression over `blocks`.
///
/// Returns `true` when the CPU supports ARMv8 `sha2` and all blocks were
/// compressed; returns `false` without mutating `state` otherwise so the caller
/// runs the pure-safe scalar fallback.
#[inline]
pub(super) fn try_compress_blocks(state: &mut [u32; 8], blocks: &[[u8; 64]]) -> bool {
    if !std::arch::is_aarch64_feature_detected!("sha2") {
        return false;
    }
    if blocks.is_empty() {
        return true;
    }
    // SAFETY: `is_aarch64_feature_detected!("sha2")` just confirmed hardware
    // support for the `sha2` target feature on this CPU.
    unsafe { compress_blocks_sha2(state, blocks) };
    true
}

#[target_feature(enable = "sha2")]
unsafe fn compress_blocks_sha2(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    // SAFETY: `state` has length 8 (`[u32; 8]`), so offsets 0..4 and 4..8 are in-bounds.
    let mut abcd: uint32x4_t = unsafe { vld1q_u32(state.as_ptr()) };
    let mut efgh: uint32x4_t = unsafe { vld1q_u32(state.as_ptr().add(4)) };

    macro_rules! rounds4 {
        ($msg:expr, $round:literal) => {{
            // SAFETY: `K` has 64 elements and `$round <= 60`, so `K[$round..$round+4]` is in-bounds.
            let k = unsafe { vld1q_u32(K.as_ptr().add($round)) };
            let tmp = vaddq_u32($msg, k);
            let prev_abcd = abcd;
            abcd = vsha256hq_u32(abcd, efgh, tmp);
            efgh = vsha256h2q_u32(efgh, prev_abcd, tmp);
        }};
    }

    macro_rules! schedule4 {
        ($m0:ident, $m1:ident, $m2:ident, $m3:ident) => {{
            let su0 = vsha256su0q_u32($m0, $m1);
            $m0 = vsha256su1q_u32(su0, $m2, $m3);
        }};
    }

    for block in blocks {
        let abcd_save = abcd;
        let efgh_save = efgh;

        // SAFETY: `block` has length 64 (`[u8; 64]`), so 16-byte loads at 0, 16, 32, 48 are in-bounds.
        let mut m0 = vreinterpretq_u32_u8(vrev32q_u8(unsafe { vld1q_u8(block.as_ptr()) }));
        let mut m1 = vreinterpretq_u32_u8(vrev32q_u8(unsafe { vld1q_u8(block.as_ptr().add(16)) }));
        let mut m2 = vreinterpretq_u32_u8(vrev32q_u8(unsafe { vld1q_u8(block.as_ptr().add(32)) }));
        let mut m3 = vreinterpretq_u32_u8(vrev32q_u8(unsafe { vld1q_u8(block.as_ptr().add(48)) }));

        // Rounds 0..16 + schedule 16..32
        rounds4!(m0, 0);
        schedule4!(m0, m1, m2, m3);
        rounds4!(m1, 4);
        schedule4!(m1, m2, m3, m0);
        rounds4!(m2, 8);
        schedule4!(m2, m3, m0, m1);
        rounds4!(m3, 12);
        schedule4!(m3, m0, m1, m2);

        // Rounds 16..32 + schedule 32..48
        rounds4!(m0, 16);
        schedule4!(m0, m1, m2, m3);
        rounds4!(m1, 20);
        schedule4!(m1, m2, m3, m0);
        rounds4!(m2, 24);
        schedule4!(m2, m3, m0, m1);
        rounds4!(m3, 28);
        schedule4!(m3, m0, m1, m2);

        // Rounds 32..48 + schedule 48..64
        rounds4!(m0, 32);
        schedule4!(m0, m1, m2, m3);
        rounds4!(m1, 36);
        schedule4!(m1, m2, m3, m0);
        rounds4!(m2, 40);
        schedule4!(m2, m3, m0, m1);
        rounds4!(m3, 44);
        schedule4!(m3, m0, m1, m2);

        // Rounds 48..64
        rounds4!(m0, 48);
        rounds4!(m1, 52);
        rounds4!(m2, 56);
        rounds4!(m3, 60);

        abcd = vaddq_u32(abcd, abcd_save);
        efgh = vaddq_u32(efgh, efgh_save);
    }

    // SAFETY: `state` has length 8 (`[u32; 8]`), so stores at offsets 0 and 4 are in-bounds.
    unsafe {
        vst1q_u32(state.as_mut_ptr(), abcd);
        vst1q_u32(state.as_mut_ptr().add(4), efgh);
    }
}
