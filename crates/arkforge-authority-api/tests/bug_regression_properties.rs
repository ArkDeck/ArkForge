//! Deterministic, shrinking, zero-dependency property tests for `arkforge-authority-api`.
//!
//! Pins permit verification invariants (HMAC authenticity, single-use, pairing epoch,
//! expiry boundary `now >= expires_at`, context field binding, canonical CBOR round-trip)
//! and `evaluate_freshness` continuity precedence & overflow safety.

use arkforge_authority_api::authority_side::mint_integrity_tag;
use arkforge_authority_api::{
    ContinuityBreak, ControllerPairingSecret, CurrentFacts, DispatchIntent, FreshnessVerdict,
    PairingEpoch, PermitVerificationError, StepAdmissionSnapshot, StepPermit, evaluate_freshness,
    verify_permit,
};
use arkforge_core::digest::{CborValue, Sha256Digest, decode_canonical, sha256};
use arkforge_core::ids::{
    AttemptId, ControllerSessionId, JobId, OpaqueId, PermitId, PlanId, StepId,
};
use arkforge_core::{AuthorityBindingRef, AuthorityNamespace};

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

fn fixture_permit_and_intent(seed: u64) -> (ControllerPairingSecret, StepPermit, DispatchIntent) {
    let secret = ControllerPairingSecret::new(
        PairingEpoch(1 + (seed % 100)),
        sha256(&seed.to_le_bytes()).as_bytes().to_vec(),
    );
    let binding = AuthorityBindingRef {
        authority_namespace: AuthorityNamespace::new("test-auth").unwrap(),
        binding_id: OpaqueId::new(format!("bind-{seed}")).unwrap(),
        binding_revision: 1 + (seed % 10),
        stable_identity_digest: sha256(b"stable-target"),
    };
    let plan_digest = sha256(b"plan");
    let pub_step = sha256(b"pub-step");
    let priv_act = sha256(b"priv-act");
    let eff = sha256(b"eff");
    let dev = sha256(b"dev");
    let issued = 10_000 + (seed % 50_000);
    let expires = issued + 30_000;

    let mut permit = StepPermit {
        permit_id: PermitId::new(format!("PRM-{seed}")).unwrap(),
        authority_namespace: binding.authority_namespace.clone(),
        controller_session_id: ControllerSessionId::new("SESS-1").unwrap(),
        job_id: JobId::new("JOB-1").unwrap(),
        plan_id: PlanId::new("PLAN-1").unwrap(),
        plan_digest,
        step_id: StepId::new("STEP-1").unwrap(),
        attempt_id: AttemptId::new("ATT-1").unwrap(),
        public_step_digest: pub_step,
        private_action_digest: priv_act,
        effect_set_digest: eff,
        authority_binding: binding.clone(),
        admitted_device_facts_digest: dev,
        issued_at_epoch_ms: issued,
        expires_at_epoch_ms: expires,
        single_use: true,
        integrity_tag: arkforge_authority_api::PermitIntegrityTag {
            epoch: secret.epoch(),
            tag: Sha256Digest::from_bytes([0u8; 32]),
        },
    };
    permit.integrity_tag = mint_integrity_tag(&permit, &secret).unwrap();

    let intent = DispatchIntent {
        controller_session_id: permit.controller_session_id.clone(),
        job_id: permit.job_id.clone(),
        plan_id: permit.plan_id.clone(),
        plan_digest,
        step_id: permit.step_id.clone(),
        attempt_id: permit.attempt_id.clone(),
        public_step_digest: pub_step,
        private_action_digest: priv_act,
        effect_set_digest: eff,
        authority_binding: binding,
        admitted_device_facts_digest: dev,
        now_epoch_ms: issued + 100,
    };
    (secret, permit, intent)
}

#[test]
fn prop_permit_verification_tamper_expiry_single_use_and_canonical_decode() {
    check_prop(
        "permit_verification_strictness",
        0xBE41_0001,
        128,
        |rng| (rng.next_u64(), rng.range(32), rng.range(9)),
        |_| Vec::new(),
        |&(seed, tag_byte_idx, field_mut)| {
            let (secret, permit, intent) = fixture_permit_and_intent(seed);

            // Baseline verifies and canonical signing_body round-trips cleanly.
            verify_permit(&permit, &secret, &intent, false)
                .map_err(|e| format!("valid permit rejected: {e}"))?;
            let body = permit.signing_body().unwrap();
            let decoded = StepPermit::from_canonical_bytes(&body)
                .map_err(|e| format!("canonical permit decode failed: {e}"))?;
            if decoded.signing_body().unwrap() != body {
                return Err("decoded permit signing_body differed".into());
            }

            // Extra CBOR field in canonical permit bytes fails closed.
            let CborValue::Map(mut entries) = decode_canonical(&body).unwrap() else {
                unreachable!()
            };
            entries.push((CborValue::text("extra"), CborValue::Null));
            let extra_bytes = CborValue::Map(entries).to_canonical_bytes().unwrap();
            if StepPermit::from_canonical_bytes(&extra_bytes).is_ok() {
                return Err("permit with extra CBOR field was accepted".into());
            }

            // Already consumed ALWAYS fails with AlreadyConsumed.
            if verify_permit(&permit, &secret, &intent, true)
                != Err(PermitVerificationError::AlreadyConsumed)
            {
                return Err("already_consumed permit was not rejected".into());
            }

            // Flipping ANY bit in the integrity tag fails with IntegrityTagInvalid.
            let mut bad_tag = permit.clone();
            let mut bytes = *bad_tag.integrity_tag.tag.as_bytes();
            bytes[tag_byte_idx] ^= 1;
            bad_tag.integrity_tag.tag = Sha256Digest::from_bytes(bytes);
            if verify_permit(&bad_tag, &secret, &intent, false)
                != Err(PermitVerificationError::IntegrityTagInvalid)
            {
                return Err("1-bit flipped integrity tag was not rejected".into());
            }

            // Expiry boundary: now == expires_at_epoch_ms MUST be expired.
            let mut at_expiry = intent.clone();
            at_expiry.now_epoch_ms = permit.expires_at_epoch_ms;
            if !matches!(
                verify_permit(&permit, &secret, &at_expiry, false),
                Err(PermitVerificationError::Expired { .. })
            ) {
                return Err("permit at exact expiry boundary was accepted".into());
            }

            // Re-minting with single_use = false MUST fail with NotSingleUse.
            let mut multi = permit.clone();
            multi.single_use = false;
            multi.integrity_tag = mint_integrity_tag(&multi, &secret).unwrap();
            if verify_permit(&multi, &secret, &intent, false)
                != Err(PermitVerificationError::NotSingleUse)
            {
                return Err("single_use=false permit was accepted".into());
            }

            // Stale pairing epoch fails closed.
            let old_secret = ControllerPairingSecret::new(
                PairingEpoch(secret.epoch().0 + 1),
                sha256(&seed.to_le_bytes()).as_bytes().to_vec(),
            );
            if !matches!(
                verify_permit(&permit, &old_secret, &intent, false),
                Err(PermitVerificationError::StalePairingEpoch { .. })
            ) {
                return Err("stale pairing epoch permit was accepted".into());
            }

            // Mutating any single intent binding field fails closed (even with authentic permit).
            let mut wrong_intent = intent.clone();
            match field_mut {
                0 => wrong_intent.plan_digest = sha256(b"other-plan"),
                1 => wrong_intent.private_action_digest = sha256(b"other-act"),
                2 => {
                    wrong_intent.controller_session_id = ControllerSessionId::new("SESS-2").unwrap()
                }
                3 => wrong_intent.job_id = JobId::new("JOB-2").unwrap(),
                4 => wrong_intent.plan_id = PlanId::new("PLAN-2").unwrap(),
                5 => wrong_intent.step_id = StepId::new("STEP-2").unwrap(),
                6 => wrong_intent.attempt_id = AttemptId::new("ATT-2").unwrap(),
                7 => wrong_intent.public_step_digest = sha256(b"other-pub"),
                _ => wrong_intent.admitted_device_facts_digest = sha256(b"other-dev"),
            }
            if verify_permit(&permit, &secret, &wrong_intent, false).is_ok() {
                return Err(format!(
                    "mismatched DispatchIntent field #{field_mut} was accepted"
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_evaluate_freshness_continuity_precedence_and_clock_safety() {
    // Continuity breaks ALWAYS take precedence over StaleSnapshot, even when expired;
    // clock rollback (now < captured) never panics or underflows `elapsed_ms`.
    check_prop(
        "freshness_continuity_precedence_and_no_underflow",
        0xF4E5_0001,
        160,
        |rng| {
            let captured = rng.next_u64() % 1_000_000;
            let deadline = captured.saturating_add(1 + (rng.next_u64() % 60_000));
            let now = rng.next_u64() % 1_100_000;
            let break_kind = rng.range(7); // 0 = intact, 1..=6 = specific break
            let also_stale = rng.bool();
            (captured, deadline, now, break_kind, also_stale)
        },
        |_| Vec::new(),
        |&(captured, deadline, now, break_kind, also_stale)| {
            let d1 = sha256(b"dev");
            let d2 = sha256(b"sess");
            let d3 = sha256(b"prov");
            let d4 = sha256(b"tool");
            let d5 = sha256(b"art");
            let snap = StepAdmissionSnapshot {
                captured_at_epoch_ms: captured,
                freshness_deadline_epoch_ms: deadline,
                device_facts_digest: d1,
                transport_session_digest: Some(d2),
                provider_facts_digest: d3,
                toolchain_facts_digest: d4,
                artifact_facts_digest: d5,
            };
            let mut cur = CurrentFacts {
                now_epoch_ms: if also_stale { deadline } else { now },
                device_facts_digest: d1,
                transport_session_digest: Some(d2),
                saw_detach_since_snapshot: false,
                provider_facts_digest: d3,
                toolchain_facts_digest: d4,
                artifact_facts_digest: d5,
            };
            let other = sha256(b"changed");
            let expected_break = match break_kind {
                1 => {
                    cur.saw_detach_since_snapshot = true;
                    Some(ContinuityBreak::DetachObserved)
                }
                2 => {
                    cur.transport_session_digest = Some(other);
                    Some(ContinuityBreak::SessionChanged)
                }
                3 => {
                    cur.device_facts_digest = other;
                    Some(ContinuityBreak::DeviceFactsChanged)
                }
                4 => {
                    cur.provider_facts_digest = other;
                    Some(ContinuityBreak::ProviderFactsChanged)
                }
                5 => {
                    cur.toolchain_facts_digest = other;
                    Some(ContinuityBreak::ToolchainFactsChanged)
                }
                6 => {
                    cur.artifact_facts_digest = other;
                    Some(ContinuityBreak::ArtifactFactsChanged)
                }
                _ => None,
            };

            let verdict = evaluate_freshness(&snap, &cur);
            if let Some(brk) = expected_break {
                if verdict != FreshnessVerdict::ContinuityBroken(brk) {
                    return Err(format!(
                        "continuity break {brk:?} did not take precedence: got {verdict:?}"
                    ));
                }
                if verdict.permits_dispatch() || verdict.is_retryable_without_device_blame() {
                    return Err("ContinuityBroken must forbid dispatch and not be retryable".into());
                }
            } else if cur.now_epoch_ms < captured || cur.now_epoch_ms >= deadline {
                if !matches!(verdict, FreshnessVerdict::StaleSnapshot { .. }) {
                    return Err(format!(
                        "clock-rollback or expired snapshot (now={}, cap={captured}, dl={deadline}) returned {verdict:?}",
                        cur.now_epoch_ms
                    ));
                }
                if cur.now_epoch_ms < captured
                    && verdict != (FreshnessVerdict::StaleSnapshot { elapsed_ms: 0 })
                {
                    return Err(format!(
                        "clock rollback did not saturate elapsed_ms to 0: {verdict:?}"
                    ));
                }
                if verdict.permits_dispatch() || !verdict.is_retryable_without_device_blame() {
                    return Err("StaleSnapshot verdict flags wrong".into());
                }
            } else if verdict != FreshnessVerdict::Fresh || !verdict.permits_dispatch() {
                return Err(format!("valid fresh snapshot returned {verdict:?}"));
            }
            Ok(())
        },
    );
}
