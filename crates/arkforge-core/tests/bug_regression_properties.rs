//! Deterministic, shrinking, zero-dependency property tests for `arkforge-core`.
//!
//! Every property pins a historical defect (`AD-*`, `SI-*`, `AF-CONF-*`) or a
//! formal-verification counterexample discovered during the invariant audit.

use arkforge_core::digest::sha256::sha256_scalar;
use arkforge_core::digest::{
    CborError, CborValue, Domain, Sha256, constant_time_eq, decode_canonical, digest_in_domain,
    hmac_sha256, sha256,
};
use arkforge_core::effect::{
    AgentStage, BootMetadataField, ByteRange, DataImpact, DataImpactState, DeviceMode, EffectError,
    EffectSet, MemoryRegion, PersistentEffect, TransientEffect, TypedValue,
};
use arkforge_core::identity::{
    ArtifactFormat, ArtifactIdentity, DeviceProfileIdentity, MaturityState, NegotiatedCapabilities,
    ProviderIdentity, ToolchainIdentity, ToolchainKind, Version,
};
use arkforge_core::ids::{ActionId, OpaqueId, PartitionId, PlanId, RegionId, StepId};
use arkforge_core::plan::{
    ExecutionPurpose, FlashPlanEnvelope, PlanSchemaVersion, PlanSealInput, PostflightPolicy,
};
use arkforge_core::profile;
use arkforge_core::projection::{
    PrivateActionRecord, PrivateActionRole, ProjectionError, StoredProviderPlan,
    validate_projection,
};
use arkforge_core::step::{
    BindingRequirement, CancellationPolicy, FlashStepKind, PublicFlashStep, SemanticTarget,
    WorkflowEffect,
};
use arkforge_core::verification::{
    FailureClassification, MeasuredReadDomain, ReadbackObservation, TargetVerificationDeclaration,
    TypedSkipReason, VerificationFallback, VerificationOutcome, VerificationStrength,
    classify_verification,
};
use arkforge_core::yaml;
use arkforge_core::{
    AuthorityBindingRef, AuthorityNamespace, AuthoritySupportBinding, AuthoritySupportState,
};
use std::collections::BTreeSet;

/// Deterministic xorshift64* PRNG (zero third-party dependencies, AFD-0001).
#[derive(Clone)]
struct PropRng(u64);

impl PropRng {
    fn new(seed: u64) -> Self {
        PropRng(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn range(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.range(max_len + 1);
        (0..len).map(|_| self.next_u64() as u8).collect()
    }

    fn ascii_token(&mut self, min_len: usize, max_len: usize) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789-_.:";
        let len = min_len + self.range(max_len - min_len + 1);
        (0..len)
            .map(|_| ALPHABET[self.range(ALPHABET.len())] as char)
            .collect()
    }
}

fn shrink_u64(v: u64) -> Vec<u64> {
    if v == 0 {
        return Vec::new();
    }
    let mut out = vec![0];
    if v > 1 {
        out.push(v / 2);
        out.push(v - 1);
    }
    out
}

fn shrink_vec<T: Clone>(xs: &[T]) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    if xs.is_empty() {
        return out;
    }
    out.push(Vec::new());
    if xs.len() > 1 {
        out.push(xs[..xs.len() / 2].to_vec());
        for i in 0..xs.len().min(8) {
            let mut copy = xs.to_vec();
            copy.remove(i);
            out.push(copy);
        }
    }
    out
}

fn check_prop<T, G, S, P>(name: &str, seed: u64, cases: usize, mut generate: G, shrink: S, prop: P)
where
    T: Clone + std::fmt::Debug,
    G: FnMut(&mut PropRng) -> T,
    S: Fn(&T) -> Vec<T>,
    P: Fn(&T) -> Result<(), String>,
{
    let mut rng = PropRng::new(seed);
    for case_idx in 0..cases {
        let input = generate(&mut rng);
        if let Err(mut reason) = prop(&input) {
            let mut minimal = input;
            let mut steps = 0usize;
            while steps < 64 {
                let mut improved = false;
                for candidate in shrink(&minimal) {
                    if let Err(next_reason) = prop(&candidate) {
                        minimal = candidate;
                        reason = next_reason;
                        improved = true;
                        steps += 1;
                        break;
                    }
                }
                if !improved {
                    break;
                }
            }
            panic!(
                "property `{name}` failed (seed={seed:#x}, case={case_idx}, shrink_steps={steps}): \
                 {reason}\nminimal counterexample: {minimal:?}"
            );
        }
    }
}

fn gen_cbor(rng: &mut PropRng, depth: usize) -> CborValue {
    let kind = if depth == 0 {
        rng.range(6)
    } else {
        rng.range(8)
    };
    match kind {
        0 => CborValue::Unsigned(rng.next_u64()),
        1 => CborValue::Negative((rng.next_u64() as i64).min(-1)),
        2 => CborValue::Bytes(rng.bytes(16)),
        3 => CborValue::Text(rng.ascii_token(0, 16)),
        4 => CborValue::Bool(rng.bool()),
        5 => CborValue::Null,
        6 => {
            let len = rng.range(4);
            CborValue::Array((0..len).map(|_| gen_cbor(rng, depth - 1)).collect())
        }
        _ => {
            let len = rng.range(4);
            let mut entries = Vec::with_capacity(len);
            for i in 0..len {
                let key = format!("k{i}-{}", rng.ascii_token(1, 6));
                entries.push((CborValue::Text(key), gen_cbor(rng, depth - 1)));
            }
            CborValue::Map(entries)
        }
    }
}

#[test]
fn prop_cbor_canonical_bijection_and_depth_limit() {
    check_prop(
        "cbor_canonical_bijection",
        0xC80B_0001,
        200,
        |rng| gen_cbor(rng, 4),
        |v| match v {
            CborValue::Array(items) => shrink_vec(items)
                .into_iter()
                .map(CborValue::Array)
                .collect(),
            CborValue::Map(entries) => shrink_vec(entries)
                .into_iter()
                .map(CborValue::Map)
                .collect(),
            _ => Vec::new(),
        },
        |val| {
            let bytes = val
                .to_canonical_bytes()
                .map_err(|e| format!("encode failed: {e}"))?;
            let decoded = decode_canonical(&bytes).map_err(|e| format!("decode failed: {e}"))?;
            let reencoded = decoded
                .to_canonical_bytes()
                .map_err(|e| format!("re-encode failed: {e}"))?;
            if bytes != reencoded {
                return Err("canonical encode -> decode -> encode was not idempotent".into());
            }
            Ok(())
        },
    );

    // Depth-bound parity between encode and decode (MAX_DEPTH = 64, Step-2 Z3 audit fix).
    check_prop(
        "cbor_encode_enforces_max_depth",
        0xC80B_0002,
        32,
        |rng| 65usize + rng.range(16),
        |&d| if d > 65 { vec![d - 1] } else { Vec::new() },
        |&depth| {
            let mut v = CborValue::Null;
            for _ in 0..depth {
                v = CborValue::Array(vec![v]);
            }
            match v.to_canonical_bytes() {
                Err(CborError::DepthLimit) => Ok(()),
                other => Err(format!(
                    "depth {depth} should fail with DepthLimit, got {other:?}"
                )),
            }
        },
    );

    // Non-canonical duplicate keys fail closed.
    check_prop(
        "cbor_rejects_duplicate_map_keys",
        0xC80B_0003,
        64,
        |rng| rng.ascii_token(1, 10),
        |s| {
            if s.len() > 1 {
                vec![s[..s.len() - 1].to_string()]
            } else {
                Vec::new()
            }
        },
        |key| {
            let mut raw = Vec::new();
            raw.push(0xa2); // 2-entry map
            for _ in 0..2 {
                raw.push(0x60 | (key.len() as u8));
                raw.extend_from_slice(key.as_bytes());
                raw.push(0x01);
            }
            match decode_canonical(&raw) {
                Err(CborError::DuplicateMapKey(_) | CborError::UnsortedMapKeys) => {}
                other => {
                    return Err(format!(
                        "duplicate raw key `{key}` was not rejected: {other:?}"
                    ));
                }
            }
            let dup = CborValue::Map(vec![
                (CborValue::Text(key.clone()), CborValue::Unsigned(1)),
                (CborValue::Text(key.clone()), CborValue::Unsigned(2)),
            ]);
            match dup.to_canonical_bytes() {
                Err(CborError::DuplicateMapKey(_)) => Ok(()),
                other => Err(format!(
                    "duplicate encode key `{key}` was not rejected: {other:?}"
                )),
            }
        },
    );
}

#[test]
fn prop_domain_separation_and_hmac_ct_eq() {
    // SI-008: Every domain tag is NUL-terminated, unique, and collision-free across random payloads.
    check_prop(
        "domain_separation_no_collisions",
        0xD0A1_0008,
        128,
        |rng| rng.bytes(48),
        |b| shrink_vec(b),
        |payload| {
            let mut seen = BTreeSet::new();
            for domain in Domain::ALL {
                let tag = domain.as_bytes();
                if tag.last() != Some(&0) {
                    return Err(format!("domain {domain:?} is missing trailing NUL"));
                }
                let digest = digest_in_domain(domain, payload);
                if !seen.insert(digest) {
                    return Err(format!(
                        "domain {domain:?} collided on payload len {}",
                        payload.len()
                    ));
                }
            }
            Ok(())
        },
    );

    // Constant-time comparison matches digest equality and HMAC flips under any 1-bit mutation.
    check_prop(
        "hmac_and_constant_time_eq",
        0x4AC0_0001,
        128,
        |rng| (rng.bytes(40), rng.bytes(64), rng.range(64)),
        |(k, _, _)| vec![(k.clone(), Vec::new(), 0)],
        |(key, msg, flip_idx)| {
            let tag = hmac_sha256(key, msg);
            if !constant_time_eq(&tag, &tag) {
                return Err("constant_time_eq(tag, tag) returned false".into());
            }
            if !msg.is_empty() {
                let mut mutated = msg.clone();
                let idx = flip_idx % mutated.len();
                mutated[idx] ^= 1;
                let tag2 = hmac_sha256(key, &mutated);
                if constant_time_eq(&tag, &tag2) || tag == tag2 {
                    return Err("hmac_sha256 / constant_time_eq collided on 1-bit flip".into());
                }
            }
            Ok(())
        },
    );
}

#[test]
fn prop_yaml_strict_subset_rejects_hazards_and_preserves_quotes() {
    // SI-010, AF-CONF-YAML-012, Step-2 YAML audit fixes.
    check_prop(
        "yaml_rejects_indirection_tabs_and_mid_doc",
        0x7A11_0010,
        128,
        |rng| {
            let tok = rng.ascii_token(1, 8);
            match rng.range(7) {
                0 => format!("a: &{tok} val\n"),
                1 => format!("a: *{tok}\n"),
                2 => format!("a: !{tok} val\n"),
                3 => format!("a:\n\t{tok}: 1\n"),
                4 => format!("a: 1\n---\nb: {tok}\n"),
                5 => format!("a: 1\na: {tok}\n"),
                _ => format!("a: [{tok}, bad]]\n"),
            }
        },
        |_| Vec::new(),
        |doc| {
            if yaml::parse(doc).is_ok() {
                return Err(format!("strict YAML accepted forbidden document: {doc:?}"));
            }
            Ok(())
        },
    );

    // Escaped quotes inside double-quoted scalars and doubled '' inside single-quoted scalars
    // (AF-YAML-005 / AF-CONF-YAML-012 keep inner escape bytes verbatim while rejecting unclosed/unescaped quotes).
    check_prop(
        "yaml_quoted_scalar_roundtrip",
        0x7A11_0012,
        128,
        |rng| (rng.ascii_token(1, 10), rng.ascii_token(1, 10)),
        |(a, b)| vec![(a[..1].to_string(), b[..1].to_string())],
        |(left, right)| {
            let dq = format!("key: \"{left}\\\"{right} # not comment\"\n");
            let parsed = yaml::parse(&dq).map_err(|e| format!("dq parse failed: {e}"))?;
            let got = parsed.get("key").and_then(|v| v.as_scalar());
            let want = format!("{left}\\\"{right} # not comment");
            if got != Some(want.as_str()) {
                return Err(format!("dq mismatch: got {got:?}, want {want:?}"));
            }
            let sq = format!("key: '{left}''{right}'\n");
            let parsed_sq = yaml::parse(&sq).map_err(|e| format!("sq parse failed: {e}"))?;
            let got_sq = parsed_sq.get("key").and_then(|v| v.as_scalar());
            let want_sq = format!("{left}''{right}");
            if got_sq != Some(want_sq.as_str()) {
                return Err(format!("sq mismatch: got {got_sq:?}, want {want_sq:?}"));
            }
            let unclosed = format!("key: \"{left}\\\"\n");
            if yaml::parse(&unclosed).is_ok() {
                return Err("unclosed escaped double-quoted string was accepted".into());
            }
            let bad_sq = format!("key: '{left}'{right}'\n");
            if yaml::parse(&bad_sq).is_ok() {
                return Err(
                    "unpaired single quote inside single-quoted scalar was accepted".into(),
                );
            }
            Ok(())
        },
    );
}

#[test]
fn prop_ids_and_device_mode_grammars() {
    // SI-015: Distinct identifier grammars refuse whitespace, control chars, >128B.
    check_prop(
        "opaque_id_and_device_mode_strict",
        0x1D50_0015,
        128,
        |rng| (rng.ascii_token(1, 16), rng.range(5)),
        |_| Vec::new(),
        |(base, bad_kind)| {
            if OpaqueId::new(base.clone()).is_err() {
                return Err(format!("valid opaque id `{base}` was rejected"));
            }
            let invalid = match bad_kind {
                0 => format!(" {base}"),
                1 => format!("{base}/slash"),
                2 => format!("{base}\n"),
                3 => "a".repeat(129),
                _ => String::new(),
            };
            if OpaqueId::new(invalid.clone()).is_ok() {
                return Err(format!("invalid opaque id {invalid:?} was accepted"));
            }
            let bad_mode = match bad_kind {
                0 => "UPPER".to_string(),
                1 => "has_underscore".to_string(),
                2 => "has space".to_string(),
                3 => "a".repeat(65),
                _ => String::new(),
            };
            if DeviceMode::new(bad_mode.clone()).is_ok() {
                return Err(format!("invalid device mode {bad_mode:?} was accepted"));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_byte_range_and_effect_set_invariants() {
    // ByteRange: empty or overflowing ranges always rejected; overlaps is symmetric.
    check_prop(
        "byte_range_overflow_and_symmetry",
        0xEFFE_0001,
        256,
        |rng| {
            (
                rng.next_u64(),
                rng.next_u64(),
                rng.next_u64(),
                rng.next_u64(),
            )
        },
        |&(s1, l1, s2, l2)| {
            shrink_u64(l1)
                .into_iter()
                .map(|nl| (s1, nl, s2, l2))
                .collect()
        },
        |&(s1, l1, s2, l2)| {
            let r1 = ByteRange::new(s1, l1);
            if l1 == 0 {
                if r1 != Err(EffectError::EmptyRange) {
                    return Err("length 0 did not fail with EmptyRange".into());
                }
                return Ok(());
            }
            match s1.checked_add(l1) {
                None => {
                    if !matches!(r1, Err(EffectError::RangeOverflow { .. })) {
                        return Err("overflowing range was accepted".into());
                    }
                }
                Some(end1) => {
                    let r1 = r1.map_err(|e| format!("valid range failed: {e}"))?;
                    if r1.end_exclusive() != end1 {
                        return Err("end_exclusive disagreed with checked_add".into());
                    }
                    if let Ok(r2) = ByteRange::new(s2, l2)
                        && r1.overlaps(&r2) != r2.overlaps(&r1)
                    {
                        return Err("overlaps was asymmetric".into());
                    }
                }
            }
            Ok(())
        },
    );

    // Step-2 Z3 fixes in EffectSet: overlapping WriteRawRegion, duplicate ReplacePartitionTable,
    // conflicting ChangeBootMetadata, empty/overflowing MemoryRegion, Unknown data impact.
    let settled = DataImpact {
        userdata: DataImpactState::Preserved,
        calibration: DataImpactState::Preserved,
        non_volatile_config: DataImpactState::Preserved,
        secure_storage: DataImpactState::Preserved,
    };

    check_prop(
        "effect_set_rejects_overlapping_raw_regions_and_conflicts",
        0xEFFE_0002,
        128,
        |rng| {
            let base = rng.next_u64() % 1_000_000;
            let len1 = 1 + (rng.next_u64() % 4096);
            let delta = rng.next_u64() % len1;
            let len2 = 1 + (rng.next_u64() % 4096);
            (base, len1, delta, len2)
        },
        |&(_, l1, d, l2)| vec![(0, l1.min(2), d.min(l1.min(2) - 1), l2.min(2))],
        |&(base, len1, delta, len2)| {
            let region = RegionId::new("raw-a").unwrap();
            let r1 = ByteRange::new(base, len1).unwrap();
            let r2 = ByteRange::new(base + delta, len2).unwrap();
            let d1 = sha256(&base.to_le_bytes());
            let d2 = sha256(&len2.to_le_bytes());
            let overlap_raw = EffectSet {
                persistent: vec![
                    PersistentEffect::WriteRawRegion {
                        region: region.clone(),
                        range: r1,
                        content: d1,
                    },
                    PersistentEffect::WriteRawRegion {
                        region,
                        range: r2,
                        content: d2,
                    },
                ],
                transient: Vec::new(),
                data_impact: settled,
            };
            if overlap_raw.validate_executable().is_ok() {
                return Err("overlapping WriteRawRegion was accepted".into());
            }

            let dup_pt = EffectSet {
                persistent: vec![
                    PersistentEffect::ReplacePartitionTable { layout_digest: d1 },
                    PersistentEffect::ReplacePartitionTable { layout_digest: d2 },
                ],
                transient: Vec::new(),
                data_impact: settled,
            };
            if dup_pt.validate_executable().is_ok() {
                return Err("duplicate ReplacePartitionTable was accepted".into());
            }

            let conflict_bm = EffectSet {
                persistent: vec![
                    PersistentEffect::ChangeBootMetadata {
                        field: BootMetadataField::ActiveSlot,
                        expected_value: TypedValue::Text("a".into()),
                    },
                    PersistentEffect::ChangeBootMetadata {
                        field: BootMetadataField::ActiveSlot,
                        expected_value: TypedValue::Text("b".into()),
                    },
                ],
                transient: Vec::new(),
                data_impact: settled,
            };
            if conflict_bm.validate_executable().is_ok() {
                return Err("conflicting ChangeBootMetadata was accepted".into());
            }

            let bad_mem = EffectSet {
                persistent: Vec::new(),
                transient: vec![TransientEffect::LoadEphemeralAgent {
                    stage: AgentStage::new("stage1").unwrap(),
                    memory_region: MemoryRegion {
                        base_address: u64::MAX - 10,
                        length: if base & 1 == 0 { 0 } else { 32 },
                    },
                    content: d1,
                }],
                data_impact: settled,
            };
            if bad_mem.validate_executable().is_ok() {
                return Err("empty or overflowing MemoryRegion was accepted".into());
            }

            let unknown_impact = EffectSet {
                persistent: Vec::new(),
                transient: Vec::new(),
                data_impact: DataImpact {
                    userdata: DataImpactState::Unknown,
                    ..settled
                },
            };
            if unknown_impact.validate_executable().is_ok() {
                return Err("Unknown DataImpact axis was accepted".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_projection_completeness_and_required_targets() {
    let settled = DataImpact {
        userdata: DataImpactState::Overwritten,
        calibration: DataImpactState::Preserved,
        non_volatile_config: DataImpactState::Preserved,
        secure_storage: DataImpactState::Preserved,
    };

    // PROJ-01: WriteTarget / EraseTarget MUST carry declared_target and valid declared_range.
    check_prop(
        "proj_01_write_erase_require_target_and_range",
        0xB010_0001,
        64,
        |rng| (rng.bool(), rng.bool(), 1 + (rng.next_u64() % 4096)),
        |_| Vec::new(),
        |&(is_erase, drop_target, len)| {
            let part = PartitionId::new("part-a").unwrap();
            let range = ByteRange::new(0, len).unwrap();
            let digest = sha256(b"payload");
            let step_id = StepId::new("step-1").unwrap();
            let private_action = PrivateActionRecord {
                action_id: ActionId::new("act-1").unwrap(),
                step_id: step_id.clone(),
                role: PrivateActionRole::PrimaryEffect,
                effect_class: WorkflowEffect::Destructive,
                declared_target: if drop_target {
                    None
                } else {
                    Some(SemanticTarget::Partition(part.clone()))
                },
                declared_range: if drop_target { Some(range) } else { None },
                content_digest: if is_erase { None } else { Some(digest) },
                body: CborValue::Null,
            };
            let public_step = PublicFlashStep {
                step_id,
                kind: if is_erase {
                    FlashStepKind::EraseTarget
                } else {
                    FlashStepKind::WriteTarget
                },
                effect: WorkflowEffect::Destructive,
                cancellation: CancellationPolicy::NonInterruptible,
                binding: BindingRequirement::ExactBoundTarget,
                semantic_target: Some(SemanticTarget::Partition(part.clone())),
                content_digest: if is_erase { None } else { Some(digest) },
                expected_mode_before: None,
                expected_mode_after: None,
                private_action_digest: private_action.digest().unwrap(),
            };
            let effect = if is_erase {
                PersistentEffect::ErasePartition {
                    partition: part,
                    range,
                }
            } else {
                PersistentEffect::WritePartition {
                    partition: part,
                    range,
                    content: digest,
                }
            };
            let effect_set = EffectSet {
                persistent: vec![effect],
                transient: Vec::new(),
                data_impact: settled,
            };
            match validate_projection(
                &[public_step],
                &StoredProviderPlan {
                    actions: vec![private_action],
                },
                &effect_set,
            ) {
                Err(
                    ProjectionError::PrivateTargetOutsidePublicTarget { .. }
                    | ProjectionError::StepEffectNotDeclared { .. },
                ) => Ok(()),
                other => Err(format!(
                    "omitted target/range should fail projection, got {other:?}"
                )),
            }
        },
    );

    // PROJ-02: Kuhn bipartite matching accepts ANY permutation of N writes on the same partition.
    check_prop(
        "proj_02_bipartite_matching_permutation_invariant",
        0xB010_0002,
        96,
        |rng| {
            let n = 2 + rng.range(5);
            let mut order: Vec<usize> = (0..n).collect();
            for i in (1..n).rev() {
                let j = rng.range(i + 1);
                order.swap(i, j);
            }
            order
        },
        |ord| {
            if ord.len() > 2 {
                vec![vec![1, 0]]
            } else {
                Vec::new()
            }
        },
        |perm| {
            let part = PartitionId::new("sys").unwrap();
            let mut effects = Vec::new();
            let mut steps = Vec::new();
            let mut actions = Vec::new();
            for (idx, &slot) in perm.iter().enumerate() {
                let start = (slot as u64) * 10_000;
                let effect_range = ByteRange::new(start, 4096).unwrap();
                let action_range = ByteRange::new(start + 512, 2048).unwrap();
                let digest = sha256(&(slot as u64).to_le_bytes());
                effects.push(PersistentEffect::WritePartition {
                    partition: part.clone(),
                    range: effect_range,
                    content: digest,
                });
                let sid = StepId::new(format!("step-{idx}")).unwrap();
                let act = PrivateActionRecord {
                    action_id: ActionId::new(format!("act-{idx}")).unwrap(),
                    step_id: sid.clone(),
                    role: PrivateActionRole::PrimaryEffect,
                    effect_class: WorkflowEffect::Destructive,
                    declared_target: Some(SemanticTarget::Partition(part.clone())),
                    declared_range: Some(action_range),
                    content_digest: Some(digest),
                    body: CborValue::Unsigned(idx as u64),
                };
                steps.push(PublicFlashStep {
                    step_id: sid,
                    kind: FlashStepKind::WriteTarget,
                    effect: WorkflowEffect::Destructive,
                    cancellation: CancellationPolicy::NonInterruptible,
                    binding: BindingRequirement::ExactBoundTarget,
                    semantic_target: Some(SemanticTarget::Partition(part.clone())),
                    content_digest: Some(digest),
                    expected_mode_before: None,
                    expected_mode_after: None,
                    private_action_digest: act.digest().unwrap(),
                });
                actions.push(act);
            }
            effects.sort();
            let effect_set = EffectSet {
                persistent: effects,
                transient: Vec::new(),
                data_impact: settled,
            };
            validate_projection(&steps, &StoredProviderPlan { actions }, &effect_set)
                .map(|_| ())
                .map_err(|e| format!("valid bipartite projection rejected: {e}"))
        },
    );
}

#[test]
fn prop_verification_windowed_read_domain_never_inflates_or_false_fails() {
    // AD-006: Outside a windowed read domain, ANY observation MUST be TypedSkip.
    let strengths = [
        VerificationStrength::SemanticOnly,
        VerificationStrength::PrefixHash,
        VerificationStrength::SampledRanges,
        VerificationStrength::FullHash,
    ];
    check_prop(
        "ad_006_read_domain_classification",
        0xAD06_0001,
        200,
        |rng| {
            let start = rng.next_u64() % 1_000_000;
            let len = 1 + (rng.next_u64() % 1_000_000);
            let windowed = rng.bool();
            let strength = strengths[rng.range(strengths.len())];
            let obs_kind = rng.range(4);
            let filler = rng.next_u64() as u8;
            (start, len, windowed, strength, obs_kind, filler)
        },
        |&(_s, l, w, st, ok, f)| vec![(0, l.min(512), w, st, ok, f)],
        |&(start, len, windowed, strength, obs_kind, filler)| {
            let range = ByteRange::new(start, len).unwrap();
            let domain = if windowed {
                MeasuredReadDomain::Windowed {
                    detail: "read window stops before medium end".into(),
                }
            } else {
                MeasuredReadDomain::Full
            };
            let decl = TargetVerificationDeclaration {
                max_strength_when_readable: strength,
                fallback: VerificationFallback {
                    write_completion_semantics: true,
                    build_postflight: true,
                },
            };
            let obs = match obs_kind {
                0 => None,
                1 => Some(ReadbackObservation::ContentMatched),
                2 => Some(ReadbackObservation::UniformFiller { byte: filler }),
                _ => Some(ReadbackObservation::ContentMismatched {
                    observed: sha256(&[filler]),
                }),
            };
            let out = classify_verification(range, &domain, &decl, obs);
            if windowed {
                if out.is_failure() || out.verified_strength().is_some() {
                    return Err(format!("windowed domain produced non-skip: {out:?}"));
                }
                if !matches!(
                    out,
                    VerificationOutcome::TypedSkip {
                        reason: TypedSkipReason::OutsideReadDomain,
                        ..
                    }
                ) {
                    return Err(format!("windowed domain used wrong skip reason: {out:?}"));
                }
                return Ok(());
            }
            match obs_kind {
                0 => {
                    if out.is_failure() || out.verified_strength().is_some() {
                        return Err(format!("None under Full must be TypedSkip: {out:?}"));
                    }
                }
                1 => {
                    if out.verified_strength() != Some(strength) {
                        return Err(format!("ContentMatched altered strength: {out:?}"));
                    }
                }
                2 => {
                    if !matches!(
                        out,
                        VerificationOutcome::Failed {
                            classification: FailureClassification::ErasedMediumFiller,
                            ..
                        }
                    ) {
                        return Err(format!("UniformFiller under Full wrong: {out:?}"));
                    }
                }
                _ => {
                    if !matches!(
                        out,
                        VerificationOutcome::Failed {
                            classification: FailureClassification::ContentMismatch,
                            ..
                        }
                    ) {
                        return Err(format!("ContentMismatched under Full wrong: {out:?}"));
                    }
                }
            }
            Ok(())
        },
    );
}

#[test]
fn prop_maturity_campaign_sealing_and_profile_bounds() {
    // AD-025: Only ProductionVerified and HardwareCampaign permit executable plans;
    // HardwareCampaign is never production evidence and seals a distinct plan_digest.
    let states = [
        MaturityState::Unavailable {
            reason: "absent".into(),
        },
        MaturityState::ResearchOnly {
            blocker: "research".into(),
        },
        MaturityState::PlanOnly {
            blocker: "plan-only".into(),
        },
        MaturityState::HardwareGated {
            blocker: "awaiting-hw".into(),
        },
        MaturityState::HardwareCampaign {
            campaign: "camp-1".into(),
        },
        MaturityState::ProductionVerified,
    ];
    for state in &states {
        assert_eq!(
            state.permits_executable_plan(),
            matches!(
                state,
                MaturityState::HardwareCampaign { .. } | MaturityState::ProductionVerified
            )
        );
        assert_eq!(
            state.is_production_evidence(),
            matches!(state, MaturityState::ProductionVerified)
        );
    }

    let settled = DataImpact {
        userdata: DataImpactState::Preserved,
        calibration: DataImpactState::Preserved,
        non_volatile_config: DataImpactState::Preserved,
        secure_storage: DataImpactState::Preserved,
    };
    check_prop(
        "ad_025_campaign_and_production_digests_always_differ",
        0xAD25_0001,
        48,
        |rng| (rng.ascii_token(1, 10), 1_000u64 + rng.next_u64() % 100_000),
        |_| Vec::new(),
        |(suffix, created)| {
            let step_id = StepId::new(format!("step-{suffix}")).unwrap();
            let act = PrivateActionRecord {
                action_id: ActionId::new("act-probe").unwrap(),
                step_id: step_id.clone(),
                role: PrivateActionRole::PrimaryEffect,
                effect_class: WorkflowEffect::ReadOnly,
                declared_target: Some(SemanticTarget::Device),
                declared_range: None,
                content_digest: None,
                body: CborValue::Null,
            };
            let public_steps = vec![PublicFlashStep {
                step_id,
                kind: FlashStepKind::ProbeDevice,
                effect: WorkflowEffect::ReadOnly,
                cancellation: CancellationPolicy::CancellableImmediately,
                binding: BindingRequirement::ExactBoundTarget,
                semantic_target: Some(SemanticTarget::Device),
                content_digest: None,
                expected_mode_before: None,
                expected_mode_after: None,
                private_action_digest: act.digest().unwrap(),
            }];
            let private_plan = StoredProviderPlan { actions: vec![act] };
            let effect_set = EffectSet {
                persistent: Vec::new(),
                transient: Vec::new(),
                data_impact: settled,
            };
            let projection =
                validate_projection(&public_steps, &private_plan, &effect_set).unwrap();

            let make_input = |maturity: MaturityState| PlanSealInput {
                schema_version: PlanSchemaVersion::CURRENT,
                plan_id: PlanId::new(format!("plan-{suffix}")).unwrap(),
                execution_purpose: ExecutionPurpose::PrimaryFlash,
                authority_binding: AuthorityBindingRef {
                    authority_namespace: AuthorityNamespace::new("test-auth").unwrap(),
                    binding_id: OpaqueId::new("bind-1").unwrap(),
                    binding_revision: 1,
                    stable_identity_digest: sha256(b"target"),
                },
                provider: ProviderIdentity {
                    id: OpaqueId::new("generic-provider").unwrap(),
                    version: Version::new(1, 0, 0),
                    implementation_digest: sha256(b"provider-impl"),
                },
                profile: DeviceProfileIdentity {
                    id: OpaqueId::new("generic-device").unwrap(),
                    version: Version::new(1, 0, 0),
                    digest: sha256(b"profile"),
                },
                artifact: ArtifactIdentity {
                    artifact_id: OpaqueId::new("art-1").unwrap(),
                    format: ArtifactFormat {
                        id: OpaqueId::new("tar-gz").unwrap(),
                        version: Version::new(1, 0, 0),
                    },
                    content_digest: sha256(b"artifact"),
                    size_bytes: 1024,
                    manifest_digest: sha256(b"manifest"),
                },
                toolchain: ToolchainIdentity {
                    id: OpaqueId::new("native").unwrap(),
                    kind: ToolchainKind::NativeProtocol,
                    version: Version::new(1, 0, 0),
                    backend_digest: sha256(b"backend"),
                    upstream_ref: None,
                },
                maturity,
                authority_support: AuthoritySupportBinding {
                    key_digest: sha256(b"support"),
                    state: AuthoritySupportState::ProductionVerified,
                },
                negotiated_capabilities: NegotiatedCapabilities::empty(),
                public_steps: public_steps.clone(),
                effect_set: effect_set.clone(),
                projection: projection.clone(),
                recovery_contract: None,
                postflight: PostflightPolicy::none(),
                created_at_epoch_ms: *created,
                expires_at_epoch_ms: *created + 60_000,
            };

            let campaign = FlashPlanEnvelope::seal(make_input(MaturityState::HardwareCampaign {
                campaign: format!("camp-{suffix}"),
            }))
            .map_err(|e| format!("campaign seal failed: {e}"))?;
            let prod = FlashPlanEnvelope::seal(make_input(MaturityState::ProductionVerified))
                .map_err(|e| format!("prod seal failed: {e}"))?;
            if campaign.plan_digest == prod.plan_digest {
                return Err(
                    "HardwareCampaign and ProductionVerified sealed identical digest".into(),
                );
            }
            if FlashPlanEnvelope::seal(make_input(MaturityState::HardwareGated {
                blocker: "unmeasured".into(),
            }))
            .is_ok()
            {
                return Err("HardwareGated was allowed to seal an executable plan".into());
            }
            let mut gated_auth = make_input(MaturityState::ProductionVerified);
            gated_auth.authority_support.state = AuthoritySupportState::HardwareGated {
                blocker: "authority unverified".into(),
            };
            if FlashPlanEnvelope::seal(gated_auth).is_ok() {
                return Err(
                    "AuthoritySupportState::HardwareGated was allowed to seal an executable plan"
                        .into(),
                );
            }
            Ok(())
        },
    );

    // Step-2 Profile audit fixes: min >= max version range rejected.
    check_prop(
        "profile_rejects_inverted_version_range",
        0xB0F1_0001,
        48,
        |rng| (rng.range(10) as u32, rng.range(10) as u32),
        |_| Vec::new(),
        |&(major, patch)| {
            let min = format!("{major}.0.{patch}");
            let max = format!("{major}.0.{patch}");
            let doc = format!(
                "schemaVersion: v1\n\
                 id: test.device\n\
                 version: 1.0.0\n\
                 productModels: [test]\n\
                 soc:\n\
                   vendor: generic\n\
                   family: gen1\n\
                 hardwareRevisions:\n\
                   policy: allow-all\n\
                 providers:\n\
                   - id: generic-provider\n\
                     versionRange: \">={min} <{max}\"\n\
                     toolchainKind: native-protocol\n\
                     hostPlatforms: [macos-arm64]\n"
            );
            if profile::load(&doc).is_ok() {
                return Err(format!("empty version range >={min} <{max} was accepted"));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_sha256_hardware_matches_scalar_oracle() {
    // AFD-0001 Amendment (2026-12-10): hardware-accelerated `sha256` / streaming `Sha256`
    // MUST agree byte-for-byte with pure-safe `sha256_scalar` across arbitrary lengths,
    // alignments, and chunk boundaries (including 55/56/63/64/65/128/256+ byte boundaries).
    for boundary in [
        0usize, 1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128, 129, 256, 4096,
    ] {
        let data: Vec<u8> = (0..boundary)
            .map(|i| (i.wrapping_mul(37) ^ 0xa5) as u8)
            .collect();
        assert_eq!(sha256(&data), sha256_scalar(&data), "boundary {boundary}");
    }
    check_prop(
        "sha256_hw_vs_scalar_differential",
        0x54A2_0256,
        256,
        |rng| {
            let data = rng.bytes(1024);
            let split1 = if data.is_empty() {
                0
            } else {
                rng.range(data.len())
            };
            let split2 = if data.is_empty() {
                0
            } else {
                rng.range(data.len())
            };
            let offset = if data.len() > 16 { rng.range(16) } else { 0 };
            (data, split1.min(split2), split1.max(split2), offset)
        },
        |(d, a, b, o)| {
            if d.len() > 1 {
                let half = d.len() / 2;
                vec![(
                    d[..half].to_vec(),
                    (*a).min(half),
                    (*b).min(half),
                    (*o).min(half),
                )]
            } else {
                Vec::new()
            }
        },
        |(data, s1, s2, off)| {
            let slice = &data[*off..];
            let expected = sha256_scalar(slice);
            let oneshot = sha256(slice);
            if oneshot != expected {
                return Err(format!(
                    "one-shot sha256 diverged from scalar at len={}, off={off}: {oneshot} != {expected}",
                    slice.len()
                ));
            }
            let a = (*s1).saturating_sub(*off).min(slice.len());
            let b = (*s2).saturating_sub(*off).min(slice.len());
            let mut streamed = Sha256::new();
            streamed.update(&slice[..a]);
            streamed.update(&slice[a..b]);
            streamed.update(&slice[b..]);
            let got = streamed.finalize();
            if got != expected {
                return Err(format!(
                    "streamed sha256 diverged at splits ({a}, {b}) of len {}: {got} != {expected}",
                    slice.len()
                ));
            }
            Ok(())
        },
    );
}
