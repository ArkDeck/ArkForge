//! Executable spec-integrity guards replacing prose rules from AUTHORING.md,
//! GROWTH.md, state-machines/README.md, conformance/README.md, and AGENTS.md.

use arkforge_core::yaml::{self, YamlValue};
use arkforge_engine::JobState;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn spec_root() -> PathBuf {
    repo_root().join("docs/spec")
}

fn collect_files(dir: &Path, skip_dir_names: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && skip_dir_names.contains(&name)
            {
                continue;
            }
            collect_files(&path, skip_dir_names, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn manifest_matches_committed_spec_tree_and_suite_counts() {
    let root = repo_root();
    let spec = spec_root();
    let manifest_text = std::fs::read_to_string(spec.join("manifest.yaml")).expect("manifest.yaml");
    let manifest = yaml::parse(&manifest_text).expect("manifest.yaml parses as strict YAML");

    let manifest_version = manifest
        .get("version")
        .and_then(YamlValue::as_scalar)
        .expect("manifest version");
    assert!(
        manifest_version.starts_with("1.0.0-"),
        "docs/spec/manifest.yaml version has unexpected format: {manifest_version}"
    );

    let versions_yaml = std::fs::read_to_string(root.join("api/versions.yaml")).expect("versions");
    assert!(
        versions_yaml.contains(&format!(
            "specVersion: {}",
            arkforge_conformance::SPEC_VERSION
        )),
        "api/versions.yaml does not match arkforge_conformance::SPEC_VERSION ({})",
        arkforge_conformance::SPEC_VERSION
    );

    let mut declared_files = BTreeSet::new();
    for entry in manifest
        .get("files")
        .and_then(YamlValue::as_sequence)
        .expect("manifest.files sequence")
    {
        let rel = entry
            .get("path")
            .and_then(YamlValue::as_scalar)
            .expect("manifest.files[].path");
        assert!(
            spec.join(rel).exists(),
            "docs/spec/manifest.yaml lists missing file: {rel}"
        );
        assert!(
            declared_files.insert(rel.to_string()),
            "duplicate path in docs/spec/manifest.yaml: {rel}"
        );
    }

    for entry in manifest
        .get("external")
        .and_then(YamlValue::as_sequence)
        .expect("manifest.external sequence")
    {
        let rel = entry
            .get("path")
            .and_then(YamlValue::as_scalar)
            .expect("manifest.external[].path");
        assert!(
            root.join(rel).exists(),
            "docs/spec/manifest.yaml external lists missing path: {rel}"
        );
    }

    // Every non-fixture file under docs/spec/ (except manifest.yaml itself) must
    // be listed in manifest.yaml so no orphan prose or schema accumulates silently.
    let mut actual_files = Vec::new();
    collect_files(&spec, &["v1"], &mut actual_files);
    for file in actual_files {
        let rel = file
            .strip_prefix(&spec)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "manifest.yaml" {
            continue;
        }
        assert!(
            declared_files.contains(&rel),
            "docs/spec/{rel} exists on disk but is missing from docs/spec/manifest.yaml"
        );
    }

    // Suite case counts in manifest.yaml must match docs/spec/conformance/v1/<suite>/.
    let mut declared_suites = BTreeMap::new();
    for suite in manifest
        .get("suites")
        .and_then(YamlValue::as_sequence)
        .expect("manifest.suites sequence")
    {
        let id = suite
            .get("id")
            .and_then(YamlValue::as_scalar)
            .expect("suite id");
        let count: usize = suite
            .get("cases")
            .and_then(YamlValue::as_scalar)
            .expect("suite cases")
            .parse()
            .expect("numeric suite case count");
        assert!(
            declared_suites.insert(id.to_string(), count).is_none(),
            "duplicate suite id in manifest.yaml: {id}"
        );
    }

    let v1_root = spec.join("conformance/v1");
    let mut actual_suites = BTreeMap::new();
    for entry in std::fs::read_dir(&v1_root)
        .expect("conformance/v1")
        .flatten()
    {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let suite_id = path.file_name().unwrap().to_string_lossy().to_string();
        let cases = std::fs::read_dir(&path)
            .expect("suite dir")
            .flatten()
            .filter(|case_entry| case_entry.path().is_dir())
            .count();
        actual_suites.insert(suite_id, cases);
    }

    assert_eq!(
        declared_suites, actual_suites,
        "docs/spec/manifest.yaml suite counts drifted from docs/spec/conformance/v1"
    );
}

fn parse_job_state(name: &str) -> JobState {
    match name {
        "planned" => JobState::Planned,
        "awaitingStart" => JobState::AwaitingStart,
        "preflight" => JobState::Preflight,
        "awaitingPermit" => JobState::AwaitingPermit,
        "stepIntentDurable" => JobState::StepIntentDurable,
        "dispatching" => JobState::Dispatching,
        "receiptDurable" => JobState::ReceiptDurable,
        "checkpointed" => JobState::Checkpointed,
        "rebindWait" => JobState::RebindWait,
        "postflight" => JobState::Postflight,
        "succeeded" => JobState::Succeeded,
        "confirmedFailed" => JobState::ConfirmedFailed,
        "cancelledSafe" => JobState::CancelledSafe,
        "outcomeUnknown" => JobState::OutcomeUnknown,
        "reconciling" => JobState::Reconciling,
        "recoveryAssessable" => JobState::RecoveryAssessable,
        other => panic!("unknown JobState in job.yaml: {other:?}"),
    }
}

#[test]
fn job_state_machine_yaml_matches_rust_transition_table() {
    let source = std::fs::read_to_string(spec_root().join("state-machines/job.yaml"))
        .expect("state-machines/job.yaml");
    let doc = yaml::parse(&source).expect("job.yaml parses as strict YAML");

    let all_rust_states = [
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

    let mut yaml_states = BTreeSet::new();
    for entry in doc
        .get("states")
        .and_then(YamlValue::as_sequence)
        .expect("job.yaml states")
    {
        let id = entry
            .get("id")
            .and_then(YamlValue::as_scalar)
            .expect("state id");
        let state = parse_job_state(id);
        assert!(
            yaml_states.insert(state),
            "duplicate state in job.yaml: {id}"
        );
        let terminal = entry
            .get("terminal")
            .and_then(YamlValue::as_scalar)
            .expect("terminal flag")
            == "true";
        let permits_dispatch = entry
            .get("permits_external_dispatch")
            .and_then(YamlValue::as_scalar)
            .expect("permits_external_dispatch flag")
            == "true";
        assert_eq!(
            terminal,
            state.is_terminal(),
            "job.yaml terminal flag disagrees with Rust for {id}"
        );
        assert_eq!(
            permits_dispatch,
            state.permits_external_dispatch(),
            "job.yaml permits_external_dispatch disagrees with Rust for {id}"
        );
    }

    let rust_state_set: BTreeSet<JobState> = all_rust_states.into_iter().collect();
    assert_eq!(
        yaml_states, rust_state_set,
        "job.yaml state set drifted from arkforge_engine::JobState"
    );

    let mut yaml_edges = BTreeSet::new();
    for transition in doc
        .get("transitions")
        .and_then(YamlValue::as_sequence)
        .expect("job.yaml transitions")
    {
        let from = parse_job_state(
            transition
                .get("from")
                .and_then(YamlValue::as_scalar)
                .expect("transition.from"),
        );
        let to = parse_job_state(
            transition
                .get("to")
                .and_then(YamlValue::as_scalar)
                .expect("transition.to"),
        );
        assert!(
            yaml_edges.insert((from, to)),
            "duplicate transition edge in job.yaml: {from:?} -> {to:?}"
        );
    }

    let mut rust_edges = BTreeSet::new();
    for &from in &all_rust_states {
        for &to in &all_rust_states {
            if from.may_transition_to(to) {
                rust_edges.insert((from, to));
            }
        }
    }

    assert_eq!(
        yaml_edges, rust_edges,
        "job.yaml transitions drifted from JobState::may_transition_to"
    );
}

#[test]
fn fuzz_seeds_and_conformance_tree_stay_within_size_budget() {
    // Replaces GROWTH.md prose limits with executable bounds:
    // - each reviewed fuzz seed under fuzz/corpus/*/seed-* stays <= 64 KiB
    // - docs/spec/conformance/v1 stays <= 5 MiB total
    const MAX_SEED_BYTES: u64 = 64 * 1024;
    const MAX_CONFORMANCE_TOTAL_BYTES: u64 = 5 * 1024 * 1024;

    let root = repo_root();
    let mut seed_files = Vec::new();
    collect_files(&root.join("fuzz/corpus"), &[], &mut seed_files);
    let mut checked_seeds = 0usize;
    for path in seed_files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.starts_with("seed-") {
            continue;
        }
        let size = std::fs::metadata(&path).expect("seed metadata").len();
        assert!(
            size <= MAX_SEED_BYTES,
            "{} is {size} bytes, exceeding the 64 KiB fuzz seed budget",
            path.display()
        );
        checked_seeds += 1;
    }
    assert!(checked_seeds > 0, "expected reviewed fuzz seeds");

    let mut fixture_files = Vec::new();
    collect_files(&spec_root().join("conformance/v1"), &[], &mut fixture_files);
    let total_bytes: u64 = fixture_files
        .iter()
        .map(|p| std::fs::metadata(p).expect("fixture metadata").len())
        .sum();
    assert!(
        total_bytes <= MAX_CONFORMANCE_TOTAL_BYTES,
        "docs/spec/conformance/v1 is {total_bytes} bytes, exceeding the 5 MiB budget"
    );
}

#[test]
fn requirement_files_follow_authoring_contract() {
    // Replaces AUTHORING.md prose rules:
    // - every requirements/*.md declares a valid file status
    // - every ### AF-<AREA>-<NNN> uses a known area and is globally unique
    let valid_statuses = ["normative", "draft", "informative", "withdrawn"];
    let valid_areas = [
        "DIG", "ID", "ART", "PROF", "PLAN", "PROJ", "EFF", "AUTH", "ENG", "JRN", "CRASH", "REC",
        "VER", "TRN", "CTL", "IPC", "CLI", "PORT", "YAML",
    ];

    let spec = spec_root();
    let mut req_files = Vec::new();
    collect_files(&spec.join("requirements"), &[], &mut req_files);
    req_files.push(spec.join("model/strict-yaml.md"));
    req_files.sort();

    let mut seen_ids = BTreeMap::new();
    for file in req_files {
        if file.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let rel = file
            .strip_prefix(&spec)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&file).expect("requirement file");
        let file_status = text
            .lines()
            .take(10)
            .find_map(|line| line.strip_prefix("status: "))
            .map(str::trim)
            .unwrap_or_else(|| panic!("{rel} is missing a top-level `status:` header"));
        assert!(
            valid_statuses
                .iter()
                .any(|allowed| file_status.starts_with(allowed)),
            "{rel} has unrecognized status `{file_status}`"
        );

        for (index, line) in text.lines().enumerate() {
            if let Some(rest) = line.strip_prefix("### AF-") {
                let id_tail = rest
                    .split_once(' ')
                    .map(|(id, _)| id)
                    .unwrap_or(rest)
                    .trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
                let full_id = format!("AF-{id_tail}");
                let area = id_tail.split('-').next().unwrap_or("");
                assert!(
                    valid_areas.contains(&area),
                    "{rel}:{}: requirement {full_id} uses unknown area `{area}`",
                    index + 1
                );
                if let Some(previous) = seen_ids.insert(full_id.clone(), rel.clone()) {
                    panic!(
                        "duplicate requirement id {full_id} in {previous} and {rel}:{}",
                        index + 1
                    );
                }
            }
        }
    }
    assert!(!seen_ids.is_empty());
}

#[test]
fn cli_spec_cites_no_removed_commands() {
    let cli_md = std::fs::read_to_string(spec_root().join("requirements/cli.md"))
        .expect("docs/spec/requirements/cli.md");
    for removed in [
        "`doctor`",
        "`flash apply`",
        "`flash assess`",
        "`job watch",
        "`device show`",
        "`device probe`",
        "`artifact inspect`",
    ] {
        assert!(
            !cli_md.contains(removed),
            "docs/spec/requirements/cli.md still cites removed CLI command {removed}"
        );
    }
}
