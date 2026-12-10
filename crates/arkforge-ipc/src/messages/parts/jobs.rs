use super::*;
use crate::{proto_codec, wire_enum};

proto_codec!(JobSummary {
    1: job_id => string,
    2: plan_id => string,
    3: plan_sha256 => bytes,
    4: state => string,
    5: terminal => bool,
    6: current_step_id => string,
    7: completed_steps => u64,
    8: total_steps => u64,
    9: last_sequence => u64,
    10: stopped_reason => string,
});

proto_codec!(WatchJobRequest {
    1: job_id => string,
    2: from_sequence => u64,
});

/// `JobEventKind`. An unknown value is a hard error, never a default
/// (architecture.md 15.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobEventKind {
    StateChanged,
    StepAdmissionRequested,
    ManagedControlRequested,
    ActionReceipt,
    StepCheckpointed,
    PostflightRecorded,
    OutcomeClassified,
    PossibleEffectSet,
    RecoveryAssessment,
}

wire_enum!(JobEventKind {
    StateChanged = 1 => "stateChanged",
    StepAdmissionRequested = 2 => "stepAdmissionRequested",
    ManagedControlRequested = 3 => "managedControlRequested",
    ActionReceipt = 4 => "actionReceipt",
    StepCheckpointed = 5 => "stepCheckpointed",
    PostflightRecorded = 6 => "postflightRecorded",
    OutcomeClassified = 7 => "outcomeClassified",
    PossibleEffectSet = 8 => "possibleEffectSet",
    RecoveryAssessment = 9 => "recoveryAssessment",
});

/// `StepAdmissionSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StepAdmissionSnapshot {
    pub job_id: String,
    pub plan_id: String,
    pub plan_sha256: Vec<u8>,
    pub step_id: String,
    pub attempt_id: String,
    pub public_step_sha256: Vec<u8>,
    pub private_action_sha256: Vec<u8>,
    pub effect_set_sha256: Vec<u8>,
    pub admitted_device_facts_sha256: Vec<u8>,
    pub observed_mode: String,
    pub observed_at_epoch_ms: u64,
    pub snapshot_lifetime_ms: u64,
    pub request_id: String,
    pub topology_sha256: Vec<u8>,
    pub descriptor_sha256: Vec<u8>,
    pub serial_sha256: Vec<u8>,
    pub serial_evidence_kind: String,
    pub protocol_identity: Vec<KeyValue>,
    pub identity_strength: String,
    pub malformed_descriptor: bool,
    pub transport_session_sha256: Vec<u8>,
}

proto_codec!(StepAdmissionSnapshot {
    1: job_id => string,
    2: plan_id => string,
    3: plan_sha256 => bytes,
    4: step_id => string,
    5: attempt_id => string,
    6: public_step_sha256 => bytes,
    7: private_action_sha256 => bytes,
    8: effect_set_sha256 => bytes,
    9: admitted_device_facts_sha256 => bytes,
    10: observed_mode => string,
    11: observed_at_epoch_ms => u64,
    12: snapshot_lifetime_ms => u64,
    13: request_id => string,
    14: topology_sha256 => bytes,
    15: descriptor_sha256 => bytes,
    16: serial_sha256 => bytes,
    17: serial_evidence_kind => string,
    18: protocol_identity => vec_msg(KeyValue),
    19: identity_strength => string,
    20: malformed_descriptor => bool,
    21: transport_session_sha256 => bytes,
});

impl StepAdmissionSnapshot {
    /// Whether a permit signed against this snapshot may still be accepted.
    pub fn is_fresh_at(&self, now_epoch_ms: u64) -> bool {
        now_epoch_ms >= self.observed_at_epoch_ms
            && self
                .observed_at_epoch_ms
                .checked_add(self.snapshot_lifetime_ms)
                .is_some_and(|expiry| now_epoch_ms < expiry)
    }
}

/// `ManagedControlAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ManagedControlAction {
    EnterUpdater,
    RebootToNormal,
    ReadProductFacts,
    ReadBuildFacts,
}

wire_enum!(ManagedControlAction {
    EnterUpdater = 1 => "enter-updater",
    RebootToNormal = 2 => "reboot-to-normal",
    ReadProductFacts = 3 => "read-product-facts",
    ReadBuildFacts = 4 => "read-build-facts",
});

/// `ManagedControlRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedControlRequest {
    pub job_id: String,
    pub step_id: String,
    pub request_id: String,
    pub action: ManagedControlAction,
    pub permit_id: String,
    pub expected_facts: Vec<KeyValue>,
    pub deadline_epoch_ms: u64,
}

impl Default for ManagedControlRequest {
    fn default() -> Self {
        ManagedControlRequest {
            job_id: String::new(),
            step_id: String::new(),
            request_id: String::new(),
            action: ManagedControlAction::ReadBuildFacts,
            permit_id: String::new(),
            expected_facts: Vec::new(),
            deadline_epoch_ms: 0,
        }
    }
}

proto_codec!(ManagedControlRequest {
    1: job_id => string,
    2: step_id => string,
    3: request_id => string,
    4: action => enum_def(ManagedControlAction, ManagedControlAction::ReadBuildFacts),
    5: permit_id => string,
    6: expected_facts => vec_msg(KeyValue),
    7: deadline_epoch_ms => u64,
});

/// `ActionReceiptSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionReceiptSummary {
    pub job_id: String,
    pub plan_id: String,
    pub step_id: String,
    pub action_id: String,
    pub attempt_id: String,
    pub permit_id: String,
    pub disposition: String,
    pub evidence_sha256: Vec<u8>,
    pub verification_outcome: String,
    pub verification_strength: String,
    pub verified_range_start: u64,
    pub verified_range_length: u64,
    pub typed_skip_reason: String,
    pub failure_classification: String,
    pub facts: Vec<KeyValue>,
}
