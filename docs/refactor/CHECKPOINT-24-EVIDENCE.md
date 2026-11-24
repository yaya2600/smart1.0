# CHECKPOINT-24 实测证据表（Heron 工位）

> 采集时间：2026-11-23（Asia/Shanghai）
> 仓库：`D:\claude\smart1.0`，分支 `main`，HEAD `17d4420`
> 口径：行数一律 `(Get-Content -LiteralPath <f> -Encoding UTF8 | Where-Object { $_ -match '\S' }).Count`（非空行）；未跑 `cargo`、未用 `wc -l`、未扫二进制。
> 快照说明：并行工位仍在落码，本表是采集瞬间的实测值；`git status` 共 **84** 条（含本证据文件；不含本文件为 83 条）。采集期间 HEAD 由 `946dfca` 前进到 `17d4420`（并行工位提交了 `skills/smartlink-remote-ops/`）；20:48 起并行工位又落盘 `core/src/remote/sftp.rs`（未声明、不参与编译，行数在变）。

---

## 1. 改动清单（`git status --porcelain` 全量 84 条）

### 1.1 汇总

| 分组 | M | A | D | ?? | 小计 |
|---|---:|---:|---:|---:|---:|
| `core/` | 12 | 0 | 1 | 10 | 23 |
| `app/` | 3 | 0 | 0 | 2 | 5 |
| `master/` | 18 | 0 | 6 | 26 | 50 |
| `skills/` | 0 | 0 | 0 | 1 | 1 |
| `docs/` | 1 | 0 | 0 | 0 | 1 |
| 其他（仓库根 / migrations） | 2 | 0 | 0 | 2 | 4 |
| **合计** | **36** | **0** | **7** | **41** | **84** |

### 1.2 `core/`（23）

| 状态 | 路径 |
|---|---|
| M | `core/Cargo.toml` |
| M | `core/src/ai/agent_loop.rs` |
| M | `core/src/ai/knowledge.rs` |
| M | `core/src/ai/memory.rs` |
| M | `core/src/ai/mod.rs` |
| M | `core/src/ai/run.rs` |
| M | `core/src/ai/skill.rs` |
| M | `core/src/ai/tools/memory/mod.rs` |
| M | `core/src/ai/tools/mod.rs` |
| M | `core/src/ai/tools/runtime.rs` |
| M | `core/src/ai/tools/screen/mod.rs` |
| M | `core/src/lib.rs` |
| D | `core/src/ai/tools/screen/encode.rs` |
| ?? | `core/src/ai/mcp/` |
| ?? | `core/src/ai/perception.rs` |
| ?? | `core/src/ai/redact.rs` |
| ?? | `core/src/ai/tools/remote.rs` |
| ?? | `core/src/ai/tools/screen/decode.rs` |
| ?? | `core/src/ai/tools/skill.rs` |
| ?? | `core/src/image_encode.rs` |
| ?? | `core/src/remote/` |
| ?? | `core/tests/remote_input_encoding.rs` |
| ?? | `core/tests/remote_session_smoke.rs` |

### 1.3 `app/`（5）

| 状态 | 路径 |
|---|---|
| M | `app/src/core/boot/mod.rs` |
| M | `app/src/core/dispatch/mod.rs` |
| M | `app/src/core/mod.rs` |
| ?? | `app/src/core/dispatch/remote.rs` |
| ?? | `app/src/core/dispatch/skills.rs` |

### 1.4 `master/`（50）

| 状态 | 路径 |
|---|---|
| M | `master/package.json` |
| M | `master/pnpm-lock.yaml` |
| M | `master/src-tauri/Cargo.toml` |
| M | `master/src-tauri/src/commands/ai.rs` |
| M | `master/src-tauri/src/commands/mod.rs` |
| M | `master/src-tauri/src/lib.rs` |
| M | `master/src/App.tsx` |
| M | `master/src/components/Sidebar.tsx` |
| M | `master/src/index.css` |
| M | `master/src/lib/ai/chatStore/actions.ts` |
| M | `master/src/lib/ai/runApi.ts` |
| M | `master/src/lib/aiRun.test.ts` |
| M | `master/src/lib/commands.ts` |
| M | `master/src/pages/ai/chat/Composer.tsx` |
| M | `master/src/pages/ai/chat/index.tsx` |
| M | `master/src/pages/files/FileBrowser.tsx` |
| M | `master/src/pages/logs/LogPanel.tsx` |
| M | `master/src/pages/scripts/localScriptStore.ts` |
| D | `master/src/lib/navCounts.test.ts` |
| D | `master/src/lib/navCounts.ts` |
| D | `master/src/lib/useNavCounts.ts` |
| D | `master/src/pages/Knowledge.tsx` |
| D | `master/src/pages/Settings.tsx` |
| D | `master/src/pages/SystemInfo.tsx` |
| ?? | `master/src-tauri/src/commands/mcp.rs` |
| ?? | `master/src-tauri/src/commands/memory.rs` |
| ?? | `master/src-tauri/src/commands/remote.rs` |
| ?? | `master/src-tauri/src/commands/remote_session.rs` |
| ?? | `master/src-tauri/src/commands/remote_sftp.rs` |
| ?? | `master/src-tauri/src/commands/skills.rs` |
| ?? | `master/src/components/AiPanel/` |
| ?? | `master/src/components/remote/` |
| ?? | `master/src/lib/mcpApi.ts` |
| ?? | `master/src/lib/memoryApi.ts` |
| ?? | `master/src/lib/panel.ts` |
| ?? | `master/src/lib/remoteApi.ts` |
| ?? | `master/src/lib/sftpApi.ts` |
| ?? | `master/src/lib/skillsApi.ts` |
| ?? | `master/src/pages/ai/chat/ChatBody.tsx` |
| ?? | `master/src/pages/ai/distill/DistillTab.tsx` |
| ?? | `master/src/pages/ai/memory/` |
| ?? | `master/src/pages/ai/overview/AiOverviewPanel.tsx` |
| ?? | `master/src/pages/remote/` |
| ?? | `master/src/pages/settings/AboutTab.tsx` |
| ?? | `master/src/pages/settings/InterfaceTab.tsx` |
| ?? | `master/src/pages/settings/McpTab.tsx` |
| ?? | `master/src/pages/settings/ModelTab.tsx` |
| ?? | `master/src/pages/settings/SkillsTab.tsx` |
| ?? | `master/src/pages/settings/index.tsx` |
| ?? | `master/src/pages/settings/settings.css` |

### 1.5 `skills/`、`docs/`、其他

| 分组 | 状态 | 路径 |
|---|---|---|
| skills | 已跟踪 | `skills/smartlink-remote-ops/`（已于 `17d4420` 提交，不在未跟踪列表；`SKILL.md` 123 非空行） |
| docs | M | `docs/refactor/PLAN-V2-COMPLETE.md` |
| 其他 | M | `Cargo.lock` |
| 其他 | M | `Cargo.toml` |
| 其他 | ?? | `core/migrations/20261123090000_remote_targets.up.sql` |
| 其他 | ?? | `core/migrations/20261123090000_remote_targets.down.sql` |

### 1.6 全部 `D`（7 条，profile 拆除侧证）

| 路径 | 说明 |
|---|---|
| `core/src/ai/tools/screen/encode.rs` | 旧编码器删除（屏幕路径统一到 `image_encode.rs` + `perception`） |
| `master/src/lib/navCounts.test.ts` | 计数旁路测试删除 |
| `master/src/lib/navCounts.ts` | 导航计数模块删除 |
| `master/src/lib/useNavCounts.ts` | 计数 Hook 删除 |
| `master/src/pages/Knowledge.tsx` | 知识库独立页删除 |
| `master/src/pages/Settings.tsx` | 旧设置页删除（改 `pages/settings/` 页签） |
| `master/src/pages/SystemInfo.tsx` | 系统信息页删除（并入设置页） |

---

## 2. 行数表（非空行）

### 2.1 `core/src/remote/`（全部 `.rs`）

| 文件 | 非空行 |
|---|---:|
| `core/src/remote/mod.rs` | 25 |
| `core/src/remote/input.rs` | 978 |
| `core/src/remote/ssh.rs` | 339 |
| `core/src/remote/ssh_pty.rs` | 303 |
| `core/src/remote/ssh_pty/tests.rs` | 43 |
| `core/src/remote/session.rs` | 249 |
| `core/src/remote/targets.rs` | 244 |
| `core/src/remote/vault.rs` | 181 |
| `core/src/remote/rdp_registry.rs` | 341 |
| `core/src/remote/rdp/mod.rs` | 53 |
| `core/src/remote/rdp/client.rs` | 242 |
| `core/src/remote/rdp/error.rs` | 70 |
| `core/src/remote/rdp/frame.rs` | 81 |
| `core/src/remote/sftp.rs` | 419（20:49 实测；并行工位正在改写，行数在 419↔490 波动） |
| `core/src/remote/sftp/tests.rs` | **MISSING** |
| core/src/remote/rdp/transport.rs | **MISSING** |

> 漂移说明：`sftp.rs` 于 20:48 由并行工位落盘，但 `core/src/remote/mod.rs` 至今（20:49）没有 `pub mod sftp;`，该文件不参与编译；`sftp/tests.rs` 仍不存在，而 `sftp.rs` 末尾已写 `mod tests;`——一旦声明模块即会编译失败。

### 2.2 `core/src/ai/tools/`（全部 `.rs`）+ AI 本体

| 文件 | 非空行 |
|---|---:|
| `core/src/ai/tools/mod.rs` | 1606 |
| `core/src/ai/tools/api.rs` | 340 |
| `core/src/ai/tools/exec.rs` | 437 |
| `core/src/ai/tools/kill.rs` | 284 |
| `core/src/ai/tools/knowledge.rs` | 411 |
| `core/src/ai/tools/listener.rs` | 166 |
| `core/src/ai/tools/remote.rs` | 933 |
| `core/src/ai/tools/runtime.rs` | 363 |
| `core/src/ai/tools/skill.rs` | 44 |
| `core/src/ai/tools/transfer.rs` | 487 |
| `core/src/ai/tools/memory/mod.rs` | 268 |
| `core/src/ai/tools/memory/scope.rs` | 139 |
| `core/src/ai/tools/screen/mod.rs` | 275 |
| `core/src/ai/tools/screen/decode.rs` | 87 |
| `core/src/ai/tools/screen/encode.rs` | **MISSING（git 已 D）** |
| `core/src/ai/tools/workspace/mod.rs` | 162 |
| `core/src/ai/tools/workspace/edit.rs` | 81 |
| `core/src/ai/tools/workspace/read.rs` | 53 |
| `core/src/ai/tools/workspace/shell.rs` | 279 |
| `core/src/ai/tools/workspace/write.rs` | 38 |
| `core/src/ai/run.rs` | 3050 |
| `core/src/ai/agent_loop.rs` | 950 |
| `core/src/ai/skill.rs` | 1162 |

### 2.3 `app/src/core/dispatch/*.rs` + `app/src/core/mod.rs`

| 文件 | 非空行 |
|---|---:|
| `app/src/core/mod.rs` | 189 |
| `app/src/core/dispatch/mod.rs` | 372 |
| `app/src/core/dispatch/agents.rs` | 839 |
| `app/src/core/dispatch/credentials.rs` | 319 |
| `app/src/core/dispatch/jobs.rs` | 283 |
| `app/src/core/dispatch/listeners.rs` | 499 |
| `app/src/core/dispatch/loot.rs` | 484 |
| `app/src/core/dispatch/loot_ops.rs` | 153 |
| `app/src/core/dispatch/misc.rs` | 183 |
| `app/src/core/dispatch/payload.rs` | 770 |
| `app/src/core/dispatch/remote.rs` | 457 |
| `app/src/core/dispatch/skills.rs` | 66 |
| `app/src/core/dispatch/transfer.rs` | 476 |
| `app/src/core/dispatch/uploads.rs` | 386 |

### 2.4 `master/`（命令 / SFTP 前端 / 远程组件）

| 文件 | 非空行 |
|---|---:|
| `master/src-tauri/src/commands/remote.rs` | 222 |
| `master/src-tauri/src/commands/remote_session.rs` | 427 |
| `master/src-tauri/src/commands/remote_sftp.rs` | 110 |
| `master/src/lib/sftpApi.ts` | 48 |
| `master/src/pages/remote/sftp/sftp.css` | 74 |
| `master/src/pages/remote/sftp/SftpBrowser.tsx` | 186 |
| `master/src/pages/remote/sftp/SftpDialogs.tsx` | 224 |
| `master/src/pages/remote/sftp/SftpPane.tsx` | 25 |
| `master/src/pages/remote/sftp/useSftp.ts` | 245 |
| `master/src/components/remote/RdpCanvas.tsx` | 364 |
| `master/src/components/remote/SessionPane.tsx` | 202 |
| `master/src/components/remote/SessionTabs.tsx` | 76 |
| `master/src/components/remote/SshTerminal.tsx` | 168 |
| `master/src/components/remote/terminal.css` | 14 |
| `master/src/components/ui/status-bar*` | **MISSING（全仓无此组件，状态栏内联在 `App.tsx`）** |

### 2.5 `skills/*/SKILL.md`（6 个）

| 文件 | 非空行 |
|---|---:|
| `skills/smartlink-command-exec/SKILL.md` | 32 |
| `skills/smartlink-file-ops/SKILL.md` | 28 |
| `skills/smartlink-incident/SKILL.md` | 31 |
| `skills/smartlink-remote-ops/SKILL.md` | 123 |
| `skills/smartlink-screen/SKILL.md` | 25 |
| `skills/smartlink-triage/SKILL.md` | 30 |

### 2.6 `core/tests/*.rs`（13 个）

| 文件 | 非空行 |
|---|---:|
| `core/tests/callback_framing.rs` | 390 |
| `core/tests/ctr_offset_persistence.rs` | 632 |
| `core/tests/database.rs` | 114 |
| `core/tests/database_agents.rs` | 889 |
| `core/tests/database_common.rs` | 110 |
| `core/tests/database_listeners.rs` | 270 |
| `core/tests/database_loot.rs` | 497 |
| `core/tests/ecdh_conformance.rs` | 203 |
| `core/tests/ecdh_transport_reload.rs` | 273 |
| `core/tests/fixture_builder_validation.rs` | 346 |
| `core/tests/remote_input_encoding.rs` | 298 |
| `core/tests/remote_session_smoke.rs` | 175 |
| `core/tests/wire_replay.rs` | 582 |

---

## 3. 关键接线取证（`文件:行号` + 该行原文）

### 3.1 MCP 挂载

| 位置 | 原文 |
|---|---|
| `core/src/ai/agent_loop.rs:21` | `use crate::ai::McpHub;` |
| `core/src/ai/agent_loop.rs:128` | `fn build_tool_context<'a>(` |
| `core/src/ai/agent_loop.rs:131` | `mcp: Option<Arc<McpHub>>,` |
| `core/src/ai/agent_loop.rs:138` | `.with_mcp(mcp)` |
| `core/src/ai/agent_loop.rs:253` | `let mcp_hub = McpHub::current();` |
| `core/src/ai/agent_loop.rs:266` | `"MCP 中枢已挂载到 AI 工具上下文"` |
| `core/src/ai/agent_loop.rs:276` | `let tool_context = build_tool_context(operator, config, mcp_hub);` |
| `core/src/ai/agent_loop.rs:866` | `const MCP_TEST_TOOL: &str = "mcp__missing__ping";` |
| `core/src/ai/agent_loop.rs:868` | `async fn build_tool_context_mounts_mcp_hub_for_dispatch() {` |

### 3.2 `screen_read` / 读屏阶梯

| 位置 | 原文 |
|---|---|
| `core/src/ai/tools/mod.rs:64` | `pub const TOOL_SCREEN_READ: &str = "screen_read";` |
| `core/src/ai/tools/mod.rs:422` | `name: TOOL_SCREEN_READ.to_owned(),` |
| `core/src/ai/tools/mod.rs:1148` | `if name == TOOL_SCREEN_READ {` |
| `core/src/ai/tools/mod.rs:1163` | `TOOL_SCREEN_READ => screen::run(core, args, context.vision).await,` |
| `core/src/ai/tools/mod.rs:1372` | `"本 run 的 ... 已达上限 ... 次；读屏是低频动作，请改用 ..."`（限流提示） |
| `core/src/ai/tools/screen/mod.rs:23` | `mod decode;` |
| `core/src/ai/tools/screen/mod.rs:25` | `use decode::{decode_frame, parse_region, parse_rung};` |
| `core/src/ai/tools/screen/mod.rs:67` | `let frame = decode_frame(&captured)?;` |
| `core/src/ai/tools/screen/mod.rs:34` | `const STATUS_HINT: &str = "当前只返回状态，不含画面；要看画面请用 rung 2 或 3";` |
| `core/src/ai/tools/screen/mod.rs:36` | `const DIRTY_HINT: &str = "脏矩形为空表示本工具不做帧间比对；要看具体区域请用 rung 3 指定 region";` |

> 阶梯：rung 0/1 只回状态、不编码像素；rung 2 缩到长边 1024；rung 3 指定 region；rung 4（默认）按脏矩形并集裁剪（`screen/mod.rs:4-6,31-36`）。

### 3.3 KCP 屏幕通道

| 位置 | 原文 |
|---|---|
| `core/src/screen_udp.rs:31` | `use red_cell_common::transport::kcp::KcpSession;` |
| `core/src/screen_udp.rs:40` | `use crate::screen_udp_kcp_lane::{KCP_LANE_TICK_US, now_ms, try_take_kcp};` |
| `core/src/screen_udp.rs:225` | `/// None 表示这条 agent 目前只跑屏幕 lane。KCP 段头里没有 agent_id，` |
| `core/src/screen_udp.rs:227` | `kcp: Option<KcpSession>,` |
| `core/src/screen_udp.rs:404` | `// KCP lane：先抽干入站处理攒下的回包（ACK / 窗口通告），再` |
| `core/src/screen_udp.rs:600` | `/// KCP 段头只有 conv（由会话密钥派生），没有 agent_id，所以先线性扫描` |
| `core/src/screen_udp.rs:624` | `let session = KcpSession::from_session_id(&key);` |
| `core/src/screen_udp.rs:648` | `crate::screen_udp_kcp_dispatch::dispatch_kcp_message(data_plane, agent_id, &message)` |
| `core/src/screen_udp_kcp_lane.rs:15` | `//! 已知限制：KCP 段头只有 conv（由会话密钥派生），没有 agent_id，` |
| `core/src/screen_udp_kcp_lane.rs:28` | `pub(crate) const KCP_LANE_TICK_US: u64 = KCP_TICK_INTERVAL_MS as u64 * 1000;` |
| `core/src/screen_udp_kcp_lane.rs:35` | `pub(crate) fn try_take_kcp(datagram: &[u8]) -> Option<&[u8]> {` |
| `core/src/screen_udp_kcp_lane.rs:76` | `fn push_segment_is_recognised_as_kcp() {` |
| `core/src/screen_udp_kcp_lane.rs:84` | `fn screen_data_datagram_is_not_kcp() {` |
| `core/src/screen_udp_kcp_lane.rs:92` | `fn screen_idr_request_is_not_kcp() {` |

> 附：`core/src/screen_udp_kcp_dispatch.rs` 存在，154 非空行（KCP 完整消息派发）。

### 3.4 remote 命令臂（`app/src/core/dispatch/remote.rs`）

| 行号 | 匹配臂 |
|---|---|
| 51 | `"remote.list_targets" => list_targets(core).await,` |
| 52 | `"remote.ssh_exec" => ssh_exec(core, params).await,` |
| 53 | `"remote.target_upsert" => target_upsert(core, params).await,` |
| 54 | `"remote.target_delete" => target_delete(core, params).await,` |
| 55 | `"remote.ssh_open" => ssh_open(core, params).await,` |
| 56 | `"remote.ssh_read" => ssh_read(core, params).await,` |
| 57 | `"remote.ssh_write" => ssh_write(core, params).await,` |
| 58 | `"remote.ssh_resize" => ssh_resize(core, params).await,` |
| 59 | `"remote.ssh_close" => ssh_close(core, params).await,` |
| 60 | `"remote.session_close" => session_close(core, params).await,` |
| 62 | `"remote.session_list" => session_list(core),` |

> 共 11 条；**没有** `remote.sftp_*` 分支。

### 3.5 skill 读写工具

| 位置 | 原文 |
|---|---|
| `core/src/ai/tools/mod.rs:116` | `pub const TOOL_SKILL_LIST: &str = "skill_list";` |
| `core/src/ai/tools/mod.rs:118` | `pub const TOOL_SKILL_READ: &str = "skill_read";` |
| `core/src/ai/tools/mod.rs:120` | `pub const TOOL_SKILL_WRITE: &str = "skill_write";` |
| `core/src/ai/tools/mod.rs:122` | `pub const TOOL_SKILL_DELETE: &str = "skill_delete";` |
| `core/src/ai/tools/mod.rs:954` | `name: TOOL_SKILL_LIST.to_owned(),` |
| `core/src/ai/tools/mod.rs:964` | `name: TOOL_SKILL_READ.to_owned(),` |
| `core/src/ai/tools/mod.rs:979` | `name: TOOL_SKILL_WRITE.to_owned(),` |
| `core/src/ai/tools/mod.rs:998` | `name: TOOL_SKILL_DELETE.to_owned(),` |
| `core/src/ai/tools/mod.rs:1189` | `TOOL_SKILL_LIST => skill::run_list(core).await,` |
| `core/src/ai/tools/mod.rs:1192` | `TOOL_SKILL_DELETE => skill::run_delete(core, args).await,` |
| `core/src/ai/tools/mod.rs:1608` | `fn definitions_include_skill_tools() {` |
| `core/src/ai/tools/runtime.rs:125` | `SkillList,` |
| `core/src/ai/tools/runtime.rs:129` | `SkillRead {` |
| `core/src/ai/tools/runtime.rs:136` | `SkillWrite {` |
| `core/src/ai/tools/runtime.rs:143` | `SkillDelete {` |
| `app/src/core/dispatch/mod.rs:19` | `mod skills;` |
| `app/src/core/dispatch/mod.rs:136` | `| CoreCommand::SkillDelete { .. }) => skills::dispatch(self, cmd).await,` |

### 3.6 侧栏六项（`master/src/App.tsx:33` 起 `ROUTE_BY_KEY`）

| 导航键 | 路由 |
|---|---|
| `overview` | `/` |
| `remote` | `/remote` |
| `listener` | `/listeners` |
| `payload` | `/payloads` |
| `loot` | `/loot` |
| `settings` | `/settings` |

> `logs: "/logs"`、`scripts: "/scripts"` 仍保留为深链，不占主导航（`App.tsx:40-44`）。

### 3.7 profile 拆除（`git status` 的 `D`）

| 路径 | 说明 |
|---|---|
| `master/src/pages/Knowledge.tsx` | 知识库页删除 |
| `master/src/pages/Settings.tsx` | 旧设置页删除 |
| `master/src/pages/SystemInfo.tsx` | 系统信息页删除 |
| `master/src/lib/navCounts.ts` | 计数模块删除 |
| `master/src/lib/navCounts.test.ts` | 计数测试删除 |
| `master/src/lib/useNavCounts.ts` | 计数 Hook 删除 |

---

## 4. 一致性矛盾表（PLAN 原文 vs 代码实测）

| # | 主题 | PLAN 原文 | 代码实测（`文件:行号`） | 结论 |
|---|---|---|---|---|
| 1 | **SFTP 接线** | `PLAN-V2-COMPLETE.md:2321` D-5：「SFTP 未做」/ 进行中 | `core/src/remote/sftp.rs` 已落盘（20:48，419 行，仍在改写中）但 `core/src/remote/mod.rs` 无 `pub mod sftp;`，不参与编译；`app/src/core/mod.rs:77/79/81/86/91` 只有 `remote`/`remote_targets`/`remote_vault`/`remote_pty`/`remote_rdp`，无 `remote_sftp`；`master/src-tauri/src/lib.rs:383-401` 注册 17 条 remote 命令，**无 `remote_sftp_*`**；`master/src-tauri/src/commands/remote_sftp.rs:5` 注释「`lib.rs` **不注册**这 6 条命令」，`:22` `const NOT_WIRED: &str = "SFTP 后端未接线：core.remote_sftp 尚未提供";`，`:47-120` 六个函数全部 `Err(not_wired())`；前端 `master/src/lib/sftpApi.ts:26` 调用 `CMD.remoteSftp*`（`commands.ts:179-189`）→ 运行期 invoke 未注册命令必失败 | **未接线，属实**；但 `core/src/remote/` 目录与整页 SFTP UI 已存在，易被误读为已完成 |
| 2 | **RDP 真协议** | `PLAN-V2-COMPLETE.md:2323` D-7：「IronRDP 真取帧未通」 | `core/src/remote/rdp/mod.rs:10`：「当前提交是骨架：TCP 建连与输入编码已经真实执行，RDP 协商与像素解码在下一版接入」；`core/src/remote/rdp/client.rs:4`：「协商在下一版接入」；`core/src/remote/rdp/transport.rs` **MISSING** | **一致**；不得在任何台账里标「IronRDP 已集成」 |
| 3 | **UI 状态栏** | `PLAN-V2-COMPLETE.md:2295` B12：「状态栏=运行日志已落 `App.tsx:132`」 | `master/src/components/ui/status-bar*` **MISSING**；`StatusBar` 是 `App.tsx:71` 的内联函数，`:318` 渲染；`App.tsx:132` 实测是按钮文案 `运行日志` | 说法本身成立，但**没有独立组件文件**；按文件清单核验会显示 MISSING |
| 4 | **工具总数** | `core/src/ai/tools/mod.rs:7` 注释：「工具面固定 **34** 个」 | 实测 `name: TOOL_` = **34**、`ToolDefinition` = **34**、`pub const TOOL_` = **34** | **一致，非矛盾**（记录以关闭该问题） |
| 5 | **skill 四工具挂载** | `PLAN-V2-COMPLETE.md:2303` C2 标「已完成」 | 已接线：`app/src/core/dispatch/mod.rs:19` + `:136` 分支 → `dispatch/skills.rs`（66 行）；`tools/mod.rs:116-122/954-998/1189-1192`；`runtime.rs:125/129/136/143` | **一致**；先前「skill 工具未挂」的疑点已被并行工位修复，`dispatch/skills.rs` 仍为未跟踪文件 |

> 补充观察（非 PLAN 冲突）：`master/src-tauri/src/commands/mod.rs:25/26/27` 同时 `pub mod remote; remote_session; remote_sftp;`，但 `lib.rs` 只注册前两个模块的 17 条命令，SFTP 模块处于「编译在、未注册」状态。

---

## 5. 本次执行命令清单

```powershell
git status --porcelain
(Get-Content -LiteralPath <f> -Encoding UTF8 | Where-Object { $_ -match '\S' }).Count   # 全部行数
Get-ChildItem -Recurse -File <dir> -Filter *.rs                                          # 枚举 remote/tools/tests
Select-String -LiteralPath <f> -Pattern <正则>                                           # 全部 文件:行号 取证
Get-ChildItem -Directory skills | ForEach-Object { $_.Name }
```

- 未执行：`cargo build/check/test`（避免抢 `target` 锁）、`wc -l`、二进制扫描。
- 未修改任何既有文件；本文件为唯一新增产物。
