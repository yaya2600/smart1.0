# SmartLink 项目状态（M1 进行中）

> 更新：2026-11-09
> 依据：`docs/PLAN-SMARTLINK-V1.md` §7（557–605 行）、`docs/SCREEN-STREAM-PROTOCOL.md` §10–§12
> 说明：负责人一栏统一写「并行 agent / 待指定」，本文不编造人名。

## 1. 模块进度

| 模块 | 状态 | 负责人 | 备注 |
|---|---|---|---|
| `common/src/screen/udp_header.rs` | 已完成 | 并行 agent / 待指定 | 18 字节头编解码、分片范围计算、CTR nonce（`9952711`） |
| `common/src/screen/crypto.rs` | 已完成 | 并行 agent / 待指定 | AES-256-CTR + HKDF 密钥派生，仅加密 payload（`517b659`） |
| `common/src/screen/fec.rs` | 已完成 | 并行 agent / 待指定 | GF(256) + RS 编解码 + 丢包自适应；P `RS(11,2)` / I `RS(104,21)`（`741e029`） |
| `common/src/screen/reassembly.rs` | 已完成 | 并行 agent / 待指定 | 分片重组、30 ms 解码时限、200 ms 丢弃、NACK 提示（`741e029`） |
| `common/src/screen/ring_buffer.rs` | 已完成 | 并行 agent / 待指定 | 8 帧重传环形缓冲（`741e029`） |
| `common/src/screen/keepalive.rs` | 已完成 | 并行 agent / 待指定 | 10 秒心跳、30 秒判死（`9dd38cd`） |
| `common/src/screen/channel.rs` | 已完成 | 并行 agent / 待指定 | 通道状态机 + NACK + IDR 请求（`eaa1dc3` / `fe9d729`） |
| `common/src/screen/transport.rs` | 已完成 | 并行 agent / 待指定 | 时钟换算 + 单拍推进 + 收包缓冲常量（`92282b6`） |
| `teamserver/src/screen_udp.rs` | 已完成 | 并行 agent / 待指定 | UDP 监听与通道派发（`a149a24`）；端口配置化、端点公告与健康接口字段（`86eff41`） |
| Specter UDP 发端 | 已完成（待 E2E 联调） | 并行 agent / 待指定 | `agent/specter/src/agent/screen_bridge.rs` 解析 2590 扩展端点（host + port）；`agent/specter/src/agent/screen_udp.rs` 完成 UDP 发端（分片发送、NACK 重传、IDR 请求、保活）。单测已绿，尚未接真实 200 ms RTT 链路 |
| Phantom | 未开始 | 并行 agent / 待指定 | 现有 2510 单张截图；Linux 屏幕流排在 M6 |
| master UI 屏幕页 | 部分完成 | 并行 agent / 待指定 | `Screen.tsx`、`screenCapability.ts`、`screenStreamCommand.ts`、`useServerStatus.ts` 已接入 UDP 端点（`6c43dc2`）；UDP 端到端联调未做 |
| M1 验收 | 未完成 | 并行 agent / 待指定 | 代码侧齐了（common + teamserver + Specter 发端）；仅缺真实 200 ms RTT / 3% 丢包下 1080p30 连续 10 分钟联调与长稳 |

## 2. 里程碑与人日

数字直接取自 `docs/PLAN-SMARTLINK-V1.md` 557–605 行；人日为累计值。

| 里程碑 | 内容 | 累计人日 | 判定条件 |
|---|---|---|---|
| M1 传输验证 | U1 + U2 + U3 | 8.0 | 200 ms RTT / 3% 丢包下，1080p30 连续 10 分钟无花屏，P 帧断链率 < 1% |
| M2 Windows 实时画面（可看） | + U4 + U5 + U6 | 11.2 | 操作员可实时观看 Windows 目标，延迟 < 300 ms；本阶段不带输入 |
| M3 AI 闭环 | + A1–A4 | 20.7 | AI 完成一次真实处置 run，审计可按 `run_id` 回放 |
| M4 输入控制闭环 | + I1 + I2 | 25.7 | master 鼠标 / 键盘可控 Windows 目标；断开无卡键；每次注入在审计表留行 |
| M5 文件与剪贴板 | + A5 + A6 | 27.7 | AI 能复制 / 移动远端文件、读写纯文本剪贴板 |
| M6 Linux | + L0–L6 | 34.4 | Ubuntu 24.04 X11 会话 720p25 连续 10 分钟无花屏，画面与注入可用；Wayland 正确降级 |

## 3. 工作量分解

| 组 | 内容 | 人日 |
|---|---|---|
| U 小计 | U1 UDP 数据面 + 分片重组 + 8 帧 ring buffer；U2 NACK + IDR 请求；U3 FEC 组管理 + RS 编解码 | 11.2 |
| A 小计 | A1 `screen_read`；A2 策略引擎；A3 审计落库；A4 命令输出；A5 文件工具面；A6 剪贴板 | 11.5 |
| I 小计 | I1 2600 协议 + VK 映射 + Windows 注入；I2 master 输入采集与联调 | 5.0 |
| Windows 合计 | U + A + I | 27.7 |
| Linux 小计 | L0–L6 | 6.7 |
| **总计** | — | **34.4** |

## 4. 剩余工作与顺序

- **当前卡点**：M1 验收未完成；Specter UDP 发端实现中，端到端链路尚未跑通。
- **M1 验收完成后的剩余量**：`34.4 - 8.0 = 26.4` 人日（M2–M6）。
- **固定顺序**：`U1 → U2 → U3 → U4 → U5 → U6 → A1 → A2 → A3 → A4 → I1 → I2 → A5 → A6 → L0 → L1 → L2 → L3 → L4 → L5 → L6`。
- **M1 是路线闸门**：M1 不成立则 UDP + FEC 方案整体推倒，后续里程碑不启动；因此先做 M1。
- **输入注入排在 M3 之后**：先跑通「看 + 命令闭环」，再上「动手」，便于定位问题。