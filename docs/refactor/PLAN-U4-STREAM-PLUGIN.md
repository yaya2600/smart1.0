# U4 屏幕流插件试点接口（2027-01-02）

## 范围

本阶段只迁**采集 + 编码**，不迁传输、会话调度、UDP/KCP 与生命周期：

- Agent 仍负责 `2590` 启停、UDP/KCP、FEC/NACK、帧率节拍、错误恢复和键鼠/剪贴板实时通道。
- 插件 `screen-capture`（物理 DLL：`specter_screen_capture_plugin.dll`，资产槽：`screen-capture`）
  仅在宿主显式请求时创建/复用 Windows `ScreenStreamer`，并返回 `ScreenFrame::encode()` 字节。
- 插件失败时宿主明确报错，不静默假装采集成功；现有原生实现仍作为回退基线。

## 控制协议（复用 `CommandNet` 2100，避免引入新命令号）

| 子命令 | 方向 | 载荷 | 回包 |
|---:|---|---|---|
| 20 | host → plugin | `[width_hint u32][max_height u32][monitor u32][fps u32]` | `[20 u32][width u32][height u32]` |
| 21 | host → plugin | `[]` | `[21 u32][frame_count u32][encoded_frame_bytes...]` |
| 22 | host → plugin | `[]` | `[]`（停止并释放采集器） |

- 帧字节格式与现有 `ScreenFrame::encode()` 完全一致，core 可直接复用帧解析/重组逻辑；
  21 的 `frame_count` 为 0 表示本拍无新帧，不是错误。
- 插件回调仍走 `CommandNet`，core 按 20/21/22 分类解析并生成 `AgentResponse` 事件；
  21 的二进制帧载荷按现有 2590 回调格式交给帧通道处理（后续接线）。
- 非 Windows 返回 `unsupported`，所有参数做上界/越界校验。

## 生命周期与加载确认

- 插件 manifest 名 `screen-capture`，ABI 版本仍为 1，命令仍为 `CommandNet`。
- 宿主 `plugin::ensure_screen_capture()` 负责加载确认：缺资产或 manifest 错误直接返回可读错误。
- 插件全局互斥保护单例 `ScreenStreamer`；`22` 或 `specter_plugin_shutdown` 释放。

## 后续阶段

1. 本阶段：插件 DLL、core 解析、host 加载门禁与单测（不切换默认屏幕流）。
2. 试点接线（已落地，默认关闭）：`SpecterConfig.memory_execute = 1` 复用 `MemoryExecute`
   配置键启用 `screen-capture` 内联采集；仅当没有 UDP 加速通道时进入插件分支，
   插件加载或初始化失败即返回错误而不静默回退。`pump_and_send_screen` 对插件返回的
   字节逐个 `ScreenFrame::decode()` 后按现有 TCP 2590 回调发送。仍需验证本机回环推流、
   键鼠/剪贴板联动、断流/重连与失败回退。
3. 稳定后再迁调度/UDP/KCP，并通过真实推流 soak、静态门、release 与 Agent/插件/总字节报告。
