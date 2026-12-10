use super::*;
use arkforge_ipc::proto_codec;
use arkforge_platform::{atomic_write_owner_only, create_new_owner_only, ensure_owner_dir};

proto_codec!(ActiveTargetLineage {
    1: plan_id => string,
    2: current_device_id => string,
    3: current_stable_identity_sha256 => bytes,
    4: topology_sha256 => string,
    5: revision => u64,
});

proto_codec!(AuthorityPlanRecord {
    1: plan => req_msg(ExecutablePlan),
    2: binding_id => string,
    3: stable_identity_sha256 => bytes,
    4: device_id => string,
    5: profile_id => string,
    6: supersedes_job_id => string,
    7: topology_sha256 => string,
    8: toolchain_id => string,
});

pub(super) fn job_lineage_path(runtime_dir: &Path, job_id: &str) -> PathBuf {
    runtime_dir
        .join("authority")
        .join("jobs")
        .join(format!("{}.binding", sha256(job_id.as_bytes())))
}

pub(super) fn persist_job_lineage(
    runtime_dir: &Path,
    job_id: &str,
    lineage: &ActiveTargetLineage,
) -> Result<(), StandaloneError> {
    let path = job_lineage_path(runtime_dir, job_id);
    let root = path.parent().expect("job lineage path has parent");
    ensure_owner_dir(root).map_err(|e| internal("prepare the authority job journal", e))?;
    if path.exists() {
        let existing = load_job_lineage(runtime_dir, job_id)?;
        if existing.revision > lineage.revision {
            return Err(StandaloneError::new(
                "TARGET_LINEAGE_STALE",
                "A stale target-lineage revision cannot replace newer durable evidence.",
                6,
                false,
            ));
        }
        if existing.revision == lineage.revision {
            if existing == *lineage {
                return Ok(());
            }
            return Err(StandaloneError::new(
                "TARGET_LINEAGE_CONFLICT",
                "The same target-lineage revision already names different facts.",
                6,
                false,
            ));
        }
    }
    atomic_write_owner_only(&path, &lineage.encode())
        .map_err(|e| internal("publish target-lineage revision", e))
}

pub(super) fn load_job_lineage(
    runtime_dir: &Path,
    job_id: &str,
) -> Result<ActiveTargetLineage, StandaloneError> {
    let encoded = std::fs::read(job_lineage_path(runtime_dir, job_id))
        .map_err(|e| internal("read the authority job lineage", e))?;
    let lineage = ActiveTargetLineage::decode(&encoded).map_err(status_decode)?;
    if lineage.plan_id.is_empty()
        || lineage.current_device_id.is_empty()
        || lineage.current_stable_identity_sha256.len() != 32
        || lineage.topology_sha256.is_empty()
        || lineage.revision == 0
    {
        return Err(StandaloneError::new(
            "TARGET_LINEAGE_INVALID",
            "The durable target lineage is incomplete.",
            10,
            false,
        ));
    }
    Ok(lineage)
}

pub(super) fn encode_authority_plan(record: &AuthorityPlanRecord) -> Vec<u8> {
    record.encode()
}

pub(super) fn persist_authority_plan(
    runtime_dir: &Path,
    record: &AuthorityPlanRecord,
) -> Result<(), StandaloneError> {
    let path = authority_plan_path(runtime_dir, &record.plan.plan_id);
    let root = path.parent().expect("plan path has parent");
    ensure_owner_dir(root).map_err(|e| internal("prepare the authority plan journal", e))?;
    let encoded = record.encode();
    if path.exists() {
        let existing =
            std::fs::read(&path).map_err(|e| internal("read the authority plan journal", e))?;
        if existing != encoded {
            return Err(StandaloneError::new(
                "PLAN_STATE_CONFLICT",
                format!(
                    "Authority plan {} already exists with different bytes.",
                    record.plan.plan_id
                ),
                6,
                false,
            ));
        }
        return Ok(());
    }
    create_new_owner_only(&path, &encoded)
        .map_err(|e| internal("commit the authority plan journal", e))
}

pub(super) fn load_authority_plan(
    runtime_dir: &Path,
    plan_id: &str,
) -> Result<AuthorityPlanRecord, StandaloneError> {
    let path = authority_plan_path(runtime_dir, plan_id);
    let encoded = std::fs::read(&path).map_err(|error| {
        StandaloneError::new(
            "PLAN_NOT_FOUND",
            format!(
                "Cannot read authority plan {plan_id} at {}: {error}",
                path.display()
            ),
            5,
            false,
        )
    })?;
    let record = AuthorityPlanRecord::decode(&encoded).map_err(status_decode)?;
    if record.plan.plan_id != plan_id
        || record.binding_id.is_empty()
        || record.stable_identity_sha256.len() != 32
        || record.topology_sha256.is_empty()
        || record.toolchain_id.is_empty()
    {
        return Err(StandaloneError::new(
            "PLAN_STATE_INVALID",
            format!("Authority plan journal for {plan_id} is incomplete or mismatched."),
            10,
            false,
        ));
    }
    Ok(record)
}

pub(super) fn drive_active_jobs(
    runtime_dir: &Path,
    epoch: u64,
    pairing: &ControllerPairingSecret,
    mut hdc: Option<&mut HdcControlPort>,
    cursors: &mut BTreeMap<String, u64>,
    target_lineages: &mut BTreeMap<String, ActiveTargetLineage>,
) -> Result<(), StandaloneError> {
    let mut public = PublicClient::connect(runtime_dir)?;
    recovery::finalize(runtime_dir, &mut public)?;
    let active = public
        .job_list()?
        .into_iter()
        .filter(|job| !job.terminal)
        .collect::<Vec<_>>();
    if active.is_empty() {
        return Ok(());
    }
    let mut controller = ControllerClient::connect(runtime_dir)?;
    for job in active {
        let mut cursor = *cursors.get(&job.job_id).unwrap_or(&0);
        let events = controller.job_events(&job.job_id, cursor)?;
        for event in events {
            match event.kind {
                JobEventKind::StepAdmissionRequested => {
                    let snapshot = event.admission.as_ref().ok_or_else(|| {
                        StandaloneError::new(
                            "ADMISSION_EVENT_INVALID",
                            "A stepAdmissionRequested event contains no admission snapshot.",
                            10,
                            false,
                        )
                    })?;
                    answer_admission(
                        runtime_dir,
                        epoch,
                        pairing,
                        &mut public,
                        &mut controller,
                        snapshot,
                        target_lineages,
                    )?;
                }
                JobEventKind::ManagedControlRequested => {
                    let request = event.control_request.as_ref().ok_or_else(|| {
                        StandaloneError::new(
                            "CONTROL_EVENT_INVALID",
                            "A managedControlRequested event contains no typed request.",
                            10,
                            false,
                        )
                    })?;
                    if let Some(port) = hdc.as_deref_mut() {
                        let record = load_authority_plan(runtime_dir, &job.plan_id)?;
                        if let Err(error) = recovery::before_effect(
                            runtime_dir,
                            &mut public,
                            &mut controller,
                            &record,
                            &job.job_id,
                        ) {
                            submit_control_refusal(&mut controller, request, &error.message)?;
                            cursor = event.sequence;
                            cursors.insert(job.job_id.clone(), cursor);
                            continue;
                        }
                        let lineage = match target_lineages.get(&job.job_id) {
                            Some(lineage) => lineage.clone(),
                            None => {
                                let loaded = load_job_lineage(runtime_dir, &job.job_id)?;
                                target_lineages.insert(job.job_id.clone(), loaded.clone());
                                loaded
                            }
                        };
                        if lineage.plan_id != record.plan.plan_id
                            || lineage.topology_sha256 != record.topology_sha256
                        {
                            return Err(StandaloneError::new(
                                "TARGET_LINEAGE_CONFLICT",
                                "The active target lineage does not belong to the job's sealed plan.",
                                6,
                                false,
                            ));
                        }
                        let result = port.perform(
                            &mut public,
                            request,
                            &ControlContext {
                                current_device_id: lineage.current_device_id.clone(),
                                profile_id: record.profile_id.clone(),
                                authority_stable_identity_sha256: digest_bytes(
                                    &record.stable_identity_sha256,
                                    "authority stable identity",
                                )?
                                .to_hex(),
                                topology_sha256: lineage.topology_sha256.clone(),
                            },
                        );
                        if result.receipt.accepted
                            && let Some(rebound) = result.rebound_observation
                        {
                            let current_stable = current_stable_identity(
                                &mut public,
                                &rebound.observation_id,
                                &record.profile_id,
                            )?;
                            let advanced = ActiveTargetLineage {
                                plan_id: lineage.plan_id,
                                current_device_id: rebound.observation_id,
                                current_stable_identity_sha256: current_stable.as_bytes().to_vec(),
                                topology_sha256: lineage.topology_sha256,
                                revision: lineage.revision.saturating_add(1),
                            };
                            persist_job_lineage(runtime_dir, &job.job_id, &advanced)?;
                            target_lineages.insert(job.job_id.clone(), advanced);
                        }
                        submit_control_receipt(&mut controller, &result.receipt)?;
                    } else {
                        submit_control_refusal(
                            &mut controller,
                            request,
                            "No exact HDC executable is bound to this authority runtime.",
                        )?;
                    }
                }
                _ => {}
            }
            cursor = event.sequence;
            cursors.insert(job.job_id.clone(), cursor);
        }
    }
    Ok(())
}

pub(super) fn submit_control_receipt(
    controller: &mut ControllerClient,
    receipt: &SubmitManagedControlReceiptRequest,
) -> Result<(), StandaloneError> {
    let outcome = controller.submit_control_receipt(receipt)?;
    if !outcome.accepted {
        return Err(StandaloneError::new(
            outcome.rejection_code,
            outcome.rejection_message,
            3,
            false,
        ));
    }
    Ok(())
}
