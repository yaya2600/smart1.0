# SmartLink 单进程重构方案（v1，已被 v2 替代）

> **v2 架构已落地**：见 [ARCH-V2-RUSTDESK.md](./ARCH-V2-RUSTDESK.md)。
> 本文档保留作历史参考，分层与 crate 布局以 v2 为准。

## 决策（用户已拍板）

- **单进程**：teamserver + master 合并成一个 SmartLink.exe，无跨进程通信。
- **单机单用户**：砍鉴权/RBAC/多 operator/audit webhook/service bridge。
- **PyO3/Python 插件砍**：-30 MB 体积，桌面 app 不需要动态脚本扩展。
- **client-cli 砍**：AI 编程助手不再独立连 C2，AI 副驾驶内置在 master。
- **AI 功能全留并加强**：run/memory/agent_loop/knowledge/confirm/provider/tools 全部搬进 core/ai/。
- **agent 通道保留**：mini-Axum 只给 agent 回连用（/havoc + external listener 路径），绑外部端口。

## 砍掉清单（teamserver 15.3 万行 → core 8-9 万行）

| 模块 | 行数占比 | 处理 |
|---|---|---|
| api/ (REST 30+ 文件) | ~35% | 砍，换成 Tauri command |
| websocket/ (operator WS) | ~8% | 砍，换 EventBus→tauri::emit |
| auth/ + rbac/ + rate_limiter | ~8% | 砍 |
| mcp/ + mcp_stdio | ~2% | 砍 |
| plugins/ + PyO3 | ~3% | 砍 |
| metrics/ Prometheus | ~1% | 砍 |
| webhook/ + service/ ServiceBridge | ~3% | 砍 |
| audit/ | ~4% | 砍到最小（只留本地 SQLite 写入） |
| corpus_capture | ~1% | 砍（测试专用） |

## 保留清单（搬进 core/）

- database/、agents/、agent_liveness/、agent_events.rs、events.rs
- listeners/（砍 external bridge 路径）
- demon/、dispatch/、sockets/
- payload_builder/
- screen_stream.rs、screen_udp.rs、image_format.rs
- ai/ 整个目录（run/memory/agent_loop/knowledge/skill/confirm/provider/tools/kb）
- ai-core/ crate 不动
- shutdown.rs、logging/、normalize.rs

## 新目录结构

```
core/                      # 新 crate：业务核心
  Cargo.toml
  src/
    lib.rs                 # pub struct SmartLinkCore
    database/
    agents/
    listeners/
    demon/
    dispatch/
    payload_builder/
    screen/
    sockets/
    ai/                    # 从 teamserver/src/ai/ 整树搬
    events.rs
    shutdown.rs

agent-callback/           # 新 crate：agent 回连 HTTP server
  Cargo.toml
  src/
    lib.rs                 # build_agent_router(core) -> axum::Router

master/src-tauri/src/
  lib.rs                   # Tauri Builder + setup 起 core + agent HTTP
  commands/                # 新：每个原 REST endpoint 变 Tauri command
    sessions.rs files.rs listeners.rs payloads.rs system.rs ai.rs
  events.rs                # EventBus -> tauri::emit 桥
```

砍：teamserver/ 整个目录、client/ (egui 旧 GUI)、client-cli/。

## 阶段拆解（15-20 工作日）

- P1 (4-5d) 抽 core crate：database + agents + ai 先搬，cargo build 通过
- P2 (2-3d) 砍 REST/auth/ws/pyo3/plugins/metrics/webhook/service
- P3 (1-2d) agent-callback crate：/havoc + external listener 独立
- P4 (4-5d) Tauri commands 桥（含 AI commands）
- P5 (1-2d) EventBus -> emit（含 ai:event）
- P6 (1-2d) 屏幕流改造：WSS 代理 → Tauri channel
- P7 (2-3d) E2E 测试 + Tauri bundle（目标 ≤ 80 MB）

