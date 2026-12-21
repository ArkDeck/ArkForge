# ArkForge

简体中文 · [English](README.md)

[![Rust](https://github.com/ArkDeck/ArkForge/actions/workflows/rust.yml/badge.svg)](https://github.com/ArkDeck/ArkForge/actions/workflows/rust.yml) [![Fuzz](https://github.com/ArkDeck/ArkForge/actions/workflows/fuzz.yml/badge.svg)](https://github.com/ArkDeck/ArkForge/actions/workflows/fuzz.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

ArkForge 是一个开源、设备无关的固件操作平台，用 Rust 实现了固件解析、内容寻址存储、设备识别、原生刷写协议、刷后验证、任务恢复和独立救援。它既可以通过 `arkforge` 独立运行，也可以作为 [ArkDeck](https://github.com/ArkDeck/ArkDeck)（[ArkDeck 组织](https://github.com/ArkDeck)的主工具集）的刷机层；Trace 工具位于 [ArkTrace](https://github.com/ArkDeck/ArkTrace)。

ArkForge 不会「找到一台设备就开始刷」，而是先把设备、固件、Profile、数据影响和执行环境封进一份计划，经明确同意后再执行，并为每一步留下可审计记录。

```text
识别设备与固件 → 评估影响 → 封存计划 → 明确同意 → 执行 → 验证与恢复
```

## 当前状态

| 设备 | Profile | 当前能力 | 状态 |
| --- | --- | --- | --- |
| DAYU200（RK3568 / 原生 RockUSB） | [`dayu200.yaml`](profiles/dayu200.yaml) | 固件检查、设备观察、9 个分区完整覆写、read-domain-aware 逐分区验证、Normal 模式全范围 `flash verify`（支持通过临时 preboot ramdisk 在挂载前校验 `userdata`）、耐久核对与恢复、原生 RockUSB 救援 | 处于 `HardwareGated` 状态，真机写入需显式指定 `HardwareCampaign`。原生 RockUSB 执行层已完成多次真机全量刷写（见 [AF-V2 验收记录](docs/evidence/AF-V2-acceptance.md)与 [2026-08-19 实测记录](docs/evidence/runs/2026-08-19-dayu200-green-flash-and-native-cutover.md)）；独立 CLI 授权路径和救援路径仍需各自的受控真机验收与维护者审核。 |
| DAYU600（uis7885 / PAC） | [`dayu600.yaml`](profiles/dayu600.yaml) | PAC 结构观察、Profile 候选、不可执行的 `PlanAssessment` | 仅限研究与计划评估。18 条执行证据门目前 0 条通过（17 条为 `MISSING`，第 18 条无旁路不变量持续处于 `HELD`），不提供刷写入口。 |

`--hardware-campaign <campaign-id>` 用于开启具名、受控的真机验收，并把 campaign 标识封进每份计划摘要与回执。它不是 `--force`，不会跳过安全门，也不会自动把组合提升为 `ProductionVerified`。当前门控与实测细节见[证据账本](docs/evidence/ledger.md)。

## 架构与安全边界

ArkForge 把授权（Authority）和执行（Mechanics）拆成两层。授权方决定谁可以对哪台设备执行什么操作，并为每一步签发单次 permit；`arkforged` 执行层只负责把已授权计划落实到固件格式、Provider 和原生 USB 传输，`arkforge-core` 不引入任何具体产品的类型。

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

独立 CLI 与 ArkDeck 使用各自的 runtime namespace，不能接管对方已配对的守护进程。DAYU200 的枚举、Loader 切换、分区读写、复位和 read-domain-aware 验证都在 `arkforged` 内通过原生 RockUSB 完成，不安装也不调用厂商 RockUSB 刷写工具。

安全与实现约束如下：

- 每份计划绑定一次具名的设备 observation；未匹配、匹配多台或设备身份变化都会在写入前被拒绝。
- 固件先进入 SHA-256 内容寻址存储，调用方路径不进入计划；计划用确定性 CBOR 和 SHA-256 封存固件、Profile、工具链、数据影响、成熟度与授权方。
- 执行必须提供完整的计划摘要和全部 acknowledgement token，没有 `--yes` 或 `--force`。
- 哈希链 journal 在副作用前持久化 intent；结果不确定的写入在重启后不会自动 replay，需要通过只读核对并生成独立的取代计划来恢复。
- 正常刷写与原生 RockUSB 救援使用各自的计划、收据与证据域，不会静默降级。
- 运行时工作区没有第三方 crate（由 `architecture_guard` 强制检查）。SHA-256、HMAC-SHA-256、RFC 8949 deterministic CBOR、DEFLATE/gzip、CRC-32、tar、Protobuf wire codec 和严格 YAML 都在仓内实现，并对照公开测试向量验证。绝大部分 crate 与可执行程序启用 `#![forbid(unsafe_code)]`，`unsafe` 只保留在 [`arkforge-usb`](crates/arkforge-usb) 的 macOS IOKit USB 批量传输边界以及 [`arkforge-core`](crates/arkforge-core) 的 aarch64 SHA-256 硬件加速模块中。
- 同一套命令树生成人类可读输出、稳定 JSON/JSONL、带修复建议的错误对象以及 `bash`、`zsh`、`fish` 自动补全。核心语义由[机器可读规范清单](docs/spec/manifest.yaml)（`1.0.0-draft.6`）和 16 套 conformance 测试夹具定义。

## 环境要求

- macOS 宿主（通过 IOKit 提供原生 USB）；不支持 Linux 与 Windows。
- Rust stable，通过 [`rust-toolchain.toml`](rust-toolchain.toml) 指定；最低支持 Rust 1.100.1，Edition 2024。
- Swift 6.0 及以上（macOS 13 及以上），仅运行 [`ArkForgeSDK`](swift/ArkForgeSDK) 测试（`swift test`）时需要。
- Python 3，仅运行 [`hack/`](hack/) 中的 preboot 固件准备脚本和启动循环恢复脚本时需要。
- [`just`](https://github.com/casey/just)（可选），用于根目录 [`justfile`](justfile) 中的快捷命令。

## 构建与使用

### 从源码构建

```bash
git clone https://github.com/ArkDeck/ArkForge.git
cd ArkForge
rustup update stable
cargo build --workspace
./target/debug/arkforge
```

不带子命令运行 `arkforge` 等价于 `arkforge status`。它只读汇总宿主、runtime、设备、artifact、任务与 blocker 状态，不会为了查询状态而启动 `arkforged`，也不会修改设备。

### 查看设备、固定工具绑定与导入固件

需要 runtime 的命令会按配置自动启动本地已配对的 `arkforged`；如果不希望自动启动，传入 `--no-auto-start`。复用的 HDC 绑定必须同时指定绝对路径和文件 SHA-256。

```bash
# 发现设备并探测候选 Profile
./target/debug/arkforge device list --deep

# 固定可复用的 HDC 路径与摘要
./target/debug/arkforge config set \
  hdc.path=/usr/local/bin/hdc \
  hdc.sha256=<64hex>
./target/debug/arkforge config show

# 将固件导入内容寻址存储并查看 Profile 覆盖情况
./target/debug/arkforge artifact import --file ./firmware.tar.gz
./target/debug/arkforge artifact show \
  --artifact <artifact-id> \
  --profile-file profiles/dayu200.yaml
```

### 刷写设备

在生产支持发布前，任何真实写入都必须使用同一个显式 `--hardware-campaign <campaign-id>` 启动配对 runtime，并在 plan 与 apply 命令中重复指定同一个 campaign 标识；campaign 不会隐式继承。

在有人值守的终端里，可以用单命令入口完成导入、识别、封存计划、确认与写入：

```bash
./target/debug/arkforge flash run --file ./firmware.tar.gz
```

只有当 stdin、stdout、stderr 均为 TTY、输出格式为 `human` 且未指定 `--no-input` 时，ArkForge 才会展示交互确认。管道、重定向和结构化输出（`--output json|jsonl`）始终走非交互路径，不会挂起等待输入，而是返回带封存计划与精确 `apply` 命令的拒绝响应。

需要分阶段评审，或由脚本与 Agent 调用时，先封存计划，再原样带回 plan ID、摘要和全部 acknowledgement token：

```bash
# 仅评估，不封存计划
./target/debug/arkforge flash plan --file ./firmware.tar.gz --assess-only

# 绑定精确 Profile 与设备 observation 并封存计划
./target/debug/arkforge flash plan \
  --file ./firmware.tar.gz \
  --profile org.openharmony.dayu200@1.0.0 \
  --device <observation-id>

# 核对摘要与全部 acknowledgement token 后执行
./target/debug/arkforge apply \
  --plan <plan-id> \
  --expect-plan-sha256 <sha256> \
  --ack <token>
```

### 验证、恢复与救援

DAYU200 完成刷写并回到 Normal 模式，且已配置固定摘要的 HDC 后，可以在 Normal 模式下补验原 Job 的完整镜像范围（覆盖 Loader 读取窗口之外的静态分区）：

```bash
./target/debug/arkforge --output json flash verify \
  --job <job-id> \
  --hardware-campaign <campaign-id>
```

验证范围和期望 SHA-256 仅来自已完成 Job 的封存计划，结果另存为独立验证记录，不会改动历史 Job 收据。退出码 `0` 表示全部镜像范围匹配，`9` 表示无失败但存在显式跳过（例如启动后可写挂载的 `userdata`），`7` 表示验证失败。如果需要在首次可写挂载前校验 `userdata`，先用 `arkforge artifact preboot-ramdisk` 生成临时验收 ramdisk，再通过 `--preboot-ramdisk <sha256>` 传入 `flash verify`。

其他恢复与救援入口：

- `arkforge job reconcile --job <job-id>`：只读评估未决任务的可能影响，不自动 replay，也不乐观改判原任务状态。
- `arkforge job recover --job <job-id> ...`：针对完整的未决集合封存独立的取代计划。
- `arkforge rescue <list|inspect|read|plan|apply>`：在独立计划与收据域内执行原生 RockUSB 救援。
- `arkforge flash restore-ramdisk` 与 [`hack/restore-boot-loop.py`](hack/restore-boot-loop.py)：临时验收 ramdisk 导致已确认最终重启的 DAYU200 进入重启循环时，恢复原固定 ramdisk 并做完整哈希验证；没有 USB 枚举时仍需手动进入 Loader 模式。

### 命令总览

| 命令 | 用途 |
| --- | --- |
| `status` | 只读汇总宿主、runtime、设备、artifact、任务与 blocker 状态 |
| `device <list\|wait>` | 发现、深度探测并等待精确的设备 observation |
| `artifact <import\|list\|show\|preboot-ramdisk>` | 管理内容寻址固件对象与 preboot ramdisk |
| `flash <run\|plan\|verify\|restore-ramdisk>` | 暂存、封存、执行、验证与恢复正常固件操作 |
| `apply` / `watch` / `cancel` | 执行已封存计划、跟踪耐久任务事件或在安全边界取消任务 |
| `job <list\|show\|reconcile\|recover>` | 查看耐久任务、评估未知结果并封存取代恢复计划 |
| `rescue <list\|inspect\|read\|plan\|apply>` | 使用独立计划与收据域的原生 RockUSB 救援 |
| `daemon <run\|start\|stop>` | 管理本地配对的 supervisor 与 `arkforged` 守护进程 |
| `config <show\|set\|unset\|add\|remove>` | 绑定摘要固定的工具、签名策略与附加 Profile |
| `signing verify` | 离线检查 Mach-O 签名与空 entitlement 契约（`development` / `release`） |
| `completion` / `help` | 生成 `bash`、`zsh`、`fish` 自动补全和完整 JSON 帮助契约 |

不要猜测参数或复用历史命令名，直接从当前二进制查询完整帮助与补全：

```bash
./target/debug/arkforge help --all --format json
./target/debug/arkforge completion --shell zsh
```

## 接入方式与 SDK

| 接口 | 路径 | 职责 |
| --- | --- | --- |
| `arkforge` | [`cmd/arkforge-cli`](cmd/arkforge-cli) | 面向开发者、脚本与 Agent 的统一 CLI |
| `arkforged` | [`cmd/arkforged`](cmd/arkforged) | 本地 mechanics 守护进程（`public.sock` 只读，`controller.sock` 负责执行与 permit） |
| `arkforge-client` | [`crates/arkforge-client`](crates/arkforge-client) | Rust 本地 IPC 客户端（`PublicClient`、`ControllerClient`），位于授权层之下，不负责签发 permit |
| `arkforge-standalone` | [`crates/arkforge-standalone`](crates/arkforge-standalone) | 可复用的独立 Rust 授权层（守护进程监管、配对、HDC 控制、审批记录、preboot 与配置） |
| `ArkForgeSDK` | [`swift/ArkForgeSDK`](swift/ArkForgeSDK) | Swift 6 / macOS 13+ SDK（`ArkForgeProtocol`、`ArkForgeClient` 与发布包 manifest 校验） |
| `arkforge-arkdeck-adapter` | [`crates/arkforge-arkdeck-adapter`](crates/arkforge-arkdeck-adapter) | ArkDeck 步骤与控制准入映射表、消费契约常量（`arkforge-contract-v1.0.0`、IPC `1.0`）以及进程内维护工作流（`verify`、`restore`） |

外部 Rust 消费方需将所有 `arkforge-*` crate 钉扎到同一个 40 位 hex commit，而不使用 tag 或分支。握手常量与兼容规则见 [docs/arkdeck-contract.md](docs/arkdeck-contract.md) 和 [`api/versions.yaml`](api/versions.yaml)。

## 开发与测试

在仓库根目录执行 Rust 门禁检查和 Swift SDK 测试：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets
swift test
```

修改规范或线协议编码后，运行 `cargo test -p arkforge-conformance`。仅在确认要做规范修订时运行 `cargo run -p arkforge-conformance -- generate`，并逐项审阅生成的字节 diff。

根目录 [`justfile`](justfile) 封装了常用开发命令（`just` 不是运行时依赖）：

| 命令 | 执行内容 |
| --- | --- |
| `just build` | `cargo build --workspace` |
| `just test` | `cargo test --workspace --all-targets` |
| `just lint` | `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `just fmt` | `cargo fmt --all`（就地格式化） |
| `just ci` | 执行 [`rust.yml`](.github/workflows/rust.yml) 中的全部宿主检查：格式检查、preboot 与启动循环脚本测试、clippy、workspace 测试和 `swift test` |

### 持续集成与模糊测试

| Workflow | 触发条件 | 运行环境 | 检查内容 |
| --- | --- | --- | --- |
| [`rust.yml`](.github/workflows/rust.yml) | push、pull request | `macos-latest` | `cargo fmt`、clippy `-D warnings`、`cargo test --workspace --all-targets`、`swift test` 以及 `hack/` 下的脚本测试 |
| [`fuzz.yml`](.github/workflows/fuzz.yml) | push、pull request | `ubuntu-latest` | 对 [`fuzz/`](fuzz/) 中 6 个目标（`tar`、`deflate`、`cbor`、`protobuf`、`artifact-import`、`profile`）做限时 `cargo-fuzz` 冒烟 |
| [`fuzz-nightly.yml`](.github/workflows/fuzz-nightly.yml) | 每晚、手动触发 | `ubuntu-latest` | 对这 6 个目标做更长时间的 libFuzzer 运行 |

每次 `cargo test` 还会运行带种子的确定性解析器变异测试（见 [`crates/arkforge-artifact/tests/parser_fuzz.rs`](crates/arkforge-artifact/tests/parser_fuzz.rs)）；libFuzzer 目标与语料位于 [`fuzz/`](fuzz/)。

打包带空 entitlements 的 macOS 签名发布包（`ArkForge.bundle`）见 [`packaging/macos/package-arkforge.sh`](packaging/macos/package-arkforge.sh)，离线验签使用 `arkforge signing verify`。

## 仓库结构

| 路径 | 内容 |
| --- | --- |
| [`cmd/`](cmd/) | 可执行程序：`arkforge` CLI 与 `arkforged` 守护进程 |
| [`crates/`](crates/) | 零第三方运行时依赖的 Rust 库 crate（`core`、`authority-api`、`artifact`、`engine`、`provider`、`transport`、`usb`、`platform`、`ipc`、`client`、`standalone`、`arkdeck-adapter`、`conformance`） |
| [`swift/ArkForgeSDK/`](swift/ArkForgeSDK/) | Swift 6 SDK，由根目录 [`Package.swift`](Package.swift) 构建 |
| [`profiles/`](profiles/) | 设备 Profile（`dayu200.yaml`、`dayu600.yaml`） |
| [`api/`](api/) | 本地 IPC Protobuf 定义（`arkforge.proto`）与契约版本标识（`versions.yaml`） |
| [`docs/`](docs/) | 机器可读规范、真机证据与消费契约 |
| [`fuzz/`](fuzz/) | 独立的 `cargo-fuzz` 工作区，排除在运行时依赖之外 |
| [`test/`](test/) | 采集与合成的 USB transcript 测试夹具 |
| [`packaging/`](packaging/) | macOS 发布包签名脚本与空 entitlements 配置 |
| [`hack/`](hack/) | preboot 固件准备、启动循环恢复脚本及其测试 |

## 文档

- [机器可读规范清单](docs/spec/manifest.yaml)（`1.0.0-draft.6`）——状态机、摘要模型、稳定错误码与 conformance 测试夹具
- [真机与验收证据](docs/evidence/)及[证据账本](docs/evidence/ledger.md)
- [ArkDeck 消费契约与版本钉扎](docs/arkdeck-contract.md)（[`api/versions.yaml`](api/versions.yaml)）
- [变更记录](CHANGELOG.md)

## 参与贡献

[AGENTS.md](AGENTS.md) 规定了 Agent 与维护者的边界，社区规范见 [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)。

## 安全

请按 [SECURITY.md](SECURITY.md) 通过 [GitHub Security Advisories](https://github.com/ArkDeck/ArkForge/security/advisories/new) 私下报告漏洞，不要为安全问题开公开 issue。

## 许可证

ArkForge 以 [MIT License](LICENSE) 发布。
