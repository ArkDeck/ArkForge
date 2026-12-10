//! Read-only recovery assessments. These messages describe verified source
//! records and a candidate plan; they never carry a permit or caller facts.

use crate::messages::ManagedControlAction;
use crate::proto_codec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedControlEvidence {
    pub step_id: String,
    pub permit_id: String,
    pub request_id: String,
    pub action: ManagedControlAction,
    pub dispatch_record_sha256: String,
    pub deadline_epoch_ms: u64,
    pub dispatched_at_epoch_ms: u64,
    pub attempt_id: String,
    pub controller_session_id: String,
}

proto_codec!(ClosedControlEvidence {
    1: step_id => string,
    2: permit_id => string,
    3: request_id => string,
    4: action => req_enum(ManagedControlAction),
    5: dispatch_record_sha256 => string,
    6: deadline_epoch_ms => u64,
    7: dispatched_at_epoch_ms => u64,
    8: attempt_id => string,
    9: controller_session_id => string,
});

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoverySourceEvidence {
    pub plan_id: String,
    pub plan_sha256: String,
    pub journal_head_sha256: String,
    pub journal_sequence: u64,
    pub closed_control: Option<ClosedControlEvidence>,
}

proto_codec!(RecoverySourceEvidence {
    1: plan_id => string,
    2: plan_sha256 => string,
    3: journal_head_sha256 => string,
    4: journal_sequence => u64,
    5: closed_control => msg(ClosedControlEvidence),
});

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SupersedingRecoveryAssessment {
    pub job_id: String,
    pub eligible: bool,
    pub blocker_code: String,
    pub blocker_reason: String,
    pub covered_effects: Vec<String>,
    pub recovery_contract_id: String,
    pub recovery_contract_version: String,
    pub recovery_contract_sha256: String,
    pub source: Option<RecoverySourceEvidence>,
    pub candidate_plan_id: String,
    pub candidate_plan_sha256: String,
    pub candidate_profile_sha256: String,
    pub candidate_artifact_sha256: String,
}

proto_codec!(SupersedingRecoveryAssessment {
    1: job_id => string,
    2: eligible => bool,
    3: blocker_code => string,
    4: blocker_reason => string,
    5: covered_effects => vec_string,
    6: recovery_contract_id => string,
    7: recovery_contract_version => string,
    8: recovery_contract_sha256 => string,
    9: source => msg(RecoverySourceEvidence),
    10: candidate_plan_id => string,
    11: candidate_plan_sha256 => string,
    12: candidate_profile_sha256 => string,
    13: candidate_artifact_sha256 => string,
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{self, WireError};

    #[test]
    fn assessment_round_trips_source_control_and_exact_candidate_references() {
        let assessment = SupersedingRecoveryAssessment {
            job_id: "JOB-OLD".into(),
            eligible: true,
            source: Some(RecoverySourceEvidence {
                plan_id: "PLAN-OLD".into(),
                plan_sha256: "01".repeat(32),
                journal_head_sha256: "02".repeat(32),
                journal_sequence: 11,
                closed_control: Some(ClosedControlEvidence {
                    step_id: "STEP-1".into(),
                    permit_id: "PERMIT-OLD".into(),
                    request_id: "REQUEST-OLD-control".into(),
                    action: ManagedControlAction::EnterUpdater,
                    dispatch_record_sha256: "03".repeat(32),
                    deadline_epoch_ms: 120_100,
                    dispatched_at_epoch_ms: 100,
                    attempt_id: "ATTEMPT-1".into(),
                    controller_session_id: "CLI-SESSION-5".into(),
                }),
            }),
            candidate_plan_id: "PLAN-NEW".into(),
            candidate_plan_sha256: "04".repeat(32),
            candidate_profile_sha256: "05".repeat(32),
            candidate_artifact_sha256: "06".repeat(32),
            ..Default::default()
        };
        assert_eq!(
            SupersedingRecoveryAssessment::decode(&assessment.encode()).unwrap(),
            assessment
        );
        let mut future = assessment.encode();
        wire::write_string(&mut future, 99, "ignored additive field");
        assert_eq!(
            SupersedingRecoveryAssessment::decode(&future).unwrap(),
            assessment
        );
    }

    #[test]
    fn missing_or_unknown_control_action_never_defaults_to_enter_updater() {
        assert!(matches!(
            ClosedControlEvidence::decode(&[]),
            Err(WireError::MissingField { field: 4, .. })
        ));
        let mut unknown = Vec::new();
        wire::write_enum(&mut unknown, 4, 99);
        assert!(matches!(
            ClosedControlEvidence::decode(&unknown),
            Err(WireError::UnknownEnumValue {
                field: 4,
                value: 99
            })
        ));
    }

    #[test]
    fn legacy_assessment_has_no_source_or_candidate_authority() {
        let mut legacy = Vec::new();
        wire::write_string(&mut legacy, 1, "JOB-OLD");
        wire::write_bool(&mut legacy, 2, true);
        wire::write_string(&mut legacy, 5, "system");
        let decoded = SupersedingRecoveryAssessment::decode(&legacy).unwrap();
        assert!(decoded.source.is_none());
        assert!(decoded.candidate_plan_sha256.is_empty());
        assert_eq!(decoded.encode(), legacy);
    }
}
