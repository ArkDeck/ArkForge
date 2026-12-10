use super::*;
use crate::proto_codec;

/// The handshake a peer opens with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub protocol_major: u32,
    pub protocol_minor: u32,
    pub session_kind: SessionKind,
}

proto_codec!(Hello {
    1: protocol_major => u32,
    2: protocol_minor => u32,
    3: session_kind => req_enum(SessionKind),
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloAck {
    pub protocol_major: u32,
    pub protocol_minor: u32,
    pub session_kind: SessionKind,
    pub daemon_version: String,
    pub refusal: Option<String>,
    pub execution_ready: bool,
    pub execution_blockers: Vec<String>,
    pub toolchain_id: String,
    pub toolchain_sha256: String,
}

proto_codec!(HelloAck {
    1: protocol_major => u32,
    2: protocol_minor => u32,
    3: session_kind => enum_def(SessionKind, SessionKind::Public),
    4: daemon_version => string,
    5: refusal => opt_string,
    6: execution_ready => bool,
    7: execution_blockers => vec_string,
    8: toolchain_id => string,
    9: toolchain_sha256 => string,
});

/// A request envelope. The payload stays opaque so one framing serves all APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub request_id: String,
    pub api: Api,
    pub payload: Vec<u8>,
}

proto_codec!(Request {
    1: request_id => string,
    2: api => req_enum(Api),
    3: payload => bytes,
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub request_id: String,
    pub api: Api,
    pub status: Status,
    pub payload: Vec<u8>,
    pub stream_sequence: u64,
    pub stream_end: bool,
}

proto_codec!(Response {
    1: request_id => string,
    2: api => req_enum(Api),
    3: status => req_enum(Status),
    4: payload => bytes,
    5: stream_sequence => u64,
    6: stream_end => bool,
});

/// A typed error body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

proto_codec!(ErrorBody {
    1: code => string,
    2: message => string,
});

/// A `key: value` pair, used for facts, unknowns and impacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
}

proto_codec!(KeyValue {
    1: key => string,
    2: value => string,
});

/// The existing controller-only import header. Content follows in frames,
/// terminated by an empty frame; a caller's path is never sent to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportArtifactRequest {
    pub expected_size_bytes: u64,
    pub expected_sha256: String,
}

proto_codec!(ImportArtifactRequest {
    1: expected_size_bytes => u64,
    2: expected_sha256 => string,
});

/// The content-addressed object returned by `importArtifact`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportArtifactResponse {
    pub artifact_id: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub deduplicated: bool,
}

proto_codec!(ImportArtifactResponse {
    1: artifact_id => string,
    2: sha256 => string,
    3: size_bytes => u64,
    4: deduplicated => bool,
});

/// `InspectArtifactResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InspectArtifactResponse {
    pub format_id: String,
    pub content_sha256: String,
    pub size_bytes: u64,
    pub members: Vec<ArchiveMember>,
    pub partitions: Vec<PartitionEntry>,
    pub build_facts: Vec<KeyValue>,
    pub unclassified_members: Vec<String>,
    pub execution_relevant_unknowns: Vec<KeyValue>,
    pub confidence: String,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArchiveMember {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub role: String,
}

proto_codec!(ArchiveMember {
    1: path => string,
    2: size_bytes => u64,
    3: sha256 => string,
    4: role => string,
});

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PartitionEntry {
    pub index: u32,
    pub name: String,
    pub offset_sectors: u64,
    /// `None` for a remainder partition — carried explicitly rather than as a
    /// zero, because zero sectors and "grows to the end" are different facts.
    pub size_sectors: Option<u64>,
    pub attribute: String,
    pub grammar_branch: String,
}

impl PartitionEntry {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        wire::write_uint32(&mut out, 1, self.index);
        wire::write_string(&mut out, 2, &self.name);
        wire::write_uint64(&mut out, 3, self.offset_sectors);
        if let Some(size) = self.size_sectors {
            wire::write_uint64(&mut out, 4, size);
            wire::write_bool(&mut out, 5, true);
        }
        wire::write_string(&mut out, 6, &self.attribute);
        wire::write_string(&mut out, 7, &self.grammar_branch);
        out
    }

    pub fn decode(input: &[u8]) -> Result<Self, WireError> {
        let mut entry = PartitionEntry::default();
        let mut size = 0u64;
        let mut has_size = false;
        let mut reader = Reader::new(input);
        while let Some((field, value)) = reader.next_field()? {
            match field {
                1 => entry.index = value.as_u64()? as u32,
                2 => entry.name = value.as_str(2)?.to_string(),
                3 => entry.offset_sectors = value.as_u64()?,
                4 => size = value.as_u64()?,
                5 => has_size = value.as_bool()?,
                6 => entry.attribute = value.as_str(6)?.to_string(),
                7 => entry.grammar_branch = value.as_str(7)?.to_string(),
                _ => {}
            }
        }
        entry.size_sectors = if has_size { Some(size) } else { None };
        Ok(entry)
    }
}
