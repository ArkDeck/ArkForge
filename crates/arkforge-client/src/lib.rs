//! Typed clients for the versioned local ArkForge protocol.
//!
//! This crate is intentionally below every product authority. It knows how to
//! negotiate, frame and decode ArkForge IPC, but it cannot decide whether a
//! destructive step is authorized and does not depend on `arkforged`.

#![forbid(unsafe_code)]

mod controller;
mod public;

pub use controller::{ControllerClient, MaterializeInput};
pub use public::{
    ClientError, DeviceObservationView, DeviceProbeView, PublicClient, PublicClientError,
    PublicRuntimeInfo, RecoveryGuideView,
};

use arkforge_ipc::framing::{read_frame, write_frame};
use arkforge_ipc::messages::{
    ErrorBody, Hello, HelloAck, JobEvent, Request, Response, WatchJobRequest,
};
use arkforge_ipc::{Api, PROTOCOL_MAJOR, PROTOCOL_MINOR, SessionKind, Status, wire};
use arkforge_platform::{LocalChannel, LocalEndpoint, LocalStream};
use std::fmt::Display;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const IMPORT_CHUNK_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
struct SessionProfile {
    channel: LocalChannel,
    kind: SessionKind,
    label: &'static str,
    unavailable_code: &'static str,
    io_code: &'static str,
    invalid_code: &'static str,
}

const PUBLIC_PROFILE: SessionProfile = SessionProfile {
    channel: LocalChannel::Public,
    kind: SessionKind::Public,
    label: "public",
    unavailable_code: "DAEMON_UNAVAILABLE",
    io_code: "IPC_IO_FAILED",
    invalid_code: "IPC_RESPONSE_INVALID",
};

const CONTROLLER_PROFILE: SessionProfile = SessionProfile {
    channel: LocalChannel::Controller,
    kind: SessionKind::Controller,
    label: "controller",
    unavailable_code: "CONTROLLER_UNAVAILABLE",
    io_code: "CONTROLLER_IO_FAILED",
    invalid_code: "CONTROLLER_RESPONSE_INVALID",
};

#[derive(Debug)]
pub(crate) struct Session {
    profile: SessionProfile,
    stream: Option<LocalStream>,
    next_request: u64,
    runtime_info: PublicRuntimeInfo,
}

impl Session {
    fn connect(
        profile: SessionProfile,
        runtime_dir: &Path,
        read_timeout: Option<Duration>,
    ) -> Result<Self, ClientError> {
        if let Some(timeout) = read_timeout
            && timeout.is_zero()
        {
            return Err(ClientError::new(
                "INVALID_TIMEOUT",
                format!("The {} read timeout must be positive.", profile.label),
                2,
                false,
            ));
        }
        let endpoint = LocalEndpoint::for_runtime(runtime_dir, profile.channel);
        let mut stream = LocalStream::connect(&endpoint).map_err(|error| {
            ClientError::new(
                profile.unavailable_code,
                format!(
                    "Cannot connect to the ArkForge {} runtime at {}: {error}",
                    profile.label,
                    endpoint.display()
                ),
                5,
                true,
            )
        })?;
        let handshake_timeout = read_timeout
            .unwrap_or(HANDSHAKE_TIMEOUT)
            .min(HANDSHAKE_TIMEOUT);
        stream
            .set_read_timeout(Some(handshake_timeout))
            .map_err(|e| {
                profile.io(format!("Cannot bound the {} handshake: {e}", profile.label))
            })?;
        let hello = Hello {
            protocol_major: PROTOCOL_MAJOR,
            protocol_minor: PROTOCOL_MINOR,
            session_kind: profile.kind,
        };
        write_frame(&mut stream, &hello.encode())
            .map_err(|e| profile.io(format!("Cannot send the {} handshake: {e}", profile.label)))?;
        let frame = read_frame(&mut stream)
            .map_err(|e| {
                profile.io(format!(
                    "Cannot read the {} handshake response: {e}",
                    profile.label
                ))
            })?
            .ok_or_else(|| {
                let code = if profile.kind == SessionKind::Controller {
                    profile.unavailable_code
                } else {
                    profile.io_code
                };
                let exit = if profile.kind == SessionKind::Controller {
                    5
                } else {
                    10
                };
                ClientError::new(
                    code,
                    format!("The daemon closed during the {} handshake.", profile.label),
                    exit,
                    true,
                )
            })?;
        let ack = HelloAck::decode(&frame)
            .map_err(|e| profile.invalid(format!("Invalid {} handshake", profile.label), e))?;
        if let Some(refusal) = ack.refusal {
            let msg = if profile.kind == SessionKind::Public {
                format!("The daemon refused the public session: {refusal}")
            } else {
                refusal
            };
            return Err(ClientError::new("PROTOCOL_REFUSED", msg, 3, false));
        }
        if ack.protocol_major != PROTOCOL_MAJOR || ack.session_kind != profile.kind {
            return Err(ClientError::new(
                "PROTOCOL_REFUSED",
                format!(
                    "The daemon acknowledged protocol {}.{} as {:?}, not ArkForge {} protocol {}.{}.",
                    ack.protocol_major,
                    ack.protocol_minor,
                    ack.session_kind,
                    profile.label,
                    PROTOCOL_MAJOR,
                    PROTOCOL_MINOR
                ),
                3,
                false,
            ));
        }
        stream.set_read_timeout(read_timeout).map_err(|e| {
            profile.io(format!(
                "Cannot configure the {} session wait: {e}",
                profile.label
            ))
        })?;
        Ok(Self {
            profile,
            stream: Some(stream),
            next_request: 1,
            runtime_info: PublicRuntimeInfo {
                protocol_major: ack.protocol_major,
                protocol_minor: ack.protocol_minor,
                daemon_version: ack.daemon_version,
                execution_ready: ack.execution_ready,
                execution_blockers: ack.execution_blockers,
                toolchain_id: ack.toolchain_id,
                toolchain_sha256: ack.toolchain_sha256,
            },
        })
    }

    fn runtime_info(&self) -> &PublicRuntimeInfo {
        &self.runtime_info
    }

    fn set_timeout(&mut self, timeout: Option<Duration>) -> Result<(), ClientError> {
        let p = self.profile;
        let stream = self.stream.as_mut().ok_or_else(|| {
            p.io(format!(
                "Cannot bound the {} session: connection is closed",
                p.label
            ))
        })?;
        stream
            .set_read_timeout(timeout)
            .map_err(|e| p.io(format!("Cannot bound the {} session: {e}", p.label)))
    }

    fn call(&mut self, api: Api, payload: Vec<u8>) -> Result<Vec<u8>, ClientError> {
        self.exchange(api, payload, None)
    }

    fn exchange(
        &mut self,
        api: Api,
        payload: Vec<u8>,
        content: Option<(&mut File, u64)>,
    ) -> Result<Vec<u8>, ClientError> {
        let p = self.profile;
        let mut stream = self.stream.take().ok_or_else(|| {
            p.io(format!(
                "The {} connection is closed after a failed exchange.",
                p.label
            ))
        })?;
        let request_id = if p.kind == SessionKind::Public {
            format!("arkforge-{}-{}", std::process::id(), self.next_request)
        } else {
            format!("CLI-CONTROLLER-{}", self.next_request)
        };
        self.next_request += 1;
        let request = Request {
            request_id: request_id.clone(),
            api,
            payload,
        };
        write_frame(&mut stream, &request.encode())
            .map_err(|e| p.io(format!("Cannot send {api}: {e}")))?;
        if let Some((file, size)) = content {
            stream_artifact(&mut stream, file, size, p)?;
        }
        let frame = read_frame(&mut stream)
            .map_err(|e| p.io(format!("Cannot read the {api} response: {e}")))?
            .ok_or_else(|| {
                p.io(format!(
                    "The daemon closed before returning the {api} response."
                ))
            })?;
        let response =
            Response::decode(&frame).map_err(|e| p.invalid("Invalid response envelope", e))?;
        if response.request_id != request_id || response.api != api {
            let code = if p.kind == SessionKind::Public {
                "IPC_RESPONSE_MISMATCH"
            } else {
                p.invalid_code
            };
            return Err(ClientError::new(
                code,
                format!(
                    "Expected {api} response {request_id}, received {} response {}.",
                    response.api, response.request_id
                ),
                10,
                false,
            ));
        }
        if response.status == Status::Ok {
            self.stream = Some(stream);
            return Ok(response.payload);
        }
        let error = ErrorBody::decode(&response.payload)
            .map_err(|e| p.invalid("Invalid daemon error", e))?;
        if api != Api::ImportArtifact {
            self.stream = Some(stream);
        }
        let (exit_code, retryable) = if p.kind == SessionKind::Public {
            match response.status {
                Status::InvalidArgument => (2, false),
                Status::NotFound => (5, false),
                Status::Refused => (3, false),
                Status::Unavailable => (3, true),
                Status::Internal => (10, true),
                Status::Ok => unreachable!(),
            }
        } else {
            let exit = match error.code.as_str() {
                "UNKNOWN_JOB" | "PROFILE_NOT_FOUND" | "ARTIFACT_NOT_INSPECTED" => 5,
                "STALE_JOB_SEQUENCE" | "PLAN_NOT_STARTABLE" => 6,
                _ => match response.status {
                    Status::InvalidArgument => 2,
                    Status::Refused | Status::Unavailable => 3,
                    Status::NotFound => 5,
                    Status::Internal | Status::Ok => 10,
                },
            };
            (exit, false)
        };
        Err(ClientError::new(
            error.code,
            error.message,
            exit_code,
            retryable,
        ))
    }

    fn job_events(
        &mut self,
        job_id: &str,
        after_sequence: u64,
        enforce_strict_order: bool,
    ) -> Result<Vec<JobEvent>, ClientError> {
        let p = self.profile;
        let payload = self.call(
            Api::WatchJob,
            WatchJobRequest {
                job_id: job_id.to_string(),
                from_sequence: after_sequence,
            }
            .encode(),
        )?;
        let events =
            decode_repeated_messages(&payload, 1, "Invalid job event", p, JobEvent::decode)?;
        if enforce_strict_order
            && events
                .windows(2)
                .any(|pair| pair[0].sequence >= pair[1].sequence)
        {
            return Err(ClientError::new(
                p.invalid_code,
                "watchJob returned events outside strict sequence order.",
                10,
                false,
            ));
        }
        Ok(events)
    }
}

impl SessionProfile {
    fn io(self, message: impl Into<String>) -> ClientError {
        ClientError::new(self.io_code, message, 10, true)
    }

    fn invalid(self, context: impl Display, error: impl Display) -> ClientError {
        ClientError::new(self.invalid_code, format!("{context}: {error}"), 10, false)
    }
}

impl std::fmt::Debug for SessionProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label)
    }
}

pub(crate) fn stream_artifact(
    stream: &mut impl Write,
    file: &mut impl Read,
    size: u64,
    profile: SessionProfile,
) -> Result<(), ClientError> {
    let mut remaining = size;
    let mut buffer = vec![0; IMPORT_CHUNK_BYTES];
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])
            .map_err(|e| profile.io(format!("Cannot read the artifact content: {e}")))?;
        write_frame(stream, &buffer[..count])
            .map_err(|e| profile.io(format!("Cannot send the artifact content: {e}")))?;
        remaining -= count as u64;
    }
    let mut extra = [0];
    if file
        .read(&mut extra)
        .map_err(|e| profile.io(format!("Cannot finish reading the artifact: {e}")))?
        != 0
    {
        return Err(profile.io("Cannot send the artifact: file size changed during import"));
    }
    write_frame(stream, &[])
        .map_err(|e| profile.io(format!("Cannot finish the artifact stream: {e}")))
}

pub(crate) fn decode_repeated_messages<T, E: Display>(
    payload: &[u8],
    field_number: u32,
    context: &str,
    profile: SessionProfile,
    decode: fn(&[u8]) -> Result<T, E>,
) -> Result<Vec<T>, ClientError> {
    let mut out = Vec::new();
    let mut reader = wire::Reader::new(payload);
    while let Some((field, value)) = reader
        .next_field()
        .map_err(|e| profile.invalid(context, e))?
    {
        if field == field_number {
            let bytes = value.as_bytes().map_err(|e| profile.invalid(context, e))?;
            out.push(decode(bytes).map_err(|e| profile.invalid(context, e))?);
        }
    }
    Ok(out)
}

pub(crate) fn encode_strings(values: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, value) in values.iter().enumerate() {
        wire::write_string(&mut out, (i + 1) as u32, value);
    }
    out
}
