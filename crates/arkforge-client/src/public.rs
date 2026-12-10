//! Typed client for ArkForge's public, read-only local endpoint.
//!
//! The canonical CLI derives `public.sock` from one runtime directory. It does
//! not accept an arbitrary socket path and it never opens the controller
//! authority surface.

use crate::{PUBLIC_PROFILE, Session, decode_repeated_messages, encode_strings};
use arkforge_ipc::messages::{
    Assessment, InspectArtifactResponse, JobEvent, JobSummary, KeyValue, MaterializePlanResponse,
};
use arkforge_ipc::{Api, proto_codec, wire};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientError {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub retryable: bool,
}

/// Compatibility name retained for existing CLI consumers.
pub type PublicClientError = ClientError;

impl ClientError {
    pub(crate) fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        exit_code: i32,
        retryable: bool,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            retryable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceObservationView {
    pub observation_id: String,
    pub observed_at_epoch_ms: u64,
    pub mode: String,
    pub topology_sha256: String,
    pub descriptor_sha256: String,
    pub identity_strength: String,
    pub malformed_descriptor: bool,
    pub protocol_identity: Vec<KeyValue>,
    /// Domain-separated digest only; raw descriptor serial/connect key is never exposed publicly.
    pub serial_sha256: String,
    pub serial_evidence_kind: String,
}

proto_codec!(DeviceObservationView {
    1: observation_id => string,
    2: observed_at_epoch_ms => u64,
    3: mode => string,
    4: topology_sha256 => string,
    5: descriptor_sha256 => string,
    6: identity_strength => string,
    7: malformed_descriptor => bool,
    8: protocol_identity => vec_msg(KeyValue),
    9: serial_sha256 => string,
    10: serial_evidence_kind => string,
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceProbeView {
    pub observation: DeviceObservationView,
    pub protocol_facts: Vec<KeyValue>,
    pub profile_id: String,
    pub facts_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryGuideView {
    pub job_id: String,
    pub original_state: String,
    pub original_outcome_immutable: bool,
    pub automatic_replay_forbidden: bool,
    pub actions: Vec<String>,
    pub complete_overwrite_supported: bool,
    pub contract_id: String,
    pub contract_version: String,
    pub contract_sha256: String,
}

proto_codec!(RecoveryGuideView {
    1: job_id => string,
    2: original_state => string,
    3: original_outcome_immutable => bool,
    4: automatic_replay_forbidden => bool,
    5: actions => vec_string,
    6: complete_overwrite_supported => bool,
    7: contract_id => string,
    8: contract_version => string,
    9: contract_sha256 => string,
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRuntimeInfo {
    pub protocol_major: u32,
    pub protocol_minor: u32,
    pub daemon_version: String,
    pub execution_ready: bool,
    pub execution_blockers: Vec<String>,
    pub toolchain_id: String,
    pub toolchain_sha256: String,
}

#[derive(Debug)]
pub struct PublicClient(Session);

impl PublicClient {
    pub fn connect(runtime_dir: &Path) -> Result<Self, ClientError> {
        Session::connect(PUBLIC_PROFILE, runtime_dir, None).map(Self)
    }

    /// Bounds idle reads on a separate inspection/assessment connection.
    pub fn connect_with_read_timeout(
        runtime_dir: &Path,
        timeout: Duration,
    ) -> Result<Self, ClientError> {
        Session::connect(PUBLIC_PROFILE, runtime_dir, Some(timeout)).map(Self)
    }

    pub fn runtime_info(&self) -> &PublicRuntimeInfo {
        self.0.runtime_info()
    }

    pub fn set_timeout(&mut self, timeout: Option<Duration>) -> Result<(), ClientError> {
        self.0.set_timeout(timeout)
    }

    pub fn device_list(&mut self) -> Result<Vec<DeviceObservationView>, ClientError> {
        let payload = self.0.call(Api::DiscoverDevices, Vec::new())?;
        decode_observations(&payload)
    }

    pub fn device_probe(
        &mut self,
        device_id: &str,
        profile_id: &str,
    ) -> Result<DeviceProbeView, ClientError> {
        let payload = self
            .0
            .call(Api::ProbeDevice, encode_strings(&[device_id, profile_id]))?;
        decode_probe(&payload)
    }

    pub fn artifact_show(
        &mut self,
        artifact_id: &str,
    ) -> Result<InspectArtifactResponse, ClientError> {
        let payload = self
            .0
            .call(Api::InspectArtifact, encode_strings(&[artifact_id]))?;
        InspectArtifactResponse::decode(&payload)
            .map_err(|e| PUBLIC_PROFILE.invalid("Invalid artifact manifest", e))
    }

    pub fn flash_assess(
        &mut self,
        artifact_id: &str,
        profile_id: &str,
        device_id: &str,
    ) -> Result<Assessment, ClientError> {
        let request = encode_public_assessment(artifact_id, profile_id, device_id);
        let payload = self.0.call(Api::MaterializePlan, request)?;
        match MaterializePlanResponse::decode(&payload)
            .map_err(|e| PUBLIC_PROFILE.invalid("Invalid flash assessment", e))?
        {
            MaterializePlanResponse::Assessment(assessment) => Ok(assessment),
            MaterializePlanResponse::Plan(_) => Err(ClientError::new(
                "PUBLIC_ASSESSMENT_VIOLATION",
                "The public runtime returned an executable plan to a read-only client.",
                10,
                false,
            )),
        }
    }

    pub fn job_list(&mut self) -> Result<Vec<JobSummary>, ClientError> {
        let payload = self.0.call(Api::ListJobs, Vec::new())?;
        decode_repeated_messages(
            &payload,
            1,
            "Invalid job summary",
            PUBLIC_PROFILE,
            JobSummary::decode,
        )
    }

    pub fn job_show(&mut self, job_id: &str) -> Result<JobSummary, ClientError> {
        let payload = self.0.call(Api::GetJob, encode_strings(&[job_id]))?;
        let mut summaries = decode_repeated_messages(
            &payload,
            1,
            "Invalid job summary",
            PUBLIC_PROFILE,
            JobSummary::decode,
        )?;
        if summaries.len() != 1 {
            return Err(ClientError::new(
                "IPC_RESPONSE_INVALID",
                format!(
                    "getJob returned {} summaries; exactly one is required.",
                    summaries.len()
                ),
                10,
                false,
            ));
        }
        Ok(summaries.remove(0))
    }

    pub fn job_events(
        &mut self,
        job_id: &str,
        after_sequence: u64,
    ) -> Result<Vec<JobEvent>, ClientError> {
        self.0.job_events(job_id, after_sequence, true)
    }

    pub fn recovery_guide(&mut self, job_id: &str) -> Result<RecoveryGuideView, ClientError> {
        let payload = self
            .0
            .call(Api::GetRecoveryGuide, encode_strings(&[job_id]))?;
        decode_recovery_guide(&payload)
    }
}

pub(crate) fn decode_observations(
    payload: &[u8],
) -> Result<Vec<DeviceObservationView>, ClientError> {
    let items = decode_repeated_messages(
        payload,
        1,
        "Invalid device observation",
        PUBLIC_PROFILE,
        DeviceObservationView::decode,
    )?;
    if items.iter().any(|o| o.observation_id.is_empty()) {
        return Err(ClientError::new(
            "IPC_RESPONSE_INVALID",
            "A device observation has no observation_id.",
            10,
            false,
        ));
    }
    Ok(items)
}

fn decode_observation(payload: &[u8]) -> Result<DeviceObservationView, ClientError> {
    let observation = DeviceObservationView::decode(payload)
        .map_err(|e| PUBLIC_PROFILE.invalid("Invalid device observation", e))?;
    if observation.observation_id.is_empty() {
        return Err(ClientError::new(
            "IPC_RESPONSE_INVALID",
            "A device observation has no observation_id.",
            10,
            false,
        ));
    }
    Ok(observation)
}

fn decode_probe(payload: &[u8]) -> Result<DeviceProbeView, ClientError> {
    let mut observation = None;
    let mut protocol_facts = Vec::new();
    let mut profile_id = String::new();
    let mut facts_sha256 = String::new();
    let mut reader = wire::Reader::new(payload);
    while let Some((field, value)) = reader
        .next_field()
        .map_err(|e| PUBLIC_PROFILE.invalid("Invalid device probe", e))?
    {
        match field {
            1 => {
                observation =
                    Some(decode_observation(value.as_bytes().map_err(|e| {
                        PUBLIC_PROFILE.invalid("Invalid probed observation", e)
                    })?)?)
            }
            2 => protocol_facts.push(
                KeyValue::decode(
                    value
                        .as_bytes()
                        .map_err(|e| PUBLIC_PROFILE.invalid("Invalid probe fact", e))?,
                )
                .map_err(|e| PUBLIC_PROFILE.invalid("Invalid probe fact", e))?,
            ),
            3 => {
                profile_id = value
                    .as_str(field)
                    .map_err(|e| PUBLIC_PROFILE.invalid("Invalid probe profile", e))?
                    .to_owned()
            }
            4 => {
                facts_sha256 = value
                    .as_str(field)
                    .map_err(|e| PUBLIC_PROFILE.invalid("Invalid probe facts digest", e))?
                    .to_owned()
            }
            _ => {}
        }
    }
    Ok(DeviceProbeView {
        observation: observation.ok_or_else(|| {
            ClientError::new(
                "IPC_RESPONSE_INVALID",
                "The device probe has no observation.",
                10,
                false,
            )
        })?,
        protocol_facts,
        profile_id,
        facts_sha256,
    })
}

fn decode_recovery_guide(payload: &[u8]) -> Result<RecoveryGuideView, ClientError> {
    let guide = RecoveryGuideView::decode(payload)
        .map_err(|e| PUBLIC_PROFILE.invalid("Invalid recovery guide", e))?;
    if guide.job_id.is_empty() {
        return Err(ClientError::new(
            "IPC_RESPONSE_INVALID",
            "The recovery guide has no job_id.",
            10,
            false,
        ));
    }
    Ok(guide)
}

fn encode_public_assessment(artifact_id: &str, profile_id: &str, device_id: &str) -> Vec<u8> {
    encode_strings(&[artifact_id, profile_id, device_id, "fullRestore"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_assessment_production_encoder_matches_wire_schema() {
        let hex: String = encode_public_assessment("A", "P", "O")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hex, "0a01411201501a014f220b66756c6c526573746f7265");
    }

    #[test]
    fn observation_decoder_preserves_agent_visible_identity_evidence() {
        let encoded = DeviceObservationView {
            observation_id: "OBS-1".into(),
            observed_at_epoch_ms: 42,
            mode: "loader".into(),
            topology_sha256: "topology".into(),
            descriptor_sha256: "descriptor".into(),
            identity_strength: "serialAndTopology".into(),
            malformed_descriptor: false,
            protocol_identity: vec![KeyValue {
                key: "usbVendorId".into(),
                value: "2207".into(),
            }],
            serial_sha256: "serial-digest".into(),
            serial_evidence_kind: "descriptor".into(),
        }
        .encode();
        let decoded = decode_observation(&encoded).unwrap();
        assert_eq!(decoded.observation_id, "OBS-1");
        assert_eq!(decoded.protocol_identity[0].key, "usbVendorId");
        assert_eq!(decoded.protocol_identity[0].value, "2207");
        assert_eq!(decoded.serial_sha256, "serial-digest");
        assert_eq!(decoded.serial_evidence_kind, "descriptor");
    }

    #[test]
    fn recovery_decoder_carries_no_replay_guards_and_contract_identity() {
        let encoded = RecoveryGuideView {
            job_id: "JOB-1".into(),
            original_state: "outcomeUnknown".into(),
            original_outcome_immutable: true,
            automatic_replay_forbidden: true,
            actions: vec!["do not replay".into()],
            complete_overwrite_supported: true,
            contract_id: "complete-overwrite".into(),
            contract_version: "1".into(),
            contract_sha256: "contract-digest".into(),
        }
        .encode();
        let decoded = decode_recovery_guide(&encoded).unwrap();
        assert!(decoded.original_outcome_immutable);
        assert!(decoded.automatic_replay_forbidden);
        assert_eq!(decoded.contract_id, "complete-overwrite");
        assert_eq!(decoded.contract_version, "1");
        assert_eq!(decoded.contract_sha256, "contract-digest");
    }
}
