//! Plan materialization: an executable envelope, or an assessment that says
//! exactly what is missing.
//!
//! architecture.md 5.2 / 5.3. The separation is the whole point: incomplete
//! evidence must produce something displayable and exportable that *cannot* be
//! handed to `startExecution`, rather than an executable plan with a warning.

use crate::authority::{AuthorityBindingRef, AuthoritySupportBinding};
use crate::digest::{CanonicalCbor, CborError, CborValue, Domain, Sha256Digest, digest_in_domain};
use crate::effect::EffectSet;
use crate::identity::{
    ArtifactIdentity, DeviceProfileIdentity, MaturityState, NegotiatedCapabilities,
    ProviderIdentity, ToolchainIdentity,
};
use crate::ids::{EvidenceId, OpaqueId, PlanId};
use crate::projection::{ActionDigestBinding, ProjectionDigests};
use crate::step::PublicFlashStep;
use core::fmt;

/// The plan schema version. A change here invalidates stored plans rather than
/// letting a new daemon reinterpret an old private plan (architecture.md 6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlanSchemaVersion(pub u32);

impl PlanSchemaVersion {
    pub const CURRENT: PlanSchemaVersion = PlanSchemaVersion(1);
}

impl CanonicalCbor for PlanSchemaVersion {
    fn to_cbor(&self) -> CborValue {
        CborValue::Unsigned(self.0 as u64)
    }
}

/// Why a plan exists. A superseding recovery plan is a distinct plan with a
/// distinct purpose, never a retry of the original (architecture.md 14.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExecutionPurpose {
    PrimaryFlash,
    SupersedingRecovery,
}

crate::string_enum!(cbor ExecutionPurpose {
    PrimaryFlash => "primaryFlash",
    SupersedingRecovery => "supersedingRecovery",
});

/// What postflight must confirm after the last step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostflightPolicy {
    pub require_exact_target_lineage: bool,
    pub require_mode: Option<crate::effect::DeviceMode>,
    pub required_runtime_facts: Vec<(OpaqueId, String)>,
}

impl PostflightPolicy {
    pub fn none() -> Self {
        PostflightPolicy {
            require_exact_target_lineage: false,
            require_mode: None,
            required_runtime_facts: Vec::new(),
        }
    }
}

impl CanonicalCbor for PostflightPolicy {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! {
            "requireExactTargetLineage" => self.require_exact_target_lineage,
            "requireMode" => self.require_mode,
            "requiredRuntimeFacts" => CborValue::Map(
                self.required_runtime_facts
                    .iter()
                    .map(|(k, v)| (k.to_cbor(), v.to_cbor()))
                    .collect(),
            ),
        }
    }
}

/// Reference to a published recovery coverage declaration (architecture.md 14.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryContractRef {
    pub id: OpaqueId,
    pub version: crate::identity::Version,
    pub digest: Sha256Digest,
}

impl CanonicalCbor for RecoveryContractRef {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! { "id" => self.id, "version" => self.version, "digest" => self.digest }
    }
}

/// An immutable, executable plan.
///
/// Construct through [`FlashPlanEnvelope::seal`] so `plan_digest` can never
/// disagree with the contents it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlashPlanEnvelope {
    pub schema_version: PlanSchemaVersion,
    pub plan_id: PlanId,
    pub plan_digest: Sha256Digest,
    pub execution_purpose: ExecutionPurpose,

    pub authority_binding: AuthorityBindingRef,
    pub provider: ProviderIdentity,
    pub profile: DeviceProfileIdentity,
    pub artifact: ArtifactIdentity,
    pub toolchain: ToolchainIdentity,

    /// The published state of the combination this plan was materialized
    /// under.
    ///
    /// Sealed rather than merely recorded. A plan that executed under
    /// `HardwareCampaign` and one that executed under `ProductionVerified`
    /// must not share a digest, because the authority's StepPermit binds the
    /// plan digest and nothing else: if the two were identical, a campaign
    /// run's permits and receipts would be indistinguishable from a
    /// production run's, and "it passed acceptance once" would become "this
    /// combination is supported" with nothing in the evidence able to
    /// contradict it.
    pub maturity: MaturityState,
    /// Independent support decision for the authority implementation that
    /// will drive this plan. Sealed separately from mechanics maturity.
    pub authority_support: AuthoritySupportBinding,

    pub negotiated_capabilities: NegotiatedCapabilities,
    pub public_steps: Vec<PublicFlashStep>,
    pub effect_set: EffectSet,

    pub provider_execution_plan_digest: Sha256Digest,
    pub public_projection_digest: Sha256Digest,
    pub per_action_digests: Vec<ActionDigestBinding>,

    pub recovery_contract: Option<RecoveryContractRef>,
    pub postflight: PostflightPolicy,
    pub created_at_epoch_ms: u64,
    pub expires_at_epoch_ms: u64,
}

/// Everything a plan digest covers except the digest itself (architecture.md 15.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSealInput {
    pub schema_version: PlanSchemaVersion,
    pub plan_id: PlanId,
    pub execution_purpose: ExecutionPurpose,
    pub authority_binding: AuthorityBindingRef,
    pub provider: ProviderIdentity,
    pub profile: DeviceProfileIdentity,
    pub artifact: ArtifactIdentity,
    pub toolchain: ToolchainIdentity,
    pub maturity: MaturityState,
    pub authority_support: AuthoritySupportBinding,
    pub negotiated_capabilities: NegotiatedCapabilities,
    pub public_steps: Vec<PublicFlashStep>,
    pub effect_set: EffectSet,
    pub projection: ProjectionDigests,
    pub recovery_contract: Option<RecoveryContractRef>,
    pub postflight: PostflightPolicy,
    pub created_at_epoch_ms: u64,
    pub expires_at_epoch_ms: u64,
}

impl FlashPlanEnvelope {
    /// Seals a validated plan, computing `plan_digest` over its contents.
    ///
    /// The projection digests must come from
    /// [`crate::projection::validate_projection`]: sealing does not re-derive
    /// them, it binds them.
    pub fn seal(input: PlanSealInput) -> Result<Self, PlanError> {
        if input.expires_at_epoch_ms <= input.created_at_epoch_ms {
            return Err(PlanError::ExpiryNotAfterCreation {
                created: input.created_at_epoch_ms,
                expires: input.expires_at_epoch_ms,
            });
        }
        if !input.maturity.permits_executable_plan() {
            return Err(PlanError::MaturityNotExecutable(
                input.maturity.as_str().to_string(),
            ));
        }
        if !input.authority_support.state.permits_execution() {
            return Err(PlanError::AuthoritySupportNotExecutable(
                input.authority_support.state.as_str().to_string(),
            ));
        }
        input
            .effect_set
            .validate_executable()
            .map_err(PlanError::Effect)?;

        let body = plan_digest_body(&input);
        let bytes = body.to_canonical_bytes().map_err(PlanError::Cbor)?;
        let plan_digest = digest_in_domain(Domain::Plan, &bytes);

        Ok(FlashPlanEnvelope {
            schema_version: input.schema_version,
            plan_id: input.plan_id,
            plan_digest,
            execution_purpose: input.execution_purpose,
            authority_binding: input.authority_binding,
            provider: input.provider,
            profile: input.profile,
            artifact: input.artifact,
            toolchain: input.toolchain,
            maturity: input.maturity,
            authority_support: input.authority_support,
            negotiated_capabilities: input.negotiated_capabilities,
            public_steps: input.public_steps,
            effect_set: input.effect_set,
            provider_execution_plan_digest: input.projection.provider_execution_plan_digest,
            public_projection_digest: input.projection.public_projection_digest,
            per_action_digests: input.projection.per_action,
            recovery_contract: input.recovery_contract,
            postflight: input.postflight,
            created_at_epoch_ms: input.created_at_epoch_ms,
            expires_at_epoch_ms: input.expires_at_epoch_ms,
        })
    }

    /// Recomputes the plan digest from the envelope's own contents.
    ///
    /// Used on load: a store that returns a plan whose digest no longer matches
    /// its bytes is corruption, and corruption fails closed rather than
    /// executing (architecture.md 6.3).
    pub fn recompute_digest(&self) -> Result<Sha256Digest, PlanError> {
        let bytes = self.digest_body_bytes()?;
        Ok(digest_in_domain(Domain::Plan, &bytes))
    }

    /// The deterministic CBOR bytes `plan_digest` is computed over, without
    /// the domain prefix: `plan_digest = SHA-256(Domain::Plan || bytes)`.
    ///
    /// Exposed so a conformance fixture can publish the exact preimage a
    /// second implementation has to reproduce (docs/spec/conformance/v1/plan).
    pub fn digest_body_bytes(&self) -> Result<Vec<u8>, PlanError> {
        plan_digest_body_ref(PlanDigestBodyRef {
            schema_version: self.schema_version,
            plan_id: &self.plan_id,
            execution_purpose: self.execution_purpose,
            authority_binding: &self.authority_binding,
            provider: &self.provider,
            profile: &self.profile,
            artifact: &self.artifact,
            toolchain: &self.toolchain,
            maturity: &self.maturity,
            authority_support: &self.authority_support,
            negotiated_capabilities: &self.negotiated_capabilities,
            public_steps: &self.public_steps,
            effect_set: &self.effect_set,
            provider_execution_plan_digest: self.provider_execution_plan_digest,
            public_projection_digest: self.public_projection_digest,
            recovery_contract: self.recovery_contract.as_ref(),
            postflight: &self.postflight,
            created_at_epoch_ms: self.created_at_epoch_ms,
            expires_at_epoch_ms: self.expires_at_epoch_ms,
        })
        .to_canonical_bytes()
        .map_err(PlanError::Cbor)
    }

    pub fn verify_self_digest(&self) -> Result<(), PlanError> {
        let recomputed = self.recompute_digest()?;
        if recomputed != self.plan_digest {
            return Err(PlanError::DigestMismatch {
                stored: self.plan_digest,
                recomputed,
            });
        }
        Ok(())
    }

    pub fn is_expired_at(&self, now_epoch_ms: u64) -> bool {
        now_epoch_ms >= self.expires_at_epoch_ms
    }
}

struct PlanDigestBodyRef<'a> {
    schema_version: PlanSchemaVersion,
    plan_id: &'a PlanId,
    execution_purpose: ExecutionPurpose,
    authority_binding: &'a AuthorityBindingRef,
    provider: &'a ProviderIdentity,
    profile: &'a DeviceProfileIdentity,
    artifact: &'a ArtifactIdentity,
    toolchain: &'a ToolchainIdentity,
    maturity: &'a MaturityState,
    authority_support: &'a AuthoritySupportBinding,
    negotiated_capabilities: &'a NegotiatedCapabilities,
    public_steps: &'a [PublicFlashStep],
    effect_set: &'a EffectSet,
    provider_execution_plan_digest: Sha256Digest,
    public_projection_digest: Sha256Digest,
    recovery_contract: Option<&'a RecoveryContractRef>,
    postflight: &'a PostflightPolicy,
    created_at_epoch_ms: u64,
    expires_at_epoch_ms: u64,
}

fn plan_digest_body(input: &PlanSealInput) -> CborValue {
    plan_digest_body_ref(PlanDigestBodyRef {
        schema_version: input.schema_version,
        plan_id: &input.plan_id,
        execution_purpose: input.execution_purpose,
        authority_binding: &input.authority_binding,
        provider: &input.provider,
        profile: &input.profile,
        artifact: &input.artifact,
        toolchain: &input.toolchain,
        maturity: &input.maturity,
        authority_support: &input.authority_support,
        negotiated_capabilities: &input.negotiated_capabilities,
        public_steps: &input.public_steps,
        effect_set: &input.effect_set,
        provider_execution_plan_digest: input.projection.provider_execution_plan_digest,
        public_projection_digest: input.projection.public_projection_digest,
        recovery_contract: input.recovery_contract.as_ref(),
        postflight: &input.postflight,
        created_at_epoch_ms: input.created_at_epoch_ms,
        expires_at_epoch_ms: input.expires_at_epoch_ms,
    })
}

fn plan_digest_body_ref(input: PlanDigestBodyRef<'_>) -> CborValue {
    crate::cbor_map! {
        "schemaVersion" => input.schema_version,
        "planId" => input.plan_id,
        "executionPurpose" => input.execution_purpose,
        "authorityBinding" => input.authority_binding,
        "provider" => input.provider,
        "profile" => input.profile,
        "artifact" => input.artifact,
        "toolchain" => input.toolchain,
        "maturity" => input.maturity,
        "authoritySupport" => input.authority_support,
        "negotiatedCapabilities" => input.negotiated_capabilities,
        "publicSteps" => input.public_steps,
        "effectSet" => input.effect_set,
        "providerExecutionPlanDigest" => input.provider_execution_plan_digest,
        "publicProjectionDigest" => input.public_projection_digest,
        "recoveryContract" => input.recovery_contract,
        "postflight" => input.postflight,
        "createdAtEpochMs" => input.created_at_epoch_ms,
        "expiresAtEpochMs" => input.expires_at_epoch_ms,
    }
}

/// Why execution is not available for an assessed combination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionAvailability {
    Available,
    Unavailable { reason: String },
}

impl ExecutionAvailability {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExecutionAvailability::Available => "available",
            ExecutionAvailability::Unavailable { .. } => "unavailable",
        }
    }
}

impl CanonicalCbor for ExecutionAvailability {
    fn to_cbor(&self) -> CborValue {
        let reason = match self {
            ExecutionAvailability::Available => None,
            ExecutionAvailability::Unavailable { reason } => Some(reason.as_str()),
        };
        crate::cbor_map! { "availability" => self.as_str(), "reason" => reason }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionUnknown {
    pub id: OpaqueId,
    pub summary: String,
}

impl CanonicalCbor for ExecutionUnknown {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! { "id" => self.id, "summary" => self.summary }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRequirement {
    pub id: EvidenceId,
    pub closes: Vec<OpaqueId>,
    pub description: String,
    pub minimum_grade: char,
}

impl CanonicalCbor for EvidenceRequirement {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! {
            "id" => self.id,
            "closes" => self.closes,
            "description" => self.description,
            "minimumGrade" => self.minimum_grade.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCandidate {
    pub provider: ProviderIdentity,
    pub maturity: MaturityState,
    pub rationale: String,
}

impl CanonicalCbor for ProviderCandidate {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! { "provider" => self.provider, "maturity" => self.maturity, "rationale" => self.rationale }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileCandidate {
    pub profile: DeviceProfileIdentity,
    pub maturity: MaturityState,
    pub rationale: String,
}

impl CanonicalCbor for ProfileCandidate {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! { "profile" => self.profile, "maturity" => self.maturity, "rationale" => self.rationale }
    }
}

/// A non-executable assessment (no plan id, no plan digest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanAssessment {
    pub provider_candidates: Vec<ProviderCandidate>,
    pub profile_candidates: Vec<ProfileCandidate>,
    pub would_be_steps: Vec<PublicFlashStep>,
    pub known_effects: EffectSet,
    pub unknowns: Vec<ExecutionUnknown>,
    pub evidence_requirements: Vec<EvidenceRequirement>,
    pub availability: ExecutionAvailability,
}

impl CanonicalCbor for PlanAssessment {
    fn to_cbor(&self) -> CborValue {
        crate::cbor_map! {
            "providerCandidates" => self.provider_candidates,
            "profileCandidates" => self.profile_candidates,
            "wouldBeSteps" => self.would_be_steps,
            "knownEffects" => self.known_effects,
            "unknowns" => self.unknowns,
            "evidenceRequirements" => self.evidence_requirements,
            "availability" => self.availability,
        }
    }
}

/// The result of materialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanMaterialization {
    Executable(Box<FlashPlanEnvelope>),
    Assessment(Box<PlanAssessment>),
}

impl PlanMaterialization {
    pub fn executable(&self) -> Option<&FlashPlanEnvelope> {
        match self {
            PlanMaterialization::Executable(plan) => Some(plan),
            PlanMaterialization::Assessment(_) => None,
        }
    }

    pub fn assessment(&self) -> Option<&PlanAssessment> {
        match self {
            PlanMaterialization::Assessment(assessment) => Some(assessment),
            PlanMaterialization::Executable(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    ExpiryNotAfterCreation {
        created: u64,
        expires: u64,
    },
    DigestMismatch {
        stored: Sha256Digest,
        recomputed: Sha256Digest,
    },
    MaturityNotExecutable(String),
    AuthoritySupportNotExecutable(String),
    Effect(crate::effect::EffectError),
    Cbor(CborError),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::ExpiryNotAfterCreation { created, expires } => {
                write!(f, "plan expiry {expires} must be after creation {created}")
            }
            PlanError::DigestMismatch { stored, recomputed } => write!(
                f,
                "stored plan digest {stored} does not match recomputed {recomputed}"
            ),
            PlanError::MaturityNotExecutable(state) => {
                write!(
                    f,
                    "maturity state {state} does not permit an executable plan"
                )
            }
            PlanError::AuthoritySupportNotExecutable(state) => {
                write!(
                    f,
                    "authority support state {state} does not permit an executable plan"
                )
            }
            PlanError::Effect(error) => write!(f, "{error}"),
            PlanError::Cbor(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PlanError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::{AuthorityNamespace, AuthoritySupportBinding, AuthoritySupportState};
    use crate::digest::sha256;
    use crate::effect::{ByteRange, DataImpact, DataImpactState, PersistentEffect};
    use crate::identity::{ArtifactFormat, ToolchainKind, Version};
    use crate::ids::{ActionId, PartitionId, StepId};
    use crate::projection::{
        PrivateActionRecord, PrivateActionRole, StoredProviderPlan, validate_projection,
    };
    use crate::step::{
        BindingRequirement, CancellationPolicy, FlashStepKind, SemanticTarget, WorkflowEffect,
    };

    fn seal_input() -> PlanSealInput {
        let content = sha256(b"system image");
        let range = ByteRange::new(0, 4096).unwrap();
        let action = PrivateActionRecord {
            action_id: ActionId::new("ACT-001").unwrap(),
            step_id: StepId::new("STEP-001").unwrap(),
            role: PrivateActionRole::PrimaryEffect,
            effect_class: WorkflowEffect::Destructive,
            declared_target: Some(SemanticTarget::Partition(
                PartitionId::new("system").unwrap(),
            )),
            declared_range: Some(range),
            content_digest: Some(content),
            body: CborValue::map(vec![("action", CborValue::text("write-partition"))]),
        };
        let step = PublicFlashStep {
            step_id: StepId::new("STEP-001").unwrap(),
            kind: FlashStepKind::WriteTarget,
            effect: WorkflowEffect::Destructive,
            cancellation: CancellationPolicy::NonInterruptible,
            binding: BindingRequirement::ExactBoundTargetWithModeLineage,
            semantic_target: Some(SemanticTarget::Partition(
                PartitionId::new("system").unwrap(),
            )),
            content_digest: Some(content),
            expected_mode_before: None,
            expected_mode_after: None,
            private_action_digest: action.digest().unwrap(),
        };
        let effect_set = EffectSet {
            persistent: vec![PersistentEffect::WritePartition {
                partition: PartitionId::new("system").unwrap(),
                range,
                content,
            }],
            transient: vec![],
            data_impact: DataImpact {
                userdata: DataImpactState::Overwritten,
                calibration: DataImpactState::Preserved,
                non_volatile_config: DataImpactState::Preserved,
                secure_storage: DataImpactState::Preserved,
            },
        };
        let projection = validate_projection(
            std::slice::from_ref(&step),
            &StoredProviderPlan {
                actions: vec![action],
            },
            &effect_set,
        )
        .unwrap();

        PlanSealInput {
            schema_version: PlanSchemaVersion::CURRENT,
            plan_id: PlanId::new("PLAN-001").unwrap(),
            execution_purpose: ExecutionPurpose::PrimaryFlash,
            maturity: MaturityState::ProductionVerified,
            authority_support: AuthoritySupportBinding {
                key_digest: sha256(b"authority support"),
                state: AuthoritySupportState::ProductionVerified,
            },
            authority_binding: AuthorityBindingRef {
                authority_namespace: AuthorityNamespace::new("test-authority").unwrap(),
                binding_id: OpaqueId::new("TGT-958780b2ffb7").unwrap(),
                binding_revision: 2,
                stable_identity_digest: sha256(b"device"),
            },
            provider: ProviderIdentity {
                id: OpaqueId::new("arkforge.example").unwrap(),
                version: Version::new(1, 0, 0),
                implementation_digest: sha256(b"impl"),
            },
            profile: DeviceProfileIdentity {
                id: OpaqueId::new("org.example.testboard").unwrap(),
                version: Version::new(1, 0, 0),
                digest: sha256(b"profile"),
            },
            artifact: ArtifactIdentity {
                artifact_id: OpaqueId::new("ART-1").unwrap(),
                format: ArtifactFormat {
                    id: OpaqueId::new("example-images-targz").unwrap(),
                    version: Version::new(1, 0, 0),
                },
                content_digest: sha256(b"archive"),
                size_bytes: 730_769_584,
                manifest_digest: sha256(b"manifest"),
            },
            toolchain: ToolchainIdentity {
                id: OpaqueId::new("example-tool-fixed").unwrap(),
                kind: ToolchainKind::FixedTool,
                version: Version::new(1, 32, 0),
                backend_digest: sha256(b"tool"),
                upstream_ref: None,
            },
            negotiated_capabilities: NegotiatedCapabilities::empty(),
            public_steps: vec![step],
            effect_set,
            projection,
            recovery_contract: None,
            postflight: PostflightPolicy::none(),
            created_at_epoch_ms: 1_000,
            expires_at_epoch_ms: 2_000,
        }
    }

    #[test]
    fn sealing_twice_produces_the_same_digest() {
        let first = FlashPlanEnvelope::seal(seal_input()).unwrap();
        let second = FlashPlanEnvelope::seal(seal_input()).unwrap();
        assert_eq!(first.plan_digest, second.plan_digest);
        first.verify_self_digest().unwrap();
    }

    #[test]
    fn mutating_a_sealed_plan_breaks_its_digest() {
        let mut plan = FlashPlanEnvelope::seal(seal_input()).unwrap();
        plan.public_steps[0].effect = WorkflowEffect::ReadOnly;
        assert!(matches!(
            plan.verify_self_digest(),
            Err(PlanError::DigestMismatch { .. })
        ));
    }

    #[test]
    fn a_changed_toolchain_changes_the_plan_digest() {
        let baseline = FlashPlanEnvelope::seal(seal_input()).unwrap();
        let mut input = seal_input();
        input.toolchain.backend_digest = sha256(b"a different tool build");
        let rebuilt = FlashPlanEnvelope::seal(input).unwrap();
        assert_ne!(baseline.plan_digest, rebuilt.plan_digest);
    }

    #[test]
    fn a_campaign_plan_and_a_production_plan_never_share_a_digest() {
        // The anti-laundering property, and the reason `maturity` is inside
        // the seal rather than beside it. A StepPermit binds the plan digest
        // and nothing else; if these two digests could coincide, every permit
        // and receipt from an acceptance campaign would be replayable as
        // evidence that the combination is production-supported.
        let production = FlashPlanEnvelope::seal(seal_input()).unwrap();

        let mut input = seal_input();
        input.maturity = MaturityState::HardwareCampaign {
            campaign: "AFA-AC-6".into(),
        };
        let campaign = FlashPlanEnvelope::seal(input).unwrap();

        assert_ne!(production.plan_digest, campaign.plan_digest);
        assert!(production.maturity.is_production_evidence());
        assert!(!campaign.maturity.is_production_evidence());
        assert_eq!(campaign.maturity.campaign(), Some("AFA-AC-6"));
    }

    #[test]
    fn authority_support_state_and_key_are_sealed_independently() {
        let production = FlashPlanEnvelope::seal(seal_input()).unwrap();

        let mut campaign_input = seal_input();
        campaign_input.authority_support.state = AuthoritySupportState::HardwareCampaign {
            campaign: "CLI-AC-28".into(),
        };
        let campaign = FlashPlanEnvelope::seal(campaign_input).unwrap();
        assert_ne!(production.plan_digest, campaign.plan_digest);

        let mut other_key_input = seal_input();
        other_key_input.authority_support.key_digest = sha256(b"rebuilt authority");
        let other_key = FlashPlanEnvelope::seal(other_key_input).unwrap();
        assert_ne!(production.plan_digest, other_key.plan_digest);
    }

    #[test]
    fn two_campaigns_are_two_plans() {
        // The campaign identifier is in the digest, not merely the state name.
        // Without this, every campaign run would seal identically and the
        // evidence could not say which campaign produced it.
        let mut first = seal_input();
        first.maturity = MaturityState::HardwareCampaign {
            campaign: "AFA-AC-6".into(),
        };
        let mut second = seal_input();
        second.maturity = MaturityState::HardwareCampaign {
            campaign: "AFA-AC-7".into(),
        };
        assert_ne!(
            FlashPlanEnvelope::seal(first).unwrap().plan_digest,
            FlashPlanEnvelope::seal(second).unwrap().plan_digest
        );
    }

    #[test]
    fn a_sealed_maturity_survives_the_round_trip() {
        // `recompute_digest` rebuilds the seal input from the envelope. A
        // field the envelope carries but the rebuild drops would make every
        // loaded plan look corrupt — which is how a fail-closed store turns
        // into an outage.
        let mut input = seal_input();
        input.maturity = MaturityState::HardwareCampaign {
            campaign: "AFA-AC-6".into(),
        };
        let sealed = FlashPlanEnvelope::seal(input).unwrap();
        assert!(sealed.verify_self_digest().is_ok());
    }

    #[test]
    fn a_plan_that_never_expires_is_rejected() {
        let mut input = seal_input();
        input.expires_at_epoch_ms = input.created_at_epoch_ms;
        assert!(matches!(
            FlashPlanEnvelope::seal(input),
            Err(PlanError::ExpiryNotAfterCreation { .. })
        ));
    }

    #[test]
    fn unknown_data_impact_cannot_be_sealed() {
        let mut input = seal_input();
        input.effect_set.data_impact.userdata = DataImpactState::Unknown;
        assert!(matches!(
            FlashPlanEnvelope::seal(input),
            Err(PlanError::Effect(_))
        ));
    }

    #[test]
    fn an_assessment_carries_no_plan_id() {
        let assessment = PlanAssessment {
            provider_candidates: vec![],
            profile_candidates: vec![],
            would_be_steps: vec![],
            known_effects: EffectSet::read_only(),
            unknowns: vec![ExecutionUnknown {
                id: OpaqueId::new("UNI-U01").unwrap(),
                summary: "UIS7885 PAC/FDL wire protocol".into(),
            }],
            evidence_requirements: vec![],
            availability: ExecutionAvailability::Unavailable {
                reason: "evidence gate 17.5 not passed".into(),
            },
        };
        let materialization = PlanMaterialization::Assessment(Box::new(assessment));
        assert!(materialization.executable().is_none());
        assert!(materialization.assessment().is_some());
    }
}
