# SmartLink v0.2 方案：架构重心转向 Havoc 技术体系

> 本文档**只讨论方案，不改代码**。实施顺序与验收标准见 §12。
> 记录日期：2026-10-19（v0.2 定稿）
> 前版备份：`ROADMAP-v0.2.md.bak-20261019`

---

## 0. 一句话定位

v0.2 的 SmartLink **不再是"远程运维管理工具"，而是一个轻量 C2 框架**：

- **没有 teamserver**。`master.exe` 二合一：既是操作界面（balloonui DUI），又是 Listener。
- 被控端（Demon）主动外连，**只有两条通道**：控制面 HTTP/HTTPS，媒体面 UDP（RawUdpChannel）。
- 内存执行不落盘（BOF/COFF），AES-256-GCM 加密，PSK 单因子认证。
- 去掉信令服务器、P2P 打洞、绝大部分安全认证、插件 DLL 落盘。
- 保留中转站 `smartsr`（agent 在内网/对称 NAT 后时使用）。

---

## 1. 删除清单（做减法）

### 1.1 整目录删除

| 目标 | 实测规模 | 删除理由 |
|---|---|---|
| `servers/smartss/` | `main.cpp` 38KB + `auth_binder.*` 30KB | 信令注册 + IP 封禁，C2 模型不需要 |
| `servers/probes/` | 13 文件 154KB | 一次性排查工具，非产品组件 |
| `loader/` | 整个目录 | 由 Havoc 体系 loader 取代 |

### 1.2 打洞 / NAT 探测（P2P 整套作废）

| 目标 | 实测规模 | 删除理由 |
|---|---|---|
| `common/net/udp/stun_client.*` | 26KB | STUN 探测作废 |
| `common/net/udp/nat_probe.*` | 9.7KB | NAT 类型探测作废 |
| `common/net/udp/stun_servers.h` | 2.2KB | 同上 |
| `common/net/tcp_stun_client.*` | 17KB | TCP NAT 探测作废 |
| `common/net/tcp_probe.*` | 4.5KB | TCP 连通性探测作废 |
| `common/net/winsock_raw_util.h` | 3.9KB | 仅供探测使用 |
| `common/net/local_address.*` | 11.3KB | 本机地址枚举，仅供打洞选路 |
| `agent/src/net/blocking_stun_client.*` | 13.9KB | agent 侧 STUN 作废 |
| `agent/src/master_endpoint_resolver.*` | 12KB | 解析 master 多端点用于打洞，改为配置内嵌单地址 |

### 1.3 KCP 整套（用户 2026-10-19 决定砍掉）

砍掉原因：KCP 的流控/乱序重组/分片在"一问一答 + FEC 媒体通道"模型下都用不上；
可靠性下沉到应用层（控制面靠 HTTP 重试，媒体面靠 NACK 选择性重传），
保留 KCP 只会多一份要维护的状态机。

| 目标 | 实测规模 | 删除理由 |
|---|---|---|
| `common/net/udp/kcp_stream.*` | 22KB | 可靠 UDP 流，由 RawUdpChannel 可靠模式取代 |
| `common/net/udp/kcp_multiplexer.*` | 13KB | 改为 `UdpChannelMux`（见 §5.3） |
| `agent/src/net/blocking_kcp_stream.*` | 18KB | 同上 |
| `agent/src/net/blocking_kcp_multiplexer.*` | 12KB | 同上 |
| `third-party/kcp/ikcp.c` + `ikcp.h` | — | 不再使用 |
| `common/CMakeLists.txt` 中 ikcp.c 编译项 | — | 不再使用 |
| `tests/test_blocking_kcp.cpp` | 11.6KB | 测 KCP 包装层 |
| `tests/test_blocking_stability.cpp` | 11.7KB | 测 KCP 打洞链路稳定性 |
| `tests/test_blocking_failover.cpp` | 11.8KB | 测 KCP/TCP 故障切换 |
| `tests/test_nat_predict_e2e.cpp` | 6.2KB | NAT 预测端到端 |

**必须迁移的两样东西（不能跟着 KCP 一起删）**：

| 项 | 原位置 | 新位置 |
|---|---|---|
| `DisableUdpConnReset` | `common/net/udp/kcp_stream.cpp:22-29` | 迁到 `common/net/udp/udp_socket_util.h`，raw 通道同样需要它（关掉 UDP connected 态下 ICMP 导致的 `WSAECONNRESET` 误判断开） |
| 10 秒定时保活 | `common/net/udp/kcp_stream.cpp:374-380` 的 `ikcp_update` 循环顺带承担 | 新增 `UdpKeepaliveLoop`（见 §5.4），由 raw 通道显式发包维持 NAT 映射 |

### 1.4 身份认证 / 信任链（精简到只剩 PSK）

| 目标 | 实测规模 | 删除理由 |
|---|---|---|
| `agent/src/device_identity.*` | 10KB | 设备身份公钥绑定作废 |
| `agent/src/machine_uuid.*` | 7KB | 机器 UUID 作废，改用配置内嵌 AgentID |
| `common/crypto/identity_crypto.cpp` + `identity_crypto_linux.cpp` | 21KB | ECDH/ECDSA 握手作废 |
| `common/crypto/plugin_whitelist.*` + `generated/` | 5.3KB | Ed25519 插件签名作废 |
| `master/src/master_identity.*` | 6.3KB | master 公钥作废 |
| `master/src/master_trust_store.*` | 17.6KB | 信任存储作废 |
| `master/src/cipher_policy.*` | 3.6KB | 加密策略协商作废 |
| `master/src/dpapi_util.*` | 3.5KB | DPAPI 凭据保护作废 |
| `tools/plugin_signer.cpp` + 白名单生成链路 | — | 签名体系作废 |

### 1.5 v0.1 "master 主动连 agent" 的会话体系

| 目标 | 实测规模 | 删除理由 |
|---|---|---|
| `master/src/master_session_manager.*` | **161KB** | v0.1 P2P 会话状态机，最大单块，C2 模型下整体作废 |
| `master/src/agent_plugin_pusher.*` | 21.7KB | 插件推送（落盘链路）作废 |
| `master/src/cloudflare_client.*` | 14.3KB | **删除**——它是往 smartss 上报用的，smartss 一删即失去依附（用户 2026-10-19 确认"按建议来"） |
| `master/src/reachability_publisher.*` + `reachability_config_loader.*` + `reachability_shared.h` | 13.6KB | **删除**——同上，发布目标是 smartss |
| `master/src/feature_registry.*` + `feature_module.*` | 9.5KB | v0.1 插件注册框架作废 |
| `common/proto/file_manager_proto.h` | 25KB | 随插件体系一并退场 |

### 1.6 v0.2 P0 阶段"只摘除编译、不物理删除"的资产

这些与"文件不落地"目标冲突，但 v0.2 P0 先用内置命令覆盖其功能，P1 改写为 BOF 后才物理删除。
**代码留在仓库里，只是不进 CMake 编译列表**。

| 目标 | 实测规模 | 何时物理删除 |
|---|---|---|
| `agent/src/plugin_host.*` | 35.8KB | v0.3 |
| `agent/src/plugin_cache.*` | 14.3KB | v0.3 |
| `agent/src/plugin_proxy.*` | 25.2KB | v0.3 |
| `agent/src/plugin_ipc/` | 22.2KB | v0.3 |
| `agent/src/plugin_worker/` | 23.1KB | v0.3 |
| `plugins/` 5 个 DLL | 76 文件 857KB | v0.3 |
| `agent/src/net/blocking_tcp_stream.*` | 12.3KB | v0.3（smartsr 中转内部仍需 TCP，见 §5.6） |
| `agent/src/net/blocking_udp_socket.*` | 12.4KB | v0.3 |
| `agent/src/net/blocking_control_channel.*` | 29.1KB | v0.3（其 15s Ping 心跳逻辑迁移到新 ControlChannel） |
| `agent/src/net/blocking_raw_udp_channel.*` | 24.9KB | v0.2 P1（改造为 agent 侧新媒体通道时重写） |

### 1.7 删除后可复用资产总览

| 资产 | 实测规模 | v0.2 用途 |
|---|---|---|
| `common/proto/`（除 file_manager_proto） | ~110KB | TLV 框架改造为 C2 帧 |
| `common/util/log.*` | 17.9KB | 日志，v0.1 刚修好 FIFO，直接继承 |
| `common/util/buffer.h` | 2.8KB | 字节缓冲 |
| `common/crypto/crypto.*` | 21.3KB | master 侧 AES-256-GCM（CNG 实现，391 行） |
| `common/net/http_client.*` | 9.8KB | HTTP 客户端，改造为 agent 控制面 transport |
| `common/net/udp/raw_udp_channel.*` | 38KB | **媒体通道主体**，加可靠模式 |
| `common/fec/reed_solomon.*` | 16KB | FEC 编解码，原样保留 |
| `common/compress/compress_codec.*` | 6.5KB | 传输前压缩，原样保留 |
| `common/control/` 全链路 | 90KB | Multiplexer + StreamTxScheduler，媒体 lane 调度原样保留 |
| `master/src/` 全部 UI | 114 文件 1.83MB | balloonui DUI 骨架 + 各页面，只换数据源 |
| `plugins/screen-desktop/`、`video-monitor/shared/media/` | ~200KB | FFmpeg/MF/Opus/WASAPI 编解码，BOF 素材 |
| `servers/smartsr/src/main.cpp` | 33KB | 中转站 80% 复用 |

---

## 2. 目标架构（对齐 Havoc，无 teamserver）

```
                    ┌───────────────────────────────────────────────┐
                    │  master.exe  (balloonui DUI，单文件 ~242KB)     │
                    │                                               │
                    │  ┌─────────────────────────────────────────┐  │
                    │  │ UI 层（四视图）                          │  │
                    │  │  会话表 / 交互终端 / 文件浏览 / 屏幕监控  │  │
                    │  └─────────────────────────────────────────┘  │
                    │  ┌─────────────────────────────────────────┐  │
                    │  │ Listener HTTP  :80    控制面（一问一答）  │  │
                    │  │ Listener HTTPS :443   控制面（TLS 开关）   │  │
                    │  │ Listener UDP   :xxxx  媒体面（RawUdpChannel）│
                    │  │ AgentTable / TaskQueue / Dispatch        │  │
                    │  │ AesGcmCipher / OperatorAuth              │  │
                    │  └─────────────────────────────────────────┘  │
                    └───────────┬───────────────────────┬───────────┘
                                │ agent 主动外连         │ 仅当中转时
              ┌─────────────────┴──────────┐   ┌────────▼─────────┐
              │                            │   │  smartsr.exe     │
        ┌─────▼──────┐              ┌──────▼───┐│  (中转站，改造)  │
        │  Demon A   │              │  Demon B ││  KCP 帧已不存在， │
        │  HTTP/HTTPS│              │  经 smartsr││  改为透传 raw   │
        │  + UDP     │              │          ││  UDP 帧         │
        └────────────┘              └──────────┘└──────────────────┘
```

### 2.1 与 v0.1 的架构差异

| 维度 | v0.1（SmartLink） | v0.2（Havoc 化） |
|---|---|---|
| 连接方向 | master 主动连 agent（打洞/中转） | **Demon 主动外连 master** |
| 服务器 | smartss + smartsr 两台 | **master 二合一**，smartsr 仅中转 |
| 传输 | TCP/UDP + KCP + 自研 TLV | **HTTP/HTTPS 控制面 + UDP 媒体面**，仅两类 |
| 执行模型 | 插件 DLL 落盘 + 白名单 | **BOF/COFF + .NET 内存执行** |
| 加密 | ECDH + AES-256-GCM | **AES-256-GCM + HKDF(PSK)** |
| 认证 | UUID + 公钥 + 挑战-响应 + 白名单 | **PSK 单因子** |
| 隐匿 | 无 | **Foliage 睡眠混淆 + 间接系统调用** |
| 操作界面 | balloonui DUI（master.exe） | **balloonui DUI 沿用**，UI 层不动，只换数据源 |
| 中转 | smartsr 独立服务 | **smartsr 保留**，透传媒体帧 |

### 2.2 与 Havoc 的架构差异（对齐与增量）

| 维度 | Havoc | SmartLink v0.2 |
|---|---|---|
| 服务器 | teamserver 独立进程（Go，16,527 行自研） | **master.exe 二合一**，无独立 teamserver |
| 控制 transport | `LISTENER_HTTP`（HTTPS 开关） | 同 |
| 媒体 transport | 无（SMB pivot 不算） | **增量：UDP RawUdpChannel**（音视频 + 文件） |
| 跳板 | `PIVOT_SMB` | 砍 |
| 操作界面 | Qt Client | balloonui DUI 沿用 |
| 命令集 | 23 个顶层命令 ID | **整套照搬** |
| 隐匿 | Foliage / 间接 syscall / Spoof | 照搬 |

Havoc transport 全集（`teamserver/pkg/agent/types.go:105`）：`LISTENER_HTTP=1`、`PIVOT_SMB=2`、`EXTERNAL=3`、`SERVICE=4`。
**Havoc 没有 WebSocket / KCP / TCP / UDP Listener**——所以"对齐 Havoc"最终就是 HTTP/HTTPS；UDP 媒体通道是 SmartLink 的增量，两者职责不重叠。

---

## 3. C2 协议设计（改造 `common/proto`）

### 3.1 帧结构

保留 v0.1 TLV 编解码器（`ProtoHelper`），重定义语义。帧头沿用 magic `0x52 0x59`（`proto.h:18-19`）。

```
┌──────────┬──────────┬──────────┬──────────┬──────────┬──────────┐
│ magic 2B │ version  │ cmdID 4B │ taskID 4B│ length 4B│ payload  │
│  52 59   │   1B     │          │          │          │ RC4 加密 │
└──────────┴──────────┴──────────┴──────────┴──────────┴──────────┘
```

上表为 v0.1 形态。v0.2 实际帧结构（加密后）：

```
┌──────────┬──────────┬──────────┬──────────┬──────────┬──────────┐
│ magic 2B │ version  │ cmdID 4B │ taskID 4B│ length 4B│          │
│  52 59   │   1B     │          │          │          │  AES-256 │
└──────────┴──────────┴──────────┴──────────┴──────────┤  -GCM    │
                                                       │ ciphertext│
                                                       │  + tag   │
                                                       └──────────┘
```

- `cmdID` 明文（master 需要它路由，对齐 Havoc `handlers.go:80` 的循环解析模型）。
- `taskID` 明文（Havoc 的 `RequestID`，用于把响应关联回任务）。
- `length` 为密文长度；GCM tag 16 字节附在密文后。
- IV 12 字节由 `AeadCipher` 内部生成并前缀到密文（复用 `common/crypto/crypto.h` 现有接口，不在帧头单独开字段）。

### 3.2 命令集（整套照搬 Havoc `Command.h`）

| cmdID | 值 | 命令 | v0.2 优先级 | 备注 |
|---|---|---|---|---|
| `CHECKIN` | 100 | 首次上线报到 | P0 | 对齐 `DEMON_COMMAND_CHECKIN` |
| `GET_JOB` | 1 | 取任务 | P0 | |
| `NO_JOB` | 10 | 无任务 | P0 | |
| `SLEEP` | 11 | 改休眠/抖动 | P0 | |
| `PROC` | 0x1010 | 进程操作 | P0 | 含 `PROC_CREATE/KILL/MODULES/GREP/MEMORY` 子命令 |
| `PROC_LIST` | 12 | 进程列表 | P0 | |
| `FS` | 15 | 文件系统 | P0 | 含 10 个子命令（`FS_DIR/CD/CAT/MKDIR/...`） |
| `INLINE_EXECUTE` | 20 | 内存执行 BOF | P1 | |
| `JOB` | 21 | 任务管理 | P1 | |
| `INJECT_DLL` | 22 | DLL 注入 | P1 | |
| `INJECT_SHELLCODE` | 24 | shellcode 注入 | P1 | |
| `SPAWN_DLL` | 26 | 派生进程注入 | P1 | |
| `TOKEN` | 40 | 令牌操纵 | P2 | |
| `ASSEMBLY_INLINE_EXECUTE` | 0x2001 | .NET 内存执行 | P2 | |
| `ASSEMBLY_VERSIONS` | 0x2003 | .NET 版本 | P2 | |
| `NET` | 2100 | 域枚举 | P2 | |
| `CONFIG` | 2500 | 改配置 | P0 | |
| `SCREENSHOT` | 2510 | 截屏 | P1 | 复用 screen-desktop 编解码 |
| `PIVOT` | 2520 | 跳板 | **砍** | 不做 SMB pivot |
| `TRANSFER` | 2530 | 传输管理 | P0 | 文件走媒体通道 |
| `SOCKET` | 2540 | socks/rportfwd | P2 | |
| `KERBEROS` | 2550 | 票据操纵 | P2 | |
| `MEM_FILE` | 2560 | 内存文件 | P0 | BOF/参数的暂存载体 |
| `EXIT` | 92 | 退出 | P0 | |

回调方向（agent → master）：
`DEMON_INFO=89` / `DEMON_OUTPUT=90` / `DEMON_ERROR=91` / `BEACON_OUTPUT=94` / `DEMON_INITIALIZE=99`。

### 3.3 控制面交互模型（对齐 Havoc `handlers.go:56-140`）

```
agent ──[cmdID=CHECKIN, taskID=N, 加密载荷]──▶ master
        master: 查 AgentTable → 没有则新建 Agent 记录 → 回 AES(AgentID 确认)
agent ──[cmdID=GET_JOB, taskID=N+1]────────▶ master
        master: 队列空 → 回 NO_JOB；非空 → 回 BuildPayloadMessage(JobQueue)
agent ──[cmdID=PROC_LIST 结果, taskID=原任务ID]──▶ master
        master: TaskDispatch → 更新任务状态 → 推事件给 UI
```

要点：
- **一个 POST body 可含多个 (cmdID, taskID) 对**（Havoc 的 `while CanIRead` 循环，`handlers.go:75`）。
- **重连识别**：cmdID = `DEMON_INITIALIZE`(99) 时不解析后续，直接回 AES(AgentID)（`handlers.go:82-90`）。
- **幂等**：master 记 `lastTaskID`，`taskID <= lastTaskID` 的重复请求直接丢弃并重发上次响应。

---

## 4. 加密设计（AES-256-GCM）

**决策：用 AES，不用 RC4。** 依据：Havoc 自身 TS_Agents 表直接存 AESKey/AESIv；
`payloads/Demon/src/crypt/AesCrypt.c` 仅 8KB 且可移植；RC4 无完整性校验，
两条消息异或即可泄露明文，必须额外做 counter 派生，代码反而更多。

### 4.1 密钥来源

- **PSK（预共享密钥）**：32 字节，生成 Demon 时内嵌进配置；**不做 ECDH 握手**。
- 会话密钥：`session_key = HKDF-SHA256(PSK, salt = AgentID, info = "smartlink-v0.2")`。
- 每条消息 12 字节随机 IV，GCM tag 自带完整性校验，**不需要额外 CRC32**。
- 每 agent 独立 PSK：拿到一个 PSK 只能伪装一个 agent，爆炸半径限制到单点。

### 4.2 实现选型

| 侧 | 选择 | 理由 |
|---|---|---|
| master | `common/crypto/crypto.*`（391 行，CNG bcrypt） | 现成，零新增 |
| agent | 移植 Havoc `payloads/Demon/src/crypt/AesCrypt.c`（8KB） | 与 master 算法一致，代码量最小 |

### 4.3 帧格式

```
[magic 2B][cmdID 4B][taskID 4B][IV 12B][tag 16B][ciphertext N B]
```

`cmdID`/`taskID` 明文（master 路由需要），其余加密。

---

## 5. Transport 层设计（最终形态：两类）

### 5.1 通道总览

```
┌───────────────────────────────────────────────────────────────┐
│ 控制面：HTTP / HTTPS（一问一答，agent 主动轮询）                │
│   命令：CHECKIN / GET_JOB / FS / PROC / SCREENSHOT / TRANSFER │
│   可靠性：HTTP 客户端超时重试 + master 侧 taskID 幂等           │
├───────────────────────────────────────────────────────────────┤
│ 媒体面：UDP RawUdpChannel（单端口，双人格）                     │
│   不可靠 lane（Audio/Video）：FEC 就地补丢包，不重传            │
│   可靠   lane（File）：NACK 选择性重传 + 文件级 CRC32           │
└───────────────────────────────────────────────────────────────┘
裸 TCP / WebSocket / SMB pivot：全部砍掉
```

**砍掉的理由**：

| 砍掉的 | 理由 |
|---|---|
| 裸 TCP | HTTP 一问一答已覆盖全部控制面需求；裸 TCP 长连接指纹更显眼 |
| WebSocket | 同上；WS 的长连接特征比"短 POST"更容易被识别 |
| SMB pivot | v0.2 不做内网跳板 |
| KCP | 见 §1.3，可靠性下沉到应用层 |

### 5.2 控制面：HTTP / HTTPS transport

**master 侧 Listener**（新增，约 600 行）：

| 组成 | 规模 | 说明 |
|---|---|---|
| HTTP/1.1 解析 | 250 | 请求行 + Header + Content-Length + chunked；ASIO 协程 |
| profile 校验 | 120 | 对齐 `handlers/http.go:149-198`：URI 白名单 + Header 白名单 + User-Agent 精确匹配；不匹配走 `fake404` |
| 请求分发 | 150 | 解密 → 循环解析 (cmdID, taskID) → Dispatch → 组响应 |
| HTTPS | 80 | ASIO `ssl::stream` + 自签证书（运行时生成，不落盘） |

**agent 侧客户端**（改造 `common/net/http_client.*`，约 300 行）：

| 改造点 | 现状 | 目标 |
|---|---|---|
| 强制 HTTPS | `http_client.cpp` 写死 `kHttpsPort=443` + `WINHTTP_FLAG_SECURE` | 加 `bool secure` 参数，纯 HTTP 也能用 |
| 单次请求 | 一次一个请求 | 加 Host 列表 + 失败轮换（对齐 Havoc `HostFailure`） |
| 无 profile | — | 请求头/URI/UA 从配置 ini 读，不用 yaotl |

**malleable profile**（ini，不用 yaotl，省掉 35,121 行 vendored）：

```ini
[http]
Secure = true
Hosts = cdn.example.com, backup.example.com
Uris = /api/v1/update, /api/v1/sync
UserAgent = Mozilla/5.0 (Windows NT 10.0; Win64; x64)
Headers = Accept: application/json
         Content-Type: application/octet-stream
ResponseHeaders = Server: nginx
                 Cache-Control: no-cache
TrustXForwardedFor = false
```

### 5.3 媒体面：UDP RawUdpChannel（单端口，双人格）

`KcpMultiplexer` 改名 `UdpChannelMux`，砍掉 KCP 分流表只留 Raw 一张（`kcp_multiplexer.h:29` 的"首字节 0xFE 分叉"逻辑随之消失，代码瘦一圈）。

```
                UDP 单端口（master 固定公网端口）
                          ▲
                          │ agent 主动 sendto 建立 NAT 映射，10s 保活
                          ▼
              ┌───────────────────────┐
              │   UdpChannelMux       │
              │   (convId → Channel)  │
              └───────────┬───────────┘
                          │
              ┌───────────┴───────────┐
              ▼                       ▼
   ┌──────────────────┐    ┌──────────────────────┐
   │ 不可靠 lane       │    │ 可靠 lane（新增）     │
   │ Audio / Video     │    │ File                 │
   │                   │    │                      │
   │ FEC K=8 M=2(自适应)│    │ NACK 选择性重传       │
   │ 超时即丢，不重传   │    │ 文件级 CRC32 校验     │
   │ kGroupTimeout=200ms│    │ 组超时 2s / 消息 5s  │
   └──────────────────┘    └──────────────────────┘
```

#### 不可靠 lane（音视频/屏幕）——现有行为，零改动

| 机制 | 现状 |
|---|---|
| 分片 | 消息 → FEC 组（K=8×1200B）→ 分片（`raw_udp_channel.cpp:19`） |
| FEC | Reed-Solomon，M=1..4 自适应（`SetLossHint` + EMA，`raw_udp_channel.h:110-137`） |
| 重组 | 两层：组内凑够 K 片解码，消息内凑齐所有组交付（`PendingGroup`/`PendingMessage`） |
| 超时 | 组 200ms / 消息 500ms，超时就丢不重传（`raw_udp_channel.cpp:33-37`） |
| 单消息上限 | 255 组 × 9600B ≈ 2.4MB（`kMaxGroupsPerMessage`） |

#### 可靠 lane（文件）——新增，约 450 行

```
文件（任意大小）
  │  按 1MB 切块（block）
  ▼
block（1MB）
  │  切成 RawUdpChannel 消息（1MB / 9600B ≈ 109 组，< 255 上限，留足余量）
  ▼
消息（1MB，约 109 组）
  │  每组 K=8 片 + M=2 冗余
  ▼
分片（1200B，独立 UDP 报文）
```

新增机制：

| 机制 | 实现 | 规模 |
|---|---|---|
| NACK 控制帧 | `common/proto/` 加一种 MsgType，载荷 = 缺失分片序号列表 | 100 行 |
| 接收端缺口位图 | 复用 `PendingGroup::present[]`（已存在），超时后把缺失序号组 NACK 回发 | 150 行 |
| 发送端重发表 | 缓存"最近 N 条消息的全部分片"供重发，`messageId` 单调递增，滑出窗口即丢弃（默认窗口 8 条 ≈ 8MB） | 200 行 |

重传策略（两路都实现，配置切换）：

| 策略 | 触发 | 适用 |
|---|---|---|
| 接收端 NACK（默认） | 消息超时（可靠模式 5s）到，缺哪些片就 NACK 哪些片 | 高效，只重发真缺的 |
| 发送端盲重发（兜底） | 发完一条消息后 5s 没收到该消息 ACK，整条重发 | NACK 本身丢失时兜底 |

可靠模式超时放宽（区别于实时的 200ms/500ms）：组超时 2s、消息超时 5s、最大重传轮次 5 轮，超过判失败。

### 5.4 UDP 保活（替代 KCP 的 `ikcp_update` 定时刷新）

| 项 | 值 |
|---|---|
| 周期 | 默认 10s，可配 5s（CGNAT / 4G 场景） |
| 内容 | 空 RawUdpChannel 消息或独立 keepalive 帧 |
| 为什么必须 | 家用路由器 UDP 映射空闲超时 30～60s，CGNAT ≤30s，个别 12s；映射过期后 master 回包被网关静默丢弃，KCP 式重传机制已不存在，应用层只能靠"探测失败 → 重建通道"恢复，白等几十秒 |
| 实现 | `UdpKeepaliveLoop`，约 50 行，挂在 agent 媒体通道上 |

### 5.5 中转降级（smartsr 改造）

```
agent ──UDP raw 帧──▶ smartsr ──TCP payload 透传──▶ master
```

`smartsr` **不需要懂媒体协议**：把收到的 UDP 帧原样作为 TCP payload 转发，master 侧解出后喂本地 `RawUdpChannel::OnRawPacket`。这是现有 711 行代码能 80% 复用的原因——配对表、常驻连接、`RelayHello`、`OneWayCopy`、`IdleWatchdog` 全部保留，只把"KCP 帧透传"改为"raw UDP 帧透传"（约 200 行改造）。

### 5.6 agent 侧 transport 组装

```
AgentCore
  ├── ControlTransport（HTTP/HTTPS）——阻塞式一问一答 + 重试
  │     复用 blocking_control_channel 的 15s Ping 心跳思路
  └── MediaTransport（UDP RawUdpChannel）
        ├── 不可靠 lane：屏幕/音视频
        └── 可靠 lane：文件
```

对外不再暴露裸 TCP；`blocking_tcp_stream` 仅在 smartsr 中转链路内部使用（v0.3 评估是否重写）。

---

## 6. 内存执行（BOF / 跨平台）

### 6.1 BOF 的本质与跨平台事实

BOF 不是可执行文件格式，而是**编译期产出的目标文件（COFF/ELF/Mach-O）**，由 C2 端的内存加载器解析后执行。特点是"加载器懂格式，操作系统不懂"。

| 平台 | BOF 实际格式 | 加载器做法 | 可行性 |
|---|---|---|---|
| Windows x64 | COFF（`.o`，`IMAGE_FILE_MACHINE_AMD64`，见 `CoffeeLdr.c:703`） | 手工解析段表 + 重定位，Beacon API 表按符号名哈希注入（`ObjectApi.c:42`），跳到入口 | **成熟，Havoc 30KB 源码可移植** |
| Linux x64 | ELF relocatable（`.o`，`ET_REL`） | 手工解析 section + `.rela.*` 重定位 + `.symtab` 符号，`mmap(RWX)` 后跳入口 | **可行**，但要自己写 |
| Linux ARM64 | ELF relocatable 同理 | 重定位类型随架构变（`R_AARCH64_*`） | 理论可行，工作量按架构线性增加 |

**三个关键限制**（必须提前讲明）：

1. **BOF 只能调"链接期已知的符号"**。Windows 侧 Beacon API 是 Havoc `ObjectApi.c:42` 提供的 31 个 C 函数（`BeaconDataParse`/`BeaconPrintf`/`BeaconOutput`/`BeaconInjectProcess`…），BOF 里 `extern` 这些函数，加载器按符号名哈希匹配填地址。**BOF 不能直接调 `kernel32!CreateFileW`**，除非加载器额外做动态导入解析（Havoc 的 `LdrApi`/`NtApi` 表，`CoffeeLdr.c:148`/`:200`）。
2. **每个平台要一份独立加载器**。Windows 版解析 COFF，Linux 版解析 ELF relocatable，除"解一段机器码然后调用"外**代码几乎不能共享**。
3. **同一份 BOF 源码要各平台分别编译**：`x86_64-w64-mingw32-gcc -c` 出 Windows 版，`gcc -c` 出 Linux 版。master 侧要有"按目标平台选产物"逻辑。

### 6.2 能力分三类，各自选最合适的落地形态

```
                   ┌────────────────────────────────────────┐
                   │  master 统一下发（按目标平台选产物）      │
                   └───────────────┬────────────────────────┘
                                   │
        ┌──────────────────────────┼──────────────────────────┐
        ▼                          ▼                          ▼
  A 类：核心内置命令        B 类：平台特定采集        C 类：通用小工具
  （编译进 agent）          （内存执行 BOF）          （内存执行 BOF）
```

| 类 | 内容 | 落地形态 | 跨平台做法 |
|---|---|---|---|
| **A 核心命令** | `CHECKIN`/`GET_JOB`/`SLEEP`/`CONFIG`/`EXIT`/`PROC_LIST`/`PROC`/`FS`/`SHELL`/`TRANSFER`/`MEM_FILE` | 编译进 agent | 条件编译：Windows 用 `NtQuerySystemInformation`/`FindFirstFileW`/`CreateProcess`；Linux 读 `/proc` + `opendir`/`open` + `fork`+`execve`；`SCREENSHOT` 在 Linux 返回"不支持" |
| **B 平台采集** | `system-manager` 那套采集器（注册表/计划任务/防火墙/事件日志/WMI/句柄，共 200KB+） | BOF 内存执行 | Windows 出 COFF，Linux 出 ELF；各平台写各平台的素材 |
| **C 通用工具** | 社区 BOF（`whoami`/`sa`/`arp`/`netview` 类） | BOF 内存执行 | 直接复用，前提是 **Beacon API 表保持 Havoc 同名同签名**（`ObjectApi.c:42` 那 31 个照抄），这是零成本兼容的关键 |

### 6.3 Havoc 资产移植清单

| 资产 | 规模 | v0.2 用途 | 优先级 |
|---|---|---|---|
| `Command.h` 命令 ID | 7KB | 整套照搬（§3.2） | P0 |
| `handlers/http.go` profile 校验 | 190 行 | URI/Header/UA 白名单 + `fake404`，等价移植到 master listener | P0 |
| `payloads/Demon/src/crypt/AesCrypt.c` | 8KB | agent 侧 AES-256-GCM | P0 |
| `payloads/Demon/src/core/TransportHttp.c` | 19KB | HTTP transport 客户端参考 | P0 |
| `payloads/Demon/src/core/CoffeeLdr.c` | 30KB | BOF/COFF 加载器，Beacon API 换成 SmartLink Task API | P1 |
| `payloads/Demon/src/core/ObjectApi.c` | 25KB | Beacon API 表 31 个函数照抄 | P1 |
| `payloads/Demon/src/inject/Inject.c` + `InjectUtil.c` | 16.8KB | shellcode 注入三式（spawn/inject/execute） | P1 |
| `payloads/Demon/src/core/Obf.c` | 33KB | Foliage 睡眠混淆 | P1 |
| `payloads/Demon/src/core/Syscalls.c` + asm | 7.2KB | 间接系统调用 | P1 |
| `payloads/Demon/src/core/Dotnet.c` + `HwBpEngine.c` | 33.4KB | .NET 内存执行（依赖硬件断点 hook） | P2 |
| `payloads/Demon/src/core/Spoof.c` + asm | 1.1KB | 调用栈伪造 | P2 |
| `profiles/havoc.yaotl` 字段集 | — | **不引入 yaotl**，ini 只取 `Uris`/`Headers`/`UserAgent`/`ResponseHeaders`/`TrustXForwardedFor`/`Sleep`/`Jitter`/`Spawnx64` | P1 |

**明确砍掉的 Havoc 组件**：builder（生成器）、`pkg/db`（换内存表）、Socks/Pivot、webhook、cert 自动生成、Service/External transport、`PIVOT_SMB`。

### 6.4 BOF 迁移代价

| 项 | Windows | Linux |
|---|---|---|
| 加载器 | CoffeeLdr 30KB 移植，约 1 周（改 API 表 + 符号哈希） | 新写 600～900 行，约 2～3 周 |
| API 表 | 31 个函数照抄 `ObjectApi.c:42` | 另建一套（`print`/`readfile`/`exec` 等约 10 个） |
| 素材重写 | `system-manager` 采集器逐个改 BOF 形态（每个 1～3 天） | 从零写，每功能 1～3 天 |
| 编译链 | mingw-gcc `-c` 加进 CMake | 原生 gcc `-c` 加进 CMake |
| 防崩溃 | BOF 崩会带崩 agent → Havoc 用 `CoffeeRunnerThread` 隔离（`CoffeeLdr.c:799`），可选 VEH 方案（`DEMON_CONFIG_IMPLANT_COFFEE_VEH`） | 同样问题，用子进程或 `sigsetjmp` 隔离 |

**Linux BOF 时间表（用户 2026-10-19 待拍板，本文按"推迟到 v0.3"写）**：

v0.2 只做 A 类内置命令的 Linux 版 + 一个内置 `/proc` 采集命令；ELF BOF 加载器列 v0.3。
理由：ELF 加载器虽不难，但"写 + 测 + 防崩溃"要 2～3 周；且 SmartLink 现有 100% 资产（插件、编解码、全部 UI）都是 Windows-only，v0.2 先出 Windows 完整闭环 ROI 最高。

### 6.5 现有 5 个插件 DLL 的处理

现状（已核对）：`agent/src/plugin_cache.cpp:196` 把插件写进 `plugins/temp/` 再 `CommitTempFile` 重命名，`plugin_host.cpp:254` 调 `LoadLibraryW`——**确认落盘两次**，与"不落地"目标直接冲突。

| 阶段 | 做法 | 落盘 |
|---|---|---|
| **v0.2 P0** | 用 Havoc 命令语义实现内置命令（`PROC_LIST`/`FS`/`SHELL`/`SCREENSHOT`/`TRANSFER`）；5 个 DLL 原样保留、暂不接入，只从 CMake 摘除编译 | DLL 仍落盘但不再由 agent 加载 |
| **v0.2 P1** | 移植 CoffeeLdr，把 `system-manager` 采集逻辑与 `screen-desktop` 编码逻辑改写为 BOF，由 `INLINE_EXECUTE` 下发 | **完全不落盘** |
| **v0.3** | 删除 `plugins/` + `plugin_host`/`plugin_cache`/`plugin_proxy`/`plugin_ipc`/`plugin_worker` 整套 | 无 |

**P0 为什么能安全"绕开"而非"删除"插件**：现有插件功能在 v0.2 P0 分别由 5 个 Havoc 命令覆盖。UI 侧 `master_sysmgr_*`/`master_file_manager` 等页面**保留但改数据源**——从"读插件 IPC 消息"改为"读 C2 命令回包"。屏幕/音视频走媒体通道，与命令通道解耦。

---

## 7. 隐匿层（对齐 Havoc）

| 技术 | Havoc 源文件 | v0.2 优先级 |
|---|---|---|
| 字符串混淆 | Havoc 编译期宏 | P0（低成本高收益） |
| 睡眠混淆 Foliage | `core/Obf.c` 33KB | P1 |
| 间接系统调用 | `core/Syscalls.c` + `Syscall.x64.asm` | P1 |
| 调用栈伪造 Spoof | `core/Spoof.c` + `Spoof.x64.asm` | P2 |
| AMSI/ETW bypass | `core/HwBpEngine.c` + VEH | P2 |

---

## 8. 安全认证精简到什么程度

**保留**：

| 项 | 说明 |
|---|---|
| PSK | 唯一身份凭据，32 字节，每 agent 独立 |
| AES-256-GCM 帧加密 | 含 tag 完整性校验，替代 CRC32 |
| 操作员认证 | 用户名 + SHA256(盐+密码)，约 150 行 |
| `lastTaskID` 幂等 | 防重放（`taskID` 单调递增，小于等于已处理的直接丢弃） |

**去掉**：UUID 与公钥绑定、挑战-响应握手、Ed25519 插件签名、`auth_bindings.dat`、`master_trust.dat`、smartss 的 IP 封禁、DPAPI 凭据保护、加密策略协商。

**代价（必须写明）**：任何拿到 PSK 的人都能伪装成合法 agent。缓解：每 agent 独立 PSK，爆炸半径限制到单点；PSK 仅在生成时内嵌，不走网络传输。

---

## 9. master Listener 详细设计（取代原 teamserver 方案）

### 9.1 为什么不做独立 teamserver

| 方案 | 评价 |
|---|---|
| 独立 teamserver（C++ ~5000 行）+ master 通过 WebSocket 连它 | **否决**。要多一个进程、多一条 WebSocket 链路（RFC6455 握手 + 帧解析 + JSON 事件总线，约 1200 行），还要处理两个进程的生命周期耦合，收益为零 |
| **master.exe 二合一（GUI + Listener）** | **采用**。Listener 就在 master 进程内，UI 直接读内存中的 AgentTable，无跨进程通信；对外仍是一个 exe，部署不变 |

代价：master 崩溃会同时丢掉界面和 Listener。缓解：Listener 无状态化设计（AgentTable 在内存，agent 会主动重连），master 重启后 agent 在下一个 `SLEEP` 周期自然重新 `CHECKIN`。

### 9.2 新增模块清单

| 模块 | 行数 | 说明 |
|---|---|---|
| `listener_http` | 600 | HTTP/1.1 解析（ASIO 协程）+ profile 校验 + 分发 |
| `listener_udp` | 300 | UDP socket + `UdpChannelMux` + 每 agent 一个 `RawUdpChannel` |
| `agent_table` | 400 | 内存表 AgentID → Session，加锁 |
| `task_queue` | 300 | 每 agent 一个 FIFO，状态机 pending/sent/done |
| `dispatch` | 600 | 按 cmdID 分发（对齐 Havoc `dispatch.go` 778 行，砍一半） |
| `session` | 500 | 一个 agent = 一个 session，持 transport + AES 上下文 + 任务队列 |
| `c2_crypto` | 100 | AES-256-GCM + HKDF，包一层 `common/crypto/crypto.*` |
| `operator_auth` | 150 | 用户名 + SHA256(盐+密码) |
| `main` 改造 | 300 | 启动 Listener、读 ini 配置、接 UI 数据源 |
| **合计** | **约 3250** | |

### 9.3 数据流

```
Demon ──[HTTP POST /api/x, body = AES(cmdID+taskID+载荷)]──▶ master
                                                            解密 → 循环解析 → dispatch
                                                            → agent_table → task_queue
                                                            → 推事件给 UI（进程内直投）
Demon ◀──[200 OK, body = AES(NO_JOB 或 JobQueue)]─────────── master
```

### 9.4 UI 数据源改造（master 侧真正的工作量）

| 现有页面 | 实测规模 | 改造方向 |
|---|---|---|
| `master_device_list.cpp` | 62KB | → **会话表**：AgentID / 主机名 / 用户 / OS / 进程名 / 架构 / 最后心跳（对齐 Havoc 会话表字段） |
| `master_terminal.cpp` | 36KB | → 交互式 shell 回显，**改造量最小，优先做** |
| `master_file_manager.cpp` | 60KB | → 文件浏览/上传/下载，对接 `FS` + `TRANSFER` + 媒体可靠 lane |
| `master_screen_preview.cpp` | **128KB** | → 截屏 + 实时桌面，对接 `SCREENSHOT` + 媒体不可靠 lane |
| `master_sysmgr_*`（13 文件） | 320KB | → 进程/服务/注册表，对接 `PROC`/`PROC_LIST`；**先只做进程列表，其余 P2** |
| `master_log_page.cpp` | 29KB | 保留，改读 Listener 日志 |
| `master_settings_page.cpp` | 98KB | **删打洞/转发线路/信任库配置**，替换为 Listener 配置（端口/TLS/PSK/profile ini） |
| `video_monitor_panel.cpp` | 15KB | 保留，音视频 lane |
| 打洞状态、转发线路、设备信任控件 | — | 删除 |

**UI 沿用 balloonui DUI，不引 Qt**：保留 ~242KB 单 exe 零依赖；Qt 6 需 5GB 工具链 + 重写约 4 万行 UI，性价比为零（用户 2026-10-19 确认）。

**ATL/WTL 不升级**：WTL 9.0 已是最终正式版（WTL 10 仅源码快照）；ATL 随 VS/SDK 自动前进；ATL 用量仅 `CString`/`CRect`/消息映射宏，浅到无新旧之分（用户 2026-10-19 确认）。

### 9.5 内存表不落盘

AgentTable / TaskQueue 全在内存，不写数据库、不落 JSON。master 重启后 agent 在下一个 `SLEEP` 周期重新 `CHECKIN`，属预期行为。

---

## 10. agent 侧改造

### 10.1 新增/改造模块

| 模块 | 行数 | 说明 |
|---|---|---|
| `control_transport_http` | 600 | 改造 `http_client`：`bool secure` 参数 + Host 轮换 + profile 头 + 一问一答循环 |
| `media_transport_udp` | 500 | `RawUdpChannel` 双人格 + `UdpChannelMux` + `UdpKeepaliveLoop` |
| `reliable_lane` | 450 | 文件可靠 lane：NACK + 重发表 + 缺口位图 + 文件级 CRC32 |
| `command_runner` | 800 | A 类内置命令的 Windows 实现（proc/fs/shell/screenshot/transfer） |
| `bof_loader` | 900 | CoffeeLdr 移植 + Beacon API 表 |
| `c2_crypto` | 100 | `AesCrypt.c` 移植 + HKDF |
| `sleep_obf` | 400 | Foliage 睡眠混淆（P1） |
| `config` | 200 | 读内嵌配置：master 地址、PSK、AgentID、sleep/jitter |
| **合计** | **约 3950** | |

### 10.2 删除后 agent 形态

```
agent.dll（v0.2 目标形态）
  ├── C2 核心：config / c2_crypto / control_transport_http
  ├── 媒体：media_transport_udp / reliable_lane / RawUdpChannel / FEC
  ├── 命令：command_runner（A 类内置）
  └── 内存执行：bof_loader
```

不再有：打洞链路、STUN、KCP、身份握手、插件加载、插件 IPC、插件缓存。

### 10.3 部署形态不变

仍是 `agent.dll` + 宿主（svchost 服务 / rundll32 计划任务 / loader）。宿主选择逻辑不动。

---

## 11. 新增工作量总览

| 侧 | 模块 | 行数 |
|---|---|---|
| master | Listener（HTTP + UDP）+ AgentTable + TaskQueue + Dispatch + 操作员认证 | 3250 |
| master | UI 数据源改造（四视图 + 设置页） | 1500 |
| agent | HTTP transport + UDP 媒体 transport + 可靠 lane | 1550 |
| agent | A 类命令实现（Windows） | 800 |
| agent | BOF 加载器（CoffeeLdr 移植） | 900 |
| agent | AES + HKDF + 配置 | 300 |
| 协议 | C2 帧 + NACK 帧 + 命令常量表 | 400 |
| smartsr | 透传改造 | 200 |
| 测试 | 协议 / 可靠 lane / Listener 端到端 / BOF | 1500 |
| **合计** | | **约 10,400** |

---

## 12. 实施顺序与验收标准

| 阶段 | 内容 | 验收标准 |
|---|---|---|
| **S1** | 按 §1 删除（含 KCP 整套）；保留 proto + log + crypto + raw_udp_channel + control/ + UI | 编译通过；`test_runner` 存量用例裁剪后全绿（预计从 303 降到约 200） |
| **S2** | C2 协议改造：帧格式 + 23 命令 ID + CHECKIN/GET_JOB/NO_JOB + master Dispatch | 单测覆盖编解码；端到端跑通"上线→取任务→回结果" |
| **S3** | master HTTP Listener + agent HTTP transport + profile 校验 | CLI 能连上、能下发 `proc list`；错误 UA/URI 返回 404 页面 |
| **S4** | AES-256-GCM + HKDF + PSK | 抓包看不到明文；篡改被 tag 拒绝；重复 taskID 被幂等丢弃 |
| **S5** | 媒体通道：`UdpChannelMux` + 不可靠 lane + `UdpKeepaliveLoop` | 屏幕/音视频端到端跑通；10s 保活下 NAT 映射不失效 |
| **S6** | 可靠 lane：NACK + 重传 + 文件级 CRC32 | 30% 人工丢包下大文件完整率达 100%；重传轮次有上限 |
| **S7** | A 类命令补全（FS/SHELL/TRANSFER/MEM_FILE） | 四视图 UI 全部接通 |
| **S8** | BOF 加载器（CoffeeLdr 移植） | 内存跑通一个 BOF，目标机无新增文件 |
| **S9** | 隐匿层（Foliage + 间接 syscall + 字符串混淆） | 休眠时进程内存无明文特征 |
| **S10** | smartsr 中转改造 | 内网 agent 经中转上线，媒体帧透传无损 |

**S6 之前的临时方案**：文件传输先走 HTTP（chunked POST / Range GET），S6 完成后切到媒体可靠 lane。

---

## 13. 已定决策（2026-10-19 定稿）

| # | 决策 | 依据 |
|---|---|---|
| 1 | **加密用 AES-256-GCM**，不用 RC4 | Havoc 自身用 AES；`AesCrypt.c` 8KB 可移植；RC4 无完整性校验 |
| 2 | **不做独立 teamserver**，master.exe 二合一（GUI + Listener） | 省掉 WebSocket 网关约 1200 行 + 进程耦合；UI 直读内存 AgentTable |
| 3 | **UI 沿用 balloonui DUI，不引 Qt** | 保留 ~242KB 单 exe 零依赖；Qt 6 需 5GB 工具链 + 重写 4 万行 UI |
| 4 | **ATL/WTL 不升级** | WTL 9.0 是最终正式版；ATL 用量仅 `CString`/`CRect`/消息映射宏 |
| 5 | **KCP 整套砍掉**，可靠性下沉应用层 | 控制面靠 HTTP 重试 + taskID 幂等；媒体面靠 NACK 选择性重传；KCP 的流控/乱序/分片在本模型下都用不上 |
| 6 | **文件 + 音视频全走媒体通道**（RawUdpChannel 双人格） | 单端口单通道；文件用可靠 lane（NACK + 1MB 分块 + 文件级 CRC32） |
| 7 | **Transport 收敛为两类**：HTTP/HTTPS 控制面 + UDP 媒体面 | 7 种 → 3 种 → 2 类；裸 TCP/WebSocket/SMB 全砍 |
| 8 | **保留 Havoc 23 命令 ID 体系** | 直接对齐，便于后续移植 Beacon API 兼容的社区 BOF |
| 9 | **agent 模型转为主动外连 master** | 去掉信令/打洞后的必然结果 |
| 10 | **保留 smartsr 中转站** | agent 在内网/对称 NAT 后时使用；透传媒体帧，无需懂协议，80% 复用 |
| 11 | **UDP 外连可行，无需 P2P 打洞** | agent `sendto` 主动外连，NAT 自动建映射；**必须加 10s 保活防映射过期** |
| 12 | **删除对外发布链路**（`cloudflare_client`/`reachability_publisher`/`reachability_config_loader`） | 它们的发布目标是 smartss，smartss 一删即失去依附 |
| 13 | **插件 DLL 分三步退场**：P0 摘除编译 → P1 改写 BOF → v0.3 物理删除 | 避免 v0.2 一次性改动过大 |
| 14 | **BOF 跨平台**：Windows 用 COFF（CoffeeLdr 移植），Linux 用 ELF relocatable（v0.3 新写加载器） | 两个平台加载器不共享；v0.2 先出 Windows 完整闭环 |

---

## 14. 待拍板 / 遗留

| 项 | 状态 |
|---|---|
| Linux BOF 是推迟到 v0.3 还是 v0.2 同步做 | **待用户拍板**（本文按推迟到 v0.3 写） |
| 可靠 lane 是否要"发送端盲重发"兜底策略 | 建议两路都实现，配置切换；待实现时定 |
| 媒体通道单端口还是双端口（不可靠/可靠分开） | 建议单端口（靠 lane 内标记区分），待实现时定 |
| `log.cpp` FIFO 验证未跑完 | `verify_log_fifo.exe` 已编译，需跑一次拿"通过"结论 |
| 测试端口占用检测缺失 | 残留 smartss 进程曾导致 6 个假失败 |
| 无 CI；AGENTS.md Gotchas 加密后端描述滞后（写 libsodium，实际已迁 CNG/mbedTLS） | 待修 |
| `loader/probe/` 130+ 未跟踪文件是否清理 | 待用户决定 |
| git 16 个已修改文件 | 不擅自 commit |

---

## 15. 附：本方案相对前版的具体变动

| 项 | 前版 | 本版 |
|---|---|---|
| teamserver | C++ ~5000 行独立进程 + WebSocket 网关 | **删除，master 二合一** |
| transport | 4 种（HTTP/HTTPS/TCP/UDP） | **2 类**（HTTP/HTTPS 控制面 + UDP 媒体面） |
| KCP | 保留作媒体通道 | **整套删除**，媒体通道单一化为 RawUdpChannel |
| 文件传输 | KCP 可靠流 | **RawUdpChannel 可靠 lane**（NACK + 重传 + 文件级 CRC32） |
| 中转 smartsr | 删除 | **保留**，透传媒体帧 |
| 对外发布 | 保留 | **删除** |
| WebSocket | master 自写客户端约 500 行 | **不需要** |
| 工作量预估 | ~10,000 行 | **约 10,400 行**（含可靠 lane 450 行，省掉 WebSocket 500 行） |