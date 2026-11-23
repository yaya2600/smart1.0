# 远程依赖探针（2026-11-23）

> 工位：远程依赖探针（M0 前置校验）。只做验证，不改产品代码。
> 仓库根：`D:/claude/smart1.0`（`git rev-parse --show-toplevel` 实测）。
> 当前 HEAD：`6601016 2026-11-23 docs(plan): 未开工台账入开工点（UI / AI / 远程）`。
> 工具链：`rustc 1.99.1 (58cf8f9c3 2026-10-13)` / `cargo 1.99.1 (5f94df478 2026-08-27)`。
> 证据核对：`git status --porcelain -- Cargo.toml Cargo.lock core/Cargo.toml common/Cargo.toml edge/Cargo.toml master/package.json master/src-tauri/Cargo.toml` 输出为空，本轮未改任何受禁文件。
> 本轮未执行 `cargo check --workspace`，未执行任何改变仓库状态的 git 命令。

## 结论速览

| # | 探测项 | 结论 | 关键依据 |
|---|---|---|---|
| 1 | `russh 0.65.4` | **通过**（必须关 `rsa`） | 0.65.4 即最新；`ring` / `aws-lc-rs` 二选一是编译期硬要求；`known_hosts`、PTY、`direct-tcpip` 全部具备 |
| 2 | `ironrdp-tokio 0.12` / `ironrdp-input 0.9.0` | **有条件通过** | 两个 crate 都存在且可 `cargo check`；但与 `russh` 的 `rsa` feature 依赖无解（`pkcs1` / `curve25519-dalek`）；`ironrdp-client 0.1.0` 依赖的是 `ironrdp-tokio ^0.10`，版本不一致 |
| 3 | 30 行探针 | **通过** | `%TEMP%\smartlink-probe-remote-m0`，`cargo check` exit 0，冷跑 26.57 s；独立 `target/`，不污染主仓库 |
| 4 | `xterm.js` | **通过** | 用 `@xterm/xterm@6.0.0` + `@xterm/addon-fit@0.11.0`；旧包 `xterm@5.3.0` 已被 npm 标记 deprecated |
| 5 | TLS / 加密栈冲突 | **通过（有取舍）** | 进程级 provider 已是 `aws-lc-rs`；`russh` 的 `ring` 不经 rustls、不打架；IronRDP 必须选 `rustls-aws-lc-rs`，禁 `rustls-ring` / `native-tls` |
| 6 | `REMOTE_LOG_TARGET` | **通过** | 建议 `"smartlink_remote"`，放 `core/src/remote/mod.rs`，与现有按 crate 名过滤的惯例一致 |
| 7 | 编译成本 | **通过** | `core` 无 `[features]` 段，22 条普通依赖 + 3 条开发依赖；探针比 core 多 31 个 crate；debug 增量估算 40–90 s（热缓存） |

---

## 1. russh

### 1.1 版本与 feature（原始输出）

```text
> cargo info russh

    Updating crates.io index
russh #ssh
A client and server SSH library.
version: 0.65.4
license: Apache-2.0
rust-version: 1.89
documentation: https://docs.rs/russh
homepage: https://github.com/warp-tech/russh
repository: https://github.com/warp-tech/russh
crates.io: https://crates.io/crates/russh/0.65.4
features:
 +default   = [flate2, aws-lc-rs, rsa]
  aws-lc-rs = [dep:aws-lc-rs]
  flate2    = [dep:flate2]
  rsa       = [dep:rsa, dep:pkcs1, ssh-key/rsa]
  _bench    = [dep:criterion]
  des       = [dep:des]
  dsa       = [ssh-key/dsa]
  ring      = [dep:ring]
  serde     = [ssh-key/serde]
```

```text
> cargo search russh

russh = "0.65.4"              # A client and server SSH library.
russh-extra = "0.1.7"         # High-level async SSH APIs built on top of russh.
russh-extra-core = "0.1.7"    # Core types shared by russh-extra crates.
russh-cli = "1.1.0"           # CLI tool for managing and connecting to SSH sessions
```

结论：**0.65.4 就是当前最新版**（`cargo info` 与 `cargo search` 互相印证）。MSRV 1.89，与 workspace 的 `rust-version = "1.89"`（`Cargo.toml:33`）正好对齐。

### 1.2 crypto backend 是编译期硬要求

`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/russh-0.65.4/src/lib.rs:91-94`：

```rust
#[cfg(not(any(feature = "ring", feature = "aws-lc-rs")))]
compile_error!(
    "`russh` requires enabling either the `ring` or `aws-lc-rs` feature as a crypto backend."
);
```

即 `default-features = false` 之后**必须**显式给 `ring` 或 `aws-lc-rs`，否则直接编译失败。

选择建议：**`ring`**。

- 仓库现有树里 `ring 0.17.14` 已经存在（`rustls 0.23.37` / `sqlx-core` / `tokio-rustls` 在用），复用它不引入新的 C 构建。
- `aws-lc-rs` 会额外触发 `aws-lc-sys` 的 CMake/汇编构建（分钟级），且仓库已有进程级 `aws-lc-rs` provider，再多一份没有收益。
- `rotating` 与 `default` 相比，`default` 还带 `rsa`；而 `rsa` 正是第 2 节冲突的根源，必须关掉。

### 1.3 known_hosts / PTY / direct-tcpip 能力

全部原生支持，源码位置（同一 registry 根）：

| 能力 | 符号 | 位置 |
|---|---|---|
| known_hosts 校验 | `check_known_hosts(host, port, key)` | `russh-0.65.4/src/keys/known_hosts.rs:15` |
| known_hosts 校验（指定文件） | `check_known_hosts_path(host, port, key, path)` | 同文件 `:24` |
| 读取已知主机键 | `known_host_keys(host, port)` / `known_host_keys_path(...)` | `:58` / `:63` |
| 首次信任写回 | `learn_known_hosts(host, port, pubkey)` / `learn_known_hosts_path(...)` | `:132` / `:137` |
| PTY 申请 | `request_pty(channel, want_reply, term, col_width, row_height, pix_width, pix_height, terminal_modes)` | `src/client/session.rs:103` |
| PTY（通道句柄侧） | `Channel::request_pty` | `src/channels/mod.rs:207`、`:511` |
| direct-tcpip（通道句柄侧） | `Session::channel_open_direct_tcpip(...)` | `src/client/session.rs:74` |
| direct-tcpip（异步句柄侧） | `Handle::channel_open_direct_tcpip(...)` | `src/client/mod.rs:888` |
| direct-streamlocal | `channel_open_direct_streamlocal(...)` | `src/client/session.rs:90`、`src/client/mod.rs:913` |

`client::Config` 默认值（`src/client/mod.rs:2763` 定义，`:2790` 起 `impl Default`）：

```text
window_size           = 2097152
maximum_packet_size   = 32768
channel_buffer_size   = 100
keepalive_interval    = None
keepalive_max         = 3
nodelay               = false
inactivity_timeout    = None
```

M0 建议：把 `keepalive_interval` 明确设成 30–60 s（默认 None 表示不发 keepalive），`nodelay` 视交互延迟需求打开。

### 1.4 坑：关掉 `rsa` 之后，默认主机键算法表仍然包含 RSA

`src/negotiation.rs:214-235` 的 `Preferred::DEFAULT.key` 是固定写死的：

```rust
key: Cow::Borrowed(&[
    Algorithm::Ed25519,
    Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 },
    Algorithm::Ecdsa { curve: EcdsaCurve::NistP384 },
    Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 },
    Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
    Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
    Algorithm::Rsa { hash: None },
]),
```

这段列表**不受 `rsa` feature 控制**。关掉 `rsa` 后，客户端仍会向服务器通告 `ssh-rsa` / `rsa-sha2-*` 主机键算法，但本地没有 RSA 验签实现，握手到验签阶段会失败。

据推测：连一台只配置 `HostKeyAlgorithms ssh-rsa` 的旧 OpenSSH 会看到验签失败而不是协商失败。
验证步骤：起一个 `sshd` 只留 RSA host key（`HostKeyAlgorithms ssh-rsa`），用 `russh` 默认 `Preferred` 连接，观察 `check_server_key` 前后的错误。

M0 必须二选一：

1. 在构造 `client::Config` 时把 `preferred.key` 过滤掉所有 `Algorithm::Rsa { .. }`；或
2. UI 明确提示"仅支持 Ed25519 / ECDSA 主机键"。

推荐做法 1 + 2 同时做：代码里剔除，UI 上给一次提示。

---

## 2. ironrdp

### 2.1 版本存在性（原始输出）

```text
> cargo info ironrdp-tokio@0.12.0

ironrdp-tokio #rdp #remote-desktop #network #client #protocol
`Framed*` traits implementation above Tokio’s traits
version: 0.12.0
license: MIT OR Apache-2.0
rust-version: 1.94
documentation: https://docs.rs/ironrdp-tokio/0.12.0
features:
 +default             = []
  reqwest             = [dep:reqwest, dep:url, dep:ironrdp-connector]
  reqwest-native-tls  = [reqwest, reqwest?/native-tls]
  reqwest-rustls-ring = [reqwest, reqwest?/rustls-tls-webpki-roots]
```

```text
> cargo info ironrdp-input@0.9.0

ironrdp-input #rdp #remote-desktop #network #client #protocol
Utilities to manage and build RDP input packets
version: 0.9.0
license: MIT OR Apache-2.0
rust-version: 1.94
```

```text
> cargo info ironrdp-tls@0.3.0

ironrdp-tls ... version: 0.3.0 ... rust-version: 1.94
features:
 +default            = []
  native-tls         = [dep:tokio-native-tls, dep:x509-cert, tokio/io-util]
  rustls             = [rustls-aws-lc-rs]
  rustls-aws-lc-rs   = [rustls-no-provider, tokio-rustls/aws_lc_rs]
  rustls-no-provider = [rustls-verifier, dep:x509-cert, tokio/io-util]
  rustls-ring        = [rustls-no-provider, tokio-rustls/ring]
  rustls-verifier    = [dep:rustls-native-certs, dep:tokio-rustls, tokio-rustls/logging, tokio-rustls/tls12]
  stub               = []
```

注意一个容易误判的细节：**不带版本号的 `cargo info ironrdp-tokio` 显示的是 0.10.0**：

```text
version: 0.10.0 (latest 0.12.0)
rust-version: 1.89
```

`cargo info ironrdp-input` 同理显示 `0.7.0 (latest 0.9.0)`。原因是 `cargo info` 会按当前 workspace 的 `rust-version = "1.89"` 做 MSRV 感知选择，自动挑"能兼容 1.89 的最高版本"。0.12 / 0.9 要求的 `rust-version: 1.94` 高于 workspace 声明值，所以不被默认选中。**写依赖时必须带 `@0.12` / `@0.9.0` 显式钉版本。**

### 2.2 `ironrdp-client` 的依赖版本与 0.12 不一致

`cargo info ironrdp-client` 实测：**只有 `0.1.0`**（`rust-version: unknown`），不是 0.12 世代。crates.io 依赖清单（`https://crates.io/api/v1/crates/ironrdp-client/0.1.0/dependencies`）原文节选：

```text
ironrdp-connector = ^0.10
ironrdp-core = ^0.2
ironrdp-pdu = ^0.9
ironrdp-session = ^0.11
ironrdp-svc = ^0.8
ironrdp-tls = ^0.2
ironrdp-tokio = ^0.10
ironrdp-displaycontrol = ^0.8
ironrdp-dvc = ^0.8
ironrdp-graphics = ^0.9
ironrdp-rdpdr = ^0.7
```

结论：**"被 `ironrdp-client` 依赖的版本与 0.12 一致"不成立**。`ironrdp-client 0.1.0` 仍停在 `ironrdp-tokio ^0.10`、`ironrdp-tls ^0.2` 一代。它的示例代码不能照抄到 0.12；接入 0.12 时必须以 docs.rs 0.12 的 API 为准（`connector 0.12` / `session 0.12` / `pdu 0.12` 等）。

据推测：0.10 → 0.12 之间 `connector` 的 `ClientConnector` 构造参数与 `session` 的 `ActiveStage` 帧循环签名有漂移。
验证步骤：以 `ironrdp-tokio 0.12` 的 docs.rs 页面逐个核对 `TokioFramed`、`split_tokio_framed`、`ClientConnector::connect` 的签名，再写最小连接骨架。

### 2.3 `ironrdp-input 0.9.0` 的键盘扫描码 API

源码是单文件 `ironrdp-input-0.9.0/src/lib.rs`（460 行），关键符号：

| 符号 | 位置 | 签名 / 说明 |
|---|---|---|
| `Scancode` | `:72` | 结构体，内部就是 `extended: bool` + `code: u8` |
| `Scancode::from_u8` | `:78` | `pub const fn from_u8(extended: bool, code: u8) -> Self` |
| `Scancode::from_u16` | `:82` | `pub const fn from_u16(scancode: u16) -> Self` |
| `Scancode::as_u8` | `:104` | `pub fn as_u8(self) -> (bool, u8)` |
| `Scancode::as_u16` | `:108` | `pub fn as_u16(self) -> u16` |
| `Operation` | `:144` | 输入操作枚举，含 `UnicodeKeyPressed(char)` |
| `Database` | `:159` | 按键状态机（按下/抬起/鼠标） |
| `Database::new` | `:173` | 构造 |
| `Database::apply` | `:217` | `-> SmallVec<[FastPathInputEvent; 2]>`，fastpath 提交路径 |
| `Database::release_all` | `:359` | 断线/失焦时统一抬键 |
| `synchronize_event` | `:421` | `(scroll_lock, num_lock, caps_lock, kana_lock) -> FastPathInputEvent` |

**关键缺口**：这个 crate **不提供 `KeyboardEvent.code → Scancode` 的映射表**。全文件搜不到任何 `pub const ...: Scancode` 命名常量（0 命中），只有上面这组通用构造器。所以前端传来的 DOM `KeyboardEvent.code`（如 `KeyA`、`Digit1`、`F5`、`ArrowUp`、`ShiftLeft`）必须在 SmartLink 侧自建映射表。

M0 必做：建 `KeyboardEvent.code → Scancode` 表 + 单测，至少覆盖 `A-Z`、`0-9`、`F1-F12`、四个方向键、`Shift/Ctrl/Alt/Meta` 左右键、`Enter/Tab/Backspace/Esc/Space`。扩展键（方向键、右 Ctrl 等）必须走 `from_u8(true, ...)`。

`ironrdp-tokio 0.12` 侧的可引用类型（`src/lib.rs`）：

```text
:16  pub type TokioFramed<S> = Framed<TokioStream<S>>;
:18  pub fn split_tokio_framed<S>(framed) -> (TokioFramed<ReadHalf<S>>, TokioFramed<WriteHalf<S>>)
:29  pub fn unsplit_tokio_framed<S>(reader, writer) -> TokioFramed<S>
```

### 2.4 依赖冲突：`russh` 的 `rsa` 与 IronRDP 的 `picky` 无解

**冲突 A：ironrdp 0.12 + `russh` 开 `rsa`**（`%TEMP%\smartlink-probe-rsa-conflict2`，`cargo check` exit 101）：

```text
error: failed to select a version for `pkcs1`.
    ... required by package `picky v7.0.0-rc.26`
    ... which satisfies dependency `picky = "=7.0.0-rc.26"` of package `ironrdp-connector v0.12.0`
    ... which satisfies dependency `ironrdp-connector = "^0.12"` of package `ironrdp-async v0.12.0`
    ... which satisfies dependency `ironrdp-async = "^0.12"` of package `ironrdp-tokio v0.12.0`
versions that meet the requirements `=0.8.0-rc.4` are: 0.8.0-rc.4

all possible versions conflict with previously selected packages

  previously selected package `pkcs1 v0.8.0`
    ... which satisfies dependency `pkcs1 = "^0.8"` of package `russh v0.65.4`
```

`picky 7.0.0-rc.26` 要的是预发布 `pkcs1 =0.8.0-rc.4`，而 `russh` 的 `rsa` feature 要 `pkcs1 ^0.8`（解析到正式版 0.8.0），两者在同一个依赖槽里无法共存。

**冲突 B：降到 0.10 也一样**（`%TEMP%\smartlink-probe-alt-010`，exit 101）：

```text
error: failed to select a version for `curve25519-dalek`.
    ... required by package `picky v7.0.0-rc.25`
    ... of package `ironrdp-connector v0.10.0` ... `ironrdp-tokio v0.10.0`
versions that meet the requirements `=5.0.0-rc.1` are: 5.0.0-rc.1
  previously selected package `curve25519-dalek v5.0.0`
    ... which satisfies dependency `curve25519-dalek = "^5"` of package `russh v0.65.4`
```

**0.11 也是同一类冲突**（`%TEMP%\smartlink-probe-alt-011`，`picky 7.0.0-rc.26` × `pkcs1`，exit 101）。0.10 / 0.11 / 0.12 三个版本都试过，**只要 `russh` 开 `rsa` 就无解**。

唯一可行解：`russh` 用 `default-features = false, features = ["ring", "flate2"]`（即不带 `rsa`）。代价见 §1.4：RSA 主机键不可用，需要剔除算法或提示用户。

---

## 3. 30 行探针（含命令与原始输出）

### 3.1 工程位置与配置

工程：`C:\Users\Administrator\AppData\Local\Temp\smartlink-probe-remote-m0`

`Cargo.toml`：

```toml
[package]
name = "smartlink-probe-remote-m0"
version = "0.1.0"
edition = "2024"

[dependencies]
ironrdp-input = "0.9.0"
ironrdp-tokio = "0.12"
russh = { version = "0.65.4", default-features = false, features = ["ring", "flate2"] }
tokio = { version = "1", features = ["rt", "io-util", "net"] }
```

`src/main.rs`（19 行，非空 16 行，只做类型引用，不连网、不发包）：

```rust
// 探针：只做类型引用，不连网、不发包。
use ironrdp_input::{Database, Operation, Scancode};

fn main() {
    // russh：客户端配置与 preferred 算法表
    let cfg = russh::client::Config::default();
    println!("russh key algorithms = {}", cfg.preferred.key.len());

    // ironrdp-input：扫描码 -> fastpath 输入事件
    let mut db = Database::new();
    let events = db.apply([
        Operation::KeyPressed(Scancode::from_u8(false, 0x1E)),
        Operation::KeyReleased(Scancode::from_u8(false, 0x1E)),
    ]);
    println!("ironrdp fastpath events = {}", events.len());

    // ironrdp-tokio：帧化流类型，不建立连接
    let _framed: Option<ironrdp_tokio::TokioFramed<tokio::io::DuplexStream>> = None;
}
```

### 3.2 冷跑 `cargo check`（独立 target）

```text
> $env:CARGO_TARGET_DIR = "$env:TEMP\smartlink-probe-target-report-1123"
> cargo check

    Checking sspi v0.23.0
    Checking ironrdp-connector v0.12.0
    Checking ironrdp-async v0.12.0
    Checking ironrdp-tokio v0.12.0
    Checking smartlink-probe-remote-m0 v0.1.0 (C:\Users\Administrator\AppData\Local\Temp\smartlink-probe-remote-m0)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 26.57s
EXIT=0 ELAPSED_SEC=26.78
```

同一工程热缓存复跑：

```text
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.29s
EXIT=0
```

依赖树顶层：

```text
> cargo tree -e normal --depth 1

smartlink-probe-remote-m0 v0.1.0 (C:\Users\Administrator\AppData\Local\Temp\smartlink-probe-remote-m0)
├── ironrdp-input v0.9.0
├── ironrdp-tokio v0.12.0
├── russh v0.65.4
└── tokio v1.54.1
```

锁文件关键条目（`Cargo.lock`）：

```text
ironrdp-connector 0.12.0
picky 7.0.0-rc.26
pkcs1 0.7.5（经 ring 链）与 0.8.0-rc.4（经 picky）并存
rsa 0.10.0-rc.18（经 picky，不是 russh）
ssh-key 0.7.0-rc.12
curve25519-dalek 5.0.0
ring 0.17.14
aws-lc-rs 1.19.0（孤儿条目，`cargo tree -i` 不认，见阻塞项 B6）
```

### 3.3 是否污染主仓库 `target/`

**不会。** 依据：

1. 探针工程有自己的 `Cargo.lock` 与 `target/`，位于 `%TEMP%\smartlink-probe-remote-m0\`。
2. 本轮冷跑显式把 `CARGO_TARGET_DIR` 指到 `%TEMP%\smartlink-probe-target-report-1123`，产物全部落在临时目录。
3. 探针不是 workspace 成员，`cargo check` 在探针目录执行时只读取探针自己的 manifest，不会写 `D:\claude\smart1.0\target`。
4. 全程未在仓库根执行带依赖变更的 `cargo` 命令；`cargo add` 一律 `--dry-run`。

唯一共享的是 `~\.cargo\registry` 的索引与源码缓存，以及可能复用的全局编译缓存（未启用 sccache 时不存在）。这属于本机 cargo 全局缓存，不是仓库状态。

### 3.4 MSRV 实测

另建 `%TEMP%\smartlink-probe-msrv-2`，manifest 显式声明 `rust-version = "1.89"`，依赖 `ironrdp-tokio = "0.12"` + `russh 0.65.4(ring,flate2)`：

```text
    Checking ironrdp-tokio v0.12.0
    Checking msrv-probe v0.1.0 (C:\Users\Administrator\AppData\Local\Temp\smartlink-probe-msrv-2)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 28.91s
EXIT=0
Cargo.lock: name = "ironrdp-tokio" | version = "0.12.0"
```

结论：`cargo 1.99.1` **不会**把依赖声明的 `rust-version: 1.94` 当成硬错误；只要实际编译器足够新（1.99.1），带 `rust-version = "1.89"` 的 crate 依然能编过 0.12。但这只是"能编"，workspace 声明的 MSRV 与依赖要求仍然不一致（见阻塞项 B2）。

## 4. xterm.js

### 4.1 现状

- 前端依赖（`master/package.json` 实测）：`react ^18.3.1` / `react-dom ^18.3.1` / `@types/react ^18.3.12` / `vite ^6.0.3` / `typescript ~5.6.2` / `react-router-dom ^7.9.0`。
- `Select-String -Path master\package.json -Pattern 'xterm' -SimpleMatch` → **无命中**，确认当前未装任何 xterm 包。
- `master/node_modules/react/package.json` 实测 `node -p` 输出：`18.3.1`；react-dom 同版本。即当前是 **React 18.3.1**。
- `master/` 下无 `package-lock.json`（`Get-ChildItem master -Filter package-lock.json` 无输出）——首次装前端依赖会新生成锁文件，入库策略需与仓库其它前端依赖对齐。

### 4.2 包名与版本（npm registry 实测）

实际执行的命令（PowerShell 7，直连 `registry.npmjs.org`，未走镜像）：

```powershell
$ProgressPreference='SilentlyContinue'
foreach ($p in '@xterm/xterm','@xterm/addon-fit','xterm') {
  $j = Invoke-RestMethod -Uri "https://registry.npmjs.org/$([uri]::EscapeDataString($p))" -TimeoutSec 30
  $latest = $j.'dist-tags'.latest
  $v = $j.versions.$latest
  "$p | latest=$latest | peerDeps=$($v.peerDependencies | ConvertTo-Json -Compress) | engines=$($v.engines | ConvertTo-Json -Compress) | deprecated=$($v.deprecated) | unpackedSize=$($v.dist.unpackedSize) | license=$($v.license)"
}
```

原始输出（2026-11-23 本轮复跑）：

```
@xterm/xterm | latest=6.0.0 | peerDeps=null | engines=null | deprecated= | unpackedSize=5921599 | license=MIT
@xterm/addon-fit | latest=0.11.0 | peerDeps=null | engines=null | deprecated= | unpackedSize=20727 | license=MIT
xterm | latest=5.3.0 | peerDeps=null | engines=null | deprecated=This package is now deprecated. Move to @xterm/xterm instead. | unpackedSize=2344879 | license=MIT
```

结论：

| 用途 | 包名 | 版本 | 说明 |
|---|---|---|---|
| 终端内核 | `@xterm/xterm` | `6.0.0` | MIT；官方现行包名 |
| 自适应尺寸 | `@xterm/addon-fit` | `0.11.0` | 与 6.x 同代；`FitAddon` 由 `Terminal.loadAddon` 挂载 |
| 旧包 | `xterm` | `5.3.0` | **npm 已标 deprecated**，禁止使用 |

- **不要** `@xterm/addon-attach`：它内部自建 WebSocket，直接违反项目铁律「页面数据只来自 Tauri command 与 `app.emit` 事件，禁止 fetch / XHR / WebSocket 客户端」（`AGENTS.md` UI 规范第 4 条）。正确接线：`Terminal.onData` → `invoke('remote_ssh_write')`，`remote_ssh_output` 事件 → `term.write()`。
- 计划文本 `docs/refactor/PLAN-REMOTE-SSH-RDP.md:546` 写的「`@xterm/xterm` 最新 5.x」**已过时**（现 6.0.0）；同文件 `:400` 的选型表同样写 5.x。以本报告为准，修订动作见 M0-9。

### 4.3 React 兼容性

- 两个包 `peerDependencies` / `engines` 均为 `null`（上表原文），不声明 React 版本约束，也不锁 Node 版本 → 与 React 18.3.1 无版本层冲突。
- xterm.js 是纯 DOM 组件：`new Terminal({...})` 后把 `term.open(container)` 的节点挂到 `useRef` 指向的 `<div>`；不依赖 React 渲染树。官方文档给的 React 集成方式就是 `useRef` + `useEffect`（挂载时 new、卸载时 `dispose()`），不用第三方 wrapper。
- **本报告不声称已验证 React 19**：全仓 `rg -n "React 19|react 19" docs/refactor` 无命中，当前实际版本是 18.3.1。据推测 React 19 用同一方式也能接（无 peer 约束、纯 DOM），验证步骤：升级 React 后跑 `npm run build`，打开 SSH 终端页确认 `onData` / `onResize` 回调正常。
- 体积：`@xterm/xterm` 解包 5,921,599 B（约 5.9 MB，含 `.d.ts`、ESM/CJS 双份与 sourcemap）；真正进 dist 的压缩产物远小于此。据推测 min 后约 300 KB 量级；验证步骤：M1 接入后 `npm run build`，对比 `master/dist/assets/*.js` 增量，把实测值回填计划。
- 本机 `Get-Command npm` **无输出**（只有 Codex 自带 `node v24.22.1`，无 npm）→ 安装动作须在装有 npm 的构建机执行（M0-4）。