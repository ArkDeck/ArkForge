//! Deterministic, shrinking, zero-dependency property tests for `arkforge-engine`.
//!
//! Pins historical defects (`SI-001..006`, `SI-011`, `SI-012`, `AF-CONF-JOURNAL-013`,
//! `PR #13`) and formal-audit fixes (extra CBOR fields in journal records, fsync-before-commit,
//! `WorkflowEffect::Mutating` in `possible_effects`, live `PermitLedger` parity).

use arkforge_authority_api::EffectSetCompleteness;
use arkforge_core::digest::{CborValue, decode_canonical, sha256};
use arkforge_core::effect::{ByteRange, DataImpact, DataImpactState, PersistentEffect};
use arkforge_core::ids::{ActionId, OpaqueId, PartitionId, StepId};
use arkforge_core::projection::{PrivateActionRecord, PrivateActionRole, StoredProviderPlan};
use arkforge_core::step::{SemanticTarget, WorkflowEffect};
use arkforge_engine::JobState;
use arkforge_engine::durable::DurableJournal;
use arkforge_engine::journal::{FsyncPolicy, Journal, JournalRecord, JournalRecordKind};
use arkforge_engine::recovery::{CrashDisposition, PermitDisposition, PermitLedger, fact};
use arkforge_engine::superseding::{
    EffectObservation, ReconcileVerdict, possible_effects, reconcile,
};
use std::path::PathBuf;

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

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arkforge-eng-prop-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn id(s: &str) -> OpaqueId {
    OpaqueId::new(s).unwrap()
}

const ALL_STATES: [JobState; 16] = [
    JobState::Planned,
    JobState::AwaitingStart,
    JobState::Preflight,
    JobState::AwaitingPermit,
    JobState::StepIntentDurable,
    JobState::Dispatching,
    JobState::ReceiptDurable,
    JobState::Checkpointed,
    JobState::RebindWait,
    JobState::Postflight,
    JobState::Succeeded,
    JobState::ConfirmedFailed,
    JobState::CancelledSafe,
    JobState::OutcomeUnknown,
    JobState::Reconciling,
    JobState::RecoveryAssessable,
];

#[test]
fn prop_job_state_machine_closed_graph_and_terminal_absorbers() {
    // SI-001/004/005/006: Terminal states have zero outgoing edges;
    // OutcomeUnknown never transitions back to Dispatching, Succeeded, or CancelledSafe;
    // total edge count equals 28.
    let mut edges = 0usize;
    for &from in &ALL_STATES {
        for &to in &ALL_STATES {
            if from.may_transition_to(to) {
                edges += 1;
                assert!(
                    !from.is_terminal(),
                    "terminal state {from:?} must have 0 outgoing edges, found -> {to:?}"
                );
                assert_ne!(from, to, "self-loop found on {from:?}");
            }
        }
    }
    assert_eq!(edges, 27, "expected 27 closed state-machine transitions");
    assert!(
        !JobState::Dispatching.may_transition_to(JobState::CancelledSafe),
        "JSM-04: dispatching must never jump directly to cancelledSafe"
    );
    assert!(
        !JobState::Reconciling.may_transition_to(JobState::OutcomeUnknown),
        "JSM-05: reconciling must not cycle back to outcomeUnknown"
    );
    assert!(
        JobState::Reconciling.may_transition_to(JobState::RecoveryAssessable),
        "JSM-05: inconclusive reconciliation concludes in recoveryAssessable"
    );
    for forbidden in [
        JobState::Dispatching,
        JobState::Succeeded,
        JobState::CancelledSafe,
        JobState::StepIntentDurable,
        JobState::AwaitingPermit,
    ] {
        assert!(!JobState::OutcomeUnknown.may_transition_to(forbidden));
    }
}

#[test]
fn prop_journal_chain_tamper_extra_fields_and_fsync_policy() {
    // SI-002, AF-CONF-JOURNAL-013, Step-2 extra unauthenticated CBOR field fix.
    check_prop(
        "journal_chain_and_extra_field_tamper",
        0x104A_0002,
        64,
        |rng| {
            let count = 2 + rng.range(6);
            let mut kinds = Vec::with_capacity(count);
            for _ in 0..count {
                kinds.push(JournalRecordKind::ALL[rng.range(JournalRecordKind::ALL.len())]);
            }
            let flip_record = rng.range(count);
            (kinds, flip_record)
        },
        |(kinds, f)| {
            if kinds.len() > 2 {
                vec![(kinds[..2].to_vec(), (*f).min(1))]
            } else {
                Vec::new()
            }
        },
        |(kinds, flip_record)| {
            let mut journal = Journal::new();
            for (idx, &kind) in kinds.iter().enumerate() {
                journal
                    .append(
                        kind,
                        1_000 + idx as u64,
                        idx as u64,
                        id("JOB-1"),
                        vec![(id("k"), format!("v{idx}"))],
                    )
                    .map_err(|e| format!("append failed: {e}"))?;
            }
            journal
                .verify()
                .map_err(|e| format!("valid chain failed verify: {e}"))?;

            // Extra unauthenticated CBOR field must be rejected by from_canonical_bytes.
            let target = &journal.records()[*flip_record];
            let raw = target.to_canonical_bytes().unwrap();
            let CborValue::Map(mut entries) = decode_canonical(&raw).unwrap() else {
                unreachable!()
            };
            entries.push((
                CborValue::text("unauthenticatedExtra"),
                CborValue::Unsigned(9),
            ));
            let tampered_extra = CborValue::Map(entries).to_canonical_bytes().unwrap();
            if JournalRecord::from_canonical_bytes(&tampered_extra).is_ok() {
                return Err("journal record with extra CBOR field was accepted".into());
            }

            // Dropping any of the 10 mandatory fields must be rejected.
            let CborValue::Map(orig_entries) = decode_canonical(&raw).unwrap() else {
                unreachable!()
            };
            for drop_idx in 0..orig_entries.len() {
                let mut missing = orig_entries.clone();
                missing.remove(drop_idx);
                let bad = CborValue::Map(missing).to_canonical_bytes().unwrap();
                if JournalRecord::from_canonical_bytes(&bad).is_ok() {
                    return Err(format!("record missing field #{drop_idx} was accepted"));
                }
            }

            // Downgrading a Durable record's fsyncPolicy to Buffered fails DurableJournal::open.
            if let Some(durable_rec) = journal
                .records()
                .iter()
                .find(|r| r.kind.fsync_policy() == FsyncPolicy::Durable)
            {
                let mut downgraded = durable_rec.clone();
                downgraded.sequence = 1;
                downgraded.previous_digest =
                    arkforge_core::Sha256Digest::from_bytes(arkforge_engine::journal::CHAIN_ORIGIN);
                downgraded.fsync_policy = FsyncPolicy::Buffered;
                downgraded.record_digest = downgraded.recompute_digest().unwrap();
                let frame = downgraded.to_canonical_bytes().unwrap();
                let dir = TempDir::new("fsync-policy");
                let path = dir.0.join("downgraded.journal");
                let mut raw_file = b"ARKFJRN1".to_vec();
                raw_file.extend_from_slice(&(frame.len() as u32).to_be_bytes());
                raw_file.extend_from_slice(&frame);
                std::fs::write(&path, &raw_file).unwrap();
                if DurableJournal::open(&path).is_ok() {
                    return Err("downgraded FsyncPolicy::Buffered on durable record passed".into());
                }
            }
            Ok(())
        },
    );
}

#[test]
fn prop_durable_journal_torn_tail_replay_never_drops_or_corrupts() {
    // SI-002: Every possible byte truncation offset of a multi-record DurableJournal
    // either replays as an exact valid prefix (when torn in frame) or fails cleanly on magic.
    let dir = TempDir::new("torn");
    let path = dir.0.join("job.journal");
    let mut dj = DurableJournal::open(&path).unwrap().0;
    for seq in 0..5u64 {
        dj.append(
            JournalRecordKind::StepIntentRecorded,
            10_000 + seq,
            seq,
            id("JOB-TORN"),
            vec![
                (id(fact::JOB_ID), "JOB-TORN".into()),
                (id(fact::PERMIT_ID), format!("PRM-{seq}")),
            ],
        )
        .unwrap();
    }
    let expected_records: Vec<_> = dj.journal().records().to_vec();
    drop(dj);
    let full_bytes = std::fs::read(&path).unwrap();

    check_prop(
        "durable_journal_torn_tail_prefix_safety",
        0x704A_0001,
        96,
        |rng| rng.range(full_bytes.len() + 1),
        |&cut| if cut > 8 { vec![cut - 1] } else { Vec::new() },
        |&cut| {
            let cut_path = dir.0.join(format!("cut-{cut}.journal"));
            std::fs::write(&cut_path, &full_bytes[..cut]).unwrap();
            let res = DurableJournal::open(&cut_path);
            let _ = std::fs::remove_file(&cut_path);
            if cut == 0 {
                let (reopened, rep) = res.map_err(|e| format!("empty file failed: {e}"))?;
                if !reopened.journal().is_empty() || rep.records_replayed != 0 {
                    return Err("empty file replayed records".into());
                }
                return Ok(());
            }
            if cut < 8 {
                if res.is_ok() {
                    return Err(format!("truncated magic ({cut}B) succeeded"));
                }
                return Ok(());
            }
            let (reopened, rep) =
                res.map_err(|e| format!("valid torn tail at {cut} failed: {e}"))?;
            let got = reopened.journal().records();
            if got.len() != rep.records_replayed {
                return Err("records_replayed mismatched journal len".into());
            }
            if got != &expected_records[..got.len()] {
                return Err(format!(
                    "replayed records at cut {cut} were not an exact prefix"
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_permit_ledger_inductive_and_crash_disposition_never_replays() {
    // SI-003 & SI-012: Random valid permit event histories satisfy:
    // 1. Live incremental `journal.permit_ledger()` agrees with batch replay.
    // 2. Once `Consumed`, no later record ever revokes `Consumed` or permits dispatch.
    // 3. `CrashDisposition::derive` NEVER permits external effect and classifies
    //    Intent/Consuming/Dispatching without receipt as `OutcomeUnknown`.
    let permit_kinds = [
        JournalRecordKind::StepPermitAccepted,
        JournalRecordKind::StepIntentRecorded,
        JournalRecordKind::PermitConsuming,
        JournalRecordKind::ExternalDispatchStarted,
        JournalRecordKind::SemanticReceiptRecorded,
        JournalRecordKind::PermitConsumed,
        JournalRecordKind::StepCheckpointed,
    ];

    check_prop(
        "permit_ledger_and_crash_disposition_invariants",
        0xB341_0003,
        160,
        |rng| {
            let n = 1 + rng.range(10);
            let mut ops = Vec::with_capacity(n);
            for _ in 0..n {
                let permit_idx = rng.range(3);
                let kind = permit_kinds[rng.range(permit_kinds.len())];
                let has_receipt = rng.bool();
                ops.push((permit_idx, kind, has_receipt));
            }
            ops
        },
        |ops| {
            if ops.len() > 1 {
                vec![ops[..ops.len() - 1].to_vec()]
            } else {
                Vec::new()
            }
        },
        |ops| {
            let mut journal = Journal::new();
            journal
                .append(
                    JournalRecordKind::JobCreated,
                    1,
                    0,
                    id("JOB-P"),
                    vec![(id(fact::JOB_ID), "JOB-P".into())],
                )
                .unwrap();

            let mut consumed_permits: std::collections::BTreeMap<String, String> =
                std::collections::BTreeMap::new();

            for (i, &(pidx, kind, has_receipt)) in ops.iter().enumerate() {
                let pid = format!("PRM-{pidx}");
                let mut facts = vec![
                    (id(fact::JOB_ID), "JOB-P".into()),
                    (id(fact::STEP_ID), format!("STEP-{pidx}")),
                    (id(fact::PERMIT_ID), pid.clone()),
                ];
                if matches!(
                    kind,
                    JournalRecordKind::SemanticReceiptRecorded | JournalRecordKind::PermitConsumed
                ) && has_receipt
                {
                    facts.push((
                        id(fact::RECEIPT_DIGEST),
                        sha256(&(i as u64).to_le_bytes()).to_hex(),
                    ));
                }
                journal
                    .append(kind, 100 + i as u64, i as u64 + 1, id("JOB-P"), facts)
                    .unwrap();

                let live = journal.permit_ledger();
                let rebuilt = PermitLedger::from_journal(&journal);
                for k in 0..3 {
                    let check_id = format!("PRM-{k}");
                    if live.disposition(&check_id) != rebuilt.disposition(&check_id) {
                        return Err("live PermitLedger diverged from from_journal".into());
                    }
                }

                // Inductive permanence of Consumed: once Consumed, stays Consumed with SAME digest.
                if let PermitDisposition::Consumed { receipt_digest } = live.disposition(&pid) {
                    consumed_permits
                        .entry(pid.clone())
                        .or_insert(receipt_digest);
                }
                for (cid, want_digest) in &consumed_permits {
                    match live.disposition(cid) {
                        PermitDisposition::Consumed { receipt_digest }
                            if receipt_digest == *want_digest => {}
                        other => {
                            return Err(format!(
                                "permit {cid} lost Consumed({want_digest}): became {other:?}"
                            ));
                        }
                    }
                    if live.disposition(cid).permits_dispatch() {
                        return Err(format!("consumed permit {cid} still permits_dispatch"));
                    }
                }

                // CrashDisposition NEVER allows replay of an external effect.
                let disp = CrashDisposition::derive(&journal, "JOB-P");
                if disp.permits_external_effect() {
                    return Err(format!(
                        "CrashDisposition permitted external effect: {disp:?}"
                    ));
                }
                // CRASH-01: if ANY permit in the job's ledger is unresolved, derive MUST return OutcomeUnknown.
                if !live.unresolved().is_empty()
                    && !matches!(disp, CrashDisposition::OutcomeUnknown { .. })
                {
                    return Err(format!(
                        "CRASH-01 violated: unresolved permits {:?} yielded {disp:?}",
                        live.unresolved()
                    ));
                }
            }
            Ok(())
        },
    );

    // CRASH-02: A StepCheckpointed occurring before a permit's first settling receipt
    // MUST classify as OutcomeUnknown even when a valid receipt appears later.
    check_prop(
        "crash_02_premature_checkpoint_forces_outcome_unknown",
        0xC4A5_0002,
        48,
        |rng| rng.range(4),
        |_| Vec::new(),
        |&prefix_len| {
            let mut j = Journal::new();
            j.append(
                JournalRecordKind::JobCreated,
                1,
                1,
                id("JOB-C2"),
                vec![(id(fact::JOB_ID), "JOB-C2".into())],
            )
            .unwrap();
            let pre_kinds = [
                JournalRecordKind::StepPermitAccepted,
                JournalRecordKind::StepIntentRecorded,
                JournalRecordKind::PermitConsuming,
                JournalRecordKind::ExternalDispatchStarted,
            ];
            for (idx, &k) in pre_kinds[..prefix_len].iter().enumerate() {
                j.append(
                    k,
                    10 + idx as u64,
                    1,
                    id("JOB-C2"),
                    vec![
                        (id(fact::JOB_ID), "JOB-C2".into()),
                        (id(fact::PERMIT_ID), "PRM-C2".into()),
                    ],
                )
                .unwrap();
            }
            // Premature checkpoint BEFORE receipt:
            j.append(
                JournalRecordKind::StepCheckpointed,
                50,
                1,
                id("JOB-C2"),
                vec![
                    (id(fact::JOB_ID), "JOB-C2".into()),
                    (id(fact::PERMIT_ID), "PRM-C2".into()),
                ],
            )
            .unwrap();
            j.append(
                JournalRecordKind::SemanticReceiptRecorded,
                60,
                1,
                id("JOB-C2"),
                vec![
                    (id(fact::JOB_ID), "JOB-C2".into()),
                    (id(fact::PERMIT_ID), "PRM-C2".into()),
                    (id(fact::RECEIPT_DIGEST), sha256(b"r").to_hex()),
                ],
            )
            .unwrap();
            match CrashDisposition::derive(&j, "JOB-C2") {
                CrashDisposition::OutcomeUnknown { permit_id } if permit_id == "PRM-C2" => Ok(()),
                other => Err(format!(
                    "CRASH-02 violated: premature checkpoint yielded {other:?}"
                )),
            }
        },
    );
}

#[test]
fn prop_superseding_mutating_never_dropped_and_reconcile_four_way() {
    // Step-2 superseding.rs fix (WorkflowEffect::Mutating) & SI-011 4-way reconcile.
    let settled = DataImpact {
        userdata: DataImpactState::Overwritten,
        calibration: DataImpactState::Preserved,
        non_volatile_config: DataImpactState::Preserved,
        secure_storage: DataImpactState::Preserved,
    };

    check_prop(
        "superseding_mutating_and_reconcile_4way",
        0x50BE_0011,
        128,
        |rng| {
            let n_obs = rng.range(6);
            let obs_kinds: Vec<usize> = (0..n_obs).map(|_| rng.range(3)).collect();
            let mutating_is_bounded = rng.bool();
            (obs_kinds, mutating_is_bounded)
        },
        |(obs, b)| {
            if obs.len() > 1 {
                vec![(obs[..obs.len() - 1].to_vec(), *b)]
            } else {
                Vec::new()
            }
        },
        |(obs_kinds, mutating_is_bounded)| {
            // Unresolved WorkflowEffect::Mutating action MUST contribute persistent effect or Unbounded.
            let mut journal = Journal::new();
            journal
                .append(
                    JournalRecordKind::StepIntentRecorded,
                    10,
                    1,
                    id("JOB-M"),
                    vec![
                        (id(fact::JOB_ID), "JOB-M".into()),
                        (id(fact::STEP_ID), "STEP-M".into()),
                        (id(fact::PERMIT_ID), "PRM-M".into()),
                    ],
                )
                .unwrap();
            let action = PrivateActionRecord {
                action_id: ActionId::new("ACT-M").unwrap(),
                step_id: StepId::new("STEP-M").unwrap(),
                role: PrivateActionRole::PrimaryEffect,
                effect_class: WorkflowEffect::Mutating,
                declared_target: if *mutating_is_bounded {
                    Some(SemanticTarget::Partition(PartitionId::new("boot").unwrap()))
                } else {
                    None
                },
                declared_range: if *mutating_is_bounded {
                    Some(ByteRange::new(0, 4096).unwrap())
                } else {
                    None
                },
                content_digest: Some(sha256(b"mutating-bytes")),
                body: CborValue::Null,
            };
            let pe = possible_effects(
                &journal,
                &StoredProviderPlan {
                    actions: vec![action],
                },
                &settled,
            );
            if *mutating_is_bounded {
                if pe.effects.persistent.is_empty() {
                    return Err("bounded Mutating unresolved action was silently dropped".into());
                }
            } else if pe.completeness != EffectSetCompleteness::Unbounded {
                return Err("unbounded Mutating unresolved action was not marked Unbounded".into());
            }

            // SI-011 4-way reconcile classification.
            let observations: Vec<(PersistentEffect, EffectObservation)> = obs_kinds
                .iter()
                .enumerate()
                .map(|(i, &k)| {
                    let eff = PersistentEffect::WritePartition {
                        partition: PartitionId::new(format!("p{i}")).unwrap(),
                        range: ByteRange::new(0, 512).unwrap(),
                        content: sha256(&(i as u64).to_le_bytes()),
                    };
                    let o = match k {
                        0 => EffectObservation::Present,
                        1 => EffectObservation::Absent,
                        _ => EffectObservation::Indeterminate,
                    };
                    (eff, o)
                })
                .collect();
            let verdict = reconcile(&observations);
            let has_indet = obs_kinds.contains(&2);
            let n_pres = obs_kinds.iter().filter(|&&k| k == 0).count();
            let n_abs = obs_kinds.iter().filter(|&&k| k == 1).count();
            if obs_kinds.is_empty() || has_indet {
                if !matches!(verdict, ReconcileVerdict::StillUnknown { .. }) {
                    return Err(format!(
                        "indeterminate/empty reconcile did not return StillUnknown: {verdict:?}"
                    ));
                }
            } else if n_abs == 0 {
                if verdict != ReconcileVerdict::Succeeded {
                    return Err(format!("all-Present did not return Succeeded: {verdict:?}"));
                }
            } else if n_pres == 0 {
                if verdict != ReconcileVerdict::ConfirmedNotExecuted {
                    return Err(format!(
                        "all-Absent did not return ConfirmedNotExecuted: {verdict:?}"
                    ));
                }
            } else if verdict
                != (ReconcileVerdict::ConfirmedPartial {
                    present: n_pres,
                    absent: n_abs,
                })
            {
                return Err(format!(
                    "mixed Present/Absent did not return ConfirmedPartial: {verdict:?}"
                ));
            }
            Ok(())
        },
    );
}
