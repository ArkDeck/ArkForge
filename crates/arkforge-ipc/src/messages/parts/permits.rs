use super::*;
use crate::proto_codec;

proto_codec!(JobEvent {
    1: job_id => string,
    2: sequence => u64,
    3: kind => enum_def(JobEventKind, JobEventKind::StateChanged),
    4: at_epoch_ms => u64,
    5: journal_record_sha256 => bytes,
    6: job_state => string,
    7: admission => msg(StepAdmissionSnapshot),
    8: control_request => msg(ManagedControlRequest),
    9: receipt => msg(ActionReceiptSummary),
    10: facts => vec_msg(KeyValue),
});

/// `SubmitStepPermitRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubmitStepPermitRequest {
    pub job_id: String,
    pub request_id: String,
    /// The permit as the authority signed it. Never re-encoded here.
    pub permit_cbor: Vec<u8>,
    pub integrity_tag: Vec<u8>,
    pub pairing_epoch: u64,
    /// Set instead of the permit when the authority declines.
    pub refusal: String,
}

proto_codec!(SubmitStepPermitRequest {
    1: job_id => string,
    2: request_id => string,
    3: permit_cbor => bytes,
    4: integrity_tag => bytes,
    5: pairing_epoch => u64,
    6: refusal => string,
});

impl SubmitStepPermitRequest {
    /// A submission carries a permit or a refusal, never both and never neither.
    pub fn is_well_formed(&self) -> bool {
        self.permit_cbor.is_empty() != self.refusal.is_empty()
    }
}

/// `SubmitStepPermitResponse` and `SubmitManagedControlReceiptResponse` share a
/// shape: what the daemon did with the submission, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubmissionOutcome {
    pub accepted: bool,
    pub rejection_code: String,
    pub rejection_message: String,
}

proto_codec!(SubmissionOutcome {
    1: accepted => bool,
    2: rejection_code => string,
    3: rejection_message => string,
});

impl SubmissionOutcome {
    pub fn accepted() -> Self {
        SubmissionOutcome {
            accepted: true,
            ..SubmissionOutcome::default()
        }
    }

    pub fn rejected(code: impl Into<String>, message: impl Into<String>) -> Self {
        SubmissionOutcome {
            accepted: false,
            rejection_code: code.into(),
            rejection_message: message.into(),
        }
    }
}

/// `SubmitManagedControlReceiptRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitManagedControlReceiptRequest {
    pub job_id: String,
    pub request_id: String,
    pub action: ManagedControlAction,
    pub accepted: bool,
    pub facts: Vec<KeyValue>,
    pub evidence_sha256: Vec<u8>,
    pub failure_reason: String,
}

impl Default for SubmitManagedControlReceiptRequest {
    fn default() -> Self {
        SubmitManagedControlReceiptRequest {
            job_id: String::new(),
            request_id: String::new(),
            action: ManagedControlAction::ReadBuildFacts,
            accepted: false,
            facts: Vec::new(),
            evidence_sha256: Vec::new(),
            failure_reason: String::new(),
        }
    }
}

/// Fact keys a control receipt may never carry (architecture.md 9.2).
pub const FORBIDDEN_CONTROL_RECEIPT_FACTS: [&str; 6] = [
    "connectKey",
    "hdcExecutablePath",
    "hdcEndpoint",
    "argv",
    "shell",
    "serverLifecycleAction",
];

proto_codec!(SubmitManagedControlReceiptRequest {
    1: job_id => string,
    2: request_id => string,
    3: action => enum_def(ManagedControlAction, ManagedControlAction::ReadBuildFacts),
    4: accepted => bool,
    5: facts => vec_msg(KeyValue),
    6: evidence_sha256 => bytes,
    7: failure_reason => string,
});

impl SubmitManagedControlReceiptRequest {
    /// Fact keys this receipt carries that the port forbids.
    pub fn forbidden_facts(&self) -> Vec<&str> {
        self.facts
            .iter()
            .map(|fact| fact.key.as_str())
            .filter(|key| FORBIDDEN_CONTROL_RECEIPT_FACTS.contains(key))
            .collect()
    }
}
