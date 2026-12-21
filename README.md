# ArkForge

[简体中文](README.zh-CN.md) · English

[![Rust](https://github.com/ArkDeck/ArkForge/actions/workflows/rust.yml/badge.svg)](https://github.com/ArkDeck/ArkForge/actions/workflows/rust.yml) [![Fuzz](https://github.com/ArkDeck/ArkForge/actions/workflows/fuzz.yml/badge.svg)](https://github.com/ArkDeck/ArkForge/actions/workflows/fuzz.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

ArkForge is an open, device-neutral firmware operations platform written in Rust. It brings
firmware parsing, content-addressed storage, device identification, native flashing protocols,
post-flash verification, durable recovery, and explicit rescue into one workflow. Run it
standalone via the `arkforge` CLI, or embed it as the flashing layer behind
[ArkDeck](https://github.com/ArkDeck/ArkDeck), the main toolkit of the
[ArkDeck organization](https://github.com/ArkDeck). Trace tooling lives in
[ArkTrace](https://github.com/ArkDeck/ArkTrace).

ArkForge never "finds a device and starts flashing." It first seals the exact device, firmware,
profile, data effects, and execution environment into a plan. Execution happens only after
explicit consent, with an auditable record for every step.

```text
identify device and firmware → assess effects → seal plan → acknowledge → execute → verify and recover
```

## Status

| Device | Profile | Capabilities | Status |
| --- | --- | --- | --- |
| DAYU200 (RK3568 / native RockUSB) | [`dayu200.yaml`](profiles/dayu200.yaml) | Firmware inspection, device observation, 9-partition complete overwrite, read-domain-aware per-partition verification, Normal-mode full-range `flash verify` (including pre-mount `userdata` verification via a temporary preboot ramdisk), durable reconciliation and recovery, and native RockUSB rescue | `HardwareGated` (`HardwareCampaign` required for real writes). Native RockUSB mechanics have completed multiple full-device hardware runs ([AF-V2 acceptance](docs/evidence/AF-V2-acceptance.md), [2026-08-19 run](docs/evidence/runs/2026-08-19-dayu200-green-flash-and-native-cutover.md)). Standalone CLI authority and rescue paths still need controlled hardware acceptance and maintainer review. |
| DAYU600 (uis7885 / PAC) | [`dayu600.yaml`](profiles/dayu600.yaml) | Structural PAC observation, profile candidates, and non-executable `PlanAssessment` | Research and assessment only. 0 of 18 execution evidence gates have passed (17 `MISSING`; gate #18 no-bypass invariant remains `HELD`). No flashing entry point is available. |

`--hardware-campaign <campaign-id>` opens a named, controlled acceptance run and seals the campaign
ID into every plan digest and receipt. It is not `--force`, never skips safety gates, and never
promotes a combination to `ProductionVerified`. See the [evidence ledger](docs/evidence/ledger.md)
for current details.

## Architecture and safety boundaries

ArkForge splits authority from mechanics. An authority decides who may run which operation on
which device and mints single-use per-step permits. The `arkforged` mechanics daemon only lowers
an authorized plan through the selected artifact format, Provider, and native USB transport,
without introducing product-specific types into `arkforge-core`.

```text
arkforge CLI + arkforge-standalone         ArkDeck (ArkForgeSDK / arkforge-arkdeck-adapter)
                │                                                │
                │   owner-only Unix sockets (Protobuf IPC v1)    │
                │   public.sock     (read-only)                  │
                │   controller.sock (execution & permits)        │
                ▼                                                ▼
                 arkforged (isolated runtime namespace per authority)
                  ├─ arkforge-artifact   content-addressed store & parsers
                  ├─ arkforge-core       profiles, plans, digests, projections
                  ├─ arkforge-provider   device lowering (Rockchip / Unisoc)
                  ├─ arkforge-engine     hash-chained journal, permits, recovery
                  └─ arkforge-usb        native RockUSB over macOS IOKit
```

The standalone CLI and ArkDeck use separate runtime namespaces and cannot take over each other's
paired daemon. DAYU200 enumeration, Loader transitions, partition I/O, reset, and read-domain-aware
verification are implemented directly inside `arkforged` over native RockUSB; ArkForge does not
install or invoke a vendor RockUSB flashing tool.

Key constraints enforced by the codebase:

- Every plan binds one named device observation; zero matches, multiple matches, or identity drift
  are refused before mutation.
- Firmware enters a SHA-256 content-addressed store first, and caller paths never enter a plan.
  Plans seal the artifact, profile, toolchain, effects, maturity, and authority with deterministic
  CBOR and SHA-256.
- Execution requires the exact plan digest and complete acknowledgement token set; there is no
  `--yes` or `--force`.
- A hash-chained journal persists intents before side effects. An outcome-unknown write is never
  replayed automatically after restart; recovery uses read-only reconciliation and a separate
  superseding plan.
- Normal flashing and native RockUSB rescue use separate plans, receipts, and evidence domains,
  with no silent fallback between them.
- The runtime workspace carries no third-party crates (enforced by `architecture_guard`). SHA-256,
  HMAC-SHA-256, RFC 8949 deterministic CBOR, DEFLATE/gzip, CRC-32, tar, the Protobuf wire codec,
  and strict YAML are implemented in-tree and checked against published test vectors. Most crates
  and binaries enforce `#![forbid(unsafe_code)]`; `unsafe` is confined to
  [`arkforge-usb`](crates/arkforge-usb) for macOS IOKit USB bulk I/O and the aarch64 SHA-256
  acceleration module in [`arkforge-core`](crates/arkforge-core).
- One typed command tree produces human output, stable JSON/JSONL, typed errors with remediation,
  and shell completions (`bash`, `zsh`, `fish`). Core semantics are defined by the
  [machine-readable specification manifest](docs/spec/manifest.yaml) (`1.0.0-draft.6`) and 16
  conformance suites.

## Requirements

- macOS host (native USB via IOKit); Linux and Windows are not supported hosts.
- Rust stable via [`rust-toolchain.toml`](rust-toolchain.toml); minimum supported Rust version is
  1.100.1, Edition 2024.
- Swift 6.0 or newer (macOS 13+), only for [`ArkForgeSDK`](swift/ArkForgeSDK) (`swift test`).
- Python 3, only for the preboot preparation and boot-loop restoration scripts in [`hack/`](hack/).
- [`just`](https://github.com/casey/just) (optional) for the shortcuts in the root
  [`justfile`](justfile).

## Build and usage

### Build from source

```bash
git clone https://github.com/ArkDeck/ArkForge.git
cd ArkForge
rustup update stable
cargo build --workspace
./target/debug/arkforge
```

A bare `arkforge` is equivalent to `arkforge status`. It reports host, runtime, device, artifact,
job, and blocker state in one read-only snapshot without starting `arkforged` or mutating hardware.

### Inspect devices, bindings, and artifacts

Commands that need the runtime start the local paired `arkforged` from configured bindings; pass
`--no-auto-start` to refuse instead. A reusable HDC binding must pin both an absolute path and the
SHA-256 digest of its bytes.

```bash
# Discover connected devices and probe candidate profiles
./target/debug/arkforge device list --deep

# Pin a reusable HDC executable by absolute path and digest
./target/debug/arkforge config set \
  hdc.path=/usr/local/bin/hdc \
  hdc.sha256=<64hex>
./target/debug/arkforge config show

# Import firmware into the content-addressed store and inspect profile coverage
./target/debug/arkforge artifact import --file ./firmware.tar.gz
./target/debug/arkforge artifact show \
  --artifact <artifact-id> \
  --profile-file profiles/dayu200.yaml
```

### Flash a device

Until production support is published, any real write requires starting the paired runtime with an
explicit `--hardware-campaign <campaign-id>` and passing that same campaign ID to plan and apply
commands; campaigns are never inherited implicitly.

With an operator at a terminal, normal flashing has a one-command entry point:

```bash
./target/debug/arkforge flash run --file ./firmware.tar.gz
```

Interactive consent is shown only when stdin, stdout, and stderr are all TTYs, output is `human`,
and `--no-input` is absent. Redirected, piped, and structured (`--output json|jsonl`) invocations
stay non-interactive, never hang waiting for input, and return a typed refusal carrying the sealed
plan and exact `apply` command.

For staged review, scripts, or Agents, seal the plan first and pass back its exact ID, digest, and
acknowledgement tokens:

```bash
# Assess without sealing a plan
./target/debug/arkforge flash plan --file ./firmware.tar.gz --assess-only

# Seal a plan against an exact profile and device observation
./target/debug/arkforge flash plan \
  --file ./firmware.tar.gz \
  --profile org.openharmony.dayu200@1.0.0 \
  --device <observation-id>

# Execute after reviewing the sealed digest and acknowledgement tokens
./target/debug/arkforge apply \
  --plan <plan-id> \
  --expect-plan-sha256 <sha256> \
  --ack <token>
```

### Verify, recover, and rescue

After a DAYU200 flash completes, the board returns to Normal mode, and a hash-pinned HDC binding is
configured, independently verify the original job's complete image ranges (covering static
partitions beyond the Loader read window):

```bash
./target/debug/arkforge --output json flash verify \
  --job <job-id> \
  --hardware-campaign <campaign-id>
```

Bounds and expected SHA-256 digests come solely from the completed job's sealed plan, and results
are stored in a separate verification record without changing historical job receipts. Exit `0`
means every image range matched, `9` means partial verification with explicit skips (such as
writable `userdata` after boot), and `7` means verification failed. To verify `userdata` before its
first writable mount, build a temporary acceptance ramdisk with `arkforge artifact preboot-ramdisk`
and pass `--preboot-ramdisk <sha256>` to `flash verify`.

Other recovery and rescue entry points:

- `arkforge job reconcile --job <job-id>`: read-only assessment of possible effects on an
  unresolved job; never replays or optimistically reclassifies the original job.
- `arkforge job recover --job <job-id> ...`: seals a separate superseding plan covering the
  complete outstanding unknown set.
- `arkforge rescue <list|inspect|read|plan|apply>`: explicit native RockUSB rescue in its own plan
  and receipt domain.
- `arkforge flash restore-ramdisk` and [`hack/restore-boot-loop.py`](hack/restore-boot-loop.py):
  restores the pinned original DAYU200 ramdisk and runs a full-hash verification when a temporary
  acceptance ramdisk leaves a confirmed-reboot board in a boot loop; without USB enumeration, the
  board still has to enter Loader mode physically.

### Command overview

| Command | Purpose |
| --- | --- |
| `status` | Aggregate read-only snapshot of host, runtime, devices, artifacts, jobs, and blockers |
| `device <list\|wait>` | Discover, deep-probe, and wait for exact device observations |
| `artifact <import\|list\|show\|preboot-ramdisk>` | Manage content-addressed firmware objects and preboot ramdisks |
| `flash <run\|plan\|verify\|restore-ramdisk>` | Stage, seal, run, verify, and restore normal firmware operations |
| `apply` / `watch` / `cancel` | Execute a sealed plan, stream durable job events, or cancel at safe boundaries |
| `job <list\|show\|reconcile\|recover>` | Inspect durable jobs, assess unknown outcomes, and seal superseding recovery plans |
| `rescue <list\|inspect\|read\|plan\|apply>` | Native RockUSB rescue with separate plans and receipts |
| `daemon <run\|start\|stop>` | Manage the paired local supervisor and `arkforged` daemon |
| `config <show\|set\|unset\|add\|remove>` | Bind hash-pinned tools, signing policy, and extra profiles |
| `signing verify` | Offline Mach-O signing and empty-entitlement verification (`development` / `release`) |
| `completion` / `help` | Generate shell completions (`bash`, `zsh`, `fish`) and full JSON help schemas |

Do not guess flags or reuse retired command names; query the current binary directly:

```bash
./target/debug/arkforge help --all --format json
./target/debug/arkforge completion --shell zsh
```

## Embedding and SDKs

| Surface | Path | Role |
| --- | --- | --- |
| `arkforge` | [`cmd/arkforge-cli`](cmd/arkforge-cli) | Unified CLI for operators, scripts, and Agents |
| `arkforged` | [`cmd/arkforged`](cmd/arkforged) | Local mechanics daemon (`public.sock` read-only, `controller.sock` execution and permits) |
| `arkforge-client` | [`crates/arkforge-client`](crates/arkforge-client) | Typed Rust local IPC clients (`PublicClient`, `ControllerClient`), below authority and unable to mint permits |
| `arkforge-standalone` | [`crates/arkforge-standalone`](crates/arkforge-standalone) | Reusable standalone Rust authority layer (supervision, pairing, HDC control, approvals, preboot, config) |
| `ArkForgeSDK` | [`swift/ArkForgeSDK`](swift/ArkForgeSDK) | Swift 6 / macOS 13+ package (`ArkForgeProtocol`, `ArkForgeClient`, release bundle manifest verification) |
| `arkforge-arkdeck-adapter` | [`crates/arkforge-arkdeck-adapter`](crates/arkforge-arkdeck-adapter) | ArkDeck step and control admission tables, contract constants (`arkforge-contract-v1.0.0`, IPC `1.0`), and in-process maintenance workflows (`verify`, `restore`) |

External Rust consumers pin every `arkforge-*` crate to the same 40-hex git commit rather than a
tag or branch. See [docs/arkdeck-contract.md](docs/arkdeck-contract.md) and
[`api/versions.yaml`](api/versions.yaml) for handshake constants and compatibility rules.

## Development

Run the Rust checks and Swift SDK tests from the repository root:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets
swift test
```

Run `cargo test -p arkforge-conformance` when changing the spec or wire encodings. Regenerate
fixtures with `cargo run -p arkforge-conformance -- generate` only for intentional spec revisions,
and review the generated byte diff.

The optional root [`justfile`](justfile) wraps common developer tasks (`just` is not a runtime
dependency):

| Recipe | What it runs |
| --- | --- |
| `just build` | `cargo build --workspace` |
| `just test` | `cargo test --workspace --all-targets` |
| `just lint` | `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `just fmt` | `cargo fmt --all` (formats in place) |
| `just ci` | The host checks from [`rust.yml`](.github/workflows/rust.yml): format check, preboot and boot-loop script tests, clippy, workspace tests, and `swift test` |

### Continuous integration and fuzzing

| Workflow | Trigger | Host | What runs |
| --- | --- | --- | --- |
| [`rust.yml`](.github/workflows/rust.yml) | push, pull request | `macos-latest` | `cargo fmt`, clippy `-D warnings`, `cargo test --workspace --all-targets`, `swift test`, and `hack/` script tests |
| [`fuzz.yml`](.github/workflows/fuzz.yml) | push, pull request | `ubuntu-latest` | Time-boxed `cargo-fuzz` smoke across all 6 targets in [`fuzz/`](fuzz/) (`tar`, `deflate`, `cbor`, `protobuf`, `artifact-import`, `profile`) |
| [`fuzz-nightly.yml`](.github/workflows/fuzz-nightly.yml) | nightly, manual | `ubuntu-latest` | Longer libFuzzer run per target |

Deterministic seeded parser mutation tests also run on every `cargo test`
([`crates/arkforge-artifact/tests/parser_fuzz.rs`](crates/arkforge-artifact/tests/parser_fuzz.rs));
libFuzzer targets and corpora live under [`fuzz/`](fuzz/).

For signed macOS release bundles (`ArkForge.bundle` with empty entitlements), see
[`packaging/macos/package-arkforge.sh`](packaging/macos/package-arkforge.sh) and
`arkforge signing verify`.

## Repository layout

| Path | Contents |
| --- | --- |
| [`cmd/`](cmd/) | Binaries: `arkforge` CLI and `arkforged` daemon |
| [`crates/`](crates/) | Zero-dependency Rust library crates (`core`, `authority-api`, `artifact`, `engine`, `provider`, `transport`, `usb`, `platform`, `ipc`, `client`, `standalone`, `arkdeck-adapter`, `conformance`) |
| [`swift/ArkForgeSDK/`](swift/ArkForgeSDK/) | Swift 6 SDK, built by the root [`Package.swift`](Package.swift) |
| [`profiles/`](profiles/) | Device profiles (`dayu200.yaml`, `dayu600.yaml`) |
| [`api/`](api/) | Local IPC Protobuf schema (`arkforge.proto`) and contract identity (`versions.yaml`) |
| [`docs/`](docs/) | Machine-readable specification, evidence, and consumer contract |
| [`fuzz/`](fuzz/) | Separate `cargo-fuzz` workspace (excluded from runtime dependencies) |
| [`test/`](test/) | Captured and synthetic USB transcript fixtures |
| [`packaging/`](packaging/) | macOS bundle signing script and empty-entitlements plist |
| [`hack/`](hack/) | Preboot firmware preparation, boot-loop restoration, and script tests |

## Documentation

- [Machine-readable specification](docs/spec/manifest.yaml) (`1.0.0-draft.6`) — state machines,
  digest models, stable errors, and conformance fixtures
- [Hardware and acceptance evidence](docs/evidence/) and the [evidence ledger](docs/evidence/ledger.md)
- [ArkDeck consumer contract and version pin](docs/arkdeck-contract.md) ([`api/versions.yaml`](api/versions.yaml))
- [Changelog](CHANGELOG.md)

## Contributing

[AGENTS.md](AGENTS.md) defines the agent and maintainer boundary. Community expectations are in
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## Security

Report vulnerabilities privately through
[GitHub Security Advisories](https://github.com/ArkDeck/ArkForge/security/advisories/new), as
described in [SECURITY.md](SECURITY.md). Do not open a public issue for a security report.

## License

ArkForge is released under the [MIT License](LICENSE).
