use super::*;

pub(super) fn append_stable_observation(
    stable: &mut Vec<u8>,
    source: &str,
    observation: &DeviceObservationView,
) {
    append_stable_field(stable, "observation.source", source.as_bytes());
    append_stable_field(
        stable,
        "observation.id",
        observation.observation_id.as_bytes(),
    );
    append_stable_field(stable, "observation.mode", observation.mode.as_bytes());
    append_stable_field(
        stable,
        "observation.topology",
        observation.topology_sha256.as_bytes(),
    );
    append_stable_field(
        stable,
        "observation.descriptor",
        observation.descriptor_sha256.as_bytes(),
    );
    append_stable_field(
        stable,
        "observation.serial",
        observation.serial_sha256.as_bytes(),
    );
    append_stable_field(
        stable,
        "observation.serial-evidence-kind",
        observation.serial_evidence_kind.as_bytes(),
    );
    append_stable_field(
        stable,
        "observation.identity-strength",
        observation.identity_strength.as_bytes(),
    );
    append_stable_field(
        stable,
        "observation.malformed-descriptor",
        &[u8::from(observation.malformed_descriptor)],
    );
    for fact in &observation.protocol_identity {
        append_stable_field(stable, "observation.fact.key", fact.key.as_bytes());
        append_stable_field(stable, "observation.fact.value", fact.value.as_bytes());
    }
}

pub(super) fn append_stable_field(stable: &mut Vec<u8>, label: &str, value: &[u8]) {
    stable.extend_from_slice(&(label.len() as u64).to_be_bytes());
    stable.extend_from_slice(label.as_bytes());
    stable.extend_from_slice(&(value.len() as u64).to_be_bytes());
    stable.extend_from_slice(value);
}

pub(super) fn recompute_admitted_device_digest(
    snapshot: &StepAdmissionSnapshot,
) -> Result<Sha256Digest, StandaloneError> {
    use arkforge_transport::{
        DeviceObservation, IdentityEvidenceStrength, ProtocolIdentityFact, SerialEvidence,
    };
    let serial_evidence = match snapshot.serial_evidence_kind.as_str() {
        "absent" if snapshot.serial_sha256.is_empty() => SerialEvidence::Absent,
        "descriptor" => SerialEvidence::Descriptor {
            digest: digest_bytes(&snapshot.serial_sha256, "serial digest")?,
        },
        "protocolUnique" => SerialEvidence::ProtocolUnique {
            digest: digest_bytes(&snapshot.serial_sha256, "serial digest")?,
        },
        _ => return Err(permit_invalid("admission serial evidence is malformed")),
    };
    let observation = DeviceObservation {
        observation_id: arkforge_core::ids::ObservationId::new("CLI-ADMISSION-SNAPSHOT")
            .map_err(permit_invalid)?,
        observed_at_epoch_ms: snapshot.observed_at_epoch_ms,
        mode: arkforge_core::DeviceMode::new(&snapshot.observed_mode).map_err(permit_invalid)?,
        topology_digest: digest_bytes(&snapshot.topology_sha256, "topology digest")?,
        descriptor_digest: digest_bytes(&snapshot.descriptor_sha256, "descriptor digest")?,
        serial_evidence,
        protocol_identity: snapshot
            .protocol_identity
            .iter()
            .map(|fact| {
                Ok(ProtocolIdentityFact {
                    key: OpaqueId::new(&fact.key).map_err(permit_invalid)?,
                    value: fact.value.clone(),
                })
            })
            .collect::<Result<Vec<_>, StandaloneError>>()?,
        provider_candidates: Vec::new(),
        identity_strength: IdentityEvidenceStrength::parse(&snapshot.identity_strength)
            .ok_or_else(|| permit_invalid("admission identity strength is unknown"))?,
        malformed_descriptor: snapshot.malformed_descriptor,
    };
    observation.admission_facts_digest().map_err(permit_invalid)
}

pub(super) fn digest_bytes(bytes: &[u8], name: &str) -> Result<Sha256Digest, StandaloneError> {
    if bytes.len() != 32 {
        return Err(permit_invalid(format!("{name} is not 32 bytes")));
    }
    let mut digest = [0u8; 32];
    digest.copy_from_slice(bytes);
    Ok(Sha256Digest::from_bytes(digest))
}

pub(super) fn permit_invalid(error: impl std::fmt::Display) -> StandaloneError {
    StandaloneError::new(
        "PERMIT_INPUT_INVALID",
        format!("Cannot construct an exact step permit: {error}"),
        10,
        false,
    )
}

pub(super) fn persist_binding(
    runtime_dir: &Path,
    binding_id: &str,
    device: &str,
    profile: &str,
    stable_identity: &str,
) -> Result<(), StandaloneError> {
    let root = runtime_dir.join("authority").join("bindings");
    arkforge_platform::ensure_owner_dir(&root)
        .map_err(|e| internal("prepare the authority binding journal", e))?;
    let path = root.join(format!("{binding_id}.binding"));
    let record = format!(
        "schema=arkforge.cli-target-binding/v1\nbinding_id={binding_id}\nrevision=1\ndevice={device}\nprofile={profile}\nstable_identity_sha256={stable_identity}\n"
    );
    if path.exists() {
        let existing = std::fs::read_to_string(&path)
            .map_err(|e| internal("read the durable target binding", e))?;
        if existing != record {
            return Err(StandaloneError::new(
                "TARGET_BINDING_CONFLICT",
                format!("Durable binding {binding_id} disagrees with the current target facts."),
                6,
                false,
            ));
        }
        return Ok(());
    }
    arkforge_platform::create_new_owner_only(&path, record.as_bytes())
        .map_err(|e| internal("commit the durable target binding", e))
}

#[derive(Default)]
struct WireStatus {
    supervisor_pid: u32,
    daemon_pid: u32,
    epoch: u64,
    protocol_major: u32,
    protocol_minor: u32,
    daemon_version: String,
    mechanics_ready: bool,
    active_jobs: u64,
    blockers: Vec<String>,
    authority_support_available: bool,
    hdc_bound: bool,
    hdc_sha256: String,
    hardware_campaign: String,
}

arkforge_ipc::proto_codec!(WireStatus {
    1: supervisor_pid => u32,
    2: daemon_pid => u32,
    3: epoch => u64,
    4: protocol_major => u32,
    5: protocol_minor => u32,
    6: daemon_version => string,
    7: mechanics_ready => bool,
    8: active_jobs => u64,
    9: blockers => vec_string,
    10: authority_support_available => bool,
    11: hdc_bound => bool,
    12: hdc_sha256 => string,
    13: hardware_campaign => string,
});

#[derive(Default)]
struct WireReply {
    disposition: u32,
    code: String,
    message: String,
    payload: Vec<u8>,
    exit_code: u32,
    retryable: bool,
    required_acknowledgements: Vec<String>,
}

arkforge_ipc::proto_codec!(WireReply {
    1: disposition => u32,
    2: code => string,
    3: message => string,
    4: payload => bytes,
    5: exit_code => u32,
    6: retryable => bool,
    7: required_acknowledgements => vec_string,
});

pub(super) fn encode_status(status: &DaemonStatus) -> Vec<u8> {
    WireStatus {
        supervisor_pid: status.supervisor_pid,
        daemon_pid: status.daemon_pid,
        epoch: status.epoch,
        protocol_major: status.protocol_major,
        protocol_minor: status.protocol_minor,
        daemon_version: status.daemon_version.clone(),
        mechanics_ready: status.mechanics_ready,
        active_jobs: status.active_jobs as u64,
        blockers: status.blockers.clone(),
        authority_support_available: status.authority_support_available,
        hdc_bound: status.hdc_bound,
        hdc_sha256: status.hdc_sha256.clone(),
        hardware_campaign: status.hardware_campaign.clone(),
    }
    .encode()
}

pub(super) fn decode_status(input: &[u8]) -> Result<DaemonStatus, StandaloneError> {
    let w = WireStatus::decode(input).map_err(status_decode)?;
    if w.supervisor_pid == 0
        || w.daemon_pid == 0
        || w.epoch == 0
        || w.protocol_major == 0
        || w.daemon_version.is_empty()
    {
        return Err(StandaloneError::new(
            "SUPERVISOR_RESPONSE_INVALID",
            "The authority supervisor returned an incomplete status response.",
            10,
            false,
        ));
    }
    Ok(DaemonStatus {
        supervisor_pid: w.supervisor_pid,
        daemon_pid: w.daemon_pid,
        epoch: w.epoch,
        protocol_major: w.protocol_major,
        protocol_minor: w.protocol_minor,
        daemon_version: w.daemon_version,
        mechanics_ready: w.mechanics_ready,
        authority_support_available: w.authority_support_available,
        hdc_bound: w.hdc_bound,
        hdc_sha256: w.hdc_sha256,
        hardware_campaign: w.hardware_campaign,
        active_jobs: w.active_jobs as usize,
        blockers: w.blockers,
    })
}

pub(super) fn decode_request(input: &[u8]) -> Result<(String, Vec<String>), StandaloneError> {
    let mut command = String::new();
    let mut arguments = Vec::new();
    let mut reader = wire::Reader::new(input);
    while let Some((field, value)) = reader
        .next_field()
        .map_err(|e| internal("decode supervisor request", e))?
    {
        match field {
            1 => command = value.as_str(1).map_err(status_decode)?.to_owned(),
            2 => arguments.push(value.as_str(2).map_err(status_decode)?.to_owned()),
            _ => {}
        }
    }
    if command.is_empty() {
        return Err(StandaloneError::new(
            "SUPERVISOR_REQUEST_INVALID",
            "The supervisor request contains no command.",
            2,
            false,
        ));
    }
    Ok((command, arguments))
}

pub(super) fn write_reply(
    stream: &mut LocalStream,
    result: Result<Vec<u8>, StandaloneError>,
) -> Result<(), StandaloneError> {
    let reply = match result {
        Ok(payload) => WireReply {
            disposition: 1,
            payload,
            ..WireReply::default()
        },
        Err(error) => WireReply {
            disposition: 2,
            code: error.code,
            message: error.message,
            exit_code: error.exit_code as u32,
            retryable: error.retryable,
            required_acknowledgements: error.required_acknowledgements,
            ..WireReply::default()
        },
    };
    write_frame(stream, &reply.encode()).map_err(|e| internal("write supervisor response", e))
}

pub(super) fn decode_reply(input: &[u8]) -> Result<Vec<u8>, StandaloneError> {
    let r = WireReply::decode(input).map_err(status_decode)?;
    match r.disposition {
        1 => Ok(r.payload),
        2 if !r.code.is_empty() => {
            Err(
                StandaloneError::new(r.code, r.message, r.exit_code as i32, r.retryable)
                    .with_required_acknowledgements(r.required_acknowledgements),
            )
        }
        _ => Err(StandaloneError::new(
            "SUPERVISOR_RESPONSE_INVALID",
            "The authority supervisor returned an incomplete response envelope.",
            10,
            false,
        )),
    }
}

pub(super) fn status_decode(error: impl std::fmt::Display) -> StandaloneError {
    StandaloneError::new(
        "SUPERVISOR_RESPONSE_INVALID",
        format!("The authority supervisor response is invalid: {error}"),
        10,
        false,
    )
}

/// Creates the per-user runtime root and applies the host owner-only boundary.
/// Offline artifact import uses this before the daemon exists so the runtime
/// storage inherits owner-only permissions.
pub fn prepare_storage(runtime_dir: &Path) -> Result<(), StandaloneError> {
    std::fs::create_dir_all(runtime_dir)
        .map_err(|error| internal("create the runtime directory", error))?;
    protect_path(runtime_dir, true)
        .map_err(|error| internal("protect the runtime directory", error))
}

pub(super) fn prepare_runtime(runtime_dir: &Path) -> Result<(), StandaloneError> {
    prepare_storage(runtime_dir)
}

pub(super) fn fresh_pairing(runtime_dir: &Path) -> Result<(u64, Vec<u8>), StandaloneError> {
    let mut secret = [0u8; 32];
    fill_random(&mut secret)
        .map_err(|error| internal("read host randomness for pairing", error))?;
    let authority = runtime_dir.join("authority");
    std::fs::create_dir_all(&authority)
        .map_err(|error| internal("create pairing epoch journal", error))?;
    protect_path(&authority, true)
        .map_err(|error| internal("protect pairing epoch journal", error))?;
    let path = authority.join("pairing-epoch");
    let previous = if path.exists() {
        std::fs::read_to_string(&path)
            .map_err(|error| internal("read pairing epoch journal", error))?
            .trim()
            .parse::<u64>()
            .map_err(|_| {
                internal(
                    "decode pairing epoch journal",
                    "epoch is not an unsigned integer",
                )
            })?
    } else {
        0
    };
    let epoch = previous.checked_add(1).ok_or_else(|| {
        StandaloneError::new(
            "PAIRING_EPOCH_EXHAUSTED",
            "The durable pairing epoch cannot advance; this runtime must not execute.",
            10,
            false,
        )
    })?;
    let transaction_id = &sha256(&secret).to_hex()[..16];
    let temporary = authority.join(format!(
        ".pairing-epoch.{}.{}.tmp",
        std::process::id(),
        transaction_id
    ));
    let mut journal = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| internal("create pairing epoch transaction", error))?;
    protect_path(&temporary, false)
        .map_err(|error| internal("protect pairing epoch transaction", error))?;
    journal
        .write_all(epoch.to_string().as_bytes())
        .and_then(|_| journal.sync_all())
        .map_err(|error| internal("commit pairing epoch bytes", error))?;
    replace_file(&temporary, &path).map_err(|error| internal("publish pairing epoch", error))?;
    sync_directory(&authority).map_err(|error| internal("sync pairing epoch directory", error))?;
    Ok((epoch, secret.to_vec()))
}
