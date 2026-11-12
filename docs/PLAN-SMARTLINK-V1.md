# SmartLink v1 完整实施方案

> 状态：设计定稿 rev3（2026-11-09：恢复屏幕控制 / T2 免确认 / 文件复制工具面 / 剪贴板），待开工。**零代码改动。**
> 日期：2026-11-09
> 关系：本文件是 `docs/PLAN-RUST-REWRITE.md` v0.3 的阶段增量，不替换它。
> 冲突提示：`docs/PLAN-MERGE-ENGINE-2026-11-08.md`（未跟踪）主张拆 `c2-core` 单进程合并，
> 与本文件所依赖的「teamserver 独立进程」前提**互斥**。该冲突已在 §14 裁决：
> 个人使用保留独立 teamserver，不做合并，只裁剪多操作员机制。

---

## 0. 一页摘要

一句话：**把「每帧一个 HTTP POST」换成「一条 UDP 单端口承载加密分片视频」；屏幕可看可控，
AI 以命令执行为主、读屏为低频逃生通道，所有变更类动作自动执行但全量落库审计。**

| 项 | 结论 |
|---|---|
| 传输 | agent → teamserver 单向 UDP；teamserver → agent 不新开通道，复用现有回调 |
| 屏幕 | **可看可控**：视频走 UDP，鼠标 / 键盘注入走 TCP 命令号 2600（rev3 恢复） |
| 编码 | 只有一种：H.264 Annex-B。Windows 用 MF 硬件，Linux 用软件 |
| 加密 | AES-256-CTR，仅 payload，必做 |
| FEC | RS(11,2) / RS(104,21)，必做 |
| KCP | 不做 |
| 平台 | Windows 全量；Linux 首版 X11（采集 + 注入）+ 软件编码 |
| 授权 | 三层：T0 只读 / T1 自动执行 + 全量审计 / T3 双确认。**T2 已并入 T1** |
| 文件复制 | 已有协议与 agent 实现，只补工具面 **0.5 人日** |
| 剪贴板 | 新增，纯文本、按需、≤256 KiB，**2.0 人日**（Windows 1.5 + Linux 0.5） |
| 输入注入 | **Windows 3.0 + 共用协议 / master 采集 2.0 + Linux 2.0 = 7.0 人日** |
| 工作量 | **34.4 人日**（Windows 27.7 / Linux +6.7） |

## 1. 目标架构

```
                     ┌─────────────────── 单向 UDP（视频）───────────────────┐
                     │                                                      v
  agent(specter/phantom) ──[H.264 Annex-B 分片 + FEC + AES-CTR]──► teamserver UDP:PORT
                                                                        │
                                                                        │ 反分片 + FEC 解码
                                                                        │ → 现有帧通道（容量 2）
                                                                        v
                                                              GET /api/v1/screen/{id}/frame
                                                                        │
                                                                        v
                                                            master（WebCodecs 解码 + 画布）
                                                                        │
                     ┌──────────────────────────────────────────────────┘
                     │ 输入注入 2600、剪贴板 2610、文件复制 / 移动（CommandFs Copy=7 / Move=8）
                     v
  agent ◄──── 现有 TCP 命令通道（Demon 协议，加密、可靠、已存在）──── teamserver
```

**一条铁律**：UDP 只载视频，永不载控制数据。

控制数据包括输入注入、剪贴板、文件传输。它们都需要可靠有序、不能丢、不能重放，全部走
已有 TCP 命令通道。

理由：视频可以丢帧、可以乱序、可以重复，实时性优先；控制类数据必须可靠有序。两条通道的
语义天然相反，混在一条流里就要在应用层重造可靠传输——那就是 KCP，明确不做。

输入注入走 TCP 还有第二个理由：**输入是有状态的**（按下 / 抬起成对）。丢一个 key-up 会让
目标机一直按着某个键，UDP 有损平面无法提供这种保证。

## 2. 平台矩阵

平台差异被严格压缩到三个点：**采集、编码、输入注入**；剪贴板是第四个可选点。
其余全部共用。

| 层 | Windows | Linux | 共用 |
|---|---|---|---|
| 采集 | DXGI Desktop Duplication（已有） | X11 `XShmGetImage`（新） | — |
| 编码 | Media Foundation H.264（已有） | 软件 H.264（新） | 输出格式统一 Annex-B |
| 输入注入 | `SendInput`（新） | `/dev/uinput` 优先，`XTEST` 兜底（新） | 2600 协议 + VK 键码表共用 |
| 分片 / 重组 | `common/src/demon/screen_*`（已有，需扩 UDP 头） | 同左 | **共用** |
| FEC 编解码 | 新增 | 同左 | **共用** |
| AES-256-CTR | 已有实现 | 同左 | **共用** |
| UDP 收发 | 新增 | 同左 | **共用** |
| 剪贴板 | `OpenClipboard` + `CF_UNICODETEXT`（新） | X11 selection（新） | 2610 协议编解码共用 |
| teamserver UDP 监听 | — | — | **共用** |
| 帧通道 / 拉取端点 | — | — | **共用**（已有） |
| master 解码 + 输入采集 | — | — | **共用** |
| AI 策略 / 审计 / 预算 | — | — | **共用** |

**结论：Linux 不是第二个实现，只是第二个平台适配层。传输层和 AI 层一行不用重写。**

## 3. Linux 方案（本次新增内容）

### 3.1 现状（已核对代码）

| 事实 | 证据 |
|---|---|
| Phantom 已有 X11 截图能力，输出 PNG，走 2510 | `agent/phantom/src/command/screenshot.rs:26`；PNG 编码在 `:362` |
| Phantom 已有 `x11-dl`、`png`、`libc` 依赖 | `agent/phantom/Cargo.toml` |
| Phantom **没有任何** 2590 / 连续推流 / 输入注入代码 | 全目录搜 `2590`、`CommandScreenStream`、`XTest`、`uinput` = 0 命中 |
| Phantom **没有** 视频编码器 | 搜 `I420`、`NV12`、`jpeg`、`encode_h264` = 0 命中 |
| master 已把 Phantom 标为「仅 2510 单张截图」 | `master/src/lib/screenCapability.ts` 的 `SCREEN_STREAM_AGENTS = ["Specter"]` |
| master 已有截图轮询降级路径（1 秒间隔） | `master/src/lib/screenSnapshot.ts` 的 `SNAPSHOT_POLL_INTERVAL_MS = 1000` |
| 帧头 26 字节是平台中立的（无 Windows 私有字段） | `docs/SCREEN-STREAM-PROTOCOL.md` §3 |
| Phantom 不在 `default-members`，只能在 Linux 上构建 | 根 `Cargo.toml` |

**推论**：Linux 侧的「应急可用」其实已经存在——master 对 Phantom 自动降级到 2510 截图轮询。
不需要为 Linux 写任何应急代码，只需要把文案和错误提示讲清楚。

### 3.2 采集：只支持 X11

| 显示服务器 | 手段 | 决定 |
|---|---|---|
| X11 | `XShmGetImage`（共享内存，1080p 约 2–4 ms）；失败退回 `XGetImage` | **v1 支持** |
| Wayland | `xdg-desktop-portal` ScreenCast + PipeWire | **不做** |

Wayland 不做的三条理由：

1. **会弹系统级授权框。** portal 在第一次录制时弹出「某应用请求录制你的屏幕」，弹窗里带
   应用名。对 C2 来说这是自曝，比拿不到画面更糟。
2. **需要人工交互才能拿到 stream handle**，无法无人值守，与「操作员不在现场也能用」矛盾。
3. **每个桌面环境实现不同**（GNOME / KDE / wlroots 各自的 portal 后端），维护面大、收益低。

后果与应对：Ubuntu 22.04 起默认是 Wayland 会话，这类目标**没有实时流**。master 已有的
2510 截图轮询会兜住（1 fps 静态画面），UI 上必须明确写「当前为 Wayland 会话，实时流不可用；
画面为每秒一张截图」。这不是缺陷，是边界，要写在界面上而不是埋在日志里。

X11 采集的实现要点：

- 用 `XShmGetImage` 拿整屏 BGRA（`ZPixmap`），一次 `shmget` + `XShmAttach` 常驻复用，
  不要每帧申请/释放共享段。
- 只采主屏，`DefaultRootWindow` + `XGetWindowAttributes` 取宽高。
- 屏幕分辨率变化时重建共享段（监听 `ConfigureNotify` 或每 30 帧比对一次宽高）。
- 采集线程与编码线程分离，中间用现有 `ScreenFrameQueue`（容量 2，满则丢最旧）。

### 3.3 编码：软件 H.264，输出 Annex-B

**决策：和 Windows 用同一种码流。** 只要 Linux 也吐 H.264 Annex-B，teamserver、帧头、
分片、FEC、UDP、master WebCodecs **全部零改动**。这是本方案最重要的一条简化。

候选与取舍：

| 方案 | 类型 | 许可证 | 构建依赖 | 结论 |
|---|---|---|---|---|
| `openh264` crate（Cisco） | 软件 | BSD | vendored C++，`cc` 编译 | **首选** |
| 系统 `libx264` | 软件 | GPL | 目标机要装包 | 不用（GPL 传染，且部署要装依赖） |
| VA-API（`libva` + dlopen） | 硬件 | MIT | 无构建依赖，但约 600 行 FFI | v1.1 再评估 |
| NVENC | 硬件 | 专有 | 只覆盖 NVIDIA | 不做 |

**已知构建风险（必须 30 分钟探针验证，不许假设）**：`openh264` 是 C++ 源码，
Phantom 当前目标三元组是 `x86_64-unknown-linux-musl`。musl 下静态链接 C++ 运行时不顺手。

探针步骤（在 Ubuntu VM 上跑，不在这台 Windows 上）：
```bash
cargo add openh264 --target x86_64-unknown-linux-musl   # 只验证能否解析依赖
cargo build --release -p phantom --target x86_64-unknown-linux-musl
```
- 若通过 → 保持 musl，方案不变。
- 若失败 → **改用 `x86_64-unknown-linux-gnu` 动态构建**。理由：目标就是 Ubuntu 桌面
  （glibc 2.35 必然存在），musl 静态主要是为了 Windows 侧那种隐蔽部署；Linux 端本来
  就不是主打隐蔽的平台。体积 2.5 MB → 4 MB，可接受。
- **该切换属于构建基线变更，需用户签字，不自行决定。**

性能预算（720p30，单帧）：

| 步骤 | 耗时 |
|---|---|
| `XShmGetImage` 抓 720p | 1–2 ms |
| BGRA → I420（含缩放到 720p） | 3–4 ms |
| openh264 编码 | 8–15 ms |
| 分片 + FEC + 加密 | 1 ms |
| **合计** | **约 13–22 ms** |

预算 33 ms/帧，占 40–67%，可行但要独占约一个核。

**Linux 默认参数**：1280×720 / 25 fps / 2 Mbps。**不给 1080p30 默认值**——软件编码在低端
机器上会顶到预算上限然后开始丢帧，体验更差。1080p 留成手动选项并提示可能掉帧。

GOP 策略：**不设固定 GOP**。靠「参考链断 → master 发 idr_req」驱动，和 RustDesk 的
`RefreshVideo` 同思路。每次 IDR 输出 SPS/PPS。窗口化场景下平均 IDR 频率远低于固定 GOP。

### 3.4 输入注入：一条内核路径打通 X11 和 Wayland

| 优先级 | 手段 | 覆盖 | 前提 |
|---|---|---|---|
| 1 | `/dev/uinput` 虚拟输入设备 | **X11 和 Wayland 都能用** | root，或 `uinput` 组可写 |
| 2 | `XTestFakeKeyEvent` / `XTestFakeButtonEvent` / `XTestFakeMotionEvent` | 仅 X11 | 有 `DISPLAY` |
| 3 | 都不满足 | — | **返回明确错误码，不静默失败** |

为什么把 `uinput` 排第一：它注入在**内核输入子系统**，桌面环境看到的是一个普通输入设备，
分辨不出来源，Wayland 下也完全有效。XTEST 只在 X11 协议层有效，Wayland 忽略。

代价：uinput 需要 root 或设备可写。Phantom 本身已有 ptrace 注入能力，说明常见部署就以
高权限运行，这个代价可接受。

实现要点：

- 创建虚拟设备要声明能力位（`EV_KEY`、`EV_REL`、`EV_ABS`、`EV_SYN`）。鼠标绝对移动用
  `EV_ABS` + `ABS_X/ABS_Y`，范围映射到 `0..32767`（Linux 惯例），再按实际分辨率换算。
  **选 `EV_ABS`**：与 Windows 的 `MOUSEEVENTF_ABSOLUTE`（0..65535）语义一致，2600
  协议不用分叉。
- **每次事件批次末尾必须发 `SYN_REPORT`**，否则内核不提交。
- 进程退出 / 流停止时必须 `UI_DEV_DESTROY`，否则内核里留下僵尸输入设备。
- **会话断开必须发一次「全释放」**：所有按下的键 key-up、所有按下的鼠标键 mouse-up。
  这是远程桌面最常见的事故——目标机卡住 Ctrl 或左键。释放包由 teamserver 在 WS 断开时
  直接下发，不依赖 master。

**键位映射**：2600 协议统一用 Windows VK 码（`u16`），因为 Windows 是主平台且 VK 码足够
表达。Linux 侧需要一张 VK → `KEY_*` 的静态映射表（约 100 项）。这张表放
`common/src/screen/input_keymap.rs`，随协议一起测，两个 agent 共用（Windows 侧走恒等映射）。

**已知边界**（写进文档，不当作 bug）：UAC 安全桌面、Windows 锁屏界面注入不进去；
Linux 下如果既没有 root 也没有 uinput 权限、且不是 X11，注入不可用。两种情况都返回
明确错误码，不静默失败。


### 3.5 剪贴板：X11 有，Wayland 不做

v1 只做**纯文本**，按需读一次、按需写一次，不轮询、不订阅、不同步。

| 显示服务器 | 手段 | 决定 |
|---|---|---|
| X11 | `XConvertSelection` 读 `UTF8_STRING` / `XSetSelectionOwner` 写 | **v1 支持** |
| Wayland | 需要 `wl-clipboard` 外部进程或 compositor 私有协议 | **不做**，返回 `UNSUPPORTED_PLATFORM` |

实现要点：

- 读：先请求 `TARGETS` 确认支持 `UTF8_STRING`，再 `XConvertSelection` 到自建 property，
  等 `SelectionNotify`，取 `XGetWindowProperty`。
- 写：`XSetSelectionOwner` 拿 `CLIPBOARD` 所有权后**必须常驻应答 `SelectionRequest`**，
  否则别的程序一读就拿到空。这个应答循环挂在一个短生命周期线程上，存活时间 = 由命令
  返回成功起 60 秒（`CLIPBOARD_OWNER_TTL_SECS`），到期自动释放所有权。
- 上限 **256 KiB**。超过直接截断并返回 `truncated=true`。不做 `INCR` 增量协议——
  那是为 MB 级传输设计的，复杂度不划算。
- 不做 `PRIMARY` selection（选中即复制），只做 `CLIPBOARD`，避免误触。

### 3.6 复用与不复用清单

| 模块 | Windows | Linux | 放在哪 |
|---|---|---|---|
| 帧头 SCM1 | 复用 | 复用 | `common/src/demon/screen_*`（已有） |
| 分片 / 重组 | 复用+扩展 | 同左 | `common/src/screen/fragment.rs` |
| UDP 包头 + 会话表 | 新增 | 共用 | `common/src/screen/udp.rs` |
| FEC 编解码 | 新增 | 共用 | `common/src/screen/fec.rs` |
| HKDF + AES-CTR 计数器 | 新增 | 共用 | `common/src/screen/crypto.rs` |
| 2600 输入编解码 | 新增 | 共用 | `common/src/screen/input.rs` |
| VK → 键码表 | 恒等 | 转换 | `common/src/screen/input_keymap.rs` |
| 剪贴板 2610 编解码 | 新增 | 共用 | `common/src/screen/clipboard.rs` |
| 采集 | DXGI | XShm | 各自 agent |
| 编码 | MF | openh264 | 各自 agent |
| 输入注入 | SendInput | uinput / XTEST | 各自 agent |
| 剪贴板后端 | Win32 Clipboard | X11 selection | 各自 agent |

**只有最后四行是平台专属。** 其余全部是共用代码，写一次测一次。

### 3.7 Linux 侧工作量

| 编号 | 内容 | 人日 |
|---|---|---|
| L0 | `screenCapability.ts` 白名单 + Wayland 提示文案 | 0.2 |
| L1 | X11 `XShm` 采集 + 2590 骨架 + 33 ms 节拍 | 1.5 |
| L2 | BGRA→I420 + openh264 + IDR 控制 | 2.0 |
| L3 | uinput 注入 + VK 键码映射表 | 1.5 |
| L4 | XTEST 兜底 + 能力探测 + 明确错误码 | 0.5 |
| L5 | Ubuntu Desktop 实测 + 文档 + 能力白名单回归 | 0.5 |
| L6 | X11 剪贴板读 / 写 + selection 所有权应答循环 | 0.5 |
| **小计** | | **6.7** |

**rev3 恢复项**：L3（uinput 1.5）+ L4（XTEST 0.5）随屏幕控制一起恢复，共 +2.0 人日。

**前置限制**：Phantom 不能在 Windows 上构建（`Cargo.toml` 的 default-members 明确排除）。
Linux 全部工作必须在 Ubuntu VM 上做，不能在这台机器上验证。

## 4. 传输层（摘要，细节见 §7）

### 4.1 UDP 包头 18 字节

```
0  type        u8     0=data 1=nack 2=idr_req 3=keepalive
1  flags       u8     bit0=IDR bit1=last_frag bit2=retransmit
2  reserved    u16
4  agent_id    u32 BE  明文，用于查密钥表
8  frame_seq   u32 BE  明文
12 frag_idx    u16 BE
14 frag_cnt    u16 BE
16 reserved2   u16    发送端写 0，接收端忽略
18 payload     ≤1200 B
```

包头 18 字节全部**明文**：接收端要先读 `agent_id` 才能找到该 agent 的密钥，才能解密 payload。
这是设计约束，不是疏漏。

### 4.1.1 保活与死链判定

| 项 | 决定 |
|---|---|
| 心跳类型 | `type=3 keepalive`，载荷为空，共用 18 字节包头 |
| 发送间隔 | 10 s；期间只要本端发出过任意数据报就顺延，不额外补心跳 |
| 判死阈值 | 连续 3 个间隔（30 s）收不到对端任何数据报 |
| 时钟来源 | 由调用方传入单调微秒 `now_us`，纯数据层不读系统时钟 |
| 实现 | `common/src/screen/keepalive.rs`（`KeepAliveTimer`） |

### 4.2 加密

| 项 | 决定 |
|---|---|
| 算法 | AES-256-CTR（复用现有实现，0 新依赖） |
| 密钥 | `HKDF(salt="screen-udp", info=agent_id)`，从现有 per-agent 会话密钥派生 |
| 范围 | 仅 payload（覆盖 FEC 冗余片） |
| 计数器 | **`(frame_seq << 18) \| (datagram_type << 16) \| frag_idx`**，每包唯一（类型进 IV，防止控制包与数据帧撞 keystream） |
| AEAD | 不做（省 16 B/包） |

**流密码头号坑**：CTR 模式下计数器重复 = 明文异或泄露。必须加断言
`assert!(frag_idx < 65536)`，并且 `frame_seq` 在会话内单调。这一条不写完不许合并。
本次修复把 2 位 `datagram_type` 并入计数器：keepalive / IDR 请求 / NACK 与数据帧共用同一发送序号，如果不带类型，序号 N 的控制包会和序号 N 的数据帧首片得到同一 IV，导致 keystream 复用。18 字节明文头格式不变。

**必须纠正的表述**：加密解决「内容不可还原」，**不解决「流量不可识别」**。
包长恒定 1200 B + 30 fps 节拍 + 单向大流量，DPI 仍然看得出是推流。
之前的文档写成「加密后 DPI 只看到普通 UDP」是过度承诺。

顺序固定：明文分片 → FEC 编码 → AES-CTR 逐包 → UDP。
反过来（先加密再 FEC）接收端无法做 FEC 解码。

### 4.3 FEC

| 对象 | 方案 | 可恢复 | 带宽代价 |
|---|---|---|---|
| P 帧 | RS(11,2) | 任意 2 片 | +18% |
| I 帧 | RS(104,21) | 任意 21 片 | +20% |
| 冗余位置 | 紧跟数据片同一突发 | 零往返 | — |
| 解码时机 | 收齐 或 30 ms 超时 | P 帧 +≤30 ms | — |
| 自适应 | 按丢包 EMA：P 帧 m=2↔3，I 帧 21↔31 | — | — |
| 大帧扩片 | 原档位单片 > 1200 B 时按 `k=ceil((4+len)/1200)` 扩数据片，`m=clamp(ceil(k×原冗余‰/1000),2,31)`；`m` 随 `flags` bit3..7 上线，接收端 `k=frag_cnt-m` | — | 同原冗余比例 |

依据：IDR 约 124,328 字节 → 104 片。3% 丢包下整帧到达率 `0.97^104 = 4.2%`，
即 96% 的关键帧收不全。200 ms RTT 下 NACK 一个来回 = 6 帧，补回来参考链已断，
重传对实时 H.264 基本无效。所以 FEC 是主防线不是优化。

**FEC 防随机丢包，不防突发。** 50 ms 黑洞 = 16 片全丢，RS 无力。突发只能靠降码率。

### 4.4 抗丢包四件套

1. **FEC**（前向冗余，主防线）
2. **NACK**（FEC 失败后兜底，最多 1 轮；发送端 8 帧 ring buffer ≈ 640 KB）
3. **IDR 请求**：带 `last_idr_seq` 去重，**1 RTT(200 ms) 退避**，上限 3 次
4. **master 冻结渲染**：参考链断 → 保持上一帧不动 → 立即发 `idr_req`

`WebCodecs` 断链后**必须显式 `reset()` 才能喂下一个 IDR**，不 reset 会一直花屏。

**抖动降级**：2 次 IDR 请求 → 码率×0.7 + 强制新 IDR；3 次 → 降到 720p（Linux 已默认 720p，
则降到 15 fps）。

### 4.5 编码器背压

现有 `mf_encoder.rs` 是 `ICodecAPI` 固定码率（默认 20 Mbps）。公网 4 Mbps 下会积压到延迟失控。

- **主回路（0 延迟）**：agent 本地发送队列深度 > 50 包 → 立即
  `SetValue(CODECAPI_AVEncCommonMeanBitRate, ×0.7)`
- **辅回路（1 RTT）**：teamserver 回报丢包率，仅本地队列正常时微调
- **必须本地队列做主回路**——等 200 ms 远端口回头再调，来不及

Linux 侧同理，但调节的是 openh264 的 `iTargetBitrate`。

---

## 5. 输入注入协议（命令号 2600）

**2600 可用**：`common/src/demon/commands.rs:153` 是 `CommandScreenStream = 2590`，
`2600` 未被占用。rev2 曾把它留空，rev3 恢复使用。

```
[seq u32][count u8][events...]
event: 1 = mouse_move_abs  [x u16][y u16]   坐标 0..65535
       2 = mouse_button    [btn u8][down u8]
       3 = wheel           [delta i16]
       4 = key             [vk u16][down u8]
       5 = text            [len u16][utf8]
```

- 最多 32 事件 / 批；master 侧把指针移动合并到 **≤60 Hz**（约 16 ms 一批），键盘事件立刻发，
  不合并。逐像素发会造成队头阻塞。
- `x/y` 用 0..65535 归一化：Windows `MOUSEEVENTF_ABSOLUTE` 原生就是这个范围；
  Linux uinput 用 `ABS_X/ABS_Y` 时按实际分辨率换算，协议不用分叉。
- `wheel` 的 `delta` 以 Windows `WHEEL_DELTA`（120）为单位，正数向上。
- `text` 用于输入法 / 非 ASCII 文本。agent 侧优先用 `SendInput` 的 `KEYEVENTF_UNICODE`；
  Linux 侧直接走 `uinput` 的 Unicode 键码路径。v1 只保证 ASCII + 中文直接注入，
  复杂输入法（组合输入、候选框）不保证。
- **状态恢复**：每个 agent 连接维护「当前按下的键 / 鼠标键」集合；WS 断开或 2590 停止时，
  teamserver 自动下发 `release_all`，把集合里所有项补 key-up / mouse-up。

**为什么走 TCP 不走 UDP**：输入是可靠有序、小包、有状态的。丢一个 key-up，目标机就一直
按着那个键。这条和 §1 铁律一致。

### 5.1 剪贴板协议（命令号 2610）

```
[op u8][len u32 BE][payload]
op: 1 = get   读远端剪贴板
    2 = set   写远端剪贴板
```

- `get`：`len` = 0，`payload` 空。返回走 `OutputUtf8`（`0x20`），
  内容形如 `{"text":"...","truncated":false}`。空剪贴板返回 `{"text":"","truncated":false}`。
- `set`：`payload` = UTF-8 文本，`len` 上限 `256 × 1024`。返回 `{"ok":true,"bytes":N}`。
- 非文本格式（图片、文件列表 `CF_HDROP`）：`get` 返回错误码 `UNSUPPORTED_FORMAT`，
  **不转码、不猜测**。
- 单次调用超时 5 秒；超时返回 `TIMEOUT`，不重试（剪贴板读是幂等的，重试无意义）。
- 同样走 TCP，理由同上。

**不做自动同步**：不做「本地复制即推送」的钩子。理由是泄露面——操作员在本地复制一个
密码，自己不知道，远端机器就多了一份。v1 只允许显式调用。

## 6. AI 操作员

### 6.1 三层授权（T2 并入 T1，T1 含输入注入）

| Tier | 范围 | 授权方式 |
|---|---|---|
| T0 | 读屏 / 列会话 / 读输出 / 读文件 / 读剪贴板 / 读审计 | 自动 |
| T1 | exec、文件收发 / 复制 / 移动、写剪贴板、**输入注入 `input_send`（鼠标 / 键盘）**、杀进程、服务 / 注册表 / 计划任务、凭据、持久化、监听器、跨主机 | **自动执行 + 全量审计** |
| T3 | 磁盘擦除、关安全软件、超授权主机、大批量销毁 | **双确认 + 默认拒绝（真阻塞）** |

**T2 已按用户决定并入 T1**：杀进程、服务 / 注册表 / 计划任务、凭据、持久化、监听器、
跨主机，全部不再要求确认。

**rev3 把 `input_send` 放回 T1**：AI 可以用鼠标 / 键盘推进 GUI 流程，因为它本质上和
`agent.exec` 一样是「操作目标机」。代价是必须补一条审计维度，见 R12：每次注入记
`op` 类型 + 归一化坐标 / 键位，**不记原始事件流**，否则 AI 可以靠点击确认框绕过命令审计。

**这带来的唯一后果要说清楚**：T2 原先的「人工确认」是最后一道人工闸门。它去掉之后，
控制手段只剩两条，**两条都不可裁剪**：

1. **run 范围声明**（§6.3）：`allowed_hosts` / `allowed_tiers` / `readonly_paths` 在 run
   创建时落库。超出范围一律拒绝，不看模型怎么说。
2. **审计落库**（§6.11）：每一次工具调用写一行 SQLite，可按 `run_id` 完整回放。

操作员的保命手段是 `run kill`——随时、无确认、立即生效。

### 6.2 三条硬约束

1. **判定必须确定性**：工具名 + 参数正则 + 路径范围 + 主机范围，写 `.toml` 随代码提交。
   **禁止模型自述危险度**——模型说「这个不危险」不算数。
2. **范围先于执行**：任何工具调用先过 §6.3 的范围声明，超范围直接拒绝。
   T1 免确认的前提是「在声明范围之内」，不是「什么都放行」。
3. **预算闸 + 熔断**：`max_actions=200 / max_duration=30min / max_bytes=256MB / max_hosts=1`；
   `run kill` 立即终止。
### 6.3 责任模型

> 责任 = **定义这次 run 目标并声明授权范围的人**。
> T3 若发生，追加批准人。T1 / T2 免确认，因此不产生「批准人」。

run 创建时必须提交**授权范围声明**，否则责任模型悬空：

```toml
run_id          = "run-20261109-01"
allowed_hosts   = ["host-a"]
allowed_tiers   = ["T0", "T1"]
readonly_paths  = ["/var/log", "/home/user/docs"]
max_hosts       = 1
```

`allowed_hosts` 为空 = 拒绝一切变更类动作。这是唯一防止「一个 run 打穿全网」的开关，
默认值必须是空表而不是 `["*"]`。
### 6.4 工具频率（用户修正后的正确权重）

| 频率 | 工具 |
|---|---|
| **高频 ≈90%** | `agent.exec` / `run_script`（拿 stdout / stderr / 退出码） |
| 中频 | `agent.output` / `file_read` / `file_copy` / `file_move` / `loot_list` / `upload` / `download` / `clipboard_get` / `clipboard_set` / **`input_send`** |
| **低频 ≈5%** | `screen_read`（硬上限 **20 次/run**） |

**关键区分**：操作员看的 30 fps 远程桌面，和 AI 用的单帧快照，是两套东西。
AI 读屏**不进视频通道**，按需取一张图（缩放 0.45 / JPEG q75 / 约 70 KB ≈ 1700 token），
带可选 `region` 参数。读屏只在任务明确要求「看看现在屏幕上是什么」时发生；
日常绝大多数工作是执行命令 / 脚本并取回结果。

**`input_send` 归中频**：它不是主力手段，但 GUI-only 场景（安装向导、老式管理工具、
需要点击的授权框）没有替代品。约束：

- 单次最多 32 个事件；鼠标移动由 master 合并到 ≤60 Hz，键盘不合并。
- 每次调用审计一行：`op` 类型 + 归一化坐标（0..65535）/ VK 键位，不记原始事件流。
- 会话断开 / 2590 停止时 teamserver 自动下发「全释放」，不依赖 master 是否还活着。

### 6.5 命令输出处理（高频刚需，0.5 人日）

| 规则 | 参数 |
|---|---|
| 默认截断 | 尾部 200 行 / 8 KB，首行注明「已截断，共 N 行」 |
| 超长输出 | 落盘 `loot/ai-run-<id>/`，返回路径 + 前 20 行 + 后 20 行 |
| 分页读取 | `output_tail <path> --offset --limit` |
| 二进制 | 只给大小 + SHA256 + 文件类型 |

### 6.6 高风险命令标记（rev2：只标记，不拦截）

T2 免确认后，原先「命中即升级为 T2」的规则改为「命中即打 `risk=high` 标记」：
仍然执行，但审计表多一个字段，master 的 run 视图标红。

- `powershell -enc` / `-EncodedCommand` / `IEX` / `FromBase64String` → `risk=high`
- `certutil -decode` / `mshta` / `regsvr32 /i:http` → `risk=high`
- `agent.exec` 命令长度 > 200 字符 → `risk=high`
- 按 `;` `&&` `||` `|` 分段，任一段命中 → 整条 `risk=high`
- 写入系统目录 / 启动项 / 服务注册路径 → `risk=high`

**T3 的触发面单独定义，且必须比上面窄**（否则一切都回到确认）：只有
「磁盘擦除（`format` / `diskpart clean` / `dd` 写块设备）」「停用或卸载安全软件」
「目标不在 `allowed_hosts`」「单 run 跨主机 > `max_hosts`」四类。
### 6.7 熔断规则

原「连续 5 次失败」是伪信号：AI 枚举 5 个不存在的目录都返回非零，是目录不存在，不是 AI 出问题。

| 信号 | 阈值 |
|---|---|
| 相同命令（参数完全一致）重复执行 | 3 次 |
| 连续动作无任何状态变化 | 5 次 |
| 预算超限 | 见 6.2 |

非零退出码算 `observation`，不算 `failure`。

### 6.8 写锁模型

- 锁持有者可以是 `operator:<id>` 或 `ai_run:<id>`
- 操作员手动操作**自动持锁**（无感）
- AI 申请锁时操作员可拒绝；**操作员永远可抢占**
- 读操作不占锁

### 6.9 长任务句柄

现有 `agent.exec --wait` 超时 30 秒。AI 跑 5 分钟扫描会超时重试 → 三个扫描进程同时跑。

```
agent.exec --async        → {"task_id": "t-abc"}
agent.task status <id>    → running | done | failed
agent.task output <id>    → 增量输出
```

### 6.10 T2 免确认的补偿控制

原 T2 pending 队列随「T2 并入 T1」一起删除。替代品是三条，全部已在前面的小节里：

| 控制 | 位置 | 说明 |
|---|---|---|
| 范围声明 | §6.3 | 超范围直接拒绝；`allowed_hosts` 默认空 |
| 全量审计 | §6.11 | 一行一次调用，含 `risk` 与 `tier`，可按 `run_id` 回放 |
| `run kill` | §6.2 | 无确认、立即生效 |

**不做「事后批量确认」**：T2 已经免确认，再补一个审批面板等于把闸门装在被拆掉的门口。
T3 需要的是**事前**双确认，仍然保留。
### 6.11 审计落库（不是日志）

**T2 免确认后，这张表是唯一的控制凭证，不是可选的观测手段。**

```sql
-- 每行 = 一次工具调用
{run_id, seq, operator_id, tool, args_hash, args_redacted,
 tier, risk, decision, result_code, ts}
```

`args_redacted` 单独一列：命令原文要能看，密码 / 令牌要脱敏。脱敏规则写死在代码里
（`audit_redact.toml`），不许模型决定。

理由：日志 50 MB 轮转会覆盖掉，出事要能按 `run_id` 完整回放。

**验收标准**：随便给一个 `run_id`，导出的事件序列能逐步重建「谁在什么时候对哪台主机
做了什么、结果是什么」，不需要翻日志文件。
## 7. 工作量与里程碑

### 7.1 总量

| 组 | 内容 | 人日 |
|---|---|---|
| U1 | UDP 数据面 + 分片重组 + 8 帧 ring buffer | 4.0 |
| U2 | NACK + IDR 请求（1 RTT 退避） | 1.5 |
| U3 | FEC 组管理 + RS 编解码 + 接收端解码 | 2.5 |
| U4 | master 冻结渲染 + WebCodecs reset | 0.7 |
| U5 | 自适应码率 / 分辨率 + 编码器本地背压 | 2.0 |
| U6 | AES-256-CTR payload 级 + 计数器断言 | 0.5 |
| | **U 小计** | **11.2** |
| A1 | `screen_read` 低频版 | 1.5 |
| A2 | 策略引擎 + 范围声明 + 预算闸 + 熔断 + 写锁 + T3 双确认 | 6.0 |
| A3 | 审计落库（含 `risk` / `args_redacted` / 回放导出） | 1.5 |
| A4 | 命令输出处理 | 0.5 |
| A5 | 文件复制 / 移动工具面（协议与 agent 已存在，只补接口 + 测试） | 0.5 |
| A6 | 剪贴板：2610 编解码 + Windows agent + 工具面 | 1.5 |
| | **A 小计** | **11.5** |
| I1 | 2600 协议编解码 + VK 映射 + Windows `SendInput` 注入 | 3.0 |
| I2 | master 输入采集 + 8～16 ms 合批 + 全释放 + 联调 | 2.0 |
| | **I 小计** | **5.0** |
| | **Windows 合计（U + A + I）** | **27.7** |
| L0 / L1 / L2 | Linux 画面（见 §3.7） | 3.7 |
| L3 / L4 / L5 | Linux 输入注入 + 实测 | 2.5 |
| L6 | Linux X11 剪贴板 | 0.5 |
| | **Linux 小计** | **6.7** |
| | **总计** | **34.4** |

**rev3 相对 rev2 的算术**：恢复 I1 / I2（输入注入）+5.0；恢复 L3 / L4 +2.0。
净变化 `27.4 + 7.0 = 34.4`（Windows 22.7 → 27.7 / Linux 4.7 → 6.7）。

### 7.2 里程碑

| 里程碑 | 内容 | 人日 | 判定条件 |
|---|---|---|---|
| **M1 传输验证** | U1 + U2 + U3 | 8.0 | 200 ms RTT / 3% 丢包下，1080p30 连续 10 分钟无花屏，P 帧断链率 < 1% |
| **M2 Windows 实时画面（可看）** | + U4 + U5 + U6 | 11.2 | 操作员可实时观看 Windows 目标，延迟 < 300 ms；本阶段不带输入 |
| **M3 AI 闭环** | + A1–A4 | 20.7 | AI 完成一次真实处置 run，审计可按 `run_id` 回放 |
| **M4 输入控制闭环** | + I1 + I2 | 25.7 | master 鼠标 / 键盘可控制 Windows 目标；断开后无卡键；每次注入在审计表留行 |
| **M5 文件与剪贴板** | + A5 + A6 | 27.7 | AI 能复制 / 移动远端文件、读写纯文本剪贴板 |
| **M6 Linux** | + L0–L6 | 34.4 | Ubuntu 24.04 X11 会话 720p25 连续 10 分钟无花屏，画面与注入可用；Wayland 正确降级 |

**顺序固定**：`U1 → U2 → U3 → U4 → U5 → U6 → A1 → A2 → A3 → A4 → I1 → I2 → A5 → A6
→ L0 → L1 → L2 → L3 → L4 → L5 → L6`

M1 结束即可判定「UDP + FEC」路线成立与否。若 M1 不成立，后面全部推倒，所以先做 M1。
输入注入排在 M3 之后：先把「看 + 命令闭环」跑通，再上「动手」，出问题好定位。

### 7.3 依赖

| 依赖 | 用途 | 说明 |
|---|---|---|
| `reed-solomon-erasure` | FEC | 纯 Rust / SIMD，11 片编码 < 50 μs。**唯一新增 Rust 依赖** |
| `openh264` | Linux 编码 | 见 §3.3；构建风险需探针验证 |
| 无 | 其余 | AES / HKDF 用现有实现，UDP 用 `tokio::net::UdpSocket` |

---

## 8. 验收标准

### 8.1 传输

- [ ] 200 ms RTT / 3% 随机丢包，1080p30，连续 10 分钟，`dropped=0` 且无花屏
- [ ] 单包 > 1200 B 分片正确，`frag_cnt` 上限内可重组
- [ ] 乱序到达可重组（打乱注入测试）
- [ ] 重复包被丢弃不重复解码
- [ ] CTR 计数器唯一性断言在 debug 构建下生效

### 8.2 FEC

- [ ] 11 数据片 + 2 冗余，随机丢 2 片可完整恢复
- [ ] 丢 3 片时降级到 NACK，NACK 一轮内恢复
- [ ] 30 ms 超时触发解码而非无限等待

### 8.3 文件复制、剪贴板与输入注入

- [ ] `file_copy` / `file_move` 走 `CommandFs Copy=7 / Move=8`，远端文件确实落位
- [ ] 跨目录复制 100 MB 文件，进度可见、可取消
- [ ] 目标路径不存在时返回明确错误，不静默创建中间目录
- [ ] `clipboard_get` 读到纯文本，512 B 中文无乱码
- [ ] `clipboard_get` 遇到图片剪贴板返回 `UNSUPPORTED_FORMAT`，不挂起
- [ ] `clipboard_set` 写入后，远端记事本粘贴得到原文
- [ ] 超过 256 KiB 文本被截断且 `truncated=true`
- [ ] X11 下 `clipboard_set` 后 60 秒内外部程序可读，到期所有权释放
- [ ] `input_send` 单键（a–z / 0–9）在远端记事本逐字正确
- [ ] 组合键 `Ctrl+C` / `Ctrl+V` / `Alt+Tab` 正确，按下 / 抬起成对
- [ ] 鼠标绝对定位点击四角与中心，1080p 下落点误差 ≤ 2 px
- [ ] 滚轮上 / 下各 3 格，方向正确
- [ ] WS 断开或 2590 stop 后 500 ms 内收到「全释放」，目标机无卡键
- [ ] UAC 安全桌面 / 锁屏注入返回 `INJECT_DENIED`，不静默成功
- [ ] 每次 `input_send` 在审计表留一行，含 `op` 与归一化坐标 / 键位
- [ ] Linux：uinput 可用时注入生效；仅 XTEST 时仍生效；两者都不可用时返回 `UNSUPPORTED_PLATFORM`

### 8.4 Linux

- [ ] Ubuntu 24.04 X11 会话，720p25 连续 10 分钟
- [ ] Ubuntu 24.04 Wayland 会话，master 正确显示「实时流不可用」并降级到截图轮询
- [ ] X11 下剪贴板读 / 写双向可用
- [ ] Wayland 下剪贴板命令返回 `UNSUPPORTED_PLATFORM`，不静默失败
### 8.5 AI

- [ ] T1 变更类动作（杀进程 / 服务 / 注册表 / 计划任务 / 凭据 / 持久化 / 监听器 / 跨主机）直接执行，不产生确认请求
- [ ] 每一次 T1 动作在审计表留一行，含 `tier=T1` 与 `risk`
- [ ] 超出 `allowed_hosts` 的动作被拒绝，且审计记录 `decision=denied`
- [ ] T3 动作默认拒绝，双确认后执行
- [ ] 200 次动作后自动停止
- [ ] 审计表可按 `run_id` 完整回放一次 run
## 9. 明确不做

| 项 | 原因 |
|---|---|
| KCP | 视频走可靠有序 = 队头阻塞 |
| 可靠 lane 双人格 | 控制数据已有 TCP 通道，不需要第二条 |
| smartsr UDP 中继 | 有公网 IP 时不需要，没有时再议 |
| 剪贴板自动同步 / 文件剪贴板 / 图片剪贴板 | 泄露面大、复杂度高；只做显式纯文本读写 |
| 音频 / 文件拖拽 | 超出「精简」边界 |
| 多显示器 | v1 只采主屏 |
| Wayland 实时流 / Wayland 剪贴板 | 见 §3.2 / §3.5（授权弹窗自曝；剪贴板需外部进程） |
| AI 自主判断危险度 | 与「确定性判定」冲突 |
| RBAC 扩展 / 多方审批 / AI 独立账号 | 用户已定为操作员单方决定；§14 进一步裁到单人模式 |
| 重建 RustDesk hbbs / hbbr 中继 | 不做第二个 RustDesk；§14 说明为什么不需要 |
| 单进程合并 | §14 已裁决：个人使用保留独立 teamserver，不合并 |
| 公网 NAT 打洞协商 | v1 假设 agent 能主动发 UDP 建映射；P2P 列为可选后续 |
| AEAD / DPI 混淆 | 省 16 B/包；混淆不在威胁模型内 |
| 块 FEC | 复杂度不成比例 |

## 10. 风险登记

| # | 风险 | 影响 | 应对 |
|---|---|---|---|
| R1 | teamserver 无公网入口 | UDP 打不通，方案退回每帧 HTTP | **开工前必须确认**。没有则 +30 行打洞协商，或性能退回 v1 |
| R2 | `openh264` 在 musl 下编译失败 | Linux 编码阻塞 | 30 分钟探针；失败则切 gnu 构建（需用户签字） |
| R3 | MF 不支持 LTR / intra refresh | IDR 频率降不下来，FEC 参数翻倍 | 30 分钟探针枚举 `ICodecAPI` GUID。**若支持，本方案能显著变简单** |
| R4 | 突发丢包 > 16 片 | FEC 失效，画面卡住等 IDR | 降码率 + 降分辨率；不追求完全恢复 |
| R5 | 架构冲突（独立进程 vs 合并） | 后续里程碑要返工 | **已裁决（§14）**：个人使用保留独立 teamserver，不合并。冲突关闭 |
| R6 | AI 上游 hy3 池 503/401（`red-cell-c2-vh5jz`） | A2 无法开工 | **A2 前置必须先清** |
| R7 | master 审批面板真实链路未验证（`red-cell-c2-tvwrp`） | T3 确认不可靠 | A2 前置必须先清；T1 已免确认，不再依赖它 |
| R8 | Phantom 只能在 Linux 构建 | 本机无法验证 Linux 改动 | L1–L6 全部在 Ubuntu VM 上做 |
| R9 | 软件编码占满 CPU | 低端机器掉帧 | 默认 720p25，可用 `nice` / CPU 亲和性隔离采集编码线程 |
| R10 | **T2 免确认后被误触发** | 一次 run 可能批量杀进程 / 清凭据 | 范围声明默认空 + `max_hosts=1` + 审计回放 + `run kill`。这是设计取舍，不是缺陷 |
| R11 | X11 剪贴板所有权生命周期泄漏 | 进程挂掉后 selection 悬空 | 所有权线程带 60 秒 TTL；进程退出显式释放 |
| R12 | **GUI 点击可绕过命令审计** | AI 用 `input_send` 点掉确认框 / 点「允许」，命令本身干净但实际产生了变更 | 注入审计记 `op` + 归一化坐标 / 键位；master 对 `input_send` 单独高亮；T3 危险动作仍走双确认，不因「只是点一下」降级 |

## 11. 开工前置

### 11.1 必须用户拍板（阻塞）

1. **teamserver 是否有公网入口 IP？** 有 → agent 主动发 UDP 建映射即可；没有 → 需要打洞协商。
2. **部署模式（§14）**：已裁决为「保留独立 teamserver + 单人模式」，本项不再阻塞。
   若要改回单进程合并或纯 RustDesk 模式，需重新评估，M1–M2 不受影响。
3. **Linux 构建基线**：musl 保留还是改 gnu（取决于 R2 探针结果）。
4. **Linux 进 v1**：**已拍板 = 进**（2026-11-09）。Windows（27.7）+ Linux（6.7）同批交付，合计 34.4 人日；不做「先 Windows 后补 Linux」的拆分。
5. **剪贴板进 v1**：**已拍板 = 进**（2026-11-09）。范围按 §3.5 原样收窄：纯文本、按需 get / set、≤256 KiB；Linux 只做 X11，Wayland 返回 UNSUPPORTED_PLATFORM；不做自动同步、不做 PRIMARY、不做 INCR。代价 +2.0 人日（Windows 1.5 / Linux 0.5），总计 34.4。

### 11.2 30 分钟探针（不写代码，先测）

```bash
# 1. MF 是否支持 LTR / intra refresh —— 唯一可能让方案变简单的东西
#    在 mf_encoder_probe 里枚举 ICodecAPI 支持的 GUID，找：
#    CODECAPI_AVEncVideoMaxNumRefFrame / CODECAPI_AVEncVideoIntraRefresh
# 2. openh264 能否在 musl 下构建（在 Ubuntu VM 上）
cargo build --release -p phantom --target x86_64-unknown-linux-musl
```

### 11.3 代码基线检查

```powershell
cargo check -p specter --target x86_64-pc-windows-msvc
cargo check -p red-cell
cargo test -p common --lib -- --test-threads=1
```

### 11.4 落地时需同步修改的文档

| 文件 | 改法 |
|---|---|
| `AGENTS.md` Deferred 列表 | UDP 媒体通道从「v0.4 暂缓」改为「v1 启用，限单向视频平面，含 FEC」；屏幕控制从「只读」改为「可看可控」 |
| `docs/ROADMAP-v0.2.md` §5.3/5.4 | FEC 升级为 P0（公网场景）；reliable lane 仍为可选 |
| `master/src/lib/screenCapability.ts` | Linux 完成后把 `Phantom` 加入 `SCREEN_STREAM_AGENTS`，更新 `UNSUPPORTED_REASON` |
| `docs/SCREEN-STREAM-PROTOCOL.md` | 增加 §7「UDP 传输层」，说明 SCM1 帧头不变；增加输入注入 2600 小节 |
| `common/src/demon/commands.rs` | 新增 `CommandInput = 2600`、`CommandClipboard = 2610`；定义 `InputEvent` / `ClipboardOp { Get=1, Set=2 }` 与长度上限常量 |

## 12. 关键文件索引

| 路径 | 用途 |
|---|---|
| `common/src/demon/commands.rs:153` | `CommandScreenStream = 2590`；rev3 新增 `CommandInput = 2600`、`CommandClipboard = 2610` |
| `common/src/screen/input.rs` | **规划新增**：2600 协议编解码（事件批，最多 32 条） |
| `common/src/screen/input_keymap.rs` | **规划新增**：Windows VK → Linux `KEY_*` 静态映射表 |
| `common/src/screen/clipboard.rs` | **规划新增**：2610 协议编解码（`[op u8][len u32 BE][payload]`），两平台共用 |
| `common/src/demon/screen_queue.rs` | `ScreenFrameQueue`（容量 2，丢最旧），两平台共用 |
| `common/src/demon/screen_keyframe.rs` | `ScreenKeyframeThrottle`（250 ms 合并 + 5 s 兜底） |
| `docs/SCREEN-STREAM-PROTOCOL.md` | SCM1 帧头 26 字节；§3 平台中立字段表 |
| `docs/SCREEN-ENCODER-RESEARCH.md` | 编码器选型 + 背压模型 §2.5.6 |
| `agent/specter/src/screen/dxgi_capture.rs` | Windows 采集（复用） |
| `agent/specter/src/screen/mf_encoder.rs` | Windows 编码（需加背压） |
| `agent/specter/src/agent/screen_bridge.rs:35,43` | 2590 start/stop；目标 30 fps 节拍（采集阻塞 + 补差） |
| `agent/phantom/src/command/screenshot.rs:26` | Linux X11 截图（PNG，2510），可作为采集起点 |
| `agent/phantom/Cargo.toml` | 已有 `x11-dl` / `png` / `libc`；无编码器 |
| `master/src/pages/Screen.tsx` | 屏幕页（383 行，WebCodecs + 截图降级已就绪）；rev3 增加鼠标 / 键盘采集与 8～16 ms 合批，全部输入走 2600 |
| `master/src/lib/screenCapability.ts` | 家族能力白名单，Linux 完成后需改 |
| `master/src/lib/screenSnapshot.ts` | 2510 截图轮询（1 s 间隔），Linux Wayland 降级靠它 |
| `common/src/demon/commands.rs:288-301` | `DemonFilesystemCommand`：`Copy=7` / `Move=8`，文件复制已存在 |
| `agent/specter/src/dispatch/filesystem.rs:68-69` | Specter 的 `fs_copy` / `fs_move` 分发 |
| `agent/phantom/src/command/filesystem.rs:157-174` | Phantom 的 Copy / Move 实现 |
| `docs/AI-SIMPLE-PLAN.md` | 现行 AI 方案，A2 基线 |

## 13. 修正清单

### 13.1 第一轮逻辑复查（rev1）

| # | 原表述 | 修正 |
|---|---|---|
| 1 | 总工作量 ≈ 25 人日 | **算术错误**，`11.2 + 5.0 + 10.8 = 27.0`。Windows 27.0，Linux +6.2，合计 33.2 |
| 2 | 「加密后 DPI 只看到普通 UDP」 | 过度承诺。恒定包长 + 固定节拍 + 单向大流量仍然可识别为推流 |
| 3 | Linux 未纳入方案 | 补 §3。平台差异收敛到采集 / 编码 / 注入三处，传输层与 AI 层零重复 |
| 4 | master 能力白名单未提 | `screenCapability.ts` 硬编码 `["Specter"]`，Linux 完成后必须同步，否则界面仍显示「不支持」 |
| 5 | Wayland 未表态 | 明确不做，并写清三条理由；降级路径已有（截图轮询），只需 UI 文案 |
| 6 | Linux 构建环境未提 | Phantom 不在 `default-members`，Windows 上无法构建，Linux 工作必须在 VM 上做 |
| 7 | `openh264` 依赖风险未提 | 补 R2 风险 + 30 分钟探针 + 备用 gnu 方案 |
| 8 | 输入注入协议未说明坐标范围分叉 | 统一 0..65535，Linux 侧换算，协议不分叉 |
| 9 | 长任务 / 输出截断 / 混淆判定分散 | 收进 §6，与 A1–A4 编号对齐 |

### 13.2 第二轮范围变更（rev2）

| # | 原表述 | 修正 |
|---|---|---|
| 10 | 「硬骨头 2：输入注入也是要」，2600 协议 + I1/I2 共 5.0 人日 | rev2 曾**删除**。rev3 已恢复，见 §13.3 第 16 条；本节保留历史记录 |
| 11 | T2「人工确认（不阻塞）」+ pending 队列 | **并入 T1**，自动执行 + 全量审计。§6.10 整节改写为补偿控制；控制面只剩范围声明、审计、`run kill` |
| 12 | 审计 1.0 人日（可选观测） | **升为一等控制 1.5 人日**，新增 `risk` / `args_redacted` 列与 `run_id` 回放导出 |
| 13 | 文件复制未提 | **已有**：协议 `CommandFs Copy=7 / Move=8`（`common/src/demon/commands.rs:296-297`），Specter 在 `agent/specter/src/dispatch/filesystem.rs:68-69`，Phantom 在 `agent/phantom/src/command/filesystem.rs:157-174`。只缺工具面，0.5 人日 |
| 14 | 剪贴板列入「不做」 | **纳入 v1**，纯文本、按需、≤256 KiB、命令号 2610、不做自动同步。Windows 1.5 + Linux X11 0.5 = 2.0 人日 |
| 15 | 总计 33.2 人日 | rev2 为 27.4 人日（Windows 22.7 / Linux 4.7）。rev3 已回到 34.4，见 §13.3 第 18 条 |

### 13.3 第三轮范围变更（rev3，本轮）

| # | 原表述 | 修正 |
|---|---|---|
| 16 | 屏幕只读（rev2 §13.2 第 10 条） | **rev3 恢复**。用户澄清「只读是我已经完成的部分」，屏幕必须带控制。恢复 §3.4 输入注入、§5 命令号 2600、I1 / I2 共 5.0 人日、L3 / L4 共 2.0 人日 |
| 17 | §9 不做清单含「鼠标 / 键盘注入」 | **删除该行**，其余保留 |
| 18 | 总量 27.4 人日 | **34.4 人日**（Windows 27.7 / Linux 6.7）。相对 rev2 恢复 7.0 人日 |
| 19 | §10 R11「屏幕只读使 AI 无法操作 GUI」 | **删除**；新增 R12「GUI 点击可绕过命令审计」，应对为注入审计 + T3 双确认 |
| 20 | 部署模式未表态；`PLAN-MERGE-ENGINE` 冲突未裁决 | **新增 §14 裁决**：个人使用保留独立 teamserver，媒体面走 teamserver UDP；P2P 打洞延后；裁剪多操作员机制 |
| 21 | §11.4 / §12 写「2600 保留空号」 | **改为 `CommandInput = 2600`**；2610 仍为剪贴板 |
| 22 | 剪贴板是否进 v1 未定（§11.1 第 5 条阻塞） | **已拍板 = 进**：纯文本、按需、≤256 KiB；Linux 限 X11；不做自动同步。总计 34.4，命令号 2610 启用 |
| 23 | §11.1 第 4 条「Linux 是否进 v1」未定 | **已拍板 = 进**（2026-11-09）：Windows + Linux 同批交付，合计 34.4 人日；Linux 构建基线仍待 R2 探针（§11.1 第 3 条） |

---

## 14. 部署模式裁决（个人使用：独立 teamserver vs RustDesk 直连）

**结论：不是二选一。控制面保留独立 teamserver，媒体面才用 RustDesk 那套「UDP 直连」思路。**

| 面 | 选型 | 理由 |
|---|---|---|
| 控制面（会话 / 命令 / 文件 / 审计 / AI 工具面） | **独立 teamserver（保留 `red-cell` 进程，不合并）** | 免确认执行的前提是「可按 `run_id` 回放」。RustDesk 模式没有会话库、没有 loot、没有审计表；AI 一旦自主连续操作，出事无法复盘 |
| 媒体面（视频） | **v1 走 teamserver UDP 单端口**；P2P 打洞列为可选后续 | agent 本来就主动外连；VPS 有公网 IP 就能收 UDP。复用现有会话与密钥，不需要新增 hbbs / hbbr 子系统 |

**先纠正一个常见误解**：RustDesk 的「直连模式」并不是没有服务端。它仍然需要 `hbbs`
（信令 / ID 注册）和 `hbbr`（中继），公网部署还要域名与端口。所以「直接用 RustDesk 模式」
省不掉服务器，只是把「一个 teamserver」换成「两个 RustDesk 服务 + 一套别人的协议」。

### 14.1 什么时候才值得上 P2P 打洞

按 RTT 与部署位置判断，不按「听起来更先进」判断：

| 条件 | 选择 |
|---|---|
| VPS 与目标同区域，RTT ≤ 80 ms | **直连 teamserver UDP 足够，不要建 hbbs / hbbr** |
| VPS 跨境，RTT 常驻 150–250 ms | 可评估 P2P：先直连，打洞失败回落 teamserver UDP |
| 目标在 NAT 后且无法主动出网 | v1 不覆盖；需要额外的中继 / 协商，不在本轮范围 |

P2P 的增量成本（据推测，需按实际网络实测修正）：打洞协商 + 双路径切换 + 失败回落，约
**+6～8 人日**。它只优化最后一跳，不改变控制面，也不减少功能。**可以延后，且不影响 v1 验收。**

### 14.2 个人使用真正该裁剪的是多操作员机制

本项目的 teamserver 是**单进程单文件**，SQLite 落盘，没有外部依赖；个人使用时它不比
hbbs / hbbr 更重。真正的浪费在别处：

| 多操作员机制 | 个人使用处理 |
|---|---|
| RBAC 多行 / 角色矩阵 | 保留表结构，只留一行 `owner`；登录用本地 token 自动进入 |
| 多人审批 / 待确认面板 | 隐藏；T3 双确认降级为「本机弹窗 + 输入 `run_id` 确认」 |
| 操作员在线列表 / 抢占锁 UI | 保留写锁逻辑，界面不显示他人 |
| 审计里的 `operator_id` | 固定写 `owner`，字段保留便于以后扩展 |

结论：**保留独立 teamserver + 单人模式，比换架构省 6～8 人日，且保住审计与回放。**
换 RustDesk 模式省的是「运维一个进程」，丢的是「出事能复盘」——个人使用同样需要复盘，
因为 AI 免确认执行是主要风险源。

### 14.3 和 `PLAN-MERGE-ENGINE` 的关系

`docs/PLAN-MERGE-ENGINE-2026-11-08.md` 主张把 teamserver 合并进单进程 `c2-core`。
本节裁决：**个人使用不做合并。** 合并的收益是少一个进程，代价是拆掉现有的 REST / WS 边界、
审计写入点和 master 独立升级能力。v1 阶段不碰。

若以后确实要合并，前置条件是：§8 验收全绿、§10 风险表清空，且合并本身单独立项。

