//! Controller-socket client used only by the persistent authority supervisor.
//!
//! Short-lived `arkforge` commands never construct this type.

use crate::{
    CONTROLLER_PROFILE, ClientError, DeviceObservationView, PublicRuntimeInfo, Session,
    encode_strings,
};
use arkforge_ipc::messages::{
    ImportArtifactRequest, ImportArtifactResponse, InspectArtifactResponse, JobEvent,
    MaterializePlanResponse, SubmissionOutcome, SubmitManagedControlReceiptRequest,
    SubmitStepPermitRequest,
};
use arkforge_ipc::{Api, wire};
use std::fs::File;
use std::path::Path;
use std::time::Duration;

#[derive(Debug)]
pub struct ControllerClient(Session);

#[derive(Debug, Clone)]
pub struct MaterializeInput<'a> {
    pub intent: &'a str,
    pub artifact_id: &'a str,
    pub profile_id: &'a str,
    pub device_id: &'a str,
    pub toolchain_id: &'a str,
    pub authority_namespace: &'a str,
    pub binding_id: &'a str,
    pub binding_revision: u64,
    pub stable_identity_sha256: &'a [u8],
    pub execution_purpose: &'a str,
    pub authority_support_key_sha256: &'a [u8],
    pub authority_support_state: &'a str,
    pub authority_support_detail: &'a str,
}

impl MaterializeInput<'_> {
    fn encode(&self) -> Vec<u8> {
        let mut p = Vec::new();
        wire::write_string(&mut p, 1, self.artifact_id);
        wire::write_string(&mut p, 2, self.profile_id);
        wire::write_string(&mut p, 3, self.device_id);
        wire::write_string(&mut p, 4, self.intent);
        wire::write_string(&mut p, 5, self.toolchain_id);
        wire::write_string(&mut p, 6, self.authority_namespace);
        wire::write_string(&mut p, 7, self.binding_id);
        wire::write_uint64(&mut p, 8, self.binding_revision);
        wire::write_bytes(&mut p, 9, self.stable_identity_sha256);
        wire::write_string(&mut p, 10, self.execution_purpose);
        wire::write_bytes(&mut p, 11, self.authority_support_key_sha256);
        wire::write_string(&mut p, 12, self.authority_support_state);
        wire::write_string(&mut p, 13, self.authority_support_detail);
        p
    }
}

impl ControllerClient {
    /// Per-read idle timeout for archive import/inspection replies.
    pub const MATERIALIZATION_READ_TIMEOUT: Duration = Duration::from_secs(900);

    pub fn connect(runtime_dir: &Path) -> Result<Self, ClientError> {
        Session::connect(CONTROLLER_PROFILE, runtime_dir, None).map(Self)
    }

    pub fn connect_with_read_timeout(
        runtime_dir: &Path,
        timeout: Duration,
    ) -> Result<Self, ClientError> {
        Session::connect(CONTROLLER_PROFILE, runtime_dir, Some(timeout)).map(Self)
    }

    pub fn runtime_info(&self) -> &PublicRuntimeInfo {
        self.0.runtime_info()
    }

    pub fn artifact_show(
        &mut self,
        artifact_id: &str,
    ) -> Result<InspectArtifactResponse, ClientError> {
        let payload = self
            .0
            .call(Api::InspectArtifact, encode_strings(&[artifact_id]))?;
        InspectArtifactResponse::decode(&payload)
            .map_err(|e| CONTROLLER_PROFILE.invalid("Cannot decode inspectArtifact", e))
    }

    pub fn device_list(&mut self) -> Result<Vec<DeviceObservationView>, ClientError> {
        crate::public::decode_observations(&self.0.call(Api::DiscoverDevices, Vec::new())?)
    }

    pub fn import_artifact(
        &mut self,
        path: &Path,
        expected_sha256: &str,
    ) -> Result<ImportArtifactResponse, ClientError> {
        let mut file = File::open(path)
            .map_err(|e| CONTROLLER_PROFILE.io(format!("Cannot open the artifact: {e}")))?;
        let metadata = file
            .metadata()
            .map_err(|e| CONTROLLER_PROFILE.io(format!("Cannot read the artifact size: {e}")))?;
        if !metadata.is_file() {
            return Err(ClientError::new(
                "INVALID_ARTIFACT_FILE",
                "The artifact must be a regular file.",
                2,
                false,
            ));
        }
        let header = ImportArtifactRequest {
            expected_size_bytes: metadata.len(),
            expected_sha256: expected_sha256.to_owned(),
        };
        let response = self.0.exchange(
            Api::ImportArtifact,
            header.encode(),
            Some((&mut file, metadata.len())),
        )?;
        ImportArtifactResponse::decode(&response)
            .map_err(|e| CONTROLLER_PROFILE.invalid("Cannot decode importArtifact", e))
    }

    pub fn materialize_plan(
        &mut self,
        input: &MaterializeInput<'_>,
    ) -> Result<MaterializePlanResponse, ClientError> {
        let response = self.0.call(Api::MaterializePlan, input.encode())?;
        MaterializePlanResponse::decode(&response)
            .map_err(|e| CONTROLLER_PROFILE.invalid("Cannot decode materializePlan", e))
    }

    pub fn start_execution(
        &mut self,
        plan_id: &str,
        plan_sha256: &str,
        execution_purpose: &str,
        controller_session_id: &str,
    ) -> Result<String, ClientError> {
        let response = self.0.call(
            Api::StartExecution,
            encode_strings(&[
                plan_id,
                plan_sha256,
                execution_purpose,
                controller_session_id,
            ]),
        )?;
        first_string(&response, 1, "Cannot decode startExecution job id")
    }

    pub fn job_events(
        &mut self,
        job_id: &str,
        after_sequence: u64,
    ) -> Result<Vec<JobEvent>, ClientError> {
        self.0.job_events(job_id, after_sequence, false)
    }

    pub fn cancel(&mut self, job_id: &str, expected_sequence: u64) -> Result<String, ClientError> {
        let mut payload = encode_strings(&[job_id]);
        wire::write_uint64(&mut payload, 2, expected_sequence);
        let response = self.0.call(Api::CancelJob, payload)?;
        first_string(&response, 1, "Cannot decode cancelJob state")
    }

    pub fn reconcile(&mut self, job_id: &str) -> Result<Vec<u8>, ClientError> {
        self.0.call(Api::ReconcileJob, encode_strings(&[job_id]))
    }

    pub fn plan_superseding_recovery(&mut self, job_id: &str) -> Result<Vec<u8>, ClientError> {
        self.0
            .call(Api::PlanSupersedingRecovery, encode_strings(&[job_id]))
    }

    pub fn assess_recovery_candidate(
        &mut self,
        job_id: &str,
        plan_id: &str,
        plan_sha256: &str,
    ) -> Result<arkforge_ipc::recovery::SupersedingRecoveryAssessment, ClientError> {
        let response = self.0.call(
            Api::PlanSupersedingRecovery,
            encode_strings(&[job_id, plan_id, plan_sha256]),
        )?;
        arkforge_ipc::recovery::SupersedingRecoveryAssessment::decode(&response).map_err(|e| {
            CONTROLLER_PROFILE.invalid("Cannot decode recovery candidate assessment", e)
        })
    }

    pub fn submit_permit(
        &mut self,
        submission: &SubmitStepPermitRequest,
    ) -> Result<SubmissionOutcome, ClientError> {
        let response = self.0.call(Api::SubmitStepPermit, submission.encode())?;
        SubmissionOutcome::decode(&response)
            .map_err(|e| CONTROLLER_PROFILE.invalid("Cannot decode submitStepPermit", e))
    }

    pub fn submit_control_receipt(
        &mut self,
        receipt: &SubmitManagedControlReceiptRequest,
    ) -> Result<SubmissionOutcome, ClientError> {
        let response = self
            .0
            .call(Api::SubmitManagedControlReceipt, receipt.encode())?;
        SubmissionOutcome::decode(&response)
            .map_err(|e| CONTROLLER_PROFILE.invalid("Cannot decode submitManagedControlReceipt", e))
    }
}

fn first_string(payload: &[u8], field: u32, context: &str) -> Result<String, ClientError> {
    let mut reader = wire::Reader::new(payload);
    while let Some((found, value)) = reader
        .next_field()
        .map_err(|e| CONTROLLER_PROFILE.invalid(context, e))?
    {
        if found == field {
            return Ok(value
                .as_str(field)
                .map_err(|e| CONTROLLER_PROFILE.invalid(context, e))?
                .to_owned());
        }
    }
    Err(CONTROLLER_PROFILE.invalid(context, "required field is missing"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream_artifact;
    use arkforge_ipc::framing::read_frame;

    #[test]
    fn a_changed_artifact_size_never_sends_a_successful_terminator() {
        let mut frames = Vec::new();
        let error = stream_artifact(
            &mut frames,
            &mut b"short".as_slice(),
            10,
            CONTROLLER_PROFILE,
        )
        .unwrap_err();
        assert_eq!(error.code, "CONTROLLER_IO_FAILED");
        assert!(frames.is_empty());

        let error = stream_artifact(&mut frames, &mut b"grew".as_slice(), 3, CONTROLLER_PROFILE)
            .unwrap_err();
        assert_eq!(error.code, "CONTROLLER_IO_FAILED");
        let mut reader = frames.as_slice();
        assert_eq!(read_frame(&mut reader).unwrap(), Some(b"gre".to_vec()));
        assert_eq!(read_frame(&mut reader).unwrap(), None);
    }

    #[test]
    fn materialize_production_encoder_matches_swift_golden() {
        let input = MaterializeInput {
            intent: "fullRestore",
            artifact_id: "A",
            profile_id: "P",
            device_id: "O",
            toolchain_id: "T",
            authority_namespace: "N",
            binding_id: "B",
            binding_revision: 7,
            stable_identity_sha256: &[0xaa, 0xbb],
            execution_purpose: "primary",
            authority_support_key_sha256: &[0xde, 0xad],
            authority_support_state: "hardwareCampaign",
            authority_support_detail: "AFA-AC-8",
        };
        let hex: String = input.encode().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "0a01411201501a014f220b66756c6c526573746f72652a015432014e3a014240074a02aabb52077072696d6172795a02dead6210686172647761726543616d706169676e6a084146412d41432d38"
        );
    }
}
