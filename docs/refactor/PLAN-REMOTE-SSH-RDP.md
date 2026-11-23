# PLAN-REMOTE-SSH-RDP · 远程 SSH / RDP 接入方案（v0.1 方案稿）

> 状态：**方案稿，未开工**。用户确认后，M0 子项追加进 `docs/refactor/PLAN-V2-COMPLETE.md` 的开工点。
> 参考实现：ashell（`rust-kotlin/ashell`，257★，GPL-3.0-or-later）、IronRDP（`Devolutions/IronRDP`，3,325★，MIT OR Apache-2.0）。
> 日期：2026-11-23。版本核实时间同一天，数据来源 crates.io API 与 docs.rs。

---

## 0. 结论先行

| 问题 | 结论 |
|---|---|
| RDP 用什么 | **直接依赖 IronRDP 子 crate**，不抄源码。伞 crate `ironrdp 0.17.0` 不用（见 §4.2）。 |
| SSH 用什么 | `russh 0.65.4` + `russh-sftp 4.0.0`；从 ashell **函数级移植**四个后端能力，终端渲染一行不抄。 |
| 抄得动吗 | ashell 的 UI 全部绑死 `gpui` + `alacritty_terminal`（Zed fork），整目录搬过来编译都过不了；可移植的是它与 UI 无关的 SSH 后端（约 600 行有效逻辑）。 |
| AI 能控制到什么程度 | 列会话、看状态、看 RDP 画面、跑 SSH 文本命令、传文件，**以及键鼠注入**（逐次确认 + 全程审计 + 人工可抢占）。 |
| 键鼠注入 | **必须有。**人工与 AI 共用同一条输入通道：前端画布 / xterm 直接写，AI 走 `remote_rdp_input`，带令牌后写。 |
| 抄哪个项目 | **RDP 用 IronRDP（依赖，不改源码）；SSH 抄 ashell 后端（函数级移植）。** |
| 放在哪一层 | 出站 dial 放 core（L3，`core/src/sockets` 已有先例）；不新增对外监听端口；RDP 像素**不进** 2601 UDP。 |
| 凭据怎么存 | 复用 `DbMasterKey` + AES-256-GCM（`core/src/database/crypto.rs:79`），不引入 ashell 的 argon2 主口令方案。 |
| 终端怎么渲染 | 前端引 `@xterm/xterm`（MIT）；禁止使用它的 WebSocket 附件，输入输出全走 Tauri command。 |

一句话：**RDP 装轮子，SSH 拆零件；AI 拿全权，但每一下「动手」都要过确认、落审计，人工随时抢占。**

---

## 1. 许可证矩阵

| 项目 | 许可证 | 与本仓 `GPL-3.0-only` 兼容 | 采用方式 |
|---|---|---|---|
| ashell | GPL-3.0-or-later | 兼容（取 "or later" 中的 3.0 分支） | 函数级移植，源文件头注明出处与许可证 |
| IronRDP | MIT OR Apache-2.0 | 兼容 | Cargo 依赖，不改源码 |
| russh / russh-sftp | Apache-2.0 | 兼容 | Cargo 依赖 |
| xterm.js | MIT | 兼容 | npm 依赖 |

### 1.1 候选项目对比（为什么是这个，不是别的）

| 候选 | 是什么 | 许可证 | 结论 |
|---|---|---|---|
| **IronRDP**（Devolutions） | 纯 Rust 的 RDP 协议栈：PDU / connector / session / graphics / input / clipboard / 服务端与代理，3.3k★ | MIT OR Apache-2.0 | **采用（RDP）**：直接依赖子 crate，源码级改动为零，和 tokio / rustls 天然一致 |
| **ashell**（rust-kotlin） | GPUI 写的 SSH/SFTP 终端，UI 与后端强耦合 | GPL-3.0-or-later | **采用（SSH）**：只移植后端四个函数族，UI 一行不抄 |
| **Water-Run/ft**（f(t)） | HTML + GSAP 逐帧动画 → 视频工具链（Puppeteer 抓帧 + ffmpeg）。"每一帧都是 t 的纯函数" | GPL-3.0-or-later | **不采用**：与远程协议完全无关。唯一可用之处是把 `kit/engine` 的思路借来做功能演示片，不进产品代码 |
| FreeRDP | C 写的 RDP 客户端，功能最全 | Apache-2.0 | **不采用**：C FFI 需要 `unsafe`，与 workspace 的 `unsafe_code = "forbid"` 冲突，且要自带构建链 |
| Apache Guacamole | 浏览器端 RDP/VNC/SSH，JS 客户端 | Apache-2.0 | **不采用**：必须配 `guacd` 反向代理，等于新增一个常驻进程 + 新端口，直接违反单进程单二进制 |
| noVNC | 浏览器 VNC 客户端 | MPL-2.0 | **不采用**：只支持 VNC，且同样需要 websockify 代理 |

判据只有三条，按优先级：① 能不能不新增进程/端口；② 能不能不引入 `unsafe` 与 C 构建链；③ 许可证能不能并进 `GPL-3.0-only`。IronRDP 和 ashell 是唯一同时过三关的组合。

注意：本仓 `Cargo.toml` 工作区声明 `license = "GPL-3.0-only"`（`Cargo.toml:31`）。移植 ashell 代码属于 GPL→GPL，内部闭环，无额外义务；但如果将来要把 `core` 单独以非 GPL 许可分发，必须先剥离这些移植代码。

---

## 2. 边界与硬约束（违反即返工）

1. **单进程单二进制**：不新建可执行文件，远程模块编进 `smartlink-core`，由 `app` 装配，`master/src-tauri` 只做薄壳。
2. **不新增对外端口**：SSH/RDP 都是**出站 TCP dial**，不 bind。`edge/` 仍然是全仓唯一 bind 外部端口的地方（agent 回连口）。
3. **RDP 像素不进 2601 UDP**：2601 是 agent 专用链路（Reed-Solomon FEC + 自有密钥，见 `common/src/screen/fec.rs`）。RDP 帧在 core 内单独编码，只在「取帧」这一层与屏幕页汇合。
4. **内部零 HTTP / 零 WebSocket**：前端拿数据只走 Tauri command 与 `app.emit`。
5. **分层铁律**：L3（`core`）做会话与业务；L4（`core/src/ai`）只编排，不碰 socket；L5 不直连 DB。
6. **单用户**：无 operator、无 RBAC、无审批队列落库。危险动作确认沿用 `core/src/ai/confirm.rs` 的令牌机制（60 秒 TTL），不新建审批表。
7. **注释中文、禁魔数、enum 逐条注释、pub 字段逐条注释**。
8. **单会话搬代码 ≤ 约 300 非空行**，按里程碑切片。
9. **禁止新增 `.github/workflows/`**。
10. **键鼠可开，但不可静默**：AI 的每一批键鼠事件都要有确认令牌与审计行；人工接管优先级最高，锁生效时 AI 一律拒绝。

---

## 3. ashell 拆解：抄什么、不抄什么

ashell 目录已核实（jsDelivr 文件清单 + 逐文件函数扫描）：

| ashell 文件 | 行数 | 抄什么 | 不抄什么 |
|---|---|---|---|
| `src/backend/ssh.rs` | 1162 | `connect_and_authenticate`、`check_server_key`（known_hosts 校验）、`load_session_private_key`、`expand_key_path`、`execute_remote_command_with_handle`（一次性 exec 通道） | `spawn_ssh_terminal` 里的 gpui 实体；`sample_remote_*` 中的 UI 状态装配 |
| `src/session/ssh_keys.rs` | 97 | `normalize_inline_private_key`、`private_keys_with_algs`、`authenticate_with_default_keys`（默认密钥探测顺序） | —— |
| `src/sftp/ops.rs` | 526 | `russh_sftp` 会话建立与 `read_dir / create / remove / rename / write` 原语的组织方式 | 右键菜单、树展开、选中态等全部 UI 逻辑 |
| `src/session/mod.rs` | 2878 | 只读参考：PTY 尺寸变化与 resize 的时序 | **整体不抄**（gpui 状态机） |
| `src/terminal/*` | —— | 不抄 | 绑定 `gpui` + `alacritty_terminal`（Zed fork，rev `fcf32fea`），搬过来等于搬半个编辑器 |
| `src/backend/serial.rs`、`local.rs` | —— | 不抄 | 串口/本地 shell，与需求无关 |

**为什么不能整仓抄**：ashell 的 `gpui` 依赖来自 Zed 的 git 源，`gpui-component` 来自 longbridge 的 git 源；这两个依赖与本仓 Tauri 2 + React 技术栈完全不兼容。把 `src/session/`、`src/terminal/` 搬进来，第一步就卡在依赖解析。

**版本差异**：ashell 用的是 `russh 0.49` / `russh-keys 0.49` / `russh-sftp 2`；落地用 `russh 0.65.4` / `russh-sftp 4.0.0`。API 有破坏性变化，**按函数语义重写，不按行粘贴**。

---

## 4. 依赖清单

### 4.1 要加进 `core/Cargo.toml`

```toml
# SSH 传输：客户端会话、通道、PTY、exec。
russh = "0.65.4"
# SFTP 子系统：目录列举、上传、下载。
russh-sftp = "4.0.0"
# 私钥解析（OpenSSH / PEM）。故意不用 russh-keys：它当前只有 0.50.0-beta.7。
ssh-key = { version = "0.6", features = ["ed25519", "rsa", "ecdsa"] }
# RDP 连接状态机。
ironrdp-connector = "0.12.0"
# RDP 活动阶段：收 PDU、合成 RGBA。
ironrdp-session = "0.13.0"
# 把 connector/session 接到 tokio TcpStream 上的帧层。
ironrdp-tokio = "0.12.0"
# 位图解码（RemoteFX / bitmap 更新）。
ironrdp-graphics = "0.11.0"
# 键鼠输入 PDU 编码（人工画布与 AI 工具共用同一个编码器）。
# 依赖极轻：bitvec + ironrdp-pdu + smallvec。
ironrdp-input = "0.9.0"
# 动态分辨率（M5 可选）。
ironrdp-displaycontrol = "0.10.0"
```

M5 可选：`ironrdp-cliprdr = "0.9.0"`（剪贴板）。

### 4.2 为什么不用伞 crate

`ironrdp 0.17.0`（2026-07-10）依赖的是 `connector ^0.10` / `session ^0.11` / `graphics ^0.9` / `input ^0.7`，比当前子 crate（0.12 / 0.13 / 0.11 / 0.9）落后一个大版本。用它等于主动降级，且 0.11→0.13 正好是 `Client` 被 `ActiveStage` 替换的那一轮（见 §6.2）。**直接依赖子 crate。**

### 4.3 TLS 与加密后端

- 本仓统一 `rustls + ring`（`core/Cargo.toml` 的 reqwest 配置即此）。IronRDP 的 TLS 升级路径在 `ironrdp-tokio` + `ironrdp-tls` 一侧，M0 用 `cargo tree -p ironrdp-tokio -e features` 核实后锁定 feature，**禁止落进 `native-tls` / OpenSSL**。
- `russh` 的 crypto backend 默认若非 `ring`，显式关默认特性并开 `ring`；M0 验证一次，结果写回本文件。

### 4.4 不新增的依赖

- 不引 `argon2`：单用户、无主口令，不需要口令派生。
- 不引 `chacha20poly1305`：仓库已有 `aes-gcm 0.10`，不要出现两套 AEAD。
- 不引 `vt100` / `alacritty_terminal`：终端在前端用 xterm.js。

---

## 5. 模块骨架

```
core/src/remote/
├── mod.rs              # 对外门面：RemoteManager、RemoteError、公开类型
├── registry.rs         # 会话注册表：session_id → 状态快照（UI 与 AI 共用）
├── profiles.rs         # 远程配置 CRUD（ssh/rdp 统一模型）
├── vault.rs            # 凭据加密：DbMasterKey 派生列密钥 + AES-256-GCM
├── audit.rs            # remote_audit 写入（连接、命令、上传下载、断开）
├── frames.rs           # RemoteFrameSink：session_id → 最新 JPEG 帧
├── ssh/
│   ├── mod.rs
│   ├── session.rs      # russh 连接、认证、PTY、exec、resize、keepalive
│   ├── known_hosts.rs  # 主机密钥校验（首次信任 / 指纹不匹配拒绝）
│   └── sftp.rs         # russh-sftp 通道：ls / get / put / rm / rename
└── rdp/
    ├── mod.rs
    ├── connect.rs      # connector → upgrade → ActiveStage
    ├── pump.rs         # PDU 循环：process → GraphicsUpdate → composite → 编码
    └── input.rs        # 键鼠 PDU 编码（人工与 AI 共用，见 6.8）
```

职责与层：

| 文件 | 层 | 说明 |
|---|---|---|
| `remote/mod.rs` | L3 | 持有注册表与各会话句柄；`Core` 增加一个字段 `remote: RemoteManager` |
| `remote/registry.rs` | L3 | 纯内存 `DashMap`/`RwLock<HashMap>`；不做 IO |
| `remote/vault.rs` | L3 | 调 `DbMasterKey::encrypt/decrypt`，不自己实现密码学 |
| `remote/frames.rs` | L3 | 只存 `Arc<Vec<u8>>` + 元数据；编码在 pump 里做 |
| `remote/ssh/*` | L3 | 唯一允许 dial 的位置，与 `core/src/sockets/relay.rs` 同级 |
| `remote/rdp/*` | L3 | 同上 |

**不做的事**：不新建 crate；不改 `edge`；不动 `agent/*`；不碰 2601 相关文件。

---

## 6. 关键技术设计

### 6.1 会话注册表与 ID

- `session_id: u64`，进程内单调递增，重启即失效（会话本来就活不过重启）。
- 两种 `kind`：`ssh` / `rdp`；共用一张表，UI 一个列表能看全。
- 每个会话带 `profile_id`、`state`（`connecting/ready/closed/failed`）、`created_at`、`last_error`。
- **AI 只拿 `session_id`**，任何工具参数里都不出现主机、用户名、密码、私钥。

### 6.2 RDP 数据流（IronRDP 0.13 的 `ActiveStage`）

核实过的 API（docs.rs `ironrdp-session 0.13.0`）：

- `ActiveStage` 方法：`process`、`composite_rgba32`、`take_damage_regions`、`request_full_redraw`、`graceful_shutdown`、`set_fastpath_processor`。
- `ActiveStageOutput` 变体：`GraphicsUpdate`、`ResponseFrame`、`PointerBitmap`、`PointerPosition`、`Terminate`、`DeactivateAll` 等。

管线：

```
TcpStream → ironrdp-tokio::Framed → ActiveStage::process(pdu)
    ├─ ResponseFrame      → 写回 socket
    ├─ GraphicsUpdate     → ActiveStage::composite_rgba32(&mut rgba)
    │                        → 缩放（默认 0.45）→ JPEG（默认质量 75）
    │                        → RemoteFrameSink::publish(session_id, jpeg)
    ├─ PointerBitmap      → 缓存指针位图（前端叠加）
    └─ Terminate          → 置 state=closed，写审计
```

编码参数直接沿用读屏工具已验证的常量（`core/src/ai/tools/screen/encode.rs:15-27`：`DEFAULT_SCALE=0.45`、`DEFAULT_JPEG_QUALITY=75`、`MAX_OUTPUT_EDGE=4096`）。M4 第一步把该文件里与 AI 无关的「缩放尺寸计算 + JPEG 编码」提到 `core/src/image_encode.rs`（`pub(crate)`），读屏和 RDP 共用，**禁止复制两份常量**。

帧率：默认 15 fps 上限（RDP 端按 `GraphicsUpdate` 到达节奏，不做主动补帧）；无人拉取时不做编码（与 `screen_frame` 的拉取模型一致，见 `master/src-tauri/src/commands/screen.rs:1-12`）。

### 6.3 RDP 分辨率与 NLA

- 初始分辨率协商走 connector 的 `DesktopSize`；M5 再接 `ironrdp-displaycontrol` 做动态 resize。
- NLA/CredSSP：IronRDP 的 connector 支持 NLA，但需要对应 feature 与 `sspi` 依赖链。**M0 必须先用一台开了 NLA 的 Windows 主机做连通性探针**；若依赖链引入 OpenSSL 或体积失控，退路是只支持「TLS + RDP Security」的服务器，并在文档里写清楚限制。这一点不允许含糊过去。

### 6.4 SSH 会话状态机

```
Idle → Connecting（TCP + 版本交换）
     → VerifyingHostKey（known_hosts 命中 / 首次信任）
     → Authenticating（password | private key | agent 转发，V2 不做 agent 转发）
     → Ready
        ├─ exec(cmd)       一次性通道，拿 stdout/stderr/exit code
        ├─ shell()         PTY 通道：持续读写，供终端页
        └─ sftp()          独立 subsystem 通道
     → Closed（客户端主动 / 服务端断开 / 心跳超时）
```

- 心跳：30 秒一次 keepalive；连续 2 次失败置 `failed` 并写审计。
- 主机密钥：默认严格校验；首次连接返回 `HostKeyUnknown { fingerprint }`，由人工确认后写入 known_hosts（落 SQLite，文件路径不使用 `~/.ssh`，避免污染用户环境）。
- 私钥：只从 profile 引用读取，解密后在内存里 `Zeroizing`；不落日志、不进事件、不返回前端。

### 6.5 SSH 终端输出通道

- core 侧每个 shell 会话维护一个环形缓冲（默认 1 MiB，常量 `SSH_OUTPUT_BUFFER_BYTES`），带递增游标。
- 前端每 30 ms 调一次 `remote_ssh_read(session_id, cursor)`，返回 `{ cursor, bytes }`（增量）。
- 同时 `app.emit("remote://ssh-output", { session_id, cursor })` 做节流通知（每 100 ms 最多一次），前端收到后再拉取；**不做逐字节事件**，否则 IPC 会被打爆。
- 输入：`remote_ssh_write(session_id, data)`，data 为 base64 或字节数组，前端把 xterm 的 `onData` 直接转发。

### 6.6 Tauri IPC 帧体积

4K RGBA 一帧约 33 MB，直接回传必卡。约束：

- core 侧只出 **JPEG**（默认 0.45 缩放 + 质量 75），1080p 典型 150–400 KB。
- 前端用 `Blob` + `createImageBitmap` 绘制到 `<canvas>`，不做 base64 字符串往返。
- 单命令返回上限 `MAX_REMOTE_FRAME_BYTES = 4 MiB`（常量），超限直接报错而不是截断。

### 6.7 凭据存储

新建表 `remote_credentials`，密文列存放「密码或私钥 PEM」的 AES-256-GCM 密文，密钥由现有 `DbMasterKey` 派生（HKDF-SHA256，info = `remote-credentials-v1`）。参考实现：`core/src/database/crypto.rs:79-176`、迁移 `20260407100000_agent_key_encryption.sql`。

**不引 argon2** 的理由：单用户、无登录口令；引入主口令等于给产品加一道启动门槛，与「单机单用户」模型冲突。

### 6.8 键鼠输入通道（人工 + AI 共用）

```r
前端 canvas / xterm
    |- 人工：mousemove / mousedown / keydown -> remote_rdp_input（无令牌，本地路径）
    |- AI  ：模型给出 events[] -> confirm 令牌 -> remote_rdp_input（带令牌）
              |
              v
      remote/rdp/input.rs    唯一编码器
              |
              v
      ironrdp_input::Database -> InputEvent
              |
              v
      ActiveStage fastpath -> ResponseFrame -> TCP
```

规则（写死在代码里，不靠提示词）：

1. **事件是原始事件，不是语义动作**。只接受 `key_down / key_up / mouse_move / mouse_button / wheel` 五种，单批 <= 64 个；不提供「点开始菜单」「打开浏览器」这类封装。
2. **AI 路径恒判 `RISK_CRITICAL`**：复用 `core/src/ai/confirm.rs` 的令牌机制（60 秒 TTL），摘要写「目标 profile + 事件数量 + 前 5 个事件摘要」。
3. **人工接管锁**：前端画布 / 终端收到第一个真实输入事件即置 `human_owned = 1`，此后 AI 的 `remote_rdp_input` 直接返回 `HumanTakeover`，直到用户点「交还 AI」。反向：AI 正在输入时前端显示「AI 操作中（可抢占）」状态条。
4. **坐标统一用远端桌面像素**，由 core 按当前分辨率换算；前端缩放只影响显示，不影响输入坐标。
5. **审计**：每次执行写 `remote_audit`，`action = 'rdp_input'`，`detail` 存事件摘要（类型 + 坐标 + 键名），**不存屏幕内容**。
6. **SSH 侧共用同一把锁**：`remote_ssh_write` 与 `remote_rdp_input` 都受 `human_owned` 约束，写同一张审计表。
7. **释放语义**：`remote_close` 前补发 `key_up`（记录未释放的修饰键），避免远端残留按下的 `Ctrl` / `Shift`。
8. **不做键位重映射层**：直接按扫描码（scan code）走，中文输入依赖远端输入法，不在本地做 IME 代理。

---

## 7. 数据库迁移

`core/migrations/20261123100000_remote.sql`：

```sql
-- 远程连接配置（SSH / RDP 统一模型）。
CREATE TABLE remote_profiles (
    id            TEXT PRIMARY KEY,          -- UUID v4
    kind          TEXT NOT NULL CHECK (kind IN ('ssh', 'rdp')),
    name          TEXT NOT NULL,             -- 展示名
    host          TEXT NOT NULL,
    port          INTEGER NOT NULL,          -- SSH 默认 22，RDP 默认 3389
    username      TEXT,                      -- RDP 可为空（域账号另存）
    domain        TEXT,                      -- RDP 域，可空
    auth_kind     TEXT NOT NULL CHECK (auth_kind IN ('password', 'key', 'none')),
    credential_id TEXT,                      -- 指向 remote_credentials
    rdp_width     INTEGER,                   -- RDP 初始宽，像素
    rdp_height    INTEGER,                   -- RDP 初始高，像素
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    last_used_at  TEXT
);

-- 加密凭据。明文永不出库。
CREATE TABLE remote_credentials (
    id           TEXT PRIMARY KEY,           -- UUID v4
    kind         TEXT NOT NULL CHECK (kind IN ('password', 'private_key')),
    ciphertext   TEXT NOT NULL,              -- base64(AES-256-GCM)
    created_at   TEXT NOT NULL
);

-- 远程操作审计。旧 audit_log 已被 20261113100000 删除，这里是独立新表。
CREATE TABLE remote_audit (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER,                      -- 进程内会话号，重启后仅作关联线索
    profile_id TEXT,
    action     TEXT NOT NULL,                -- connect / exec / upload / download / disconnect / host_key_accept
    detail     TEXT,                         -- 命令摘要、路径、失败原因；禁止写密钥
    ok         INTEGER NOT NULL,             -- 1 成功 / 0 失败
    actor      TEXT NOT NULL,                -- 'human' | 'ai'
    at         TEXT NOT NULL
);

CREATE INDEX idx_remote_audit_at ON remote_audit(at);
CREATE INDEX idx_remote_audit_profile ON remote_audit(profile_id);
```

会话本身不落库：进程重启即失效，落库只会产生脏状态。

---

## 8. AI 工具面

### 8.1 工具清单

| 工具名 | 参数 | 风险 | 确认策略 |
|---|---|---|---|
| `remote_list` | 无 | 只读 | 自动 |
| `remote_status` | `session_id` | 只读 | 自动 |
| `remote_rdp_view` | `session_id`、`scale?`、`quality?`、`region?` | 只读 | 自动，计入读图配额 |
| `remote_ssh_exec` | `session_id`、`command`、`timeout?` | 写 | 过 `DANGEROUS_PATTERNS`；命中则人工确认 |
| `remote_ssh_upload` | `session_id`、`local_path`、`remote_path` | 写 | 路径白名单 + 人工确认 |
| `remote_ssh_download` | `session_id`、`remote_path`、`local_path` | 写 | 路径白名单 + 人工确认 |
| `remote_rdp_input` | `session_id`、`events[]`（<= 64 个）、`token` | **危险** | 恒 `RISK_CRITICAL`：确认令牌 + 人工接管锁 + 落审计 |

**为什么键鼠仍要单列成一个工具**：RDP 键鼠的危害面比 `ssh_exec` 更大（图形界面上一次误点就可能改域策略或下单），所以不能塞进 `remote_ssh_exec` 或含糊的「通用输入」里；必须独立成一个显式工具，带独立风险级、独立确认、独立审计行。能力给足，痕迹留全。

### 8.2 需要改的三个点

1. `core/src/ai/tools/mod.rs`
   - 常量区（`TOOL_SCREEN_READ` 附近，line 55）：新增 `TOOL_REMOTE_LIST` 等 7 个常量。
   - `definitions()`（line 97）：追加 7 个 schema（含 `remote_rdp_input`）。
   - `call()`（line 635）：在 `TOOL_SCREEN_READ` 分支（line 642/657）旁加 `remote::*` 分支。
   - 配额：新增 `MAX_REMOTE_VIEW_PER_RUN: usize = 20`，参照 `MAX_SCREEN_READ_PER_RUN`（line 82）的实现方式。
2. `core/src/ai/confirm.rs`
   - `assess()`（line 123）：新增 `TOOL_REMOTE_SSH_EXEC` 分支——复用现有 `DANGEROUS_PATTERNS` 判定，命中即 `RISK_CRITICAL`，摘要里写明「目标 session + 命令前 200 字符」。
   - 上传/下载：`TOOL_REMOTE_SSH_UPLOAD/DOWNLOAD` 恒为 `RISK_CRITICAL`（写到远端等于改生产环境）。
   - 键鼠：`TOOL_REMOTE_RDP_INPUT` 恒为 `RISK_CRITICAL`，摘要写明事件数量与目标 profile；`human_owned` 锁命中时直接拒绝，不进确认流程。
3. `core/src/ai/agent_loop.rs`
   - `is_deep_read_only_tool()`（line 566）白名单追加 `remote_list` / `remote_status` / `remote_rdp_view`。
   - `remote_rdp_input` 不进白名单：每次都要确认，禁止在深读循环里静默执行。

### 8.3 工具返回形态

- `remote_rdp_view` 返回与 `screen_read` 同构的结果（JPEG + 尺寸 + 缩放比），复用 `core/src/ai/tools/screen/encode.rs` 的输出结构，避免模型侧出现两套图像格式。
- `remote_ssh_exec` 返回 `{ exit_code, stdout, stderr, truncated }`；stdout 上限沿用 `MAX_COMMAND_CHARS` 同量级（8192 字符），超出标记截断。
- 所有返回都不含主机名以外的连接细节；密码、私钥、cookie 一律过滤。

---

## 9. 前端设计（`master/src/pages/remote/`）

### 9.1 页面结构

```
master/src/pages/remote/
├── index.tsx           # 远程页：左侧会话/配置列表，右侧工作区
├── SessionList.tsx     # 进行中会话（按 kind 分组）
├── ProfileForm.tsx     # 新建/编辑 SSH、RDP 配置
├── SshTerminal.tsx     # xterm.js 终端
├── RdpCanvas.tsx       # <canvas> 绘制 JPEG 帧
└── useRemoteFrames.ts  # 拉帧节拍器（requestAnimationFrame + 上限 15 fps）
```

### 9.2 终端选型：xterm.js

| 方案 | 工作量 | 风险 | 结论 |
|---|---|---|---|
| 自研最小 VT100 | 高（颜色、光标、滚动区、宽字符、粘贴模式） | 中文宽字符与 `vim`/`htop` 兼容性坑多 | 不选 |
| `@xterm/xterm` 5.x | 低 | 体积约 300 KB | **选它** |
| `alacritty_terminal`（wasm） | 极高 | 需要 wasm 工具链，仓库目前没有 | 不选 |

约束：
- 只用 `@xterm/xterm` + `@xterm/addon-fit`；**禁用 `@xterm/addon-attach`**（它内部走 WebSocket，违反仓库铁律）。
- 主题色用 `master/src/index.css` 的 token，不新开一套色板。
- 输入：`term.onData(d => invoke("remote_ssh_write", { sessionId, data: btoa(d) }))`。

### 9.3 Tauri command 清单

| 命令 | 作用 | 备注 |
|---|---|---|
| `remote_profiles_list` | 列配置 | 不含凭据 |
| `remote_profile_save` / `remote_profile_delete` | 配置 CRUD | 保存时凭据单独走 vault |
| `remote_open` | 建会话（ssh/rdp） | 返回 `session_id` |
| `remote_close` | 主动断开 | 幂等 |
| `remote_status` | 取状态快照 | UI 轮询 1 s |
| `remote_frame` | 取最新 JPEG | 返回 `Response`，空数组表示无帧（沿用 `screen_frame` 约定） |
| `remote_ssh_write` | 写终端输入 | base64 |
| `remote_ssh_resize` | 改 PTY 尺寸 | rows/cols |
| `remote_ssh_read` | 拉增量输出 | `(session_id, cursor)` |
| `remote_rdp_input` | 键鼠事件（人工与 AI 共用） | 人工路径无令牌；AI 路径必须带确认令牌；两者共用同一把 `human_owned` 锁 |

事件：`app.emit("remote://state", ...)`（状态跃迁）、`app.emit("remote://ssh-output", ...)`（节流通知）。

注册位置：`master/src-tauri/src/lib.rs` 的 `tauri::generate_handler!`（line 300 起），新增 `commands::remote::*`；新增 `master/src-tauri/src/commands/remote.rs`。

---

## 10. 里程碑（每阶段 ≤ 约 300 行新增代码）

| 阶段 | 内容 | 交付物 | 验收 | 回滚 |
|---|---|---|---|---|
| **M0** 骨架与依赖（约 150 行） | 依赖入 `core/Cargo.toml`；`core/src/remote/` 空模块；迁移脚本；`Core` 挂 `remote` 字段；`lib.rs` 注册模块 | 编译通过、迁移可跑 | `cargo check`；`cargo test -p smartlink-core --lib -- --test-threads=1`；启动后 `remote_profiles` 表存在 | 删模块 + 回滚迁移（新增 down 脚本） |
| **M1** 配置与凭据（约 250 行） | `profiles.rs`、`vault.rs`；Tauri 三命令；前端 `ProfileForm` | 能存/读 SSH、RDP 配置，密码加密落库 | 单测：加解密往返；重启后配置仍在；日志无明文 | 删表 + 删模块 |
| **M2** SSH exec + AI（约 300 行） | `ssh/session.rs` 的 dial/auth/exec；`known_hosts.rs`；审计；AI 三工具（list/status/ssh_exec）+ `assess` 分支 | AI 能对已存配置跑 `uname -a` 并拿到输出 | 对真实 Linux 主机连通；危险命令触发确认；审计表有记录 | 关闭 AI 工具常量 |
| **M3** SSH shell + 终端 + SFTP（约 300 行） | PTY 通道、环形缓冲、增量拉取；`SshTerminal.tsx`；`sftp.rs` + 上传下载命令 | 终端可交互；`ls`/`vim`/`htop` 正常；SFTP 能传文件 | 手工测试 30 分钟无断流；resize 生效；中文不乱码 | 隐藏远程页入口 |
| **M4** RDP 取帧 + AI 看图（约 300 行） | `rdp/connect.rs`、`pump.rs`、`frames.rs`；`image_encode.rs` 抽取；`RdpCanvas.tsx`；`remote_rdp_view` | 能看到 Windows 桌面；AI 能读一帧并描述 | 1080p 下 15 fps、单帧 < 500 KB；断线有明确状态 | 下线 RDP kind，保留 SSH |
| **M5** 输入与加固（约 300 行） | 键鼠 PDU（人工 + AI 共用编码器）、人工接管锁、displaycontrol resize、重连、配额、审计汇总、可选剪贴板 | 人工可操作 RDP；AI 经确认可操作 RDP | 键鼠延迟可接受；接管锁生效；AI 输入全部落审计 | 关闭输入路径 |

依赖顺序：M1 必须先于 M2/M3（凭据）；M4 与 M2/M3 可并行（不同文件）。

---

## 11. 风险清单

| 风险 | 影响 | 处置 |
|---|---|---|
| `russh-keys` 只有 beta | 若强行用它，构建随 beta 漂移 | 用 `ssh-key 0.6` 解析私钥，`russh` 只吃已解析的 key |
| `russh 0.49 → 0.65` API 变化 | ashell 代码不能逐行粘 | 按函数语义重写；每个函数先写单测再移植 |
| IronRDP API 迭代快（0.13 已用 `ActiveStage` 取代 `Client`） | 照旧教程写会编译不过 | 以 docs.rs 0.13 为准；M0 写一个最小连通探针锁定 API |
| NLA/CredSSP 依赖链 | 可能引入 OpenSSL 或体积膨胀 | M0 探针先验；不行就明确只支持 TLS + RDP Security |
| Tauri IPC 帧体积 | 页面卡死 | JPEG + 缩放 + 4 MiB 硬上限 + 拉取模型 |
| `FrameSink` 键空间冲突 | agent 页显示错帧 | 新建独立 `RemoteFrameSink`，不复用 `agent_id: u32` |
| GPL 移植代码扩散 | 未来单独分发 core 受限 | 移植文件头标注来源；集中放在 `core/src/remote/ssh/`，便于剥离 |
| 凭据泄漏到日志/事件 | 安全事故 | 类型层面禁止：`Secret` 包装类型不实现 `Serialize`/`Display`，只能显式 `expose()` |
| RDP 与 2601 混流 | 破坏现有屏幕链路 | 代码评审红线：`remote/` 不得引用 `screen_udp` |

---

## 12. 工作量估算

按「一个会话搬完一个逻辑模块」的节奏，单人：

| 阶段 | 估时 |
|---|---|
| M0 | 0.5–1 天 |
| M1 | 2 天 |
| M2 | 4–5 天 |
| M3 | 5–6 天 |
| M4 | 6–8 天 |
| M5 | 5–6 天 |
| 联调与文档 | 3 天 |
| **合计** | **约 4–5 周**（此前口头估的 2–3 个月是含 VNC、音频、录屏、多协议的宽口径；本方案不含这些） |

---

## 13. 明确不做

- VNC 协议（用户问过；本轮不做，RDP + SSH 已覆盖主场景）。
- RDP 服务端 / 被控端（IronRDP 的 `server` crate 不引入）。
- 音频重定向（`ironrdp-rdpsnd` 不引）。
- 会话录制、屏幕转码、Web 端访问。
- AI 自动登录、AI 自动提权（键鼠注入本身已开放，但登录与提权不封装成高层动作）。
- 把远程流量塞进 2601 UDP 或 BOF 通道（见 `docs/refactor/SCREEN-BOF-NOTRDP.md` 的边界说明）。

---

## 14. 开工前待办（M0 一并做掉）

1. `cargo tree` 核实 `russh 0.65.4` 的 crypto feature 与 `ironrdp-tokio 0.12` 的 TLS feature。
2. 写 30 行探针：连一台真实 Linux（SSH）与一台 Windows（RDP，先关 NLA，再开 NLA），确认 API 形态。
3. 把本文件的 M0 子项追加到 `docs/refactor/PLAN-V2-COMPLETE.md` 的开工点。
4. 确认 xterm.js 版本（`@xterm/xterm` 最新 5.x）与打包体积，记录进 `master/package.json`。
5. `ironrdp-input 0.9.0` 探针：确认 `Database` 的扫描码表覆盖 `A-Z / 0-9 / F1-F12 / 方向键 / 修饰键`，以及 fastpath 提交路径。