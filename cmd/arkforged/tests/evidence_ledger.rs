//! Machine-checked evidence, profile, transcript, durability, and packaging boundaries.
//!
//! Enforces safety invariants directly on Rust constants, published profiles,
//! synthetic transcripts, entitlements, and release packaging scripts rather
//! than matching prose in Markdown documents.

use arkforge_artifact::pac;
use arkforge_transport::transcript::{self, TranscriptProvenance};
use std::collections::BTreeSet;

const DAYU600_PROFILE: &str = include_str!("../../../profiles/dayu600.yaml");
const DAYU600_TRANSCRIPT: &str =
    include_str!("../../../test/transcripts/dayu600-research-synthetic.yaml");

#[test]
fn dayu600_execution_unknowns_are_non_empty_and_unique() {
    assert!(
        !pac::DAYU600_EXECUTION_UNKNOWNS.is_empty(),
        "DAYU600 execution unknowns must stay declared while hardware gates are open"
    );
    let mut seen = BTreeSet::new();
    for (id, description) in pac::DAYU600_EXECUTION_UNKNOWNS {
        assert!(id.starts_with("UNI-U"), "unexpected unknown id {id:?}");
        assert!(!description.is_empty(), "{id} has an empty description");
        assert!(seen.insert(id), "duplicate unknown id {id}");
    }
}

#[test]
fn the_dayu600_profile_references_only_static_ad004_evidence() {
    let profile = arkforge_core::profile::load(DAYU600_PROFILE).unwrap();
    let refs: Vec<&str> = profile
        .evidence_refs
        .iter()
        .map(|reference| reference.as_str())
        .collect();
    assert_eq!(
        refs,
        vec!["AD-004"],
        "the only confirmed DAYU600 evidence is AD-004"
    );
}

#[test]
fn dayu600_transcript_stays_marked_synthetic_and_non_authoritative() {
    let parsed = transcript::parse(DAYU600_TRANSCRIPT).unwrap();
    assert_eq!(parsed.provenance, TranscriptProvenance::Synthetic);
    assert!(!parsed.provenance.supports_protocol_claims());
}

#[test]
fn journal_durability_scope_stays_process_death_only() {
    assert_eq!(
        arkforge_engine::durable::JOURNAL_DURABILITY_SCOPE,
        arkforge_engine::durable::DurabilityScope::ProcessDeathOnly,
        "durable journal must declare process-death-only scope until power-loss evidence exists"
    );
    assert!(
        !arkforge_engine::durable::JOURNAL_DURABILITY_SCOPE.claims_power_loss_safety(),
        "power-loss safety must not be claimed without F_FULLFSYNC and power-loss evidence"
    );
}

#[test]
fn the_entitlement_deadlock_stays_closed_by_empty_entitlements() {
    let source = arkforged::packaging::ARKFORGED_ENTITLEMENTS;
    assert!(
        arkforged::packaging::plist_keys(source).is_empty(),
        "an entitlement key appeared in packaging/macos/arkforged.entitlements"
    );

    let sandboxed = "<plist><dict><key>com.apple.security.app-sandbox</key><true/></dict></plist>";
    assert_eq!(
        arkforged::packaging::plist_keys(sandboxed),
        vec!["com.apple.security.app-sandbox"],
        "the reader must detect com.apple.security.app-sandbox"
    );
}

#[test]
fn native_packaging_excludes_retired_vendor_toolchain() {
    let package_script = include_str!("../../../packaging/macos/package-arkforge.sh");
    assert!(!package_script.contains("rkdeveloptool"));
    assert!(!package_script.contains("RKDEVELOPTOOL"));
}
