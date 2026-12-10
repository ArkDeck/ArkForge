//! DAYU200 `rockchip-images-targz` parser.
//!
//! architecture.md 10.4. Streams gzip/tar, hashes every member, decodes the
//! `parameter.txt` partition table, extracts build facts from inside a hashed
//! image rather than from a filename, and classifies members by the container
//! format's own rules.
//!
//! What this module must *not* do, and does not: decide which partitions may be
//! written. The nine-partition allowlist is a DeviceProfile fact
//! (architecture.md 10.4), so a Profile change cannot be defeated by a parser
//! that already made up its mind.

use crate::inflate::GzipReader;
use crate::manifest::{
    ArchiveMemberFact, ArtifactManifest, GrammarBranch, MemberRole, ParserConfidence,
    PartitionAttribute, PartitionEntryFact, PartitionTableFact,
};
use crate::tar::{ArchiveError, TarReader};
use arkforge_core::digest::{Sha256, Sha256Digest};
use arkforge_core::identity::{ArtifactFormat, Version};
use arkforge_core::ids::OpaqueId;
use arkforge_core::plan::ExecutionUnknown;
use core::fmt;
use std::collections::BTreeMap;
use std::io::Read;

/// The format identifier this parser claims.
pub const FORMAT_ID: &str = "rockchip-images-targz";
pub const FORMAT_VERSION: Version = Version::new(1, 0, 0);

/// The member that declares the on-device layout. A format-level name, not a
/// device-level one.
pub const PARTITION_TABLE_MEMBER: &str = "parameter.txt";
/// The maskrom-stage loader. Also a format-level name.
pub const LOADER_MEMBER: &str = "MiniLoaderAll.bin";

/// Runtime keys worth extracting from inside an image, and later compared
/// against what the booted device answers (architecture.md 16.4 postflight).
pub const BUILD_FACT_KEYS: [&str; 3] = [
    "const.ohos.fullname",
    "const.product.model",
    "const.product.name",
];

/// Longest plausible value; a properties line longer than this is not a fact
/// this parser will claim.
const MAX_VALUE_LEN: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParameterError {
    MissingCmdline,
    MissingMtdparts,
    MissingDevice,
    EmptyPartitionList,
    MalformedPartition(String),
    UnknownAttribute {
        partition: String,
        attribute: String,
    },
    BadHex {
        partition: String,
        field: String,
        value: String,
    },
    NotUtf8,
    TooLarge(u64),
}

impl fmt::Display for ParameterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParameterError::MissingCmdline => f.write_str("parameter file has no CMDLINE line"),
            ParameterError::MissingMtdparts => {
                f.write_str("CMDLINE carries no mtdparts= assignment")
            }
            ParameterError::MissingDevice => f.write_str("mtdparts has no device prefix"),
            ParameterError::EmptyPartitionList => f.write_str("mtdparts declares no partitions"),
            ParameterError::MalformedPartition(text) => {
                write!(f, "malformed partition descriptor {text:?}")
            }
            ParameterError::UnknownAttribute {
                partition,
                attribute,
            } => write!(
                f,
                "partition {partition:?} carries unknown attribute {attribute:?}"
            ),
            ParameterError::BadHex {
                partition,
                field,
                value,
            } => write!(f, "partition {partition:?} has non-hex {field} {value:?}"),
            ParameterError::NotUtf8 => f.write_str("parameter file is not UTF-8"),
            ParameterError::TooLarge(size) => {
                write!(f, "parameter file of {size} bytes is implausibly large")
            }
        }
    }
}

impl std::error::Error for ParameterError {}

/// Decodes the `mtdparts` partition table.
///
/// Grammar (ArkDeck `partition-mapping.json`, schema
/// `arkdeck-dayu200-partition-mapping-1.0.0`):
///
/// ```text
/// CMDLINE:mtdparts=<device>:<partition>[,<partition>...]
/// partition := (<hex-size>|-)@<hex-offset>(<name>[:<attribute>])
/// attribute := bootable | grow
/// ```
///
/// Numeric values are kept in the unit the source encodes — sectors — and are
/// never converted here. A parser that silently rebased units would make two
/// honest readers of the same file disagree about an address.
pub fn parse_parameter(
    text: &str,
    logical_block_size: u32,
) -> Result<PartitionTableFact, ParameterError> {
    let cmdline = text
        .lines()
        .map(|line| line.trim())
        .find(|line| line.starts_with("CMDLINE:"))
        .ok_or(ParameterError::MissingCmdline)?;
    let body = &cmdline["CMDLINE:".len()..];

    let mtdparts = body
        .split_whitespace()
        .find_map(|token| token.strip_prefix("mtdparts="))
        .ok_or(ParameterError::MissingMtdparts)?;

    let (device, list) = mtdparts
        .split_once(':')
        .ok_or(ParameterError::MissingDevice)?;
    if device.is_empty() {
        return Err(ParameterError::MissingDevice);
    }
    if list.is_empty() {
        return Err(ParameterError::EmptyPartitionList);
    }

    let mut entries = Vec::new();
    for (index, descriptor) in list.split(',').enumerate() {
        let descriptor = descriptor.trim();
        if descriptor.is_empty() {
            return Err(ParameterError::EmptyPartitionList);
        }
        entries.push(parse_partition(index as u32, descriptor)?);
    }
    Ok(PartitionTableFact {
        device: device.to_string(),
        logical_block_size,
        entries,
    })
}

fn parse_partition(index: u32, descriptor: &str) -> Result<PartitionEntryFact, ParameterError> {
    let malformed = || ParameterError::MalformedPartition(descriptor.to_string());

    let at = descriptor.find('@').ok_or_else(malformed)?;
    let size_text = &descriptor[..at];
    let rest = &descriptor[at + 1..];

    let open = rest.find('(').ok_or_else(malformed)?;
    if !rest.ends_with(')') {
        return Err(malformed());
    }
    let offset_text = &rest[..open];
    let inside = &rest[open + 1..rest.len() - 1];
    if inside.is_empty() {
        return Err(malformed());
    }

    let (name, attribute_text) = match inside.split_once(':') {
        Some((name, attribute)) => (name, Some(attribute)),
        None => (inside, None),
    };
    if name.is_empty() {
        return Err(malformed());
    }

    let attribute = match attribute_text {
        None => None,
        Some(text) => Some(PartitionAttribute::parse(text).ok_or_else(|| {
            ParameterError::UnknownAttribute {
                partition: name.to_string(),
                attribute: text.to_string(),
            }
        })?),
    };

    let size_sectors = if size_text == "-" {
        None
    } else {
        Some(parse_hex(size_text).ok_or_else(|| ParameterError::BadHex {
            partition: name.to_string(),
            field: "size".into(),
            value: size_text.to_string(),
        })?)
    };
    let offset_sectors = parse_hex(offset_text).ok_or_else(|| ParameterError::BadHex {
        partition: name.to_string(),
        field: "offset".into(),
        value: offset_text.to_string(),
    })?;

    let grammar_branch = match (size_sectors, attribute) {
        (None, Some(PartitionAttribute::Grow)) => GrammarBranch::RemainderGrow,
        (Some(_), Some(PartitionAttribute::Bootable)) => GrammarBranch::FixedBootable,
        (Some(_), None) => GrammarBranch::Fixed,
        // A remainder without `grow`, or a fixed size with `grow`, is a
        // combination the pinned grammar does not produce.
        _ => return Err(malformed()),
    };

    Ok(PartitionEntryFact {
        index,
        name: name.to_string(),
        offset_sectors,
        size_sectors,
        attribute,
        grammar_branch,
    })
}

fn parse_hex(text: &str) -> Option<u64> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dayu200ParseError {
    Archive(ArchiveError),
    Parameter(ParameterError),
    Manifest(crate::manifest::ManifestError),
    /// Two members disagree about the same build fact. Not resolved by
    /// preference — a contradiction is an unknown.
    ContradictoryBuildFact {
        key: String,
        first: String,
        second: String,
    },
}

impl fmt::Display for Dayu200ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Dayu200ParseError::Archive(error) => write!(f, "{error}"),
            Dayu200ParseError::Parameter(error) => write!(f, "parameter.txt: {error}"),
            Dayu200ParseError::Manifest(error) => write!(f, "{error}"),
            Dayu200ParseError::ContradictoryBuildFact { key, first, second } => write!(
                f,
                "build fact {key} appears as both {first:?} and {second:?}"
            ),
        }
    }
}

impl std::error::Error for Dayu200ParseError {}

impl From<ArchiveError> for Dayu200ParseError {
    fn from(error: ArchiveError) -> Self {
        Dayu200ParseError::Archive(error)
    }
}

/// Classifies a member by the container format's rules.
fn classify(path: &str) -> MemberRole {
    match path {
        PARTITION_TABLE_MEMBER => MemberRole::PartitionTable,
        LOADER_MEMBER => MemberRole::Loader,
        _ if path.ends_with(".img") => MemberRole::ImageCandidate,
        _ if path.ends_with(".cfg") || path.ends_with(".xml") || path.ends_with(".log") => {
            MemberRole::Metadata
        }
        _ => MemberRole::Unclassified,
    }
}

/// Streams a `.tar.gz` and produces its manifest.
///
/// `source` is read exactly once. Nothing is written to disk, and no member is
/// held in memory beyond `parameter.txt`.
pub fn inspect<R: Read>(source: R) -> Result<ArtifactManifest, Dayu200ParseError> {
    let mut counting = CountingHasher::new(source);
    let manifest = {
        let gzip = GzipReader::new(&mut counting)
            .map_err(|error| ArchiveError::ArchiveInvalid(error.to_string()))?;
        inspect_decompressed(gzip)?
    };
    let (size_bytes, content_digest) = counting.finish();
    Ok(ArtifactManifest {
        content_digest,
        size_bytes,
        ..manifest
    })
}

fn inspect_decompressed<R: Read>(source: R) -> Result<ArtifactManifest, Dayu200ParseError> {
    let mut reader = TarReader::new(source);
    let mut members = Vec::new();
    let mut unclassified = Vec::new();
    let mut parameter_text: Option<String> = None;
    let mut build_facts: BTreeMap<String, (String, String)> = BTreeMap::new();

    while let Some(header) = reader.next_member()? {
        let role = classify(&header.path);
        if role == MemberRole::Unclassified {
            unclassified.push(header.path.clone());
        }

        let mut parameter_buffer: Option<Vec<u8>> = None;
        if role == MemberRole::PartitionTable {
            if header.size > 1 << 20 {
                return Err(Dayu200ParseError::Parameter(ParameterError::TooLarge(
                    header.size,
                )));
            }
            parameter_buffer = Some(Vec::with_capacity(header.size as usize));
        }

        let mut scanner = if role == MemberRole::ImageCandidate {
            Some(BuildFactScanner::new())
        } else {
            None
        };

        let observation = reader.read_member_body(&header, |chunk| {
            if let Some(buffer) = parameter_buffer.as_mut() {
                buffer.extend_from_slice(chunk);
            }
            if let Some(scanner) = scanner.as_mut() {
                scanner.push(chunk);
            }
        })?;

        if let Some(buffer) = parameter_buffer {
            let text = String::from_utf8(buffer)
                .map_err(|_| ParameterError::NotUtf8)
                .map_err(Dayu200ParseError::Parameter)?;
            parameter_text = Some(text);
        }
        if let Some(scanner) = scanner {
            for (key, value) in scanner.finish() {
                match build_facts.get(&key) {
                    Some((existing, source)) if existing != &value => {
                        return Err(Dayu200ParseError::ContradictoryBuildFact {
                            key,
                            first: format!("{existing} (from {source})"),
                            second: format!("{value} (from {})", header.path),
                        });
                    }
                    Some(_) => {}
                    None => {
                        build_facts.insert(key, (value, header.path.clone()));
                    }
                }
            }
        }

        members.push(ArchiveMemberFact {
            path: observation.path,
            size_bytes: observation.size,
            sha256: observation.sha256,
            role,
        });
    }

    let mut unknowns = Vec::new();
    let partition_table = match parameter_text {
        Some(text) => {
            let table = parse_parameter(&text, 512).map_err(Dayu200ParseError::Parameter)?;
            table.validate().map_err(Dayu200ParseError::Manifest)?;
            Some(table)
        }
        None => {
            unknowns.push(ExecutionUnknown {
                id: OpaqueId::new("RK-A01").expect("literal identifier"),
                summary: format!(
                    "archive carries no {PARTITION_TABLE_MEMBER}; the on-device layout is undeclared"
                ),
            });
            None
        }
    };

    if !unclassified.is_empty() {
        // An unclassified member is execution-relevant on purpose: something is
        // in the bundle that this parser cannot account for, and a plan built
        // over it would be a plan over partly-understood bytes
        // (architecture.md 5.5, AF-V1 "unknown member fail closed").
        unknowns.push(ExecutionUnknown {
            id: OpaqueId::new("RK-A02").expect("literal identifier"),
            summary: format!("unclassified archive members: {}", unclassified.join(", ")),
        });
    }
    if build_facts.is_empty() {
        unknowns.push(ExecutionUnknown {
            id: OpaqueId::new("RK-A03").expect("literal identifier"),
            summary: "no build facts were found inside any hashed image member".into(),
        });
    }

    let confidence = if unknowns.is_empty() {
        ParserConfidence::ProductionManifest
    } else {
        ParserConfidence::ResearchOnly
    };

    let manifest = ArtifactManifest {
        format: ArtifactFormat {
            id: OpaqueId::new(FORMAT_ID).expect("literal identifier"),
            version: FORMAT_VERSION,
        },
        // Filled in by `inspect` once the whole stream has been hashed.
        content_digest: arkforge_core::digest::sha256(b""),
        size_bytes: 0,
        members,
        partition_table,
        build_facts: build_facts
            .into_iter()
            .filter_map(|(key, (value, _))| OpaqueId::new(key).ok().map(|id| (id, value)))
            .collect(),
        unclassified_members: unclassified,
        execution_relevant_unknowns: unknowns,
        confidence,
    };
    manifest.validate().map_err(Dayu200ParseError::Manifest)?;
    Ok(manifest)
}

/// Wraps a reader to hash and count everything it yields.
#[derive(Debug)]
struct CountingHasher<R: Read> {
    inner: R,
    hasher: Sha256,
    count: u64,
}

impl<R: Read> CountingHasher<R> {
    fn new(inner: R) -> Self {
        CountingHasher {
            inner,
            hasher: Sha256::new(),
            count: 0,
        }
    }

    fn finish(self) -> (u64, Sha256Digest) {
        (self.count, self.hasher.finalize())
    }
}

impl<R: Read> Read for CountingHasher<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(out)?;
        self.hasher.update(&out[..count]);
        self.count += count as u64;
        Ok(count)
    }
}

/// Finds `key=value` build facts inside a streamed member.
///
/// Handles chunk boundaries by retaining a tail as long as the longest key plus
/// its value bound, so a fact split across two reads is still found.
///
/// The whole member is scanned, with no byte bound. An earlier revision capped
/// the scan at 64 MiB on the reasoning that "the facts live near the head of a
/// system image". Measurement disproved that: in the real DAYU200 daily build
/// the properties blob sits at byte 320,762,067 of a 2 GiB `system.img`
/// (evidence AD-016), so the cap silently produced "no build facts" on every
/// genuine archive while passing on every fixture small enough to fit under it.
/// Longest plausible `key="value"\n` prefix across chunk boundaries:
/// `max_key_len(19) + '='(1) + '"'(1) + MAX_VALUE_LEN(256) + '"'(1) = 278`.
const SCANNER_TAIL_KEEP: usize = 280;

const BUILD_FACT_NEEDLES: [&[u8]; 3] = [
    b"const.ohos.fullname=",
    b"const.product.model=",
    b"const.product.name=",
];

const CONST_PREFIX: &[u8; 6] = b"const.";

const CONST_BMH_SHIFT: [usize; 256] = {
    let mut table = [6usize; 256];
    table[b'c' as usize] = 5;
    table[b'o' as usize] = 4;
    table[b'n' as usize] = 3;
    table[b's' as usize] = 2;
    table[b't' as usize] = 1;
    table
};

#[derive(Debug)]
struct BuildFactScanner {
    tail: [u8; SCANNER_TAIL_KEEP],
    tail_len: usize,
    found: BTreeMap<String, String>,
}

impl BuildFactScanner {
    fn new() -> Self {
        BuildFactScanner {
            tail: [0u8; SCANNER_TAIL_KEEP],
            tail_len: 0,
            found: BTreeMap::new(),
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if self.found.len() == BUILD_FACT_KEYS.len() || chunk.is_empty() {
            return;
        }
        if self.tail_len > 0 {
            let take = chunk.len().min(SCANNER_TAIL_KEEP);
            let mut bridge = [0u8; SCANNER_TAIL_KEEP * 2];
            bridge[..self.tail_len].copy_from_slice(&self.tail[..self.tail_len]);
            bridge[self.tail_len..self.tail_len + take].copy_from_slice(&chunk[..take]);
            let bridge_len = self.tail_len + take;
            self.scan(&bridge[..bridge_len], false);
            if self.found.len() == BUILD_FACT_KEYS.len() {
                self.tail_len = 0;
                return;
            }
            if chunk.len() < SCANNER_TAIL_KEEP {
                let keep = bridge_len.min(SCANNER_TAIL_KEEP);
                self.tail[..keep].copy_from_slice(&bridge[bridge_len - keep..bridge_len]);
                self.tail_len = keep;
                return;
            }
        }

        self.scan(chunk, false);
        if self.found.len() == BUILD_FACT_KEYS.len() {
            self.tail_len = 0;
            return;
        }
        let keep = chunk.len().min(SCANNER_TAIL_KEEP);
        self.tail[..keep].copy_from_slice(&chunk[chunk.len() - keep..]);
        self.tail_len = keep;
    }

    /// `at_end_of_member` distinguishes "the value runs to the end of this
    /// chunk" from "the value runs to the end of the member". Mid-stream, an
    /// unterminated value is a value split across reads, and recording its
    /// prefix would pin a truncated build string into the manifest.
    fn scan(&mut self, window: &[u8], at_end_of_member: bool) {
        if window.len() < CONST_PREFIX.len() {
            return;
        }
        let limit = window.len() - CONST_PREFIX.len();
        let mut i = 0usize;
        while i <= limit {
            let last = window[i + 5];
            if last != b'.' {
                i += CONST_BMH_SHIFT[last as usize];
                continue;
            }
            if &window[i..i + 5] == b"const" {
                let rest = &window[i..];
                for (key, needle) in BUILD_FACT_KEYS.iter().zip(BUILD_FACT_NEEDLES.iter()) {
                    if rest.starts_with(needle) {
                        let start = i + needle.len();
                        if !self.found.contains_key(*key)
                            && let Some(value) = value_after(window, start, at_end_of_member)
                            && !value.is_empty()
                            && value.len() <= MAX_VALUE_LEN
                            && let Ok(text) = std::str::from_utf8(value)
                        {
                            let text = text.trim();
                            if !text.is_empty() && text.chars().all(|c| !c.is_control()) {
                                self.found.insert((*key).to_string(), text.to_string());
                                if self.found.len() == BUILD_FACT_KEYS.len() {
                                    return;
                                }
                            }
                        }
                        break;
                    }
                }
                i += CONST_PREFIX.len();
            } else {
                i += 6;
            }
        }
    }

    fn finish(mut self) -> BTreeMap<String, String> {
        if self.found.len() < BUILD_FACT_KEYS.len() && self.tail_len > 0 {
            let tail = self.tail;
            let len = self.tail_len;
            self.scan(&tail[..len], true);
        }
        self.found
    }
}

/// The value that follows `key=` at `start`.
///
/// Two shapes occur in a real property blob, and both were measured in the
/// pinned DAYU200 archive (AD-016):
///
/// ```text
/// const.product.model=ohos\n
/// const.product.name="OpenHarmony 3.2"\n
/// ```
///
/// A bare run ends at whitespace, NUL or newline. A double-quoted run ends at
/// the closing quote and may contain spaces; terminating it on the first space
/// would pin `"OpenHarmony` into the manifest as a build fact, and a wrong fact
/// is worse than no fact when a postflight comparison is built on it.
///
/// `None` means "not decidable from these bytes". Mid-stream that is a value
/// split across two reads; the caller retains a tail and the next window
/// decides it. At the end of a member it means the bytes never terminated, and
/// nothing is claimed.
fn value_after(window: &[u8], start: usize, at_end_of_member: bool) -> Option<&[u8]> {
    let rest = window.get(start..)?;
    // +2 leaves room for both quotes around a maximum-length value.
    let bounded = &rest[..rest.len().min(MAX_VALUE_LEN + 2)];
    if bounded.first() == Some(&b'"') {
        let close = bounded[1..].iter().position(|byte| *byte == b'"')?;
        return Some(&bounded[1..1 + close]);
    }
    match bounded
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r' | 0 | b' ' | b'\t'))
    {
        Some(index) => Some(&bounded[..index]),
        None if at_end_of_member => Some(bounded),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact CMDLINE from the pinned DAYU200 archive, reconstructed from
    /// ArkDeck `partition-mapping.json` (`arkdeck-dayu200-partition-mapping-1.0.0`).
    const PINNED_CMDLINE: &str = concat!(
        "CMDLINE:mtdparts=rk29xxnand:",
        "0x00002000@0x00002000(uboot),",
        "0x00002000@0x00004000(misc),",
        "0x00001000@0x00006000(bootctrl),",
        "0x00003000@0x00007000(resource),",
        "0x00030000@0x0000A000(boot_linux:bootable),",
        "0x00002000@0x0003A000(ramdisk),",
        "0x00400000@0x0003C000(system),",
        "0x00200000@0x0043C000(vendor),",
        "0x00019000@0x0063C000(sys-prod),",
        "0x00019000@0x00655000(chip-prod),",
        "0x00010000@0x0066E000(updater),",
        "0x00008000@0x0067E000(eng_system),",
        "0x00008000@0x00686000(eng_chipset),",
        "0x00020000@0x0069E000(chip_ckm),",
        "-@0x01308000(userdata:grow)"
    );

    #[test]
    fn decodes_the_pinned_dayu200_partition_table() {
        let table = parse_parameter(PINNED_CMDLINE, 512).unwrap();
        table.validate().unwrap();
        assert_eq!(table.device, "rk29xxnand");
        assert_eq!(table.entries.len(), 15);

        // Spot-check every value ArkDeck's pinned decode records.
        let expected: [(&str, u64, Option<u64>, GrammarBranch); 15] = [
            ("uboot", 8192, Some(8192), GrammarBranch::Fixed),
            ("misc", 16384, Some(8192), GrammarBranch::Fixed),
            ("bootctrl", 24576, Some(4096), GrammarBranch::Fixed),
            ("resource", 28672, Some(12288), GrammarBranch::Fixed),
            (
                "boot_linux",
                40960,
                Some(196_608),
                GrammarBranch::FixedBootable,
            ),
            ("ramdisk", 237_568, Some(8192), GrammarBranch::Fixed),
            ("system", 245_760, Some(4_194_304), GrammarBranch::Fixed),
            ("vendor", 4_440_064, Some(2_097_152), GrammarBranch::Fixed),
            ("sys-prod", 6_537_216, Some(102_400), GrammarBranch::Fixed),
            ("chip-prod", 6_639_616, Some(102_400), GrammarBranch::Fixed),
            ("updater", 6_742_016, Some(65536), GrammarBranch::Fixed),
            ("eng_system", 6_807_552, Some(32768), GrammarBranch::Fixed),
            ("eng_chipset", 6_840_320, Some(32768), GrammarBranch::Fixed),
            ("chip_ckm", 6_938_624, Some(131_072), GrammarBranch::Fixed),
            ("userdata", 19_955_712, None, GrammarBranch::RemainderGrow),
        ];
        for (index, (name, offset, size, branch)) in expected.into_iter().enumerate() {
            let entry = &table.entries[index];
            assert_eq!(entry.name, name, "entry {index}");
            assert_eq!(entry.offset_sectors, offset, "{name} offset");
            assert_eq!(entry.size_sectors, size, "{name} size");
            assert_eq!(entry.grammar_branch, branch, "{name} branch");
        }
        assert_eq!(
            table.entry("boot_linux").unwrap().attribute,
            Some(PartitionAttribute::Bootable)
        );
        assert_eq!(
            table.entry("userdata").unwrap().attribute,
            Some(PartitionAttribute::Grow)
        );
    }

    #[test]
    fn a_real_parameter_file_with_surrounding_lines_still_decodes() {
        let text = format!(
            "FIRMWARE_VER:1.0.0\nMACHINE_MODEL:RK3568\nMACHINE_ID:007\n{PINNED_CMDLINE} androidboot.selinux=permissive\n"
        );
        let table = parse_parameter(&text, 512).unwrap();
        assert_eq!(table.entries.len(), 15);
    }

    #[test]
    fn an_unknown_partition_attribute_fails_closed() {
        let text = "CMDLINE:mtdparts=rk29xxnand:0x00002000@0x00002000(uboot:secure)";
        assert!(matches!(
            parse_parameter(text, 512),
            Err(ParameterError::UnknownAttribute { .. })
        ));
    }

    #[test]
    fn malformed_descriptors_are_rejected() {
        let cases = [
            "CMDLINE:mtdparts=rk29xxnand:0x2000(uboot)",
            "CMDLINE:mtdparts=rk29xxnand:0x2000@0x1000uboot",
            "CMDLINE:mtdparts=rk29xxnand:0x2000@0x1000()",
            "CMDLINE:mtdparts=rk29xxnand:-@0x1000(userdata)",
            "CMDLINE:mtdparts=rk29xxnand:0x2000@0x1000(userdata:grow)",
            "CMDLINE:mtdparts=rk29xxnand:2000@0x1000(uboot)",
            "CMDLINE:mtdparts=rk29xxnand:0x2000@1000(uboot)",
            "CMDLINE:mtdparts=rk29xxnand:0xzz@0x1000(uboot)",
            "CMDLINE:mtdparts=rk29xxnand:",
            "CMDLINE:mtdparts=:0x2000@0x1000(uboot)",
            "CMDLINE:noparts=1",
            "MACHINE_MODEL:RK3568",
        ];
        for case in cases {
            assert!(
                parse_parameter(case, 512).is_err(),
                "{case:?} should have been rejected"
            );
        }
    }

    #[test]
    fn overlapping_partitions_in_a_parameter_file_are_caught_by_validation() {
        let text =
            "CMDLINE:mtdparts=rk29xxnand:0x00004000@0x00002000(uboot),0x00002000@0x00004000(misc)";
        let table = parse_parameter(text, 512).unwrap();
        assert!(table.validate().is_err());
    }

    #[test]
    fn build_fact_scanner_finds_a_fact_split_across_chunks() {
        let mut scanner = BuildFactScanner::new();
        let blob = b"junkconst.ohos.fullname=OpenHarmony-7.0.0.36\nmore junk";
        // Split in the middle of the value.
        scanner.push(&blob[..30]);
        scanner.push(&blob[30..]);
        let found = scanner.finish();
        assert_eq!(
            found.get("const.ohos.fullname").map(String::as_str),
            Some("OpenHarmony-7.0.0.36")
        );
    }

    #[test]
    fn build_fact_scanner_ignores_a_key_with_no_value() {
        let mut scanner = BuildFactScanner::new();
        scanner.push(b"const.product.model=\n");
        assert!(scanner.finish().is_empty());
    }

    /// Byte-for-byte the property run measured in the pinned archive's
    /// `system.img` (AD-016), including the quoted value with a space in it.
    #[test]
    fn build_fact_scanner_reads_the_measured_property_run() {
        let mut scanner = BuildFactScanner::new();
        scanner.push(
            b"const.build.characteristics=default\n\
              const.product.model=ohos\n\
              const.product.name=\"OpenHarmony 3.2\"\n\
              const.sandbox=enable\n",
        );
        scanner.push(b"const.ohos.fullname=OpenHarmony-7.0.0.36\n\0\0\0\0");
        let found = scanner.finish();
        assert_eq!(
            found.get("const.product.model").map(String::as_str),
            Some("ohos")
        );
        // Not `"OpenHarmony` — the quoted shape is one value, spaces and all.
        assert_eq!(
            found.get("const.product.name").map(String::as_str),
            Some("OpenHarmony 3.2")
        );
        assert_eq!(
            found.get("const.ohos.fullname").map(String::as_str),
            Some("OpenHarmony-7.0.0.36")
        );
    }

    /// AD-016 regression. The facts in the real image sit past byte 320 million
    /// of a 2 GiB member; a scanner that stops early reports "no build facts"
    /// on every genuine archive and passes on every small fixture.
    #[test]
    fn build_fact_scanner_reaches_a_fact_far_past_any_head_of_file_window() {
        let mut scanner = BuildFactScanner::new();
        let filler = vec![0u8; 1024 * 1024];
        for _ in 0..72 {
            scanner.push(&filler);
        }
        scanner.push(b"const.ohos.fullname=OpenHarmony-7.0.0.36\n");
        assert_eq!(
            scanner
                .finish()
                .get("const.ohos.fullname")
                .map(String::as_str),
            Some("OpenHarmony-7.0.0.36")
        );
    }

    #[test]
    fn build_fact_scanner_claims_nothing_from_an_unterminated_quoted_value() {
        let mut scanner = BuildFactScanner::new();
        let mut blob = b"const.product.name=\"OpenHarmony".to_vec();
        blob.extend(std::iter::repeat_n(b'x', 4096));
        scanner.push(&blob);
        assert!(scanner.finish().is_empty());
    }
}
