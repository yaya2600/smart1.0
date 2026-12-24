# SmartLink

单进程、单用户、单二进制的远程管理与桌面控制工作台。Rust 重写
[Havoc 框架](https://github.com/HavocFramework/Havoc) 通信层，保留 Demon 二进制协议兼容，
把 teamserver、UI、AI 副驾驶收进同一个 `SmartLink.exe`。

> **This is a vibe-coded hobby project.** 代码由 AI agent 在人给方向的前提下编写，
> 不是生产级软件。仅用于学习、实验和**已授权**的安全测试。

## Disclaimer

This software is provided for **authorized security testing, research, and educational
purposes only**. It is intended for use by security professionals in controlled
environments with proper authorization.

- Do not use this tool against systems you do not own or have explicit written permission to test.
- The authors assume no liability for misuse or damage caused by this software.
- Users are solely responsible for compliance with all applicable local, state, national,
  and international laws.

By using this software you agree to these terms.

---

## 组件

| 组件 | 语言 | 产物 | 说明 |
|---|---|---|---|
| **SmartLink** | Rust + React/TS | `SmartLink.exe` | Tauri 2 WebView + `smartlink-core` + `smartlink-edge`，同进程、同 Tokio runtime |
| **Demon** | C + x86/x64 ASM | payload | 原版 Havoc Demon，**冻结**，`agent/demon/` 不改一字 |
| **Archon** | C + x86/x64 ASM | payload | Demon 分支，9 项增强，线路兼容 |
| **Phantom** | Rust | Linux payload | Demon 兼容传输 + Linux 侧能力（cron/systemd、`/proc`、ptrace） |
| **Specter** | Rust | Windows payload | Demon 全命令对齐，静态 CRT，单 exe 可落地 |

Havoc 来源与许可见 [HAVOC_ATTRIBUTION.md](HAVOC_ATTRIBUTION.md)。

---

## 架构

v2 的三条不变量（违反任一条即回退到计划文档重新决策）：

1. **一个进程、一个二进制**：UI、Agent 业务、agent 传输共享同一地址空间，没有内嵌 teamserver，也没有旁路进程。
2. **内部零 HTTP、零 WebSocket**：Tauri command 直接调 `Arc<Core>` 方法；前端只订阅 `app.emit` 事件。
3. **单机单用户**：无登录页、无 operator 切换、无 RBAC、无团队审计、无限流。

五层，依赖只能向下：

| 层 | 位置 | 职责 |
|---|---|---|
| L5 界面 | `master/` + `master/src-tauri/` | React/TS 六主导航页（会话总览含统一工作台承载 Agent/SSH/RDP、监听管理、载荷生成、抓取结果、运行日志、系统设置）+ 全局右侧 AI 副驾驶面板、Tauri command 薄壳 |
| L4 AI 编排 | `core/src/ai/` + `ai-core/` | provider 池、工具表、会话循环、知识库检索、危险动作确认 |
| L3 Agent 业务 | `core/src/{agents,dispatch,listeners,payload_builder,sockets,screen,jobs,audit}` | agent 登记、任务队列、命令分发、载荷构建、投屏 |
| L2 基础设施 | `core/src/{database,logging,config,events,crypto}` | SQLite(WAL)、日志、配置、`broadcast` 事件总线、密钥 |
| L1 传输 | `edge/` | HTTP(S) listener、Demon 编解码、ECDH 握手、UDP 媒体帧通道 |

保留的核心特性：Demon 协议（`0xDEADBEEF` / AES-256-CTR / ECDH / 单调 CTR）、HTTP listener、
`PayloadBuilder`（`mingw-w64` + `nasm`）、socket pivot、job 队列、多 agent 生命周期。

屏幕通道：UDP 独立 lane，`UdpChannelMux` + FEC（P 帧 RS(11,2)/RS(11,3)，I 帧 RS(104,21)/RS(104,31)，按丢包率自适应）+ NACK 可靠 lane +
10 秒 keepalive；加密 AES-256-CTR，不做 AEAD。协议细节见
[docs/SCREEN-STREAM-PROTOCOL.md](docs/SCREEN-STREAM-PROTOCOL.md)。

详细的层间调用、模块归属、Tauri command 清单见
[docs/refactor/ARCH-V2-RUSTDESK.md](docs/refactor/ARCH-V2-RUSTDESK.md)；删除清单与工期见
[docs/refactor/PLAN-V2-COMPLETE.md](docs/refactor/PLAN-V2-COMPLETE.md)。

### 仓库结构

```
smart1.0/
├── core/                    # smartlink-core：L2-L4 业务与 AI
├── edge/                    # smartlink-edge：listener / Demon 编解码 / UDP（v2 新建）
├── master/                  # Tauri 2 壳 + React/TS 前端
├── common/                  # 共享类型：协议、加密、配置
├── ai-core/                 # provider 抽象与流式 token
├── agent/{demon,archon,phantom,specter}/
├── payloads/                # payload 模板
├── profiles/                # .yaotl 配置与 TLS 证书
├── skills/                  # AI 运行期读取的技能文档
├── automatic-test/          # E2E 测试 harness（Python）
├── docs/                    # 架构、计划、测试计划、协议
└── scripts/                 # 工具链安装与测试机准备
```

> 迁移期说明：`client/`（egui）与 `client-cli/` 已删除；`teamserver/` 已于 2026-11-19 整目录删除
> （历史可从 git 记录取回，不再作为归档副本留在工作区，避免与 `core/migrations` 混淆）。
> 迁移顺序与归属见 PLAN §P1–P8。

---

## Requirements

- **Rust** 2024 edition，最新 stable（`rust-version = 1.89`）
- **Node.js**（前端构建；包管理器用 pnpm，本机没有 pnpm 时按 Build 一节的 node 直调写法）
- **WebView2**（Windows 运行 Tauri 必需，Win11 自带）
- **Payload 工具链**：`mingw-w64` + `nasm`（Demon / Archon），Rust target（Phantom / Specter）
- 系统依赖与工具链一键安装：`sudo ./install.sh`

---

## Build

```bash
# 全量构建（默认成员，不含 Linux-only 的 phantom）
cargo build

# 前端
cd master
pnpm install
pnpm build

# 没有 pnpm / npx 的环境用 node 直调本地依赖（产物一致）
node node_modules/typescript/bin/tsc
node node_modules/vite/bin/vite.js build
```

发布构建统一 `opt-level = "s"` + `lto = "thin"` + `strip = true`，产物优先体积。

## Test

```bash
# 单 crate 单测；Windows 必须单线程，否则测试线程耗尽会报 os error 193
cargo test -p smartlink-core --lib -- --test-threads=1

# 端到端：red-cell-cli → server → agent 的替代品是 automatic-test/
python automatic-test/test.py --scenario all
```

不要执行 `cargo check --workspace`：显式 workspace 会绕过 `default-members`，强制编译
Linux-only 的 `phantom` 而失败。用裸 `cargo check` 或按包 `-p`。

## Run

```bash
cargo run -p master -- --profile profiles/havoc.yaotl
# cargo bin 目标名为 SmartLink，release 构建产物为 target/release/SmartLink.exe
# （单文件、静态 CRT；Windows 打包版文件名相同）
```

日志落在 exe 同级 `logs/`，文件名 `smartlink-YYYYMMDDHHMMSS-PPPPP.NN.log`，
单文件 50 MB 滚动，保留最近 20 个。

---

## 文档

| 文档 | 内容 |
|---|---|
| [docs/refactor/PLAN-V2-COMPLETE.md](docs/refactor/PLAN-V2-COMPLETE.md) | v2 删除清单、决策 D1-D122、工期、验收 |
| [docs/refactor/ARCH-V2-RUSTDESK.md](docs/refactor/ARCH-V2-RUSTDESK.md) | 五层架构、模块归属、Tauri 桥 |
| [docs/test-plan.md](docs/test-plan.md) | 人工验收用例 |
| [docs/setup.md](docs/setup.md) | 新机器初始化 |
| [docs/SCREEN-STREAM-PROTOCOL.md](docs/SCREEN-STREAM-PROTOCOL.md) | 屏幕 UDP 协议 |

## Status

个人项目，不接受 PR。可以围观、借鉴，但请勿直接用于未授权目标。
