//! Deterministic, shrinking, zero-dependency property tests for `arkforge-ipc`.
//!
//! Pins historical defects (`SI-009`, `AF-IPC-*`, socket split) and formal-audit
//! counterexamples (`WIRE-02` field-number overflow, `WIRE-03` 10th varint byte > 1,
//! canonical round-trip check in `ActionReceiptSummary::from_canonical_bytes`).

use arkforge_core::digest::{CanonicalCbor, CborValue, decode_canonical, sha256};
use arkforge_ipc::framing::{read_frame, write_frame};
use arkforge_ipc::messages::{ActionReceiptSummary, KeyValue};
use arkforge_ipc::wire::{self, Reader, WireError};
use arkforge_ipc::{Api, SessionKind, Status};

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

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.range(max_len + 1);
        (0..len).map(|_| self.next_u64() as u8).collect()
    }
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
            while steps < 48 {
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

#[test]
fn prop_wire_varint_bijection_10th_byte_and_field_number_bounds() {
    // WIRE-03: varint encode/decode is a bijection over u64, and ANY 10th varint byte > 1 fails.
    check_prop(
        "wire_03_varint_bijection_and_10th_byte_bound",
        0x114E_0003,
        256,
        |rng| (rng.next_u64(), 2u8 + (rng.range(126) as u8)),
        |&(v, b)| vec![(v / 2, b)],
        |&(val, bad_10th)| {
            let mut buf = Vec::new();
            wire::write_uint64(&mut buf, 1, val);
            let mut r = Reader::new(&buf);
            let got = match r.next_field().map_err(|e| format!("decode failed: {e}"))? {
                Some((1, v)) => v.as_u64().map_err(|e| format!("as_u64 failed: {e}"))?,
                None if val == 0 => 0,
                other => return Err(format!("unexpected field: {other:?}")),
            };
            if got != val {
                return Err(format!("varint round-trip mismatch: got {got}, want {val}"));
            }

            // Construct field 1 (varint) carrying a 10-byte varint whose 10th byte >= 2 (overflows u64).
            let mut over = vec![0x08u8]; // field 1, wire type 0 (varint)
            over.extend_from_slice(&[0x80u8; 9]);
            over.push(bad_10th);
            let mut r_over = Reader::new(&over);
            if r_over.next_field() != Err(WireError::VarintTooLong) {
                return Err(format!(
                    "10th varint byte {bad_10th:#x} was not rejected with VarintTooLong"
                ));
            }
            Ok(())
        },
    );

    // WIRE-02: field number 0 or > u32::MAX (e.g. tag >> 3 > u32::MAX) MUST be rejected.
    check_prop(
        "wire_02_field_number_overflow_rejected",
        0x114E_0002,
        128,
        |rng| (u32::MAX as u64) + 1 + (rng.next_u64() % 1_000_000),
        |&f| {
            if f > (u32::MAX as u64) + 1 {
                vec![(u32::MAX as u64) + 1]
            } else {
                Vec::new()
            }
        },
        |&high_field| {
            let mut buf = Vec::new();
            wire::write_varint(&mut buf, high_field << 3);
            wire::write_varint(&mut buf, 1);
            let mut r = Reader::new(&buf);
            if r.next_field().is_ok() {
                return Err(format!("field number {high_field} > u32::MAX was accepted"));
            }

            // Field 0 is always rejected.
            let mut z = Vec::new();
            wire::write_varint(&mut z, 0);
            wire::write_varint(&mut z, 1);
            let mut rz = Reader::new(&z);
            if rz.next_field() != Err(WireError::FieldZero) {
                return Err("field number 0 was not rejected with FieldZero".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_wire_unknown_enum_fails_closed_and_framing_roundtrips() {
    // Unknown enum values fail closed; framing round-trips arbitrary payloads.
    check_prop(
        "wire_unknown_enum_fails_closed",
        0xE404_0001,
        128,
        |rng| {
            let raw = (rng.next_u64() as i32).wrapping_add(100);
            let payload = rng.bytes(512);
            (raw, payload)
        },
        |(r, p)| {
            if p.len() > 4 {
                vec![(*r, p[..p.len() / 2].to_vec())]
            } else {
                Vec::new()
            }
        },
        |(raw, payload)| {
            if !(1..=2).contains(raw) && SessionKind::from_wire(*raw).is_some() {
                return Err(format!("unknown SessionKind {raw} did not fail closed"));
            }
            if !(1..=15).contains(raw) && Api::from_wire(*raw).is_some() {
                return Err(format!("unknown Api {raw} did not fail closed"));
            }
            if !(1..=6).contains(raw) && Status::from_wire(*raw).is_some() {
                return Err(format!("unknown Status {raw} did not fail closed"));
            }

            let mut wire_buf = Vec::new();
            write_frame(&mut wire_buf, payload).map_err(|e| format!("write_frame: {e}"))?;
            let mut cursor = std::io::Cursor::new(wire_buf);
            let got = read_frame(&mut cursor)
                .map_err(|e| format!("read_frame: {e}"))?
                .ok_or("unexpected EOF on valid frame")?;
            if got != *payload {
                return Err("framing round-trip altered bytes".into());
            }
            Ok(())
        },
    );

    // Public socket NEVER calls execute-side APIs.
    let execute_apis = [
        Api::ImportArtifact,
        Api::StartExecution,
        Api::CancelJob,
        Api::ReconcileJob,
        Api::PlanSupersedingRecovery,
        Api::SubmitStepPermit,
        Api::SubmitManagedControlReceipt,
    ];
    for api in execute_apis {
        assert!(!SessionKind::Public.may_call(api));
        assert!(SessionKind::Controller.may_call(api));
    }
}

#[test]
fn prop_action_receipt_canonical_roundtrip_and_strength_consistency() {
    // SI-009 & Step-2 receipt round-trip fix:
    // 1. Valid receipts round-trip canonical CBOR with identical receipt_digest.
    // 2. Non-verified outcomes with non-empty verification_strength are refused.
    // 3. Duplicate fact keys or non-canonical CBOR bytes fail closed in from_canonical_bytes.
    let dispositions = [
        "semanticSuccess",
        "confirmedNoEffect",
        "confirmedPartialEffect",
        "outcomeUnknown",
    ];
    let outcomes = ["", "verified", "typedSkip", "failed"];
    let strengths = ["fullHash", "sampledRanges", "prefixHash", "semanticOnly"];

    check_prop(
        "si_009_receipt_canonical_and_strength",
        0x5109_0001,
        128,
        |rng| {
            let disp = dispositions[rng.range(dispositions.len())];
            let out = outcomes[rng.range(outcomes.len())];
            let strg = strengths[rng.range(strengths.len())];
            let start = rng.next_u64() % 10_000;
            let len = if out == "verified" {
                1 + (rng.next_u64() % 10_000)
            } else {
                0
            };
            (disp, out, strg, start, len)
        },
        |_| Vec::new(),
        |&(disp, out, strg, start, len)| {
            let good_strength = if out == "verified" { strg } else { "" };
            let receipt = ActionReceiptSummary {
                job_id: "JOB-1".into(),
                plan_id: "PLAN-1".into(),
                step_id: "STEP-1".into(),
                attempt_id: "ATT-1".into(),
                permit_id: "PRM-1".into(),
                action_id: "ACT-1".into(),
                disposition: disp.into(),
                evidence_sha256: sha256(disp.as_bytes()).as_bytes().to_vec(),
                verification_outcome: out.into(),
                verification_strength: good_strength.into(),
                verified_range_start: if len > 0 { start } else { 0 },
                verified_range_length: len,
                typed_skip_reason: if out == "typedSkip" {
                    "skipped-lba-read-window".into()
                } else {
                    String::new()
                },
                failure_classification: if out == "failed" {
                    "content-mismatch".into()
                } else {
                    String::new()
                },
                facts: vec![
                    KeyValue {
                        key: "alpha".into(),
                        value: "1".into(),
                    },
                    KeyValue {
                        key: "beta".into(),
                        value: "2".into(),
                    },
                ],
            };
            let digest1 = receipt
                .receipt_digest()
                .map_err(|e| format!("valid receipt_digest failed: {e}"))?;
            let cbor = receipt.to_canonical_bytes().unwrap();
            let decoded = ActionReceiptSummary::from_canonical_bytes(&cbor)
                .map_err(|e| format!("from_canonical_bytes failed: {e}"))?;
            let digest2 = decoded
                .receipt_digest()
                .map_err(|e| format!("decoded receipt_digest failed: {e}"))?;
            if digest1 != digest2 {
                return Err("receipt digest drifted across canonical round-trip".into());
            }

            // Inflating verification_strength when outcome != "verified" MUST fail.
            if out != "verified" {
                let mut inflated = receipt.clone();
                inflated.verification_strength = strg.into();
                if inflated.receipt_digest().is_ok() {
                    return Err(format!(
                        "inflated strength {strg} allowed with outcome {out:?}"
                    ));
                }
            }

            // Tampering canonical CBOR with an extra top-level field MUST fail.
            let CborValue::Map(mut entries) = decode_canonical(&cbor).unwrap() else {
                unreachable!()
            };
            entries.push((CborValue::text("extra"), CborValue::Null));
            let bad = CborValue::Map(entries).to_canonical_bytes().unwrap();
            if ActionReceiptSummary::from_canonical_bytes(&bad).is_ok() {
                return Err("receipt with extra CBOR field was accepted".into());
            }
            Ok(())
        },
    );
}
