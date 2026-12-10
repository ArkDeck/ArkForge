use super::*;
use crate::proto_codec;

proto_codec!(InspectArtifactResponse {
    1: format_id => string,
    2: content_sha256 => string,
    3: size_bytes => u64,
    4: members => vec_msg(ArchiveMember),
    5: partitions => vec_msg(PartitionEntry),
    6: build_facts => vec_msg(KeyValue),
    7: unclassified_members => vec_string,
    8: execution_relevant_unknowns => vec_msg(KeyValue),
    9: confidence => string,
    10: manifest_sha256 => string,
});

/// `MaterializePlanResponse`. Exactly one side is populated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaterializePlanResponse {
    Plan(ExecutablePlan),
    Assessment(Assessment),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecutablePlan {
    pub plan_id: String,
    pub plan_sha256: String,
    pub provider_execution_plan_sha256: String,
    pub public_projection_sha256: String,
    pub public_steps: Vec<PublicStep>,
    pub persistent_effects: Vec<Effect>,
    pub transient_effects: Vec<Effect>,
    pub data_impact: Vec<KeyValue>,
    pub expires_at_epoch_ms: u64,
    pub execution_purpose: String,
    pub mechanics_maturity_key_sha256: String,
    pub mechanics_maturity_state: String,
    pub mechanics_maturity_campaign: String,
    pub authority_support_key_sha256: String,
    pub authority_support_state: String,
    pub authority_support_campaign: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Assessment {
    pub would_be_steps: Vec<PublicStep>,
    pub known_persistent_effects: Vec<Effect>,
    pub unknowns: Vec<KeyValue>,
    pub evidence_requirements: Vec<KeyValue>,
    pub availability: String,
    pub unavailable_reason: String,
    pub data_impact: Vec<KeyValue>,
    pub mechanics_maturity_key_sha256: String,
    pub mechanics_maturity_state: String,
    pub authority_support_key_sha256: String,
    pub authority_support_state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PublicStep {
    pub step_id: String,
    pub kind: String,
    pub effect: String,
    pub cancellation: String,
    pub binding: String,
    pub semantic_target: String,
    pub content_sha256: String,
    pub expected_mode_before: String,
    pub expected_mode_after: String,
    pub private_action_sha256: String,
}

proto_codec!(PublicStep {
    1: step_id => string,
    2: kind => string,
    3: effect => string,
    4: cancellation => string,
    5: binding => string,
    6: semantic_target => string,
    7: content_sha256 => string,
    8: expected_mode_before => string,
    9: expected_mode_after => string,
    10: private_action_sha256 => string,
});

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Effect {
    pub kind: String,
    pub target: String,
    pub range_start: u64,
    pub range_length: u64,
    pub content_sha256: String,
}

proto_codec!(Effect {
    1: kind => string,
    2: target => string,
    3: range_start => u64,
    4: range_length => u64,
    5: content_sha256 => string,
});

proto_codec!(ExecutablePlan {
    1: plan_id => string,
    2: plan_sha256 => string,
    3: provider_execution_plan_sha256 => string,
    4: public_projection_sha256 => string,
    5: public_steps => vec_msg(PublicStep),
    6: persistent_effects => vec_msg(Effect),
    7: transient_effects => vec_msg(Effect),
    8: data_impact => vec_msg(KeyValue),
    9: expires_at_epoch_ms => u64,
    10: execution_purpose => string,
    11: mechanics_maturity_key_sha256 => string,
    12: mechanics_maturity_state => string,
    13: mechanics_maturity_campaign => string,
    14: authority_support_key_sha256 => string,
    15: authority_support_state => string,
    16: authority_support_campaign => string,
});

proto_codec!(Assessment {
    1: would_be_steps => vec_msg(PublicStep),
    2: known_persistent_effects => vec_msg(Effect),
    3: unknowns => vec_msg(KeyValue),
    4: evidence_requirements => vec_msg(KeyValue),
    5: availability => string,
    6: unavailable_reason => string,
    7: data_impact => vec_msg(KeyValue),
    8: mechanics_maturity_key_sha256 => string,
    9: mechanics_maturity_state => string,
    10: authority_support_key_sha256 => string,
    11: authority_support_state => string,
});

impl MaterializePlanResponse {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            MaterializePlanResponse::Plan(plan) => wire::write_message(&mut out, 1, &plan.encode()),
            MaterializePlanResponse::Assessment(assessment) => {
                wire::write_message(&mut out, 2, &assessment.encode())
            }
        }
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self, WireError> {
        let mut plan = None;
        let mut assessment = None;
        let mut reader = Reader::new(input);
        while let Some((field, value)) = reader.next_field()? {
            match field {
                1 => plan = Some(ExecutablePlan::decode(value.as_bytes()?)?),
                2 => assessment = Some(Assessment::decode(value.as_bytes()?)?),
                _ => {}
            }
        }
        match (plan, assessment) {
            (Some(plan), None) => Ok(MaterializePlanResponse::Plan(plan)),
            (None, Some(assessment)) => Ok(MaterializePlanResponse::Assessment(assessment)),
            // Both or neither is a message this schema cannot mean.
            _ => Err(WireError::MissingField {
                message: "MaterializePlanResponse",
                field: 1,
            }),
        }
    }
}

/// `WatchJobRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WatchJobRequest {
    pub job_id: String,
    pub from_sequence: u64,
}

/// Durable point-in-time status, separate from the incremental event stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobSummary {
    pub job_id: String,
    pub plan_id: String,
    pub plan_sha256: Vec<u8>,
    pub state: String,
    pub terminal: bool,
    pub current_step_id: String,
    pub completed_steps: u64,
    pub total_steps: u64,
    pub last_sequence: u64,
    pub stopped_reason: String,
}
