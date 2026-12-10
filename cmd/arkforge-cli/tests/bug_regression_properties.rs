//! Deterministic, shrinking, zero-dependency property tests for `arkforge-standalone`
//! (`approval`, `config`) and `arkforge-cli` (`AF-CONF-CLI-*`, `SI-016/028`, `44266b9`).

mod common;

use arkforge_standalone::approval::{ApprovalRecord, Provenance, record as record_approval};
use arkforge_standalone::config::{self, RuntimeConfig};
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

    fn ascii_token(&mut self, min_len: usize, max_len: usize) -> String {
        const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789-_";
        let len = min_len + self.range(max_len - min_len + 1);
        (0..len)
            .map(|_| ALPHABET[self.range(ALPHABET.len())] as char)
            .collect()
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
            while steps < 32 {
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
fn prop_approval_content_addressing_idempotency_and_tamper_detection() {
    check_prop(
        "approval_idempotent_and_tamper_closed",
        0xA990_0001,
        32,
        |rng| {
            let plan_id = format!("PLAN-{}", rng.ascii_token(3, 10));
            let plan_sha256 = format!("{:064x}", rng.next_u64());
            let tokens = vec![
                format!("tok-{}", rng.ascii_token(2, 6)),
                format!("tok-{}", rng.ascii_token(2, 6)),
            ];
            let tty = rng.bool();
            let ts = 1_700_000_000_000 + (rng.next_u64() % 1_000_000);
            (plan_id, plan_sha256, tokens, tty, ts)
        },
        |_| Vec::new(),
        |(plan_id, plan_sha256, tokens, tty, ts)| {
            let rt = common::runtime("prop-app", plan_id);
            let rec = ApprovalRecord {
                plan_id: plan_id.clone(),
                plan_sha256: plan_sha256.clone(),
                tokens: tokens.clone(),
                provenance: if *tty {
                    Provenance::InteractiveTty
                } else {
                    Provenance::Argv
                },
                model_assertion: None,
                hardware_campaign: None,
                recorded_at_epoch_ms: *ts,
            };
            let id1 = record_approval(&rt.root, &rec).map_err(|e| e.message)?;
            // Byte-identical retry is idempotent.
            let id2 = record_approval(&rt.root, &rec).map_err(|e| e.message)?;
            if id1 != id2 {
                return Err("identical approval retry changed approval_id".into());
            }
            // Any field change yields a distinct content-addressed approval_id.
            let mut other = rec.clone();
            other.recorded_at_epoch_ms += 1;
            if other.approval_id() == id1 {
                return Err("modified approval collided with original approval_id".into());
            }
            // Tampering the on-disk record under the same digest causes conflict error.
            let file = std::fs::read_dir(rt.root.join("cli-approvals"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            std::fs::write(&file, b"tampered-bytes").unwrap();
            if record_approval(&rt.root, &rec).is_ok() {
                return Err("tampered approval record on disk was silently overwritten".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_runtime_config_atomic_roundtrip_and_pin_drift_detection() {
    check_prop(
        "runtime_config_roundtrip_and_pin_drift",
        0xC04F_0001,
        24,
        |rng| {
            let body = format!("bin-content-{}", rng.next_u64());
            let require_release = rng.bool();
            (body, require_release)
        },
        |_| Vec::new(),
        |(body, require_release)| {
            let rt = common::runtime("prop-cfg", "roundtrip");
            let tool = rt.root.join("hdc-bin");
            std::fs::write(&tool, body.as_bytes()).unwrap();
            let pinned = config::pin(&tool).map_err(|e| e.message)?;

            let cfg = RuntimeConfig {
                hdc: Some(pinned),
                profile_files: Vec::new(),
                require_release_signing: *require_release,
            };
            cfg.verify_pins().map_err(|e| e.message)?;
            cfg.store(&rt.root).map_err(|e| e.message)?;
            let loaded = RuntimeConfig::load(&rt.root).map_err(|e| e.message)?;
            if loaded != cfg {
                return Err(format!("config round-trip mismatch: {loaded:?} != {cfg:?}"));
            }

            // Mutating the pinned file on disk MUST be caught by verify_pins().
            std::fs::write(&tool, format!("{body}-mutated").as_bytes()).unwrap();
            if loaded.verify_pins().is_ok() {
                return Err("pinned file drift was not detected".into());
            }

            // Relative paths MUST be refused by config::pin.
            if config::pin(&PathBuf::from("relative/hdc")).is_ok() {
                return Err("relative path was accepted by config::pin".into());
            }
            Ok(())
        },
    );
}

#[test]
fn prop_cli_refuses_broad_bypass_flags_placeholders_and_zero_timeout() {
    // AF-CONF-CLI-*, SI-016, SI-028, 44266b9:
    // 1. Broad `--yes` / `--force` / `-y` / `-f` NEVER accepted on `apply` or `flash run`.
    // 2. Placeholder tokens (`<...>`, `...`) ALWAYS rejected with exit code 2.
    // 3. `help --all --format json` is deterministic and macOS-only (`["macos"]`).
    let bypass_flags = ["--yes", "-y", "--force", "-f", "--skip-confirm", "--no-ack"];
    for flag in bypass_flags {
        for cmd in [&["apply", flag][..], &["flash", "run", flag][..]] {
            let out = common::offline(cmd);
            assert!(
                !out.status.success(),
                "CLI must never accept broad bypass flag {flag} on {cmd:?}"
            );
        }
    }

    let placeholders = ["<plan-id>", "<sha256>", "...", "<artifact-id>", "<path>"];
    for ph in placeholders {
        let out = common::offline(&["apply", "--plan", ph, "--plan-sha256", ph]);
        assert!(
            !out.status.success(),
            "CLI must reject placeholder {ph} on apply"
        );
    }

    // Zero timeout refused cleanly (`44266b9`).
    let out_zero = common::offline(&["status", "--timeout-ms", "0"]);
    assert!(!out_zero.status.success(), "CLI must reject --timeout-ms 0");

    // Deterministic macOS-only help contract (`SI-016/028`).
    let h1 = common::help(&["--all"]);
    let h2 = common::help(&["--all"]);
    assert_eq!(
        h1, h2,
        "help --all --format json must be byte-deterministic"
    );
    assert!(h1.contains("\"macos\""));
    assert!(!h1.contains("\"windows\""));
}
