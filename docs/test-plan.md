# SmartLink — 手动测试计划

本文件是 SmartLink v2（单进程 `SmartLink.exe`）的操作员手动验收清单。按编号顺序执行，
记录实际结果并标记 **PASS** / **FAIL**。除标注依赖的章节外，各章可独立执行。

UI 术语约定：Toast 三色 = 绿（info，成功/进展）、黄（warn，注意但不阻断）、红（error，失败）。
核心层错误通过 IPC command 返回值 + 红 toast 呈现，不再有 HTTP 状态码这一层。

---

## 前置条件

| 项 | 说明 |
|---|---|
| 构建产物 | `cargo build --release` 得到 `target/release/SmartLink.exe`（cargo bin 目标名即 SmartLink） |
| 配置文件 | `profiles/havoc.yaotl`（或自定义 `.yaotl`），TLS 证书由用户自备 |
| 测试机 | Ubuntu Desktop（最新 LTS）记作 `linux-test`；Windows 11 记作 `windows-test` |
| Demon 二进制 | Windows 目标预编译的 Demon `.exe` |
| Phantom 二进制 | `agent/phantom/` 内 `cargo build --release --target x86_64-unknown-linux-musl` |
| Specter 二进制 | `agent/specter/` 内 `pwsh -File build-msvc-static.ps1` |
| 端口检查 | 主机侧可用 `ss` / `netstat` |
| 账号 | 单机单用户，无登录、无角色，启动即用 |

---

## 1. 监听器

> 目标：HTTP 监听器全生命周期、TLS、端口占用。DNS / SMB / external 已砍，不在验收范围。

### 1a. HTTP 监听器

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 1.1 | 监听器页 → 新建，名称 `http-test`、类型 `Http`、端口 `8080`、绑定 `0.0.0.0` | 列表出现该监听器，状态 `Stopped` |
| 1.2 | 启动 `http-test` | 状态变 `Online`，绿 toast |
| 1.3 | 主机执行 `ss -tlnp \| grep 8080` | 8080 处于 LISTEN |
| 1.4 | `curl -s http://localhost:8080/` | 有 HTTP 响应（任意状态码，不得 connection refused） |
| 1.5 | 停止 `http-test` | 状态变 `Stopped` |
| 1.6 | 停止后再查 `ss -tlnp \| grep 8080` | 8080 不再 LISTEN |
| 1.7 | 删除 `http-test` | 列表不再出现该条目 |

### 1b. HTTP 监听器 — TLS

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 1.8 | 新建 HTTP 监听器，TLS 证书/私钥指向 `profiles/havoc.tls.crt` 与 `profiles/havoc.tls.key` | 创建成功，状态 `Stopped` |
| 1.9 | 启动后 `curl -sk https://localhost:<port>/` | 有 HTTP 响应，无 TLS 握手错误 |
| 1.10 | `openssl s_client -connect localhost:<port> -showcerts` | 证书 CN 与 profile 证书一致 |
| 1.11 | 停止并删除该监听器 | 端口释放，列表干净 |

### 1c. 重复与冲突

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 1.12 | 两个 HTTP 监听器绑同一端口，先后启动 | 第二次启动报错（红 toast），端口只归第一个监听器 |
| 1.13 | 运行中直接删除监听器 | 先停止后删除，端口释放 |

---

## 2. Payload 生成

> 目标：每种架构 × 格式组合都产出合法文件。

| # | 架构 | 格式 | 步骤 | 预期结果 | 结果 |
|---|------|------|------|---------|------|
| 2.1 | x64 | Exe | Payload 页 → 选 `http-test` / x64 / Exe → 构建 | 任务完成；下载文件带 `MZ` 头 |
| 2.2 | x86 | Exe | 同上，架构改 x86 | 合法 32 位 PE |
| 2.3 | x64 | Dll | 格式改 Dll | 合法 PE DLL，`file` 识别为 DLL |
| 2.4 | x86 | Dll | x86 + Dll | 合法 32 位 PE DLL |
| 2.5 | x64 | Shellcode | 格式改 Shellcode | 构建成功；二进制块，无 PE 头 |
| 2.6 | x86 | Shellcode | x86 + Shellcode | 二进制块 |
| 2.7 | x64 | StagedShellcode | 格式改 StagedShellcode | 构建成功；二进制块 |
| 2.8 | x64 | RawShellcode | 格式改 RawShellcode | 构建成功；二进制块（仅 x64 有 DllLdr） |
| 2.9 | x86 | RawShellcode | x86 + RawShellcode | **报错**：x86 raw shellcode 不支持，不产出文件 |
| 2.10 | — | 非法架构 | 架构填 `arm64` | 构建错误（红 toast），不产出文件 |
| 2.11 | — | 非法格式 | 格式填 `bogus` | 构建错误或参数错误 |
| 2.12 | — | 缓存列表 | 打开 Payload 列表 | 每条含 `id`、`arch`、`format`、`listener` |
| 2.13 | — | 下载缓存件 | 选中 2.1 的产物下载到 `/tmp/test.exe` | 文件写入成功，sha256 与构建产物一致 |

---

## 3. Agent 上线

> 目标：Phantom 与 Demon（及 Specter）上线并出现在会话视图。

### 3a. Linux — Phantom

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 3.1 | 启动 HTTP 监听器（443 或 8080） | 监听器 `Online` |
| 3.2 | 把 Phantom 二进制拷到 `linux-test` | 文件存在 |
| 3.3 | 在 `linux-test` 执行 `./phantom --server <主机IP>:<端口>` | 进程启动，不立即崩溃 |
| 3.4 | 10 秒内查看会话视图 | 出现新条目，`os: Linux`，hostname 与目标一致 |
| 3.5 | 打开该会话详情 | 返回 `arch`、`pid`、`user`、`internal_ip`、`external_ip`、`sleep`、`jitter` |
| 3.6 | 等待一个 sleep 周期 | `last_seen` 在 `sleep + jitter` 秒内刷新 |

### 3b. Windows — Demon

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 3.7 | 把 Demon `.exe` 拷到 `windows-test` | 文件存在 |
| 3.8 | 在 `windows-test` 执行 Demon `.exe` | 进程启动 |
| 3.9 | 10 秒内查看会话视图 | 出现新条目，`os: Windows`，hostname 一致 |
| 3.10 | 打开该会话详情 | OS / 架构元数据正确 |
| 3.11 | 查看日志页 | 出现 `agent_registered` 日志行 |
| 3.12 | Linux 与 Windows 同时在线 | 会话视图同时显示两条，互不覆盖 |

---

## 4. 命令下发

> 前置：§3 至少一个在线 agent（标 Linux / Windows 的用例需对应目标）。

### 4a. Shell 执行

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.1 | 终端视图选 `<linux-id>`，执行 `id`，等待回显 | 输出含 `uid=` |
| 4.2 | 终端视图选 `<win-id>`，执行 `whoami` | 输出含 `DOMAIN\user` 或 `hostname\user` |
| 4.3 | 执行 `sleep 30`，等待超时设 5 秒 | 报超时（红 toast），不挂死界面 |
| 4.4 | 命令留空直接提交 | 提示参数错误，不生成任务 |

> 去向：命令构造、任务状态机、超时与空参校验由 Rust 单测覆盖
> （`app/src/core/dispatch/*.rs` 10 个文件共 83 条：agents 4 / credentials 7 / jobs 9 /
> listeners 11 / loot 10 / misc 4 / mod 7 / payload 13 / transfer 9 / uploads 9）。
> 本章只验 UI → IPC → agent 的真实链路。

### 4b. 文件系统

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.5 | `<linux-id>` 执行 `ls /tmp` | 返回目录列表 |
| 4.6 | `<win-id>` 执行 `dir C:\` | 返回目录列表 |
| 4.7 | `<linux-id>` 执行 `cat /etc/hostname` | 打印主机名 |
| 4.8 | `<linux-id>` 执行 `mkdir /tmp/rc-test && echo ok` | 返回 `ok`，目录已建 |

### 4c. 文件上传

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.9 | 操作端建 `/tmp/upload-src.txt`（100 B） | 文件存在 |
| 4.10 | 文件浏览器向 `<linux-id>` 上传到 `/tmp/upload-dst.txt` | 无错误，绿 toast |
| 4.11 | `<linux-id>` 执行 `sha256sum /tmp/upload-dst.txt` | 与本地文件哈希一致 |
| 4.12 | 向 Windows agent 上传 10 MB 二进制 | 上传完成，目标端文件存在 |

### 4d. 文件下载

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.13 | 从 `<linux-id>` 下载 `/etc/hostname` 到 `/tmp/dl-hostname.txt` | 文件写入成功 |
| 4.14 | 比对 `/tmp/dl-hostname.txt` 与 `<linux-id>` 上 `sha256sum /etc/hostname` | 哈希一致 |
| 4.15 | 查看 Loot 表 | 自动出现本次下载记录（详见 §6） |
| 4.16 | 从 Windows agent 下载 10 MB 文件 | 完成且无损坏 |

> 去向：上传 / 下载会话与分块逻辑由 Rust 单测覆盖
> （`core/src/dispatch/filesystem/tests/{upload,download}.rs` 共 40 条，另 `cat.rs` 5、
> `directory.rs` 32；`core/src/upload_session.rs` 10 条；`core/src/database/transfers.rs` 4 条）。
> 手工项只保留端到端哈希校验与 Loot 落库（§4c / §4d / §6）。

### 4e. 截屏

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.17 | `<win-id>` 执行 `screenshot` | 成功；返回 base64 PNG 或落地路径 |
| 4.18 | 查看 Loot 表 | 出现 `type: screenshot` 记录 |
| 4.19 | 下载该 Loot 并打开 | 合法 PNG，显示桌面内容 |

### 4f. 进程列表与结束进程

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.20 | `<linux-id>` 执行 `ps` | 返回进程列表，含 `pid`、`name`、`user` |
| 4.21 | `<win-id>` 执行 `ps` | 返回 Windows 进程列表 |
| 4.22 | 在 `linux-test` 起 `sleep 9999` 并记 PID | 进程列表可见 |
| 4.23 | `<linux-id>` 执行 `kill <pid>` | 该进程从列表消失 |
| 4.24 | 在会话视图终止 `<linux-id>` | 状态变 `dead` 或下个心跳后从列表移除 |

### 4g. 网络

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.25 | `<linux-id>` 执行 `netstat` | 返回连接与监听端口 |
| 4.26 | `<win-id>` 执行 `netstat` | 返回连接列表 |

### 4h. 跳板链

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.27 | 经 Linux Phantom 把 Demon EXE 上传到 `linux-test` | 文件到达目标 |
| 4.28 | 在同机经 HTTP / SOCKS 跳板启动 Demon | 新 Windows 协议 agent 经跳板回连成功 |
| 4.29 | 对 `<pivot-agent-id>` 执行 `whoami` | 输出经跳板链返回 |

### 4i. Kerberos 票据操作（仅 Windows 目标）

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.30 | `<win-id>` 执行 `klist` | 返回票据列表或 `no tickets` |
| 4.31 | 上传 `.kirbi` 后执行 Pass-the-Ticket | 成功，`klist` 可见该票据 |
| 4.32 | 执行票据清除（purge） | 票据被清空 |

### 4j. 代码注入

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.33 | `<win-id>` 对 notepad 的 PID 注入测试 shellcode | 返回 0，shellcode 在目标进程内运行；对不存在的 PID 注入返回错误且核心不崩溃 |

### 4k. AMSI / ETW 绕过（Specter hwbp）

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.34 | 用 `amsi_etw=hwbp` 构建 Specter，执行 `execute-assembly` 加载会被 AMSI 拦截的测试程序集 | 日志出现 `[HwBpEngine] Amsi/Etw has been hooked & patched`；程序集正常输出 |
| 4.35 | 同一 agent 换 `amsi_etw=patch` 重建复跑 | 行为与 4.34 一致，两种模式等价 |
| 4.36 | 构建 `amsi_etw=none` 的 Specter，执行 `execute-assembly`，用 Process Hacker 看线程 Dr0/Dr7 | Dr0/Dr7 未被安装，确认非 hwbp 模式不碰硬件断点寄存器 |

---

## 5. 事件流

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 5.1 | 打开事件面板 | 随核心 `broadcast<DomainEvent>` 实时刷新，无轮询延迟 |
| 5.2 | 启动一个监听器 | 事件面板立即出现 `listener_started` |
| 5.3 | 新 agent 上线 | 立即出现 `agent_registered`，会话视图同步新增 |
| 5.4 | 打开日志页 tail | 新日志行实时追加（本地 `logs/` 文件，非跨端推送） |
| 5.5 | 断开前端再重连 | 重连后不补发断线期间错过的历史事件（无重放保证） |

---

## 6. Loot 与审计

### 6a. Loot

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 6.1 | 从任一 agent 下载文件（见 §4d） | Loot 表新增记录，`agent_id` / `path` / `size` 正确 |
| 6.2 | 截屏一次（见 §4e） | Loot 表出现 `type: screenshot` |
| 6.3 | 打开 Loot 列表 | 与 6.1、6.2 条目一致 |
| 6.4 | 打开单条 Loot 详情 | 返回完整记录 |
| 6.5 | 下载 Loot 原始字节 | 内容与源文件 sha256 一致 |

### 6b. 审计

> 单用户单机：不再记录登录、operator 增删、401、按 operator/REST 过滤。

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 6.6 | 新建监听器 | `audit` 表写入 `listener_create`，含监听器名与时间 |
| 6.7 | 启动、停止该监听器 | 分别写入 `listener_start` / `listener_stop` |
| 6.8 | 删除该监听器 | 写入 `listener_delete` |
| 6.9 | 下发一次 agent 任务 | 写入 `agent_task`，含命令类型 |
| 6.10 | 下载一次文件 | 写入 `agent_download` |

---

## 7. 稳定性与边界

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 7.1 | 用非法参数调 IPC command（缺字段 / 类型错） | 返回结构化错误，界面红 toast，核心不崩溃 |
| 7.2 | 前端断开事件订阅后再触发事件 | `emit` 失败不 panic，其余功能正常 |
| 7.3 | 任务执行中杀掉 agent 进程 | 心跳超时后标记 `dead`，无 panic |
| 7.4 | 有在线 agent 时重启进程 | agent 记录从 SQLite 恢复，可继续下发 |
| 7.5 | 重复启动第二个实例 | 单实例锁生效，第二个直接退出并提示 |
| 7.6 | 上传 0 字节文件 | 返回错误，不崩溃 |
| 7.7 | 启动一个已被删除的监听器 | 返回「不存在」错误 |
| 7.8 | 用不存在的监听器构建 payload | 构建错误，不落半成品文件 |

---

## 8. 屏幕流性能验收

> 目标：把功能正确性与性能验收分开。无 GPU 的虚拟机只能证明帧可解码、桌面可见，
> 不能证明 30 fps 目标。

| # | 环境 | 步骤 | 预期结果 | 结果 |
|---|------|------|---------|------|
| 8.1 | 任意 VM（无 GPU / RDP 虚拟显示） | 启动 `screen`，采集 10 秒并解码 H.264 | 真实桌面图像，无黑屏、无解码错误；帧率不作为通过标准 | ✅ 1080×2284，首帧 55–60 ms（另测 14 ms） |
| 8.2 | VM / RDP | 观察 agent 日志中的 `in_flight` 与 `dropped` | `in_flight=0`、`dropped=0`，队列无无限增长 | ✅ dropped=0 / in_flight=0 |
| 8.3 | 物理 Windows 主机 | 原生分辨率与码率启动 `screen`（参考 1080×2284、8 Mbps CBR、动态桌面），持续 20 秒 | `encode_fps >= 29`，`tick_ms` 约 33 ms | ✅ 29.87–30.75 fps / tick 32.5–33.5 ms |
| 8.4 | 物理 Windows 主机 | 8.3 期间采样进程 CPU 与私有内存 | 12 线程参考机上 CPU 低于 3 逻辑核；内存稳定不单调增长 | ✅ 0.649 核 / specter −2.31 MB / master +0.11 MB / red-cell +2.08 MB |
| 8.5 | 物理 Windows 主机 | 桌面静止不动 | `encode_fps` 明显低于 30（实测 6.7–7.8 fps），属静帧节能，不算失败 | ✅ 实测 6.7–7.8 fps |

参考基线（2026-10-24，Windows 主机，RDP 虚拟显示 1080×2284 @32 Hz，软件 H.264 编码，
10 工作线程）：`encode_fps 28.9–30.1`、`tick_ms 32.8–33.0`、`poll_ms 12.8–13.5`、
`in_flight=0`、`dropped=0`，约 2.8 逻辑核、245 MB 私有内存。

> 去向：UDP 分片、FEC、NACK 与日志解析已有自动验收脚本
> `automatic-test/screen_udp_acceptance.py`（`parse` / `run` 两个子命令，退出码 0 / 1 / 2），
> 负责日志侧判定；真实取帧、桌面可见性与帧率仍按本章手工项执行。

> 已自动化（agent 回连链路，不是屏幕流）：`automatic-test/scenarios/33_phantom_checkin_netem.py`
> 在 Linux 靶机上给回连端口注入单向 `netem delay 200ms loss 3%`，再拉起 Phantom 走完整 DEMON_INIT。
> 判定 = 端口建连中位数抬高 ≥150 ms + `ESTABLISHED>=1` + `ts_agents` 落库 1 行；
> 过滤用 `prio` + `u32 match ip dport=<listener>` 做**端口级**损伤，SSH（22）走默认波段不受影响，
> 避免「损伤一注入管理通道先断」的假失败。实测 17 ms → 219 ms（+202 ms），2026-11-15 `run_130314_e21d000d` PASS。
> 真实屏幕流 600 s 长跑仍按本章手工项执行（需 Specter + Windows 主机）。

---

## 9. AI 助手与工具直调

> 目标：供应商 / 模型选择、流式输出、工具直调核心、危险动作确认、知识库检索。
> 工具层逻辑已有 Rust 单测（`core/src/ai/tools/*.rs` 共 59 条），本章只验 UI 与真实链路。

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 9.1 | AI 对话页顶栏选择供应商与模型 | 选择写回内存仓库，切页再回来仍是同一项；profile 未配时提示无可用项 | |
| 9.2 | 输入「列出所有在线 agent」并发送 | 回复以流式 token 逐步出现，结束后落成一条完整消息；不重复发请求 | |
| 9.3 | 对在线 agent 下达「执行 whoami」 | 工具 `agent_exec` 直调核心，终端视图出现同一任务与回显；回复引用任务 ID | |
| 9.4 | 下达「结束 PID <n>」等危险动作 | 弹危险动作确认框，仅「确认一次」「拒绝执行」两个选择；拒绝后不下发 | |
| 9.5 | 确认后重放同一批次 | 确认令牌一次性，旧令牌失效；界面提示确认失败，核心不执行 | |
| 9.6 | run 进行中点「停止」 | 当前 run 停止并回到空闲；已产生的工具结果保留 | |
| 9.7 | Knowledge 页检索一个已知文档关键词 | 返回命中块与来源；AI 侧 `knowledge_search` 结果同源 | |
| 9.8 | 对在线 agent 下达「截一张屏」 | 返回图片或落地路径；Loot 出现 `screenshot` 记录（接 §4e） | |
| 9.9 | 让 AI 发起一次文件传输 | 工具 `file_transfer` 复用文件浏览器同一会话，进度与 §4c / §4d 一致 | |

---

## 通过 / 失败汇总

| 章节 | 条数 | 通过 | 失败 | 备注 |
|------|------|------|------|------|
| 1. 监听器 | 13 | | | DNS / SMB / external 已砍 |
| 2. Payload 生成 | 13 | | | |
| 3. Agent 上线 | 12 | | | |
| 4. 命令下发 | 36 | | | 含 4k AMSI/ETW |
| 5. 事件流 | 5 | | | 不含聊天 |
| 6. Loot 与审计 | 10 | | | 单用户，无登录/角色 |
| 7. 稳定性 | 8 | | | |
| 8. 屏幕流 | 5 | | | 带实测基线 |
| 9. AI 助手 | 9 | | | 工具单测见 core/src/ai/tools/ |
| **合计** | **111** | | | |

---

*Last updated: 2026-11-12 — 收敛到 v2 单进程口径：删 Auth/RBAC、DNS、SMB、Python 插件、
REST/WebSocket、operator 审计与聊天；命令面改为 UI 视图 + IPC command。*
