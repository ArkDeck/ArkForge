//! Public step vocabulary.
//!
//! architecture.md 5.4. `FlashStepKind` belongs to Core and stays device- and
//! authority-neutral; compatibility with ArkDeck's WorkflowStep registry is the
//! adapter's published mapping table, never a Core dependency.

use crate::digest::{CanonicalCbor, CborError, CborValue, Domain, Sha256Digest, digest_canonical};
use crate::effect::{BootMetadataField, DeviceMode};
use crate::ids::{PartitionId, RegionId, StepId};
use core::fmt;

/// The closed set of public step kinds.
///
/// A provider that needs a step this list cannot express does not get a new
/// free-text kind — the vocabulary is extended here, under review, so ArkDeck
/// can keep mapping every kind to a published registry entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FlashStepKind {
    /// Bring the device into a required semantic mode.
    EnsureMode,
    /// Read identity and capability evidence.
    ProbeDevice,
    /// Compare the device's own layout against the plan's assumptions.
    ValidateLayout,
    /// Load a loader/FDL/boot agent into volatile memory.
    LoadEphemeralAgent,
    /// Erase a semantic target.
    EraseTarget,
    /// Write content to a semantic target.
    WriteTarget,
    /// Verify a previously written target.
    VerifyTarget,
    /// Wait for the device to re-enumerate into an expected identity.
    AwaitRebind,
    /// Reboot into a target mode.
    Reboot,
    /// Re-adopt the device after reboot and confirm build/model facts.
    PostflightProbe,
}

crate::string_enum!(cbor FlashStepKind {
    EnsureMode => "ensureMode",
    ProbeDevice => "probeDevice",
    ValidateLayout => "validateLayout",
    LoadEphemeralAgent => "loadEphemeralAgent",
    EraseTarget => "eraseTarget",
    WriteTarget => "writeTarget",
    VerifyTarget => "verifyTarget",
    AwaitRebind => "awaitRebind",
    Reboot => "reboot",
    PostflightProbe => "postflightProbe",
});

impl FlashStepKind {
    pub const ALL: [FlashStepKind; 10] = [
        FlashStepKind::EnsureMode,
        FlashStepKind::ProbeDevice,
        FlashStepKind::ValidateLayout,
        FlashStepKind::LoadEphemeralAgent,
        FlashStepKind::EraseTarget,
        FlashStepKind::WriteTarget,
        FlashStepKind::VerifyTarget,
        FlashStepKind::AwaitRebind,
        FlashStepKind::Reboot,
        FlashStepKind::PostflightProbe,
    ];

    /// The lowest effect class this kind can legitimately declare.
    pub fn minimum_effect(self) -> WorkflowEffect {
        match self {
            FlashStepKind::ProbeDevice
            | FlashStepKind::ValidateLayout
            | FlashStepKind::VerifyTarget
            | FlashStepKind::AwaitRebind
            | FlashStepKind::PostflightProbe => WorkflowEffect::ReadOnly,
            FlashStepKind::EnsureMode
            | FlashStepKind::LoadEphemeralAgent
            | FlashStepKind::Reboot => WorkflowEffect::Transient,
            FlashStepKind::EraseTarget | FlashStepKind::WriteTarget => WorkflowEffect::Destructive,
        }
    }
}

/// How much a step is allowed to affect the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkflowEffect {
    ReadOnly,
    Transient,
    Mutating,
    Destructive,
}

crate::string_enum!(cbor WorkflowEffect {
    ReadOnly => "readOnly",
    Transient => "transient",
    Mutating => "mutating",
    Destructive => "destructive",
});

impl WorkflowEffect {
    /// A step at or above `Mutating` needs an exact StepPermit before dispatch.
    pub fn requires_permit(self) -> bool {
        self >= WorkflowEffect::Mutating
    }
}

/// How a step behaves when cancellation arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CancellationPolicy {
    NonInterruptible,
    CancellableAtBoundary,
    CancellableImmediately,
}

crate::string_enum!(cbor CancellationPolicy {
    NonInterruptible => "nonInterruptible",
    CancellableAtBoundary => "cancellableAtBoundary",
    CancellableImmediately => "cancellableImmediately",
});

/// How tightly a step is bound to the authority's target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BindingRequirement {
    ExactBoundTarget,
    ExactBoundTargetWithModeLineage,
}

crate::string_enum!(cbor BindingRequirement {
    ExactBoundTarget => "exactBoundTarget",
    ExactBoundTargetWithModeLineage => "exactBoundTargetWithModeLineage",
});

/// What a step acts on, in semantic terms. Never an address.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SemanticTarget {
    Partition(PartitionId),
    RawRegion(RegionId),
    BootMetadata(BootMetadataField),
    /// The device as a whole (mode transitions, reboot, probe).
    Device,
}

impl CanonicalCbor for SemanticTarget {
    fn to_cbor(&self) -> CborValue {
        match self {
            SemanticTarget::Partition(id) => CborValue::map(vec![("partition", id.to_cbor())]),
            SemanticTarget::RawRegion(id) => CborValue::map(vec![("rawRegion", id.to_cbor())]),
            SemanticTarget::BootMetadata(field) => {
                CborValue::map(vec![("bootMetadata", CborValue::text(field.as_str()))])
            }
            SemanticTarget::Device => CborValue::map(vec![("device", CborValue::Null)]),
        }
    }
}

/// One ordered, externally visible step of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicFlashStep {
    pub step_id: StepId,
    pub kind: FlashStepKind,
    pub effect: WorkflowEffect,
    pub cancellation: CancellationPolicy,
    pub binding: BindingRequirement,
    pub semantic_target: Option<SemanticTarget>,
    pub content_digest: Option<Sha256Digest>,
    pub expected_mode_before: Option<DeviceMode>,
    pub expected_mode_after: Option<DeviceMode>,
    /// Binds this public step to the exact private action that implements it.
    pub private_action_digest: Sha256Digest,
}

impl PublicFlashStep {
    pub fn digest(&self) -> Result<Sha256Digest, CborError> {
        digest_canonical(Domain::PublicStep, self)
    }

    /// A step may not claim a lower effect class than its kind implies.
    pub fn validate_self_consistent(&self) -> Result<(), StepError> {
        let minimum = self.kind.minimum_effect();
        if self.effect < minimum {
            return Err(StepError::EffectBelowKindMinimum {
                step: self.step_id.to_string(),
                kind: self.kind,
                declared: self.effect,
                minimum,
            });
        }
        if matches!(self.kind, FlashStepKind::WriteTarget) && self.content_digest.is_none() {
            return Err(StepError::WriteWithoutContentDigest(
                self.step_id.to_string(),
            ));
        }
        if matches!(
            self.kind,
            FlashStepKind::WriteTarget | FlashStepKind::EraseTarget | FlashStepKind::VerifyTarget
        ) && !matches!(
            self.semantic_target,
            Some(SemanticTarget::Partition(_)) | Some(SemanticTarget::RawRegion(_))
        ) {
            return Err(StepError::TargetedStepWithoutTarget {
                step: self.step_id.to_string(),
                kind: self.kind,
            });
        }
        Ok(())
    }
}

impl CanonicalCbor for PublicFlashStep {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! {
            "stepId" => self.step_id,
            "kind" => self.kind,
            "effect" => self.effect,
            "cancellation" => self.cancellation,
            "binding" => self.binding,
            "privateActionDigest" => self.private_action_digest,
            "semanticTarget" => self.semantic_target,
            "contentDigest" => self.content_digest,
            "expectedModeBefore" => self.expected_mode_before,
            "expectedModeAfter" => self.expected_mode_after,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    EffectBelowKindMinimum {
        step: String,
        kind: FlashStepKind,
        declared: WorkflowEffect,
        minimum: WorkflowEffect,
    },
    WriteWithoutContentDigest(String),
    TargetedStepWithoutTarget {
        step: String,
        kind: FlashStepKind,
    },
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepError::EffectBelowKindMinimum {
                step,
                kind,
                declared,
                minimum,
            } => write!(
                f,
                "step {step} of kind {kind} declares effect {} below the kind minimum {}",
                declared.as_str(),
                minimum.as_str()
            ),
            StepError::WriteWithoutContentDigest(step) => {
                write!(f, "write step {step} has no content digest")
            }
            StepError::TargetedStepWithoutTarget { step, kind } => {
                write!(
                    f,
                    "step {step} of kind {kind} needs a partition or region target"
                )
            }
        }
    }
}

impl std::error::Error for StepError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::sha256;

    fn step(kind: FlashStepKind, effect: WorkflowEffect) -> PublicFlashStep {
        PublicFlashStep {
            step_id: StepId::new("STEP-1").unwrap(),
            kind,
            effect,
            cancellation: CancellationPolicy::CancellableImmediately,
            binding: BindingRequirement::ExactBoundTarget,
            semantic_target: Some(SemanticTarget::Partition(
                PartitionId::new("system").unwrap(),
            )),
            content_digest: Some(sha256(b"image")),
            expected_mode_before: None,
            expected_mode_after: None,
            private_action_digest: sha256(b"action"),
        }
    }

    #[test]
    fn write_step_cannot_declare_itself_read_only() {
        let step = step(FlashStepKind::WriteTarget, WorkflowEffect::ReadOnly);
        assert!(matches!(
            step.validate_self_consistent(),
            Err(StepError::EffectBelowKindMinimum { .. })
        ));
    }

    #[test]
    fn over_declaring_effect_is_allowed() {
        let step = step(FlashStepKind::ProbeDevice, WorkflowEffect::Destructive);
        assert!(step.validate_self_consistent().is_ok());
    }

    #[test]
    fn write_step_requires_content_digest_and_target() {
        let mut step = step(FlashStepKind::WriteTarget, WorkflowEffect::Destructive);
        step.content_digest = None;
        assert!(matches!(
            step.validate_self_consistent(),
            Err(StepError::WriteWithoutContentDigest(_))
        ));

        step.content_digest = Some(sha256(b"image"));
        step.semantic_target = Some(SemanticTarget::Device);
        assert!(matches!(
            step.validate_self_consistent(),
            Err(StepError::TargetedStepWithoutTarget { .. })
        ));
    }

    #[test]
    fn unknown_step_kind_fails_closed() {
        assert_eq!(
            FlashStepKind::parse("writeTarget"),
            Some(FlashStepKind::WriteTarget)
        );
        assert_eq!(FlashStepKind::parse("flashEverything"), None);
        assert_eq!(FlashStepKind::parse("WriteTarget"), None);
    }

    #[test]
    fn effect_severity_orders_permit_requirement() {
        assert!(!WorkflowEffect::ReadOnly.requires_permit());
        assert!(!WorkflowEffect::Transient.requires_permit());
        assert!(WorkflowEffect::Mutating.requires_permit());
        assert!(WorkflowEffect::Destructive.requires_permit());
    }

    #[test]
    fn every_kind_round_trips_through_its_wire_name() {
        for kind in FlashStepKind::ALL {
            assert_eq!(FlashStepKind::parse(kind.as_str()), Some(kind));
        }
    }
}
