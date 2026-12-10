//! FIPS 180-4 SHA-256.
//!
//! Vendored rather than depended upon: a plan digest is an authorization
//! boundary object (architecture.md 6.2), so the bytes that produce it must be
//! reviewable in this repository. Tested against the NIST published vectors in
//! the test module below.

use core::fmt;

pub(super) const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// A 32-byte SHA-256 digest.
///
/// `Sha256Digest` is the only digest representation the domain model accepts.
/// It renders as lowercase hex and parses only lowercase hex, so a digest can
/// never take two spellings inside a canonical structure.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    pub const LEN: usize = 32;

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Sha256Digest(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex_bytes(&self) -> [u8; 64] {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = [0u8; 64];
        for (index, &byte) in self.0.iter().enumerate() {
            out[index * 2] = HEX[(byte >> 4) as usize];
            out[index * 2 + 1] = HEX[(byte & 0x0f) as usize];
        }
        out
    }

    pub fn to_hex(&self) -> String {
        let buf = self.to_hex_bytes();
        // SAFETY-free: every byte in `buf` is an ASCII hex digit from `HEX`.
        String::from_utf8(buf.to_vec()).expect("ascii hex")
    }

    /// Parses a 64-character lowercase hex digest.
    ///
    /// Uppercase is rejected on purpose: mixed spellings of the same digest
    /// would compare unequal inside canonical structures.
    pub fn parse_hex(text: &str) -> Result<Self, DigestParseError> {
        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return Err(DigestParseError::Length(bytes.len()));
        }
        let mut out = [0u8; 32];
        for (slot, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
            let high = hex_value(pair[0])?;
            let low = hex_value(pair[1])?;
            *slot = (high << 4) | low;
        }
        Ok(Sha256Digest(out))
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let buf = self.to_hex_bytes();
        let text = core::str::from_utf8(&buf).expect("ascii hex");
        f.write_str(text)
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let buf = self.to_hex_bytes();
        let text = core::str::from_utf8(&buf).expect("ascii hex");
        f.write_str("sha256:")?;
        f.write_str(text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigestParseError {
    Length(usize),
    Character(char),
}

impl fmt::Display for DigestParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DigestParseError::Length(found) => {
                write!(f, "sha-256 hex must be 64 characters, found {found}")
            }
            DigestParseError::Character(found) => {
                write!(f, "sha-256 hex must be lowercase [0-9a-f], found {found:?}")
            }
        }
    }
}

impl std::error::Error for DigestParseError {}

const HEX_DECODE: [u8; 256] = {
    let mut table = [0xffu8; 256];
    let mut i = 0usize;
    while i < 10 {
        table[(b'0' as usize) + i] = i as u8;
        i += 1;
    }
    let mut j = 0usize;
    while j < 6 {
        table[(b'a' as usize) + j] = (10 + j) as u8;
        j += 1;
    }
    table
};

#[inline(always)]
fn hex_value(byte: u8) -> Result<u8, DigestParseError> {
    let value = HEX_DECODE[byte as usize];
    if value == 0xff {
        Err(DigestParseError::Character(byte as char))
    } else {
        Ok(value)
    }
}

/// Streaming SHA-256 state.
#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    length_bits: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Sha256 {
            state: IV,
            buffer: [0u8; 64],
            buffered: 0,
            length_bits: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length_bits = self
            .length_bits
            .wrapping_add((data.len() as u64).wrapping_mul(8));

        if self.buffered > 0 {
            let want = 64 - self.buffered;
            let take = want.min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress_blocks(core::slice::from_ref(&block));
                self.buffered = 0;
            }
        }

        let (blocks, remainder) = data.as_chunks::<64>();
        if !blocks.is_empty() {
            self.compress_blocks(blocks);
        }
        if !remainder.is_empty() {
            self.buffer[..remainder.len()].copy_from_slice(remainder);
            self.buffered = remainder.len();
        }
    }

    pub fn finalize(mut self) -> Sha256Digest {
        let length_bits = self.length_bits;
        let mut tail = [0u8; 72];
        tail[0] = 0x80;
        // Pad to 56 mod 64, then append the 64-bit big-endian bit length.
        let pad_len = if self.buffered < 56 {
            56 - self.buffered
        } else {
            120 - self.buffered
        };
        tail[pad_len..pad_len + 8].copy_from_slice(&length_bits.to_be_bytes());
        // `update` would re-count these bytes into the length, so feed blocks directly.
        let total = pad_len + 8;
        let mut consumed = 0usize;
        while consumed < total {
            let want = 64 - self.buffered;
            let take = want.min(total - consumed);
            self.buffer[self.buffered..self.buffered + take]
                .copy_from_slice(&tail[consumed..consumed + take]);
            self.buffered += take;
            consumed += take;
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress_blocks(core::slice::from_ref(&block));
                self.buffered = 0;
            }
        }

        let mut out = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        Sha256Digest(out)
    }

    fn compress_blocks(&mut self, blocks: &[[u8; 64]]) {
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if super::sha256_aarch64::try_compress_blocks(&mut self.state, blocks) {
            return;
        }
        for block in blocks {
            self.compress_scalar(block);
        }
    }

    fn compress_scalar(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (slot, word) in w[..16].iter_mut().zip(block.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let w15 = w[i - 15];
            let w2 = w[i - 2];
            let s0 = w15.rotate_right(7) ^ w15.rotate_right(18) ^ (w15 >> 3);
            let s1 = w2.rotate_right(17) ^ w2.rotate_right(19) ^ (w2 >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;

        macro_rules! round {
            ($a:ident, $b:ident, $c:ident, $d:ident, $e:ident, $f:ident, $g:ident, $h:ident, $k:expr, $w:expr) => {{
                let s1 = $e.rotate_right(6) ^ $e.rotate_right(11) ^ $e.rotate_right(25);
                let ch = ($e & $f) ^ ((!$e) & $g);
                let t1 = $h
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add($k)
                    .wrapping_add($w);
                let s0 = $a.rotate_right(2) ^ $a.rotate_right(13) ^ $a.rotate_right(22);
                let maj = ($a & $b) ^ ($a & $c) ^ ($b & $c);
                $d = $d.wrapping_add(t1);
                $h = t1.wrapping_add(s0.wrapping_add(maj));
            }};
        }

        for (k, wc) in K.as_chunks::<8>().0.iter().zip(w.as_chunks::<8>().0) {
            round!(a, b, c, d, e, f, g, h, k[0], wc[0]);
            round!(h, a, b, c, d, e, f, g, k[1], wc[1]);
            round!(g, h, a, b, c, d, e, f, k[2], wc[2]);
            round!(f, g, h, a, b, c, d, e, k[3], wc[3]);
            round!(e, f, g, h, a, b, c, d, k[4], wc[4]);
            round!(d, e, f, g, h, a, b, c, k[5], wc[5]);
            round!(c, d, e, f, g, h, a, b, k[6], wc[6]);
            round!(b, c, d, e, f, g, h, a, k[7], wc[7]);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

/// Pure-safe scalar SHA-256 reference implementation (independent of hardware acceleration).
pub fn sha256_scalar(data: &[u8]) -> Sha256Digest {
    let length_bits = (data.len() as u64).wrapping_mul(8);
    let (blocks, remainder) = data.as_chunks::<64>();
    let mut h = Sha256 {
        state: IV,
        buffer: [0u8; 64],
        buffered: 0,
        length_bits,
    };
    for block in blocks {
        h.compress_scalar(block);
    }
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    tail[remainder.len()] = 0x80;
    let total = if remainder.len() < 56 { 64 } else { 128 };
    tail[total - 8..total].copy_from_slice(&length_bits.to_be_bytes());
    for block in tail[..total].as_chunks::<64>().0 {
        h.compress_scalar(block);
    }
    let mut out = [0u8; 32];
    for (index, word) in h.state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    Sha256Digest(out)
}

/// One-shot SHA-256.
pub fn sha256(data: &[u8]) -> Sha256Digest {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    // FIPS 180-4 / NIST CAVP published vectors.
    #[test]
    fn nist_vectors() {
        let cases: [(&[u8], &str); 4] = [
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(sha256(input).to_hex(), expected, "input {input:?}");
        }
    }

    #[test]
    fn million_a_vector() {
        let mut hasher = Sha256::new();
        let chunk = vec![b'a'; 1000];
        for _ in 0..1000 {
            hasher.update(&chunk);
        }
        assert_eq!(
            hasher.finalize().to_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn streaming_matches_one_shot_at_every_split() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let expected = sha256(&data);
        for split in 0..data.len() {
            let mut hasher = Sha256::new();
            hasher.update(&data[..split]);
            hasher.update(&data[split..]);
            assert_eq!(hasher.finalize(), expected, "split at {split}");
        }
    }

    /// NIST CAVP CAVS 11.0 byte-oriented short and long messages.
    ///
    /// The file stores the published `MD` lines. This test fails if the
    /// implementation disagrees with those lines; it does not rewrite them.
    #[test]
    fn nist_cavp_byte_vectors() {
        for vector in cavp_vectors() {
            assert_eq!(
                sha256(&vector.bytes).to_hex(),
                vector.md,
                "{} Len={}",
                vector.file,
                vector.len_bits
            );
        }
    }

    struct CavpVector {
        file: String,
        len_bits: u64,
        bytes: Vec<u8>,
        md: String,
    }

    fn cavp_vectors() -> Vec<CavpVector> {
        let mut file = String::new();
        let mut len_bits = None;
        let mut msg = None;
        let mut out = Vec::new();
        for line in include_str!("../../testdata/nist-sha256-cavp.rsp").lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix("# file:") {
                file = name.trim().to_string();
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "Len" => len_bits = value.parse::<u64>().ok(),
                "Msg" => msg = Some(value.to_string()),
                "MD" => {
                    let len_bits = len_bits.take().unwrap();
                    let msg = msg.take().unwrap();
                    let bytes = if len_bits == 0 {
                        Vec::new()
                    } else {
                        hex_decode(&msg)
                    };
                    assert_eq!(bytes.len() as u64 * 8, len_bits);
                    out.push(CavpVector {
                        file: file.clone(),
                        len_bits,
                        bytes,
                        md: value.to_string(),
                    });
                }
                _ => {}
            }
        }
        assert_eq!(out.len(), 8);
        out
    }

    fn hex_decode(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn hex_round_trip_rejects_uppercase_and_bad_length() {
        let digest = sha256(b"abc");
        assert_eq!(Sha256Digest::parse_hex(&digest.to_hex()).unwrap(), digest);
        assert!(matches!(
            Sha256Digest::parse_hex(&digest.to_hex().to_uppercase()),
            Err(DigestParseError::Character(_))
        ));
        assert!(matches!(
            Sha256Digest::parse_hex("00"),
            Err(DigestParseError::Length(2))
        ));
    }
}
