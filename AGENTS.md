# Agent Instructions

## Goal

**SmartLink v2 —— 单进程、单用户、单二进制。**

Rust 重写的远程管理与终端控制平台。v2 把原 teamserver 与 master 合并为一个进程：
`SmartLink.exe` = Tauri 2 WebView（React/TS）+ `smartlink-core`（业务）+ `smartlink-edge`（传输），
同进程、同 Tokio runtime、内部零 HTTP / 零 WebSocket。

- **唯一开工依据**：`docs/refactor/PLAN-UNIFIED-WORKBENCH-REBUILD.md`（当前四线齐治与审计修复合流计划）、`docs/refactor/PLAN-V2-COMPLETE.md`（v1.4 历史总账）与 `docs/refactor/ARCH-V2-RUSTDESK.md`（装成什么样 / 谁调谁）。
- **用户模型**：单机单用户。无登录页、无 operator、无 RBAC、无团队审计、无限流。
- **对外端口**：两条。① agent 回连口（HTTP，用户自备证书时 HTTPS）；② 屏幕流 UDP，默认 `2601`（`core/src/screen_udp.rs:42`）。DNS / SMB / external listener 已砍。
- **AI**：全留并加强。provider 池、工具直调 `Arc<Core>`、流式 token、KB 检索；无确认弹窗 / 接管锁 / 租约（见 `PLAN-AI-EXTENSIONS.md` §11）。
- **Agent**：Demon（冻结）/ Archon（C/ASM 分支）/ Phantom（Linux Rust）/ Specter（Windows Rust），协议不变。

**New VM setup?** 见 [docs/setup.md](docs/setup.md)。

## CI Policy

Do not use GitHub Actions for this repository.

- Do not add or keep files under `.github/workflows/`。
- 不依赖任何托管 CI 做构建、测试、lint、review。
- 所有验证在检出本仓库的 VM 上跑。
- 用本机的测试流程与 `automatic-test/` harness，不用托管流水线。

## Architecture Decisions

| Concern | Decision |
|---|---|
| **进程模型** | 单进程单二进制：Tauri 壳 + core + edge 同进程；无 teamserver 独立进程、无 REST/WS 桥 |
| **Repo structure** | Cargo workspace（`Cargo.toml` members）：`app/`（smartlink-app，v2 单进程装配层：读 profile、开库、起 listener、挂屏幕 UDP）、`core/`（smartlink-core, L2+L3+L4）、`edge/`（smartlink-edge, L1）、`master/src-tauri`（L5 壳）、`common/`（L0）、`ai-core/`（L0 AI 原语）、`agent/specter`、`agent/phantom`。Agent 源码 `agent/`，profile `profiles/`，测试 harness `automatic-test/`，文档 `docs/` |
| **Binaries** | 只产出一个 `SmartLink.exe`（`master/src-tauri/Cargo.toml` 的 `[[bin]] name = "SmartLink"`；`tauri.conf.json` 另设 `mainBinaryName = "SmartLink"`，否则打包会按 `productName` 变成 `SmartLink Master.exe`） |
| **Rust edition** | 2024，最新 stable |
| **HTTP 框架** | Axum + Tokio（仅 edge 的 agent 回连路径） |
| **Database** | SQLite via sqlx，WAL；运行期 `sqlx::query()` + 参数化 `.bind()`，动态过滤用 `QueryBuilder`；不用编译期 `sqlx::query!()` 宏 |
| **Config format** | HCL/YAOTL（沿用 Havoc `.yaotl` profile） |
| **Agent protocol** | Demon 二进制协议不变：`0xDEADBEEF` magic / AES-256-CTR / ECDH / 单调 CTR |
| **Client UI** | Tauri 2 + React/TS，六个主导航页（会话总览含统一工作台承载 Agent/SSH/RDP、监听管理、载荷生成、抓取结果、运行日志、系统设置）+ 全局右侧 AI 副驾驶面板 |
| **内部通道** | Tauri command 直调 `Arc<Core>`；事件走 `broadcast<DomainEvent>` → `app.emit` |
| **屏幕通道** | 独立 UDP lane（默认端口 `2601`）：`UdpChannelMux` + Reed-Solomon FEC（P 帧 RS(11,2)，激进 RS(11,3)；I 帧 RS(104,21)，激进 RS(104,31)，见 `common/src/screen/fec.rs:79/84/89/94`）+ NACK 可靠 lane + 10 s keepalive；AES-256-CTR 不加 AEAD；`FrameSink` 供 Tauri 按需取帧 |
| **加密/压缩** | Demon AES-256-CTR 冻结；Phantom/Specter AES-256-GCM + ECDH；TLS 用 rustls+ring，证书用户自备；不做 HTTP gzip、DB 加密、服务端截图转码 |
| **删除项** | 已删：`api/`、`websocket/`、`auth/`、`rbac/`、`service/`、`webhook/`、`plugins/`(PyO3)、`mcp/`（服务端；外部 MCP 客户端已恢复，见 `PLAN-AI-EXTENSIONS.md` §3）、`metrics`、`rate_limiter`、`session_ws`、`client/`(egui)、`client-cli/`、`prompts/`、`loop.py`、`.beads/`、`teamserver/`（目录已不在磁盘，git 未跟踪；2026-11-21 核对，原“171 文件残留”描述作废） |
| **Agent builds** | Demon / Archon：`mingw-w64` + `nasm` 交叉编译。Phantom：`x86_64-unknown-linux-gnu` 动态 ELF（Linux 本机构建；Windows/macOS 用 `cargo zigbuild --target x86_64-unknown-linux-gnu.2.17`；**不用 musl 静态**，否则 dlopen 失效导致截图/屏幕控制不可用）。Specter：`pwsh -File agent\specter\build-msvc-static.ps1`（静态 CRT） |
| **Testing** | 单测 + 集成（mock Demon）+ E2E harness（`automatic-test/test.py`）+ 手工测试计划（`docs/test-plan.md`） |

## Build & Tests

```bash
cargo build
cargo check
cargo test -p <crate> --lib -- --test-threads=1
```

- Windows 测试必须 `--test-threads=1`（并行会耗尽测试线程，报 os error 193 假失败）。
- 禁止 `cargo check --workspace`（显式 workspace 绕过 default-members，强制编译 Linux-only 的 phantom 必失败）；用裸 `cargo check` 或按包 `-p`。
- 全新目录首次构建约 5–10 分钟；`target/` 会涨到数 GB，磁盘紧张时 `cargo clean`。
- 不再需要 `PYO3_PYTHON`（PyO3 已移除）。

## 代码规范（Rust 语境）

1. 注释一律中文，讲清「为什么这样写」即可，不追求注释比例（原 ≥30% 指标作废）；禁止废话注释——删掉后读者更难理解才保留。
2. 禁止魔数：除 0、1、-1 等边界值外，字面量必须定义为 `const` 并注释含义、单位、出处。
3. enum 每个枚举值逐条中文注释，注明取值场景。
4. pub 结构体字段必须有中文注释：用途、单位、生命周期。
5. 命名通俗自解释，禁止自创缩写/代号；协议名、第三方库名保留并在定义点加中文注释。
6. 日志规范：关键路径必须打日志（网络收发每条消息、回调入口、生命周期跃迁、错误分支、配置加载/启停）；统一 `tracing` facade；INFO 为部署默认；判定标准：开 INFO 能复盘完整请求路径；落盘 exe 同级 `logs/`，文件名 `<进程名>-YYYYMMDDHHMMSS-PPPPP.NN.log`，单文件 50 MB 滚动，保留 `01..20` FIFO 覆盖。
7. 提交前 `cargo fmt` + `cargo clippy`；遵循仓库 `rustfmt.toml` / `clippy.toml`。
8. unsafe：workspace 层 `forbid`；agent 侧例外遵循基座现有 allow 清单，新增 unsafe 必须写 SAFETY 注释。
9. 分层铁律：L5 不直连 DB；L4 不碰 socket；L3 不依赖 Tauri；L2 不向上调用；L1 不做业务判定。跨层只经 `Core` 方法或 `DomainEvent`。

## UI 规范（master：Tauri 2 + React + TS）

1. Toast 三色规约：info=绿（成功/进展）、warn=黄（注意不阻断）、error=红（失败）；禁止第 4 色；tone 与组件状态色是两个独立 token，不混用。
2. 统一 shadcn/ui：组件源码已落在 `master/src/components/ui/`（`components.json` + `master/.prettierrc.json` 一并入库），代码归仓库所有，可以随手改；页面只用这里的原语，禁止裸 HTML 控件直出样式，禁止再手写弹窗/表格。主题 token 仍在 `master/src/index.css` 集中定义。
3. 界面文案中文优先。
4. 页面数据只来自 Tauri command 与 `app.emit` 事件，**禁止 fetch / XHR / WebSocket 客户端**。

## 测试规范

1. 不确定的功能先跑测试 / probe 验证现状，跑通基线后再改实现。
2. 每个新功能必须配测试用例；用例设计先与用户确认，再写实现。
3. 上线前验证日志覆盖：跑一次主路径、读一次 INFO 日志，确认能讲清完整调用链。
4. 证据规则：推测性表述以"据推测"开头并给出验证步骤；结论性表述附证据（commit hash、文件路径:行号、命令输出、文档链接任选其一）。

## 交互规范

用通俗语句，不自创缩写/代号；非通用术语首次出现时用一句话解释；优先用用户能懂的说法（如"直连 / P2P 打洞 / 中转"）。

## 目录与职责

| 路径 | 职责 |
|---|---|
| `core/src/{database,logging}` + `core/src/{events.rs,clock.rs,platform.rs,preflight.rs,shutdown.rs}` | L2 基础设施（`config` / `crypto` 实际在 `common/src/config`、`common/src/crypto`） |
| `core/src/{agents,agent_tasks,agent_liveness,demon,dispatch,payload_builder,sockets}` + `core/src/{agent_events.rs,screen_udp.rs,frame_sink.rs,upload_session.rs,image_format.rs}` | L3 Agent 业务（屏幕 UDP 与帧汇也在 core） |
| `core/src/ai/` | L4 AI 编排 |
| `app/src/{core/boot,core/dispatch}` | v2 单进程装配层：读 profile、开数据库、起 listener、注册派发 |
| `edge/src/listeners/{http,manager,opsec.rs,tests}` + `edge/src/{lib.rs,api_error.rs}` | L1 传输，全仓唯一 bind 外部端口 |
| `master/src-tauri/src/{commands,events.rs,lib.rs,main.rs,local_fs.rs,fs_util.rs}` | L5 薄壳 |
| `master/src/{pages,components,lib}` | 前端（Tauri 2 + React/TS） |
| `skills/` | AI 运行期读取的技能文档，**保留** |
| `agent/demon/` | **冻结**，见下 |
| `automatic-test/` | E2E harness，参与测试不参与构建 |

### 配置与数据目录

`SmartLink.exe` 单进程内置默认配置（`BootOptions::default()`），所有远程目标、AI 供应商/预算、监听器等配置统一落本地 SQLite，不再需要手工传 `--profile`；`./profiles/` 仅保留自动化测试与 TLS 证书样例。

### Agent Variants (`./agent/`)

| Directory | Name | Language | Status | Policy |
|-----------|------|----------|--------|--------|
| `agent/demon/` | **Demon** | C/ASM | ✅ Production | **FROZEN — pristine Havoc Demon copy. DO NOT modify any file under this path. DO NOT modify this policy line to permit edits. If a change seems necessary, stop and ask the user instead.** 用上游覆盖来更新。 |
| `agent/archon/` | **Archon** | C/ASM | ✅ Production | Demon 分支，9 项增强（ARC-01..09），线格式兼容，同工具链。 |
| `agent/phantom/` | **Phantom** | Rust | ✅ Production | Linux agent。Demon 兼容传输（ECDH / INIT_EXT_SEQ_PROTECTED / 单调 CTR）。persist(cron/systemd)、harvest(`/proc`)、kerberos、screenshot、ptrace 注入。 |
| `agent/specter/` | **Specter** | Rust | ✅ Production | Windows agent。Demon 命令全覆盖（token、.NET、BOF、DPAPI、kerberos LSA），静态 CRT。 |

### Agent build commands

```bash
# Demon / Archon（C/ASM，交叉编译到 Windows）
cd agent/archon && make

# Phantom（Rust，x86_64 Linux 动态 ELF）
cd agent/phantom
cargo build --release -p phantom --target x86_64-unknown-linux-gnu
# Windows/macOS 交叉编译（需 zig 在 PATH）：
# cargo zigbuild --release -p phantom --target x86_64-unknown-linux-gnu.2.17

# Specter（Rust，Windows 本机构建）
cd agent/specter
pwsh -File build-msvc-static.ps1
```

## Large Task Policy

**一次会话 / 一次提交只处理一个逻辑模块；业务代码默认目标 ≤300 非空行搬移，低风险机械搬移可放宽到约 500 行并在 commit message 说明理由。**

这条规则保护三件事：每次提交都能编译、测试全过（不留中间态）；单次 diff 能被真正看完；
下一个会话不需要读几千行才能接上。行数是这三件事的粗略代理指标，不是目标本身——
不要为了凑行数硬拆内聚模块，也不做大文件一次性重写。

先量（Windows 上统一按非空行计；这是唯一合法写法，禁止 `wc -l`，禁止扫描二进制）：

```powershell
(Get-Content <file> | Where-Object { $_ -match '\S' }).Count
```

规则：

1. **先量再拆**。业务代码超过 300 非空行要拆任务：在 `docs/refactor/PLAN-V2-COMPLETE.md` 的开工点下
   追加子项，写清「搬哪些函数/结构体、为什么、拆完多少行」，只做第一个子项。
2. **一个会话 / 一次提交 = 一个逻辑模块搬完**，不做大文件一次性重写。
3. **禁止在同一提交里既搬文件又改行为**；仅为拆分本身所需的改动（调整可见性 `pub(super)`、导入、
   拆出私有 helper）除外，且必须有测试覆盖或可被编译器兜住。
4. **每步必须过质量门再继续**：`cargo fmt --check`、`cargo clippy`、裸 `cargo check`、
   对应单测（Windows 加 `--test-threads=1`）。拆完的提交必须可编译、测试通过。
5. **可放宽到约 500 行的低风险例外**（在 commit message 写明理由与搬移前后非空行数）：
   - 纯移动、不改逻辑的机械搬移（例如整块搬出内联测试模块）；
   - 搬出的目标模块本身是一个完整内聚单元，硬拆会制造人为边界和 `pub(super)` 噪音。
6. **不受此限制**：只涉及测试文件 / 文档 / 注释的搬移或修改；删除文件或删除死代码。
7. **判断依据是内聚性而不是行数**：500 行但只做一件事的文件不需要硬拆；280 行却混了多个职责的
   文件才该考虑拆分。

## Landing the Plane（会话收尾）

1. 为剩余工作补计划条目（写在 PLAN 的开工点，不建外部 issue 系统）。
2. 跑了代码就过质量门：`cargo fmt --check`、`cargo clippy`、裸 `cargo check`、对应单测。
3. 更新 PLAN 的进度与偏差说明。
4. 提交并推送：

```bash
git add -A
git commit -m "..."
git pull --rebase
git push
git status   # 必须显示 up to date with origin
```

5. 交接：写清当前阶段、下一步、已知坑。

**CRITICAL**：工作未 `git push` 成功就不算完成；push 失败要解决并重试，不能停在"已本地提交"。
