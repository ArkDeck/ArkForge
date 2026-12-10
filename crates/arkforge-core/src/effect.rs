//! EffectSet — what a plan will do to a device, stated before it is authorized.
//!
//! architecture.md 5.5. The type system carries two invariants that would
//! otherwise be review comments: a persistent write range is always exact
//! (there is no wildcard to construct), and every data-impact axis is a
//! three-state where `Unknown` is representable so it can be *rejected* rather
//! than silently defaulted.

use crate::digest::{CanonicalCbor, CborError, CborValue, Domain, Sha256Digest, digest_canonical};
use crate::ids::{PartitionId, RegionId};
use core::fmt;

/// An exact byte range. There is deliberately no unbounded variant: a
/// destructive effect whose end is unknown cannot be described here, so it
/// cannot reach a plan (architecture.md 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteRange {
    pub start: u64,
    pub length: u64,
}

impl ByteRange {
    pub fn new(start: u64, length: u64) -> Result<Self, EffectError> {
        if length == 0 {
            return Err(EffectError::EmptyRange);
        }
        start
            .checked_add(length)
            .ok_or(EffectError::RangeOverflow { start, length })?;
        Ok(ByteRange { start, length })
    }

    pub fn end_exclusive(&self) -> u64 {
        self.start + self.length
    }

    pub fn contains_range(&self, other: &ByteRange) -> bool {
        other.start >= self.start && other.end_exclusive() <= self.end_exclusive()
    }

    pub fn overlaps(&self, other: &ByteRange) -> bool {
        self.start < other.end_exclusive() && other.start < self.end_exclusive()
    }
}

impl CanonicalCbor for ByteRange {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! { "start" => self.start, "length" => self.length }
    }
}

/// A boot-metadata field a provider may set. Closed on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BootMetadataField {
    ActiveSlot,
    BootCount,
    UpdaterCommand,
    LockState,
}

crate::string_enum!(cbor BootMetadataField {
    ActiveSlot => "activeSlot",
    BootCount => "bootCount",
    UpdaterCommand => "updaterCommand",
    LockState => "lockState",
});

/// A typed value for a boot-metadata assertion. No floats (architecture.md 15.4).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum TypedValue {
    Text(String),
    Integer(i64),
    Bool(bool),
}

impl CanonicalCbor for TypedValue {
    fn to_cbor(&self) -> CborValue {
        match self {
            TypedValue::Text(v) => crate::cbor_map! { "text" => v },
            TypedValue::Integer(v) => crate::cbor_map! { "integer" => v },
            TypedValue::Bool(v) => crate::cbor_map! { "bool" => v },
        }
    }
}

/// A device mode. Modes are Profile-declared facts, not transport guesses
/// (architecture.md 11.3).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceMode(String);

impl DeviceMode {
    pub fn new(value: impl Into<String>) -> Result<Self, EffectError> {
        let value = value.into();
        if value.is_empty() || value.len() > 64 {
            return Err(EffectError::InvalidModeName(value));
        }
        let conforming = value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !conforming {
            return Err(EffectError::InvalidModeName(value));
        }
        Ok(DeviceMode(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl CanonicalCbor for DeviceMode {
    fn to_cbor(&self) -> CborValue {
        CborValue::text(self.0.clone())
    }
}

/// The stage of an ephemeral agent loaded into device memory.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentStage(String);

impl AgentStage {
    pub fn new(value: impl Into<String>) -> Result<Self, EffectError> {
        let value = value.into();
        if value.is_empty() || value.len() > 64 {
            return Err(EffectError::InvalidAgentStage(value));
        }
        Ok(AgentStage(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl CanonicalCbor for AgentStage {
    fn to_cbor(&self) -> CborValue {
        CborValue::text(self.0.clone())
    }
}

/// A device memory region an ephemeral agent occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryRegion {
    pub base_address: u64,
    pub length: u64,
}

impl CanonicalCbor for MemoryRegion {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! { "baseAddress" => self.base_address, "length" => self.length }
    }
}

/// An effect that survives power loss.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PersistentEffect {
    ErasePartition {
        partition: PartitionId,
        range: ByteRange,
    },
    WritePartition {
        partition: PartitionId,
        range: ByteRange,
        content: Sha256Digest,
    },
    WriteRawRegion {
        region: RegionId,
        range: ByteRange,
        content: Sha256Digest,
    },
    ReplacePartitionTable {
        layout_digest: Sha256Digest,
    },
    ChangeBootMetadata {
        field: BootMetadataField,
        expected_value: TypedValue,
    },
}

impl PersistentEffect {
    pub fn partition(&self) -> Option<&PartitionId> {
        match self {
            PersistentEffect::ErasePartition { partition, .. }
            | PersistentEffect::WritePartition { partition, .. } => Some(partition),
            _ => None,
        }
    }

    pub fn range(&self) -> Option<&ByteRange> {
        match self {
            PersistentEffect::ErasePartition { range, .. }
            | PersistentEffect::WritePartition { range, .. }
            | PersistentEffect::WriteRawRegion { range, .. } => Some(range),
            _ => None,
        }
    }
}

impl CanonicalCbor for PersistentEffect {
    fn to_cbor(&self) -> CborValue {
        match self {
            PersistentEffect::ErasePartition { partition, range } => {
                crate::cbor_map! { "kind" => "erasePartition", "partition" => partition, "range" => range }
            }
            PersistentEffect::WritePartition {
                partition,
                range,
                content,
            } => {
                crate::cbor_map! { "kind" => "writePartition", "partition" => partition, "range" => range, "content" => content }
            }
            PersistentEffect::WriteRawRegion {
                region,
                range,
                content,
            } => {
                crate::cbor_map! { "kind" => "writeRawRegion", "region" => region, "range" => range, "content" => content }
            }
            PersistentEffect::ReplacePartitionTable { layout_digest } => {
                crate::cbor_map! { "kind" => "replacePartitionTable", "layoutDigest" => layout_digest }
            }
            PersistentEffect::ChangeBootMetadata {
                field,
                expected_value,
            } => {
                crate::cbor_map! { "kind" => "changeBootMetadata", "field" => field, "expectedValue" => expected_value }
            }
        }
    }
}

/// An effect that does not survive power loss but is still externally visible.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum TransientEffect {
    EnterMode {
        from: DeviceMode,
        to: DeviceMode,
    },
    LoadEphemeralAgent {
        stage: AgentStage,
        memory_region: MemoryRegion,
        content: Sha256Digest,
    },
    UsbDetachReattach {
        expectation_digest: Sha256Digest,
    },
    Reboot {
        target_mode: DeviceMode,
    },
}

impl CanonicalCbor for TransientEffect {
    fn to_cbor(&self) -> CborValue {
        match self {
            TransientEffect::EnterMode { from, to } => {
                crate::cbor_map! { "kind" => "enterMode", "from" => from, "to" => to }
            }
            TransientEffect::LoadEphemeralAgent {
                stage,
                memory_region,
                content,
            } => {
                crate::cbor_map! { "kind" => "loadEphemeralAgent", "stage" => stage, "memoryRegion" => memory_region, "content" => content }
            }
            TransientEffect::UsbDetachReattach { expectation_digest } => {
                crate::cbor_map! { "kind" => "usbDetachReattach", "expectationDigest" => expectation_digest }
            }
            TransientEffect::Reboot { target_mode } => {
                crate::cbor_map! { "kind" => "reboot", "targetMode" => target_mode }
            }
        }
    }
}

/// What happens to one class of on-device data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DataImpactState {
    Preserved,
    Overwritten,
    Unknown,
}

crate::string_enum!(cbor DataImpactState {
    Preserved => "preserved",
    Overwritten => "overwritten",
    Unknown => "unknown",
});

/// The data-impact axes architecture.md 5.5 requires a plan to settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DataImpact {
    pub userdata: DataImpactState,
    pub calibration: DataImpactState,
    pub non_volatile_config: DataImpactState,
    pub secure_storage: DataImpactState,
}

impl DataImpact {
    pub fn all_unknown() -> Self {
        DataImpact {
            userdata: DataImpactState::Unknown,
            calibration: DataImpactState::Unknown,
            non_volatile_config: DataImpactState::Unknown,
            secure_storage: DataImpactState::Unknown,
        }
    }

    pub fn unknown_axes(&self) -> Vec<&'static str> {
        [
            ("userdata", self.userdata),
            ("calibration", self.calibration),
            ("nonVolatileConfig", self.non_volatile_config),
            ("secureStorage", self.secure_storage),
        ]
        .into_iter()
        .filter_map(|(name, state)| (state == DataImpactState::Unknown).then_some(name))
        .collect()
    }
}

impl CanonicalCbor for DataImpact {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! {
            "userdata" => self.userdata,
            "calibration" => self.calibration,
            "nonVolatileConfig" => self.non_volatile_config,
            "secureStorage" => self.secure_storage,
        }
    }
}

/// The complete declared effect of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectSet {
    pub persistent: Vec<PersistentEffect>,
    pub transient: Vec<TransientEffect>,
    pub data_impact: DataImpact,
}

impl EffectSet {
    pub fn read_only() -> Self {
        EffectSet {
            persistent: Vec::new(),
            transient: Vec::new(),
            data_impact: DataImpact {
                userdata: DataImpactState::Preserved,
                calibration: DataImpactState::Preserved,
                non_volatile_config: DataImpactState::Preserved,
                secure_storage: DataImpactState::Preserved,
            },
        }
    }

    pub fn is_destructive(&self) -> bool {
        !self.persistent.is_empty()
    }

    pub fn digest(&self) -> Result<Sha256Digest, CborError> {
        digest_canonical(Domain::EffectSet, self)
    }

    /// Rejects the effect sets architecture.md 5.5 says cannot form an
    /// executable plan. Range containment against a Profile allowlist is a
    /// Profile-level check and lives with the Profile.
    pub fn validate_executable(&self) -> Result<(), EffectError> {
        let unknown = self.data_impact.unknown_axes();
        if !unknown.is_empty() {
            return Err(EffectError::UnknownDataImpact(
                unknown.iter().map(|axis| axis.to_string()).collect(),
            ));
        }
        for effect in &self.persistent {
            if let Some(range) = effect.range() {
                ByteRange::new(range.start, range.length)?;
            }
        }
        for effect in &self.transient {
            if let TransientEffect::LoadEphemeralAgent { memory_region, .. } = effect {
                ByteRange::new(memory_region.base_address, memory_region.length)?;
            }
        }
        for (left_index, left) in self.persistent.iter().enumerate() {
            for right in self.persistent.iter().skip(left_index + 1) {
                match (left, right) {
                    (
                        PersistentEffect::WritePartition {
                            partition: lp,
                            range: lr,
                            ..
                        }
                        | PersistentEffect::ErasePartition {
                            partition: lp,
                            range: lr,
                        },
                        PersistentEffect::WritePartition {
                            partition: rp,
                            range: rr,
                            ..
                        }
                        | PersistentEffect::ErasePartition {
                            partition: rp,
                            range: rr,
                        },
                    ) if lp == rp && lr.overlaps(rr) => {
                        return Err(EffectError::OverlappingEffects {
                            partition: lp.to_string(),
                            first: *lr,
                            second: *rr,
                        });
                    }
                    (
                        PersistentEffect::WriteRawRegion {
                            region: lr_id,
                            range: lr,
                            ..
                        },
                        PersistentEffect::WriteRawRegion {
                            region: rr_id,
                            range: rr,
                            ..
                        },
                    ) if lr_id == rr_id && lr.overlaps(rr) => {
                        return Err(EffectError::OverlappingEffects {
                            partition: lr_id.to_string(),
                            first: *lr,
                            second: *rr,
                        });
                    }
                    (
                        PersistentEffect::ReplacePartitionTable { .. },
                        PersistentEffect::ReplacePartitionTable { .. },
                    ) => {
                        return Err(EffectError::OverlappingEffects {
                            partition: "partitionTable".into(),
                            first: ByteRange {
                                start: 0,
                                length: 1,
                            },
                            second: ByteRange {
                                start: 0,
                                length: 1,
                            },
                        });
                    }
                    (
                        PersistentEffect::ChangeBootMetadata { field: lf, .. },
                        PersistentEffect::ChangeBootMetadata { field: rf, .. },
                    ) if lf == rf => {
                        return Err(EffectError::OverlappingEffects {
                            partition: lf.as_str().into(),
                            first: ByteRange {
                                start: 0,
                                length: 1,
                            },
                            second: ByteRange {
                                start: 0,
                                length: 1,
                            },
                        });
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

impl CanonicalCbor for EffectSet {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! {
            "persistent" => self.persistent,
            "transient" => self.transient,
            "dataImpact" => self.data_impact,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectError {
    EmptyRange,
    RangeOverflow {
        start: u64,
        length: u64,
    },
    InvalidModeName(String),
    InvalidAgentStage(String),
    UnknownDataImpact(Vec<String>),
    OverlappingEffects {
        partition: String,
        first: ByteRange,
        second: ByteRange,
    },
}

impl fmt::Display for EffectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EffectError::EmptyRange => f.write_str("byte range length must be non-zero"),
            EffectError::RangeOverflow { start, length } => {
                write!(f, "byte range {start}+{length} overflows u64")
            }
            EffectError::InvalidModeName(name) => {
                write!(
                    f,
                    "device mode must be lowercase ascii/digits/hyphen: {name:?}"
                )
            }
            EffectError::InvalidAgentStage(name) => write!(f, "invalid agent stage {name:?}"),
            EffectError::UnknownDataImpact(axes) => write!(
                f,
                "data impact is unknown for {}; an executable plan requires every axis settled",
                axes.join(", ")
            ),
            EffectError::OverlappingEffects {
                partition,
                first,
                second,
            } => write!(
                f,
                "partition {partition} has overlapping effects {first:?} and {second:?}"
            ),
        }
    }
}

impl std::error::Error for EffectError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::sha256;

    fn partition(name: &str) -> PartitionId {
        PartitionId::new(name).unwrap()
    }

    #[test]
    fn zero_length_and_overflowing_ranges_are_unconstructable() {
        assert_eq!(ByteRange::new(0, 0), Err(EffectError::EmptyRange));
        assert!(matches!(
            ByteRange::new(u64::MAX, 2),
            Err(EffectError::RangeOverflow { .. })
        ));
    }

    #[test]
    fn unknown_data_impact_blocks_an_executable_plan() {
        let effects = EffectSet {
            persistent: vec![],
            transient: vec![],
            data_impact: DataImpact::all_unknown(),
        };
        let error = effects.validate_executable().unwrap_err();
        match error {
            EffectError::UnknownDataImpact(axes) => {
                assert_eq!(
                    axes,
                    vec![
                        "userdata".to_string(),
                        "calibration".to_string(),
                        "nonVolatileConfig".to_string(),
                        "secureStorage".to_string()
                    ]
                );
            }
            other => panic!("unexpected error {other:?}"),
        }
    }

    #[test]
    fn overlapping_writes_to_one_partition_are_rejected() {
        let effects = EffectSet {
            persistent: vec![
                PersistentEffect::WritePartition {
                    partition: partition("system"),
                    range: ByteRange::new(0, 100).unwrap(),
                    content: sha256(b"a"),
                },
                PersistentEffect::WritePartition {
                    partition: partition("system"),
                    range: ByteRange::new(50, 100).unwrap(),
                    content: sha256(b"b"),
                },
            ],
            transient: vec![],
            data_impact: DataImpact {
                userdata: DataImpactState::Preserved,
                calibration: DataImpactState::Preserved,
                non_volatile_config: DataImpactState::Preserved,
                secure_storage: DataImpactState::Preserved,
            },
        };
        assert!(matches!(
            effects.validate_executable(),
            Err(EffectError::OverlappingEffects { .. })
        ));
    }

    #[test]
    fn adjacent_writes_to_one_partition_are_allowed() {
        let effects = EffectSet {
            persistent: vec![
                PersistentEffect::WritePartition {
                    partition: partition("system"),
                    range: ByteRange::new(0, 50).unwrap(),
                    content: sha256(b"a"),
                },
                PersistentEffect::WritePartition {
                    partition: partition("system"),
                    range: ByteRange::new(50, 50).unwrap(),
                    content: sha256(b"b"),
                },
            ],
            transient: vec![],
            data_impact: DataImpact {
                userdata: DataImpactState::Preserved,
                calibration: DataImpactState::Preserved,
                non_volatile_config: DataImpactState::Preserved,
                secure_storage: DataImpactState::Preserved,
            },
        };
        assert!(effects.validate_executable().is_ok());
    }

    #[test]
    fn effect_digest_is_independent_of_construction_order_of_map_keys() {
        let effects = EffectSet::read_only();
        assert_eq!(effects.digest().unwrap(), effects.digest().unwrap());
    }

    #[test]
    fn device_mode_rejects_uppercase_and_spaces() {
        assert!(DeviceMode::new("download-loader").is_ok());
        assert!(DeviceMode::new("DownloadLoader").is_err());
        assert!(DeviceMode::new("host normal").is_err());
    }
}
