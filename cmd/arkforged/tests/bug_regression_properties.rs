//! Deterministic, shrinking, zero-dependency property tests for `arkforged`,
//! `arkforge-provider` (RockUSB protocol), `arkforge-transport` (USB identity),
//! and macOS Mach-O signing/entitlement packaging.
//!
//! Pins historical defects (`AD-007`, `AD-008/009`, `AD-013`, `AD-018`, `AD-028..032`,
//! `SI-004`, `SI-007`) and Step-2 formal-audit fixes (GPT overlapping `last_lba` &
//! duplicate names, non-zero CSW residue, `CANCEL-02` cancel in `Reconciling`,
//! clock-rollback `job_id` collision, `canonical_facts_digest` order independence).

use arkforge_artifact::inflate::Crc32;
use arkforge_artifact::{dayu200, fixture};
use arkforge_authority_api::authority_side::mint_integrity_tag;
use arkforge_authority_api::{
    ControllerPairingSecret, CurrentFacts, PairingEpoch, PermitIntegrityTag, StepPermit,
};
use arkforge_core::digest::sha256;
use arkforge_core::identity::{
    HostPlatform, MaturityKey, MaturityState, ToolchainIdentity, ToolchainKind, Version,
};
use arkforge_core::ids::{
    AttemptId, ControllerSessionId, JobId, OpaqueId, PermitId, PlanId, StepId,
};
use arkforge_core::plan::{ExecutionPurpose, FlashPlanEnvelope, PlanMaterialization};
use arkforge_core::profile::{self, DeviceProfile};
use arkforge_core::projection::StoredProviderPlan;
use arkforge_core::{
    AuthorityBindingRef, AuthorityNamespace, AuthoritySupportBinding, AuthoritySupportState,
    Sha256Digest,
};
use arkforge_engine::JobState;
use arkforge_engine::durable::DurableJournal;
use arkforge_engine::journal::JournalRecordKind;
use arkforge_engine::recovery::fact as jfact;
use arkforge_ipc::messages::{JobEventKind, KeyValue, SubmitManagedControlReceiptRequest};
use arkforge_provider::rockchip::RockchipProvider;
use arkforge_provider::rockusb_protocol::{
    LOGICAL_BLOCK_BYTES, RockUsbBulkIo, RockUsbProtocol, RockUsbProtocolError,
};
use arkforge_provider::{
    FlashIntent, FlashProvider, MaterializeRequest, MaturityRegistry, ProbeContext,
};
use arkforge_transport::replay::TranscriptTransport;
use arkforge_transport::usb::{UsbDeviceRecord, UsbEnumerator, UsbTransport};
use arkforge_transport::{DeviceTransport, TransportError, TypedDiscoveryFilter, transcript};
use arkforged::jobs::{AdmissionFacts, JobError, JobRegistry, canonical_facts_digest};
use arkforged::packaging::{self, ARKFORGED_ENTITLEMENTS};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::OnceLock;

const PROFILE_SOURCE: &str = include_str!("../../../profiles/dayu200.yaml");
const CAMPAIGN: &str = include_str!("../../../test/transcripts/dayu200-gj4-ecamp-96effff15.yaml");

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
            "arkforge-daemon-prop-{label}-{}-{id}",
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

// ---- Mock RockUSB bulk I/O ----------------------------------------------------

#[derive(Debug, Default)]
struct MockBulkIo {
    reads: VecDeque<Vec<u8>>,
    writes: Vec<Vec<u8>>,
}

impl RockUsbBulkIo for MockBulkIo {
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.writes.push(bytes.to_vec());
        Ok(())
    }

    fn read_some(&mut self, bytes: &mut [u8]) -> Result<usize, String> {
        let next = self.reads.pop_front().ok_or("unexpected read_some")?;
        let n = next.len().min(bytes.len());
        bytes[..n].copy_from_slice(&next[..n]);
        Ok(n)
    }

    fn read_exact(&mut self, bytes: &mut [u8]) -> Result<(), String> {
        let next = self.reads.pop_front().ok_or("unexpected read_exact")?;
        if next.len() != bytes.len() {
            return Err(format!("read_exact len {} != {}", next.len(), bytes.len()));
        }
        bytes.copy_from_slice(&next);
        Ok(())
    }
}

fn csw(tag: u32, residue: u32, status: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(13);
    out.extend_from_slice(b"USBS");
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&residue.to_le_bytes());
    out.push(status);
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(bytes);
    c.finalize()
}

fn build_gpt_image(entries: &[(&str, u64, u64)]) -> Vec<u8> {
    let mut img = vec![0u8; 34 * LOGICAL_BLOCK_BYTES];
    // Protective MBR at LBA 0
    img[510] = 0x55;
    img[511] = 0xaa;
    // Partition entries at LBA 2 (128 entries * 128 bytes)
    let entry_off = 2 * LOGICAL_BLOCK_BYTES;
    for (i, (name, first, last)) in entries.iter().enumerate() {
        let base = entry_off + i * 128;
        img[base] = 0xaf; // non-zero type GUID
        img[base + 16] = (i + 1) as u8; // unique GUID
        img[base + 32..base + 40].copy_from_slice(&first.to_le_bytes());
        img[base + 40..base + 48].copy_from_slice(&last.to_le_bytes());
        for (j, ch) in name.encode_utf16().take(36).enumerate() {
            img[base + 56 + j * 2..base + 58 + j * 2].copy_from_slice(&ch.to_le_bytes());
        }
    }
    let entries_crc = crc32(&img[entry_off..entry_off + 128 * 128]);
    // Primary GPT header at LBA 1
    let h = &mut img[LOGICAL_BLOCK_BYTES..2 * LOGICAL_BLOCK_BYTES];
    h[0..8].copy_from_slice(b"EFI PART");
    h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    h[12..16].copy_from_slice(&92u32.to_le_bytes());
    h[24..32].copy_from_slice(&1u64.to_le_bytes()); // current_lba
    h[32..40].copy_from_slice(&1_000_000u64.to_le_bytes()); // backup_lba
    h[40..48].copy_from_slice(&34u64.to_le_bytes()); // first_usable
    h[48..56].copy_from_slice(&999_966u64.to_le_bytes()); // last_usable
    h[72..80].copy_from_slice(&2u64.to_le_bytes()); // entries_lba
    h[80..84].copy_from_slice(&128u32.to_le_bytes()); // num_entries
    h[84..88].copy_from_slice(&128u32.to_le_bytes()); // entry_size
    h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let hdr_crc = crc32(&h[0..92]);
    h[16..20].copy_from_slice(&hdr_crc.to_le_bytes());
    img
}

#[test]
fn prop_rockusb_csw_residue_and_gpt_overlap_duplicate_rejection() {
    // Step-2 RockUSB fixes: non-zero CSW residue rejected on read_lba/write_lba,
    // and GPT parser rejects overlapping `last_lba` and duplicate partition names.
    check_prop(
        "rockusb_csw_nonzero_residue_rejected",
        0x40CB_0001,
        96,
        |rng| {
            let residue = 1u32 + (rng.next_u64() as u32 % 4096);
            let is_write = rng.bool();
            let tag = 1u32 + (rng.next_u64() as u32 % 100_000);
            (residue, is_write, tag)
        },
        |&(_r, w, t)| vec![(1, w, t)],
        |&(residue, is_write, tag)| {
            let mut io = MockBulkIo::default();
            if is_write {
                io.reads.push_back(csw(tag, residue, 0));
                let mut proto = RockUsbProtocol::new(&mut io, tag);
                let data = vec![0xaa; LOGICAL_BLOCK_BYTES];
                match proto.write_lba(64, &data) {
                    Err(RockUsbProtocolError::CommandFailed { residue: r, .. }) if r == residue => {
                        Ok(())
                    }
                    other => Err(format!(
                        "write_lba did not reject non-zero residue {residue}: {other:?}"
                    )),
                }
            } else {
                io.reads.push_back(vec![0u8; LOGICAL_BLOCK_BYTES]);
                io.reads.push_back(csw(tag, residue, 0));
                let mut proto = RockUsbProtocol::new(&mut io, tag);
                match proto.read_lba(64, 1) {
                    Err(RockUsbProtocolError::CommandFailed { residue: r, .. }) if r == residue => {
                        Ok(())
                    }
                    other => Err(format!(
                        "read_lba did not reject non-zero residue {residue}: {other:?}"
                    )),
                }
            }
        },
    );

    check_prop(
        "rockusb_gpt_rejects_overlap_and_duplicate_names",
        0x40CB_0002,
        64,
        |rng| {
            let base = 100u64 + (rng.next_u64() % 10_000);
            let len = 10u64 + (rng.next_u64() % 1000);
            let duplicate_name = rng.bool();
            (base, len, duplicate_name)
        },
        |_| Vec::new(),
        |&(base, len, duplicate_name)| {
            let gpt = if duplicate_name {
                build_gpt_image(&[
                    ("dup", base, base + len),
                    ("dup", base + len + 10, base + len + 20),
                ])
            } else {
                // Exact inclusive last_lba overlap: second starts at first's last_lba!
                build_gpt_image(&[
                    ("p1", base, base + len),
                    ("p2", base + len, base + len + 50),
                ])
            };
            let mut io = MockBulkIo::default();
            // read_partition_table reads LBA 0..34 (1 chunk of 34 sectors)
            io.reads.push_back(gpt);
            io.reads.push_back(csw(1, 0, 0));
            let mut proto = RockUsbProtocol::new(&mut io, 1);
            if proto.read_partition_table().is_ok() {
                return Err(format!(
                    "malformed GPT (duplicate_name={duplicate_name}) was accepted"
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn prop_packaging_entitlements_and_fuzz_resilience() {
    // AD-007: Shipped entitlement plist has 0 keys; any random/mutated non-empty XML dict
    // produces non-empty `plist_keys`, and arbitrary byte buffers never panic `packaging::read`.
    assert!(
        packaging::plist_keys(ARKFORGED_ENTITLEMENTS).is_empty(),
        "shipped arkforged.entitlements must declare zero keys (AD-007)"
    );

    check_prop(
        "ad_007_entitlements_and_macho_read_never_panics",
        0xAD07_0001,
        128,
        |rng| {
            (
                rng.bytes(512),
                rng.range(packaging::FORBIDDEN_ENTITLEMENTS.len()),
            )
        },
        |(b, k)| {
            if b.len() > 8 {
                vec![(b[..b.len() / 2].to_vec(), *k)]
            } else {
                Vec::new()
            }
        },
        |(raw, forbidden_idx)| {
            let key = packaging::FORBIDDEN_ENTITLEMENTS[*forbidden_idx].0;
            let plist = format!("<plist><dict><key>{key}</key><true/></dict></plist>");
            let keys = packaging::plist_keys(&plist);
            if keys != vec![key.to_string()] {
                return Err(format!("plist_keys missed forbidden key {key}: {keys:?}"));
            }
            // Random bytes must either fail cleanly or succeed without panicking.
            let _ = packaging::read(raw);
            Ok(())
        },
    );
}

#[derive(Debug)]
struct StaticEnum(Vec<UsbDeviceRecord>);

impl UsbEnumerator for StaticEnum {
    fn enumerate(&self) -> Result<Vec<UsbDeviceRecord>, TransportError> {
        Ok(self.0.clone())
    }
}

#[test]
fn prop_usb_transport_fails_closed_on_unmeasured_vid_pid_and_honors_profile_mode() {
    // AD-008/009/013: Unmeasured VID/PID yields zero devices (never guessed);
    // PID 0x5000 (hdc-normal) resolves via Profile even if product_name lies and says "Maskrom".
    let profile = profile::load(PROFILE_SOURCE).unwrap();
    let known: std::collections::BTreeSet<(u16, u16)> = profile
        .usb_identities
        .iter()
        .map(|u| (u.vendor_id, u.product_id))
        .collect();

    check_prop(
        "ad_008_013_usb_profile_mode_authority",
        0xAD13_0001,
        128,
        |rng| {
            let vid = rng.next_u64() as u16;
            let pid = rng.next_u64() as u16;
            let loc = rng.next_u64() as u32;
            (vid, pid, loc)
        },
        |_| Vec::new(),
        |&(vid, pid, loc)| {
            if !known.contains(&(vid, pid)) {
                let transport = UsbTransport::new(
                    &profile,
                    Box::new(StaticEnum(vec![UsbDeviceRecord {
                        vendor_id: vid,
                        product_id: pid,
                        location_id: loc,
                        serial: Some("SN-UNKNOWN".into()),
                        product_name: Some("Maskrom".into()),
                        vendor_name: Some("Unknown".into()),
                        bcd_device: None,
                    }])),
                );
                let found = transport
                    .discover(&TypedDiscoveryFilter::default(), 1000)
                    .map_err(|e| format!("discover errored: {e}"))?;
                if !found.is_empty() {
                    return Err(format!(
                        "unmeasured VID:PID {vid:04x}:{pid:04x} was reported as a device"
                    ));
                }
            }

            // AD-013: PID 0x5000 on Rockchip VID 0x2207 is ALWAYS hdc-normal, never maskrom.
            let lying_transport = UsbTransport::new(
                &profile,
                Box::new(StaticEnum(vec![UsbDeviceRecord {
                    vendor_id: 0x2207,
                    product_id: 0x5000,
                    location_id: loc,
                    serial: Some("BOARD-1".into()),
                    product_name: Some("Maskrom".into()),
                    vendor_name: Some("Rockchip".into()),
                    bcd_device: None,
                }])),
            );
            let obs = lying_transport
                .discover(&TypedDiscoveryFilter::default(), 1000)
                .unwrap();
            if obs.len() != 1 || obs[0].mode.as_str() != "hdc-normal" {
                return Err(format!(
                    "PID 0x5000 did not resolve strictly to hdc-normal: {obs:?}"
                ));
            }
            Ok(())
        },
    );
}

fn plan_fixture() -> &'static (
    FlashPlanEnvelope,
    StoredProviderPlan,
    DeviceProfile,
    AdmissionFacts,
) {
    static FIXTURE: OnceLock<(
        FlashPlanEnvelope,
        StoredProviderPlan,
        DeviceProfile,
        AdmissionFacts,
    )> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let profile = profile::load(PROFILE_SOURCE).unwrap();
        let archive = fixture::dayu200_archive();
        let manifest = dayu200::inspect(archive.as_slice()).unwrap();
        let campaign = transcript::parse(CAMPAIGN).unwrap();
        let transport = TranscriptTransport::new(campaign);
        let obs = transport
            .discover(&TypedDiscoveryFilter::default(), 1_000_000)
            .unwrap()
            .into_iter()
            .find(|o| o.mode.as_str() == "hdc-normal")
            .unwrap();
        let provider = RockchipProvider::new();
        let probe = provider
            .probe(&ProbeContext {
                transport: &transport,
                observation: &obs,
                profile: &profile,
            })
            .unwrap();
        let toolchain = ToolchainIdentity {
            id: OpaqueId::new("arkforged-native-rockusb").unwrap(),
            kind: ToolchainKind::NativeProtocol,
            version: Version::new(0, 1, 0),
            backend_digest: sha256(b"prop-native"),
            upstream_ref: None,
        };
        let host = HostPlatform::new("macos", "aarch64").unwrap();
        let driver = sha256(b"driver");
        let evidence = sha256(b"evidence");
        let mut maturity = MaturityRegistry::new();
        maturity.publish(
            &MaturityKey {
                provider: provider.identity().clone(),
                profile: profile.identity().unwrap(),
                artifact_format: provider.descriptor().artifact_formats[0].clone(),
                toolchain: toolchain.clone(),
                host_platform: host.clone(),
                driver_facts_digest: driver,
                evidence_set_digest: evidence,
            },
            MaturityState::HardwareCampaign {
                campaign: "PROP-CAMP".into(),
            },
        );
        let binding = AuthorityBindingRef {
            authority_namespace: AuthorityNamespace::new("test-auth").unwrap(),
            binding_id: OpaqueId::new("TGT-PROP").unwrap(),
            binding_revision: 1,
            stable_identity_digest: sha256(b"board-prop"),
        };
        let req = MaterializeRequest {
            plan_id: PlanId::new("PLAN-PROP").unwrap(),
            execution_purpose: ExecutionPurpose::PrimaryFlash,
            intent: FlashIntent::FullRestore,
            artifact: &manifest,
            artifact_id: OpaqueId::new("ART-PROP").unwrap(),
            profile: &profile,
            probe: &probe,
            authority_binding: binding,
            authority_support: AuthoritySupportBinding {
                key_digest: sha256(b"auth-sup"),
                state: AuthoritySupportState::ProductionVerified,
            },
            toolchain: toolchain.clone(),
            host_platform: host,
            driver_facts_digest: driver,
            evidence_set_digest: evidence,
            created_at_epoch_ms: obs.observed_at_epoch_ms,
            plan_lifetime_ms: 600_000,
        };
        let materialized = provider
            .materialize_with_private_plan(&req, &maturity)
            .unwrap();
        let PlanMaterialization::Executable(envelope) = materialized.materialization else {
            panic!("expected executable plan");
        };
        let private_plan = materialized.private_plan.unwrap();
        let facts = AdmissionFacts {
            observation: obs,
            transport_session_digest: sha256(b"sess"),
            provider_facts_digest: probe.facts_digest,
            toolchain_facts_digest: toolchain.backend_digest,
            artifact_facts_digest: manifest.digest().unwrap(),
        };
        (*envelope, private_plan, profile, facts)
    })
}

#[test]
fn prop_job_registry_cancel_02_control_receipts_clock_rollback_and_sequence_monotonicity() {
    let (envelope, private_plan, profile, facts) = plan_fixture();
    let secret = ControllerPairingSecret::new(PairingEpoch(7), b"prop-secret-bytes".to_vec());

    // 1. Clock rollback never causes job_id / journal file collisions across arbitrary timestamps.
    check_prop(
        "clock_rollback_never_collides_job_id",
        0xC10C_0001,
        24,
        |rng| {
            let base = facts.observation.observed_at_epoch_ms;
            let t1 = base + (rng.next_u64() % 1000);
            let t2 = t1.saturating_sub(rng.next_u64() % 500);
            (t1, t2)
        },
        |_| Vec::new(),
        |&(t1, t2)| {
            let dir = TempDir::new("rollback");
            let mut reg = JobRegistry::new(&dir.0);
            let sess = ControllerSessionId::new("SESS-1").unwrap();
            let j1 = reg
                .start(envelope, private_plan, sess.clone(), facts, t1)
                .map_err(|e| format!("start 1 failed: {e}"))?;
            // Simulate daemon restart whose counter resets to 0 AND wall clock rolls back to t1!
            let mut reg2 = JobRegistry::open(&dir.0).map_err(|e| format!("reopen failed: {e}"))?;
            let j2 = reg2
                .start(envelope, private_plan, sess.clone(), facts, t1)
                .map_err(|e| format!("start 2 at identical timestamp failed: {e}"))?;
            let j3 = reg2
                .start(envelope, private_plan, sess, facts, t2)
                .map_err(|e| format!("start 3 at rolled-back timestamp failed: {e}"))?;
            if j1 == j2 || j2 == j3 || j1 == j3 {
                return Err(format!("job_id collision: {j1}, {j2}, {j3}"));
            }
            Ok(())
        },
    );

    // 2. canonical_facts_digest is permutation-invariant across arbitrary KeyValue orderings (SI-024).
    check_prop(
        "canonical_facts_digest_order_independent",
        0x5124_0001,
        128,
        |rng| {
            let n = 2 + rng.range(6);
            let mut kvs: Vec<KeyValue> = (0..n)
                .map(|i| KeyValue {
                    key: format!("fact-{i}"),
                    value: format!("val-{}", rng.next_u64() % 1000),
                })
                .collect();
            let mut shuffled = kvs.clone();
            for i in (1..n).rev() {
                let j = rng.range(i + 1);
                shuffled.swap(i, j);
            }
            kvs.sort_by(|a, b| a.key.cmp(&b.key));
            (kvs, shuffled)
        },
        |_| Vec::new(),
        |(ordered, shuffled)| {
            if canonical_facts_digest(ordered) != canonical_facts_digest(shuffled) {
                return Err("canonical_facts_digest depended on fact ordering".into());
            }
            Ok(())
        },
    );

    // 3. CANCEL-02 + AD-030 + AD-031 + SI-007:
    //    - Control receipt refusal (`accepted=false`) requires NO evidence digest and yields OutcomeUnknown.
    //    - `cancel` in `Reconciling` fails with `CancelWouldHideAnUnresolvedEffect` WITHOUT mutating journal.
    //    - `expire_stale_controls` moves overdue control request to OutcomeUnknown.
    //    - Reopened job preserves strictly monotonic event sequences (SI-007).
    check_prop(
        "cancel_02_control_refusal_expiry_and_monotonic_sequence",
        0xCA4C_0002,
        16,
        |rng| {
            (
                rng.bool(),
                facts.observation.observed_at_epoch_ms + (rng.next_u64() % 10_000),
            )
        },
        |_| Vec::new(),
        |&(test_refusal, now)| {
            let dir = TempDir::new("ctrl");
            let mut reg = JobRegistry::new(&dir.0);
            let sess = ControllerSessionId::new("SESS-C").unwrap();
            let job_id = reg
                .start(envelope, private_plan, sess.clone(), facts, now)
                .unwrap();

            let events = reg.job(&job_id).unwrap().events_from(0);
            let snap = events
                .iter()
                .find_map(|e| e.admission.clone())
                .ok_or("missing admission snapshot")?;
            let to_digest = |bytes: &[u8]| Sha256Digest::from_bytes(bytes.try_into().unwrap());
            let dev_digest = to_digest(&snap.admitted_device_facts_sha256);
            let mut permit = StepPermit {
                permit_id: PermitId::new("PRM-CTRL-0").unwrap(),
                authority_namespace: envelope.authority_binding.authority_namespace.clone(),
                controller_session_id: sess,
                job_id: JobId::new(&job_id).unwrap(),
                plan_id: envelope.plan_id.clone(),
                plan_digest: envelope.plan_digest,
                step_id: StepId::new(&snap.step_id).unwrap(),
                attempt_id: AttemptId::new(&snap.attempt_id).unwrap(),
                public_step_digest: to_digest(&snap.public_step_sha256),
                private_action_digest: to_digest(&snap.private_action_sha256),
                effect_set_digest: envelope.effect_set.digest().unwrap(),
                authority_binding: envelope.authority_binding.clone(),
                admitted_device_facts_digest: dev_digest,
                issued_at_epoch_ms: now,
                expires_at_epoch_ms: now + 60_000,
                single_use: true,
                integrity_tag: PermitIntegrityTag {
                    epoch: secret.epoch(),
                    tag: Sha256Digest::from_bytes([0u8; 32]),
                },
            };
            let tag = mint_integrity_tag(&permit, &secret).unwrap();
            permit.integrity_tag = tag;
            let current = CurrentFacts {
                now_epoch_ms: now + 10,
                device_facts_digest: dev_digest,
                transport_session_digest: Some(facts.transport_session_digest),
                saw_detach_since_snapshot: false,
                provider_facts_digest: facts.provider_facts_digest,
                toolchain_facts_digest: facts.toolchain_facts_digest,
                artifact_facts_digest: facts.artifact_facts_digest,
            };
            reg.submit_permit(
                &job_id,
                &snap.request_id,
                Some((permit, tag.tag.as_bytes().to_vec(), tag.epoch.0)),
                "",
                &secret,
                envelope,
                private_plan,
                profile,
                Some(current),
                now + 10,
            )
            .map_err(|e| format!("submit_permit failed: {e}"))?;

            if test_refusal {
                // AD-030: accepted=false requires NO evidence digest and moves to OutcomeUnknown.
                let ctrl_req = reg
                    .job(&job_id)
                    .unwrap()
                    .events_from(0)
                    .into_iter()
                    .find_map(|e| e.control_request)
                    .ok_or("expected managed control request on step 0")?;
                reg.submit_control_receipt(
                    &SubmitManagedControlReceiptRequest {
                        job_id: job_id.clone(),
                        request_id: ctrl_req.request_id,
                        action: ctrl_req.action,
                        accepted: false,
                        failure_reason: "board refused reboot".into(),
                        evidence_sha256: Vec::new(),
                        facts: Vec::new(),
                    },
                    envelope,
                    private_plan,
                    now + 20,
                )
                .map_err(|e| format!("refusal receipt rejected: {e}"))?;
            } else {
                // AD-031: Overdue control request expires cleanly to OutcomeUnknown.
                let expired = reg.expire_stale_controls(now + 10_000_000);
                if expired != vec![job_id.clone()] {
                    return Err(format!("overdue control did not expire: {expired:?}"));
                }
            }
            if reg.job(&job_id).unwrap().state() != JobState::OutcomeUnknown {
                return Err("job did not enter OutcomeUnknown".into());
            }

            // CANCEL-02: Enter Reconciling and prove cancel fails WITHOUT appending journal records!
            reg.begin_reconcile(&job_id, sha256(b"pe"), "bounded", 1, now + 30)
                .map_err(|e| format!("begin_reconcile failed: {e}"))?;
            let before_len = reg.job(&job_id).unwrap().journal().len();
            match reg.cancel(&job_id, now + 40) {
                Err(JobError::CancelWouldHideAnUnresolvedEffect) => {}
                other => return Err(format!("cancel in Reconciling returned {other:?}")),
            }
            if reg.job(&job_id).unwrap().journal().len() != before_len {
                return Err("cancel in Reconciling mutated journal!".into());
            }
            if reg.job(&job_id).unwrap().state() != JobState::Reconciling {
                return Err("cancel in Reconciling mutated state!".into());
            }

            // SI-007: Reopen journal and ensure event sequences stay strictly monotonic.
            let old_max_seq = reg.job(&job_id).unwrap().last_sequence();
            drop(reg);
            let reopened = JobRegistry::open(&dir.0).unwrap();
            let job = reopened.job(&job_id).unwrap();
            let seqs: Vec<u64> = job.events_from(0).into_iter().map(|e| e.sequence).collect();
            for w in seqs.windows(2) {
                if w[1] <= w[0] {
                    return Err(format!(
                        "non-monotonic event sequences after reopen: {seqs:?}"
                    ));
                }
            }
            if job.last_sequence() < old_max_seq {
                return Err(format!(
                    "reopened last_sequence regressed: {} < {old_max_seq}",
                    job.last_sequence()
                ));
            }
            Ok(())
        },
    );

    // Ensure SI-007 high historical sequence in raw DurableJournal is never reused on reopen.
    let dir = TempDir::new("seq-high");
    let jpath = dir.0.join("JOB-SEQ.journal");
    let (mut dj, _) = DurableJournal::open(&jpath).unwrap();
    let oid = |s: &str| OpaqueId::new(s).unwrap();
    dj.append(
        JournalRecordKind::JobCreated,
        1000,
        1,
        oid("JOB-SEQ"),
        vec![
            (oid(jfact::JOB_ID), "JOB-SEQ".into()),
            (oid(jfact::PLAN_ID), "PLAN-1".into()),
            (oid("planDigest"), sha256(b"p").to_hex()),
            (oid("totalSteps"), "1".into()),
            (oid("controllerSessionId"), "SESS-1".into()),
        ],
    )
    .unwrap();
    for i in 0..5u64 {
        dj.append(
            JournalRecordKind::PreflightObserved,
            1001 + i,
            1,
            oid("JOB-SEQ"),
            vec![(oid(jfact::JOB_ID), "JOB-SEQ".into())],
        )
        .unwrap();
    }
    drop(dj);
    let reopened = JobRegistry::open(&dir.0).unwrap();
    let job = reopened.job("JOB-SEQ").unwrap();
    assert!(
        job.last_sequence() >= 6,
        "recovered last_sequence must be >= journal record count (SI-007)"
    );
    assert!(
        job.events_from(0)
            .iter()
            .any(|e| e.kind == JobEventKind::OutcomeClassified)
    );
}
