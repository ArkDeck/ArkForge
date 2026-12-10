//! Deterministic, shrinking, zero-dependency property tests for `arkforge-artifact`.
//!
//! Pins historical defects (`AD-016`, `ARC002..009`, `PR #29`) and formal-audit
//! counterexamples (`GZIP-01`, `TAR-01`, `PART-01/02`, `CAS-01`, `SCAN-02`).

use arkforge_artifact::cas::{CasError, CasQuota, ContentAddressedStore, VolumeSpaceProbe};
use arkforge_artifact::dayu200;
use arkforge_artifact::fixture::{TarArchiveBuilder, dayu200_archive_with, gzip_stored};
use arkforge_artifact::inflate::{Crc32, GzipReader};
use arkforge_artifact::manifest::{
    GrammarBranch, ManifestError, ParserConfidence, PartitionEntryFact, PartitionTableFact,
};
use arkforge_artifact::pac;
use arkforge_artifact::preboot;
use arkforge_artifact::staging::stage_members_expected;
use arkforge_artifact::tar::{ArchiveError, TarReader};
use arkforge_core::digest::sha256;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[derive(Clone)]
struct PropRng(u64);

impl PropRng {
    fn new(seed: u64) -> Self {
        PropRng(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn range(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.range(max_len + 1);
        (0..len).map(|_| self.next_u64() as u8).collect()
    }
}

fn check_prop<T, G, S, P>(name: &str, seed: u64, cases: usize, mut generate: G, shrink: S, prop: P)
where
    T: Clone + std::fmt::Debug,
    G: FnMut(&mut PropRng) -> T,
    S: Fn(&T) -> Vec<T>,
    P: Fn(&T) -> Result<(), String>,
{
    let mut rng = PropRng::new(seed);
    for case_idx in 0..cases {
        let input = generate(&mut rng);
        if let Err(mut reason) = prop(&input) {
            let mut minimal = input;
            let mut steps = 0usize;
            while steps < 48 {
                let mut improved = false;
                for candidate in shrink(&minimal) {
                    if let Err(next_reason) = prop(&candidate) {
                        minimal = candidate;
                        reason = next_reason;
                        improved = true;
                        steps += 1;
                        break;
                    }
                }
                if !improved {
                    break;
                }
            }
            panic!(
                "property `{name}` failed (seed={seed:#x}, case={case_idx}, shrink_steps={steps}): \
                 {reason}\nminimal counterexample: {minimal:?}"
            );
        }
    }
}

fn crc32_bitwise_ref(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc ^ 0xffff_ffff
}

struct ChunkedReader<'a> {
    data: &'a [u8],
    pos: usize,
    step: usize,
}

impl<'a> Read for ChunkedReader<'a> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.step).min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arkforge-art-prop-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
struct FixedProbe(u64);

impl VolumeSpaceProbe for FixedProbe {
    fn available_bytes(&self, _path: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

#[test]
fn prop_slice_by_8_crc32_matches_bitwise_reference() {
    check_prop(
        "crc32_slice_by_8_equivalence",
        0xC3C3_0001,
        160,
        |rng| {
            let data = rng.bytes(512);
            let split = if data.is_empty() {
                0
            } else {
                rng.range(data.len())
            };
            (data, split)
        },
        |(data, _)| {
            if data.len() > 1 {
                vec![(data[..data.len() / 2].to_vec(), 0)]
            } else {
                Vec::new()
            }
        },
        |(data, split)| {
            let expected = crc32_bitwise_ref(data);
            let mut single = Crc32::new();
            single.update(data);
            if single.finalize() != expected {
                return Err(format!(
                    "single-shot CRC mismatch: got {:#x}, want {expected:#x}",
                    single.finalize()
                ));
            }
            let mut inc = Crc32::new();
            inc.update(&data[..*split]);
            inc.update(&data[*split..]);
            if inc.finalize() != expected {
                return Err(format!(
                    "incremental CRC mismatch at split {split}: got {:#x}, want {expected:#x}",
                    inc.finalize()
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_gzip_roundtrip_zero_buf_and_latched_trailer_failure() {
    // GZIP-01: round-trip over arbitrary read chunk sizes, zero-length read safety,
    // and latched failure when CRC or ISIZE trailer is corrupted.
    check_prop(
        "gzip_01_roundtrip_and_latched_trailer",
        0x621B_0001,
        96,
        |rng| {
            let payload = rng.bytes(2048);
            let read_chunk = 1 + rng.range(128);
            let corrupt_crc = rng.bool();
            (payload, read_chunk, corrupt_crc)
        },
        |(p, c, b)| {
            if p.len() > 8 {
                vec![(p[..p.len() / 2].to_vec(), (*c).min(8), *b)]
            } else {
                Vec::new()
            }
        },
        |(payload, read_chunk, corrupt_crc)| {
            let gz = gzip_stored(payload);
            let mut reader = GzipReader::new(ChunkedReader {
                data: &gz,
                pos: 0,
                step: *read_chunk,
            })
            .map_err(|e| format!("header failed: {e}"))?;

            // Zero-length read must return Ok(0) without advancing or failing.
            if reader.read(&mut []).map_err(|e| e.to_string())? != 0 {
                return Err("zero-length read returned non-zero".into());
            }

            let mut out = Vec::new();
            let mut buf = vec![0u8; *read_chunk];
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| format!("read failed: {e}"))?;
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
            if out != *payload {
                return Err("decompressed payload mismatch".into());
            }

            // Corrupt CRC (last 8..4 bytes) or ISIZE (last 4 bytes): MUST fail and LATCH failure.
            let mut bad = gz.clone();
            let idx = if *corrupt_crc {
                bad.len() - 6
            } else {
                bad.len() - 2
            };
            bad[idx] ^= 0x55;
            let mut bad_reader = GzipReader::new(bad.as_slice()).unwrap();
            let mut sink = Vec::new();
            if bad_reader.read_to_end(&mut sink).is_ok() {
                return Err("corrupted gzip trailer succeeded".into());
            }
            // Subsequent read MUST stay failed (not return Ok(0) EOF!).
            let mut probe = [0u8; 8];
            if bad_reader.read(&mut probe).is_ok() {
                return Err("corrupted gzip trailer did not latch error on subsequent read".into());
            }
            Ok(())
        },
    );
}

fn finalize_tar_header(header: &mut [u8; 512]) {
    header[148..156].fill(b' ');
    let sum: u64 = header.iter().map(|&b| b as u64).sum();
    let text = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(text.as_bytes());
}

fn make_tar_header(name: &str, prefix: &str, type_flag: u8, size_field: &[u8; 12]) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    h[124..136].copy_from_slice(size_field);
    h[136..148].copy_from_slice(b"00000000000\0");
    h[156] = type_flag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    finalize_tar_header(&mut h);
    h
}

#[test]
fn prop_tar_hardening_pax_overflow_prefix_octal_and_hazards() {
    // TAR-01 & ARC002..008: PAX overflow, leading '/' before prefix join, GNU base-256
    // sign/high bits, POSIX leading-space octal, and symlink/hardlink/traversal rejection.
    check_prop(
        "tar_01_hardening_rules",
        0x7A70_0001,
        80,
        |rng| {
            let size = rng.next_u64() % 256;
            let case_kind = rng.range(6);
            (size, case_kind)
        },
        |_| Vec::new(),
        |&(size, case_kind)| {
            match case_kind {
                0 => {
                    // POSIX octal with leading spaces must be ACCEPTED.
                    let octal = format!("{size:>11o}\0");
                    let mut sf = [0u8; 12];
                    sf.copy_from_slice(octal.as_bytes());
                    let h = make_tar_header("ok.bin", "", b'0', &sf);
                    let mut tar = Vec::new();
                    tar.extend_from_slice(&h);
                    tar.extend(std::iter::repeat_n(0xAB, size as usize));
                    let pad = (512 - (size as usize % 512)) % 512;
                    tar.extend(std::iter::repeat_n(0, pad));
                    tar.extend_from_slice(&[0u8; 1024]);
                    let mut reader = TarReader::new(tar.as_slice());
                    let member = reader
                        .next_member()
                        .map_err(|e| format!("leading-space octal failed: {e}"))?
                        .ok_or("missing member")?;
                    if member.size != size {
                        return Err(format!("size mismatch: got {}, want {size}", member.size));
                    }
                }
                1 => {
                    // Leading '/' in name with non-empty prefix MUST be rejected (ARC003).
                    let h = make_tar_header("/etc/passwd", "dir", b'0', b"00000000000\0");
                    let mut tar = h.to_vec();
                    tar.extend_from_slice(&[0u8; 1024]);
                    let mut reader = TarReader::new(tar.as_slice());
                    match reader.next_member() {
                        Err(ArchiveError::PathAbsolute(_)) => {}
                        other => {
                            return Err(format!(
                                "prefix + /name bypass was not rejected: {other:?}"
                            ));
                        }
                    }
                }
                2 => {
                    // GNU base-256 negative (bit 6 set: 0xFF) or overflow (high bytes non-zero) rejected.
                    let mut sf = [0u8; 12];
                    sf[0] = if size & 1 == 0 { 0xff } else { 0x80 };
                    sf[1] = 0x01; // non-zero high byte outside u64 range
                    let h = make_tar_header("gnu.bin", "", b'0', &sf);
                    let mut tar = h.to_vec();
                    tar.extend_from_slice(&[0u8; 1024]);
                    let mut reader = TarReader::new(tar.as_slice());
                    if reader.next_member().is_ok() {
                        return Err("invalid GNU base-256 size was accepted".into());
                    }
                }
                3 => {
                    // PAX record length overflow (`18446744073709551615 path=x\n`) rejected cleanly.
                    let pax = b"18446744073709551615 path=x\n";
                    let octal = format!("{:011o}\0", pax.len());
                    let mut sf = [0u8; 12];
                    sf.copy_from_slice(octal.as_bytes());
                    let h = make_tar_header("pax", "", b'x', &sf);
                    let mut tar = h.to_vec();
                    tar.extend_from_slice(pax);
                    tar.extend(std::iter::repeat_n(0, 512 - pax.len()));
                    tar.extend_from_slice(&[0u8; 1024]);
                    let mut reader = TarReader::new(tar.as_slice());
                    if reader.next_member().is_ok() {
                        return Err("overflowing PAX record length was accepted".into());
                    }
                }
                4 => {
                    // Symlink/hardlink rejected with ARC007.
                    let flag = if size & 1 == 0 { b'1' } else { b'2' };
                    let h = make_tar_header("link", "", flag, b"00000000000\0");
                    let mut tar = h.to_vec();
                    tar.extend_from_slice(&[0u8; 1024]);
                    let mut reader = TarReader::new(tar.as_slice());
                    match reader.next_member() {
                        Err(ArchiveError::LinkUnsupported(_)) => {}
                        other => return Err(format!("link was not ARC007: {other:?}")),
                    }
                }
                _ => {
                    // Path traversal `..` rejected with ARC004.
                    let h = make_tar_header("a/../escape.bin", "", b'0', b"00000000000\0");
                    let mut tar = h.to_vec();
                    tar.extend_from_slice(&[0u8; 1024]);
                    let mut reader = TarReader::new(tar.as_slice());
                    match reader.next_member() {
                        Err(ArchiveError::PathTraversal(_)) => {}
                        other => return Err(format!("traversal was not ARC004: {other:?}")),
                    }
                }
            }
            Ok(())
        },
    );
}

#[test]
fn prop_partition_table_overflow_and_overlap_invariants() {
    // PART-01 / PART-02: overflowing extents and overlapping fixed/remainder extents always rejected.
    check_prop(
        "part_01_02_extent_overflow_and_overlap",
        0xBA47_0001,
        128,
        |rng| {
            let offset = u64::MAX - (rng.next_u64() % 4096);
            let size = 4097 + (rng.next_u64() % 4096);
            let base = rng.next_u64() % 100_000;
            let len = 10 + (rng.next_u64() % 1000);
            let delta = rng.next_u64() % len;
            (offset, size, base, len, delta)
        },
        |&(o, s, _b, l, d)| vec![(o, s, 0, l.min(4), d.min(l.min(4) - 1))],
        |&(offset, size, base, len, delta)| {
            // PART-01: offset + size overflows u64
            let overflow_table = PartitionTableFact {
                device: "emmc".into(),
                logical_block_size: 512,
                entries: vec![PartitionEntryFact {
                    index: 0,
                    name: "p1".into(),
                    offset_sectors: offset,
                    size_sectors: Some(size),
                    attribute: None,
                    grammar_branch: GrammarBranch::Fixed,
                }],
            };
            if !matches!(
                overflow_table.validate(),
                Err(ManifestError::ExtentOverflow(_))
            ) {
                return Err(
                    "overflowing partition extent was not rejected with ExtentOverflow".into(),
                );
            }

            // PART-02: fixed partition overlaps remainder (size=None) partition
            let overlap_rem = PartitionTableFact {
                device: "emmc".into(),
                logical_block_size: 512,
                entries: vec![
                    PartitionEntryFact {
                        index: 0,
                        name: "p1".into(),
                        offset_sectors: base,
                        size_sectors: Some(len),
                        attribute: None,
                        grammar_branch: GrammarBranch::Fixed,
                    },
                    PartitionEntryFact {
                        index: 1,
                        name: "p2".into(),
                        offset_sectors: base + delta,
                        size_sectors: None,
                        attribute: None,
                        grammar_branch: GrammarBranch::RemainderGrow,
                    },
                ],
            };
            if !matches!(
                overlap_rem.validate(),
                Err(ManifestError::OverlappingPartitions { .. })
            ) {
                return Err("overlap with remainder partition was not rejected".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_build_fact_scanner_split_and_quoted_invariance() {
    // AD-016 & SCAN-02: BuildFactScanner finds quoted values containing spaces and
    // long values (up to 256 bytes) identically across arbitrary streaming chunk boundaries.
    check_prop(
        "ad_016_scan_02_chunk_split_invariance",
        0xAD16_0002,
        48,
        |rng| {
            let pad_before = rng.range(1024);
            let value_len = 13 + rng.range(240); // exercises up to 252 bytes near 256 limit
            let chunk_size = 1 + rng.range(257);
            (pad_before, value_len, chunk_size)
        },
        |&(p, v, c)| vec![(p / 2, v, c)],
        |&(pad_before, value_len, chunk_size)| {
            let fullname = format!("OpenHarmony {}", "v".repeat(value_len.saturating_sub(12)));
            let archive = dayu200_archive_with(|name, body| {
                if name == "system.img" {
                    let mut out = vec![b'X'; pad_before];
                    out.extend_from_slice(
                        format!(
                            "const.product.model=ohos\n\
                             const.product.name=\"OpenHarmony 3.2\"\n\
                             const.ohos.fullname=\"{fullname}\"\n"
                        )
                        .as_bytes(),
                    );
                    out.extend_from_slice(&[b'Y'; 512]);
                    out
                } else {
                    body
                }
            });
            let single = dayu200::inspect(archive.as_slice())
                .map_err(|e| format!("single-pass inspect failed: {e}"))?;
            let chunked = dayu200::inspect(ChunkedReader {
                data: &archive,
                pos: 0,
                step: chunk_size,
            })
            .map_err(|e| format!("chunked inspect failed: {e}"))?;
            if single.build_facts != chunked.build_facts {
                return Err(format!(
                    "chunked scan disagreed at chunk_size={chunk_size}: {:?} vs {:?}",
                    single.build_facts, chunked.build_facts
                ));
            }
            let facts: BTreeMap<_, _> = chunked
                .build_facts
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            if facts.get("const.product.name") != Some(&"OpenHarmony 3.2") {
                return Err(format!("quoted value with spaces truncated: {facts:?}"));
            }
            if facts.get("const.ohos.fullname") != Some(&fullname.as_str()) {
                return Err(format!("long value near 256B lost: {facts:?}"));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_cas_streaming_quota_holder_sanitization_and_staging_cleanup() {
    // CAS-01: Streaming quota enforcement stops imports whose true size exceeds quota
    // even when `expected_size` claims 1 byte; invalid holders rejected; staging cleans up failures.
    check_prop(
        "cas_01_streaming_quota_and_holder_hygiene",
        0xCA50_0001,
        24,
        |rng| {
            let max_total = 256u64 + (rng.next_u64() % 1024);
            let over = (max_total as usize) + 64 + rng.range(512);
            (max_total, over)
        },
        |&(m, _o)| vec![(m, (m as usize) + 1)],
        |&(max_total, over)| {
            let dir = TempDir::new("cas");
            let quota = CasQuota {
                max_total_bytes: max_total,
                min_free_bytes: 1024,
                max_artifact_bytes: max_total * 4,
            };
            let store = ContentAddressedStore::open_with_probe(
                &dir.0,
                quota,
                Box::new(FixedProbe(10_000_000)),
            )
            .unwrap();
            let payload = vec![0x42u8; over];
            // Claim expected_size = 1 to try bypassing preflight!
            match store.import(payload.as_slice(), 1, None) {
                Err(CasError::QuotaExceeded(_)) => {}
                other => {
                    return Err(format!(
                        "streaming quota bypass succeeded with expected_size=1: {other:?}"
                    ));
                }
            }
            // Reject `.` and `..` lease holders.
            let ok_obj = store.import(b"small".as_slice(), 5, None).unwrap();
            for bad in ["", ".", "..", "../evil", "a/b"] {
                if !matches!(
                    store.acquire_lease(&ok_obj.digest, bad),
                    Err(CasError::InvalidHolder(_))
                ) {
                    return Err(format!("bad lease holder {bad:?} was accepted"));
                }
            }
            // Staging cleans up tampered/mismatched files on disk.
            let stage_dir = dir.0.join("stage");
            std::fs::create_dir_all(&stage_dir).unwrap();
            let tar = TarArchiveBuilder::new()
                .add_file("m.bin", b"actual-bytes")
                .finish();
            let gz = gzip_stored(&tar);
            let mut expected = BTreeMap::new();
            expected.insert("m.bin".to_string(), (12u64, sha256(b"different-bytes")));
            if stage_members_expected(gz.as_slice(), &expected, &stage_dir).is_ok() {
                return Err("staging accepted mismatched member digest".into());
            }
            if stage_dir.join("m.bin").exists() {
                return Err("staging left tampered file behind after digest mismatch".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_pac_research_only_and_preboot_pin_enforcement() {
    // PAC parser NEVER promotes above ResearchOnly and never emits a partition table for any bytes.
    check_prop(
        "pac_always_research_only_no_panics",
        0xBAC0_0001,
        64,
        |rng| rng.bytes(1024),
        |b| {
            if b.len() > 8 {
                vec![b[..b.len() / 2].to_vec()]
            } else {
                Vec::new()
            }
        },
        |raw| {
            if raw.is_empty() {
                return Ok(());
            }
            let (manifest, _report) =
                pac::inspect(raw.as_slice()).map_err(|e| format!("pac error: {e}"))?;
            if manifest.confidence != ParserConfidence::ResearchOnly {
                return Err(format!("PAC left ResearchOnly: {:?}", manifest.confidence));
            }
            if manifest.partition_table.is_some() {
                return Err("PAC emitted a partition table without specification".into());
            }
            if manifest.execution_relevant_unknowns.is_empty() {
                return Err("PAC cleared mandatory UNI-U* unknowns".into());
            }
            Ok(())
        },
    );

    // PR #29: preboot::derive and preboot::inspect reject unpinned bases and malformed nonces.
    check_prop(
        "preboot_rejects_unpinned_and_bad_nonces",
        0xB4EB_0029,
        32,
        |rng| (rng.bytes(128), rng.range(4)),
        |_| Vec::new(),
        |(buf, kind)| {
            let bad_nonce = match kind {
                0 => "0123456789abcdef0123456789abcde;id",
                1 => "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
                2 => "short",
                _ => "0123456789abcdef0123456789abcdef",
            };
            if preboot::derive(buf, buf, bad_nonce).is_ok() {
                return Err("preboot::derive accepted unpinned/invalid inputs".into());
            }
            if preboot::inspect(buf).is_ok() {
                return Err("preboot::inspect accepted unpinned image".into());
            }
            Ok(())
        },
    );
}
