use super::*;

impl ActionReceiptSummary {
    /// The semantic receipt digest stored in the durable permit ledger.
    ///
    /// Protobuf is intentionally not the digest body: unknown fields and field
    /// order are wire-compatible there. The corresponding canonical CBOR body
    /// is fixed by [`CanonicalCbor`] below so Rust, Swift, Zig and C++ ports can
    /// reproduce the same receipt identity.
    pub fn receipt_digest(&self) -> Result<Sha256Digest, CborError> {
        for (field, value) in [
            ("jobId", self.job_id.as_str()),
            ("planId", self.plan_id.as_str()),
            ("stepId", self.step_id.as_str()),
            ("attemptId", self.attempt_id.as_str()),
            ("permitId", self.permit_id.as_str()),
        ] {
            OpaqueId::new(value).map_err(|error| {
                CborError::ModelViolation(format!("{field} is not an OpaqueId: {error}"))
            })?;
        }
        if !self.action_id.is_empty() {
            OpaqueId::new(&self.action_id).map_err(|error| {
                CborError::ModelViolation(format!("actionId is not an OpaqueId: {error}"))
            })?;
        }
        if !matches!(
            self.disposition.as_str(),
            "semanticSuccess" | "confirmedNoEffect" | "confirmedPartialEffect" | "outcomeUnknown"
        ) {
            return Err(CborError::ModelViolation(format!(
                "unknown action disposition {:?}",
                self.disposition
            )));
        }
        if self.evidence_sha256.len() != 32 {
            return Err(CborError::ModelViolation(format!(
                "evidenceSha256 is {} bytes, expected 32",
                self.evidence_sha256.len()
            )));
        }
        if !matches!(
            self.verification_outcome.as_str(),
            "" | "verified" | "typedSkip" | "failed"
        ) {
            return Err(CborError::ModelViolation(format!(
                "unknown verification outcome {:?}",
                self.verification_outcome
            )));
        }
        if !self.strength_is_consistent() {
            return Err(CborError::ModelViolation(
                "verificationStrength is present without a verified outcome".into(),
            ));
        }
        if !self.verification_strength.is_empty()
            && !matches!(
                self.verification_strength.as_str(),
                "fullHash" | "sampledRanges" | "prefixHash" | "semanticOnly"
            )
        {
            return Err(CborError::ModelViolation(format!(
                "unknown verification strength {:?}",
                self.verification_strength
            )));
        }
        for fact in &self.facts {
            OpaqueId::new(&fact.key).map_err(|error| {
                CborError::ModelViolation(format!(
                    "fact key {:?} is not an OpaqueId: {error}",
                    fact.key
                ))
            })?;
        }
        digest_canonical(Domain::ActionReceipt, self)
    }

    /// Reconstructs the exact semantic receipt body stored in a durable
    /// journal. This is deliberately separate from protobuf decoding: the
    /// journal stores the canonical digest body so a restarted daemon can
    /// reproduce both the receipt and its identity without trusting process
    /// memory or protobuf field order.
    pub fn from_canonical_bytes(input: &[u8]) -> Result<Self, CborError> {
        let value = decode_canonical(input)?;
        let map = arkforge_core::CborMap::from_value(&value)
            .ok_or_else(|| receipt_model("receipt body is not a map"))?;
        if map.len() != 15 {
            return Err(receipt_model(format!(
                "receipt body has {} fields, expected 15",
                map.len()
            )));
        }
        if map.u64("schemaVersion") != Some(1) {
            return Err(receipt_model("schemaVersion must be 1"));
        }
        let req_text = |name: &str| {
            map.text(name)
                .map(str::to_owned)
                .ok_or_else(|| receipt_model(format!("{name} must be text")))
        };
        let opt_text = |name: &str| match map.get(name) {
            Some(CborValue::Text(v)) => Ok(v.clone()),
            Some(CborValue::Null) => Ok(String::new()),
            _ => Err(receipt_model(format!("{name} must be text or null"))),
        };
        let (verified_range_start, verified_range_length) = match map.get("verifiedRange") {
            Some(CborValue::Null) => (0, 0),
            Some(v) => {
                let r = arkforge_core::CborMap::from_value(v)
                    .ok_or_else(|| receipt_model("verifiedRange must be a map or null"))?;
                if r.len() != 2 {
                    return Err(receipt_model("verifiedRange must contain start and length"));
                }
                let start = r
                    .u64("start")
                    .ok_or_else(|| receipt_model("start must be unsigned"))?;
                let length = r
                    .u64("length")
                    .ok_or_else(|| receipt_model("length must be unsigned"))?;
                (start, length)
            }
            None => return Err(receipt_model("missing receipt field verifiedRange")),
        };
        let facts = map
            .map("facts")
            .ok_or_else(|| receipt_model("facts must be a map"))?
            .entries()
            .iter()
            .map(|(k, v)| match (k, v) {
                (CborValue::Text(key), CborValue::Text(value)) => Ok(KeyValue {
                    key: key.clone(),
                    value: value.clone(),
                }),
                _ => Err(receipt_model("fact keys and values must be text")),
            })
            .collect::<Result<Vec<_>, _>>()?;

        let receipt = ActionReceiptSummary {
            job_id: req_text("jobId")?,
            plan_id: req_text("planId")?,
            step_id: req_text("stepId")?,
            action_id: opt_text("actionId")?,
            attempt_id: req_text("attemptId")?,
            permit_id: req_text("permitId")?,
            disposition: req_text("disposition")?,
            evidence_sha256: map
                .bytes("evidenceSha256")
                .map(<[u8]>::to_vec)
                .ok_or_else(|| receipt_model("evidenceSha256 must be bytes"))?,
            verification_outcome: opt_text("verificationOutcome")?,
            verification_strength: opt_text("verificationStrength")?,
            verified_range_start,
            verified_range_length,
            typed_skip_reason: opt_text("typedSkipReason")?,
            failure_classification: opt_text("failureClassification")?,
            facts,
        };
        receipt.receipt_digest()?;
        if receipt.to_canonical_bytes()? != input {
            return Err(receipt_model("receipt body is not canonical"));
        }
        Ok(receipt)
    }

    /// A typed skip is never any grade of verified (architecture.md 16.4).
    pub fn strength_is_consistent(&self) -> bool {
        self.verification_strength.is_empty() || self.verification_outcome == "verified"
    }
}

crate::proto_codec!(ActionReceiptSummary {
    1: job_id => string,
    2: plan_id => string,
    3: step_id => string,
    4: action_id => string,
    5: attempt_id => string,
    6: permit_id => string,
    7: disposition => string,
    8: evidence_sha256 => bytes,
    9: verification_outcome => string,
    10: verification_strength => string,
    11: verified_range_start => u64,
    12: verified_range_length => u64,
    13: typed_skip_reason => string,
    14: failure_classification => string,
    15: facts => vec_msg(KeyValue),
});

pub(super) fn receipt_model(message: impl Into<String>) -> CborError {
    CborError::ModelViolation(message.into())
}

impl CanonicalCbor for ActionReceiptSummary {
    fn to_cbor(&self) -> CborValue {
        fn opt(v: &str) -> Option<&str> {
            (!v.is_empty()).then_some(v)
        }
        let facts = CborValue::Map(
            self.facts
                .iter()
                .map(|f| (CborValue::text(&f.key), CborValue::text(&f.value)))
                .collect(),
        );
        let verified_range = if self.verification_outcome.is_empty() {
            CborValue::Null
        } else {
            arkforge_core::cbor_map! {
                "start" => self.verified_range_start,
                "length" => self.verified_range_length,
            }
        };
        arkforge_core::cbor_map! {
            "schemaVersion" => 1u64,
            "jobId" => self.job_id,
            "planId" => self.plan_id,
            "stepId" => self.step_id,
            "actionId" => opt(&self.action_id),
            "attemptId" => self.attempt_id,
            "permitId" => self.permit_id,
            "disposition" => self.disposition,
            "evidenceSha256" => CborValue::bytes(self.evidence_sha256.clone()),
            "verificationOutcome" => opt(&self.verification_outcome),
            "verificationStrength" => opt(&self.verification_strength),
            "verifiedRange" => verified_range,
            "typedSkipReason" => opt(&self.typed_skip_reason),
            "failureClassification" => opt(&self.failure_classification),
            "facts" => facts,
        }
    }
}

/// `JobEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEvent {
    pub job_id: String,
    pub sequence: u64,
    pub kind: JobEventKind,
    pub at_epoch_ms: u64,
    pub journal_record_sha256: Vec<u8>,
    pub job_state: String,
    pub admission: Option<StepAdmissionSnapshot>,
    pub control_request: Option<ManagedControlRequest>,
    pub receipt: Option<ActionReceiptSummary>,
    pub facts: Vec<KeyValue>,
}

impl Default for JobEvent {
    fn default() -> Self {
        JobEvent {
            job_id: String::new(),
            sequence: 0,
            kind: JobEventKind::StateChanged,
            at_epoch_ms: 0,
            journal_record_sha256: Vec::new(),
            job_state: String::new(),
            admission: None,
            control_request: None,
            receipt: None,
            facts: Vec::new(),
        }
    }
}
