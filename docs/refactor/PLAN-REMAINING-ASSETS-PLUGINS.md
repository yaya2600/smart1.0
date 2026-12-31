# 剩余工作总方案 v2（2026-12-31 优化版）

> 本文替代上一版的编排（原 §1–§10 内容已合并、去重）。目标不变：agent 收敛为最小内核，
> 资产与插件由 master 决定并下发；同时收尾行为层强化与静态特征。
> 约束：单进程/单用户/单二进制；BOF 优先、失败不回退；不使用托管 CI；
> 每个逻辑模块独立提交，并过 `fmt → clippy → check --all-targets → test`（Windows 单线程）。

## 0. 非目标

- 不做 kernel driver / BYOVD / 反沙箱花活；不引入多用户/RBAC/teamserver；不恢复 .NET execute-assembly。
- 不再追求用户态 patch AMSI/ETW（已证明是负收益）。

## 1. 已完成基线

- BOF 加固：Beacon/Sl 与 `Nt*` 名字哈希、release tracing off、VEH 静默/单次、`.o` 掩码、无 RWX、BOF 强制不回退。
- 间接 syscall 统一出口 `nativecall`（BOF 加载器 / shellcode 注入内存路径）；`OpenProcess` 栈伪造。
- 睡眠遮蔽 `SLEEP_TECHNIQUE_HARDENED`（堆加密 + PE 头页 NOACCESS）设为默认。
- 删除 `bypass.rs`/`hwbp.rs`，默认 AMSI/ETW 模式 = none；五模块原生实现已排除出 Windows 非测试构建。
- 阶段 A：com-stub 外置（`app/assets/com_stub.dll`，master 在 COM 劫持安装时追加到 `CommandPersist` payload）。
- 静态清理：`SPECTER_*`/CLI 参数/`Nt*` 哈希、panic 路径 remap、KCP 域分隔常量更换、持久化名去品牌化。

## 2. 目标架构

```
master: 资产库(sha256) · 命名/策略(spec) · 命令调度
                │ 资产通道 / 命令 payload
                ▼
agent 最小内核: transport(TLS/KCP) · ECDH/AEAD · scheduler · AssetStore
                · BOF loader · plugin host (HostApi) · 自管理
                │ 加载
                ▼
插件(DLL) / BOF(.o) / com-stub DLL   ← 全部来自 master
```

## 3. 工作流与工作项

### WS-A · 持久化 spec（master 决定名称 + 随机化）

| ID | 任务 | 产出 |
|---|---|---|
| A1 | agent 解析 `[spec_len][TLV spec]`（版本 1）；`PersistSpec`；各 `persist_*` 与 `persist_paths` 改用字段，缺省兜底 | `persist.rs` + 测试 |
| A2 | master 安装时生成随机名称、保存到 agent 记录；`agent_send_raw` 追加 spec（COM 时再追加 stub DLL）；卸载读取同一 spec | `app` + `master` |
| A3 | `CommandUninstall(3010)` 尾部支持可选 spec，清理按 spec 查找 | `uninstall.rs` + 测试 |
| A4 | 所有 master 路径发送 spec 后删除 agent 默认常量 | 清理 |

TLV tag：1 run_value · 2 startup_file · 3 ps_marker · 4 task_user · 5 task_system · 6 service_name ·
7 service_display · 8 data_dir · 9 sct_name · 10 stub_dll_name · 11 stub_ini_name · 12 com_clsid。
**验收**：同一 install_id 安装/卸载一致；release 中 `WinSync*` 为 0；协议向后兼容（无 spec 走旧默认，A4 后必填）。

### WS-B · 资产通道 + BOF 外置

| ID | 任务 |
|---|---|
| B1 | `common` 新增 `CommandAsset`（Put/Ack/Get，按 sha256 索引）；协议带版本，大小上限校验 |
| B2 | agent `AssetStore`：内存 LRU + 可选磁盘缓存（可复用 `bof_blob` 掩码存储） |
| B3 | master 资产库（7 个 `.o`），发送 BOF 命令前确保资产已就位；按 hash 失效 |
| B4 | 7 个 dispatch handler 去掉 `include_bytes!`，改从 AssetStore 取；缺资产确定性报错；删 build.rs `.o` 掩码循环 |

**验收**：agent release 无 `.o` 指纹；无资产时报错；BOF 命令 E2E 与现状一致。
**依赖**：B3 的发送钩子与 A2 位于同一处（`app::agent_send_raw`），建议 A 完成后紧接着做 B。

### WS-C · 动态 API 解析 + 导入表最小化

| ID | 任务 |
|---|---|
| C1 | `dynapi.rs`：PEB→Ldr→模块（名哈希）→导出表（FNV-1a 哈希）→函数指针；`OnceLock` 缓存（失败不缓存） |
| C2 | `nativecall` 兜底与各 `dispatch` 高危调用改动态解析；替换清单：`OpenProcess`/`CreateRemoteThread`/`CreateProcessW`/`TerminateProcess`/`VirtualAllocEx`/`WriteProcessMemory`/`VirtualProtectEx`/`VirtualAlloc`/`VirtualProtect`/`VirtualFree`/`GetModuleHandleA/W`/`LoadLibraryA/W`/`GetProcAddress`/`CreateToolhelp32Snapshot`/`Process32*`/`Module32*`/`Thread32*`/`GlobalAlloc`/`HeapAlloc` 等 |
| C3 | `verify-bof-hardening.ps1` 增加 **PE 导入表解析**验收：敏感导入名在 release 中为 0（保留白名单） |
| C4 | 其余静态收口归入 WS-G |

**约束**：NT 函数仍走现有 indirect syscall；debug/测试允许静态导入；不引外部 DInvoke crate。
**限制**：哈希不是加密（公开名字空间可离线枚举）；PEB 遍历本身有行为特征，需与栈伪造联评。

### WS-D · 插件宿主（阶段 C）

| ID | 任务 |
|---|---|
| D1 | `HostApi` 版本化 C 表（alloc/free、emit/chunk、register_command、log、sleep、memfile）+ manifest（name/version/arch/sha256/entry/commands） |
| D2 | loader：资产通道取 DLL → 校验 sha256 → `NtCreateSection`/`NtMapViewOfSection`（或反射映射）→ 调 `specter_plugin_init` |
| D3 | 生命周期：命令注册/派发、`specter_plugin_handle`、`shutdown`、unload；ABI 版本检查 |
| D4 | 试点插件：**token**（或 kerberos），命令与现状等价；屏幕流留作后续「大插件」 |

**验收**：插件只经 master 下发；可装卸；ABI 有版本且兼容性单测通过。**依赖**：B（资产通道）。

### WS-E · 迁移与瘦身（阶段 D）

- 迁移顺序：token → kerberos → network 枚举 → 持久化辅助 → KCP 实时 input/clipboard → **屏幕流（独立里程碑）**。
- 每迁出一个就删除 agent 内原生模块/依赖/开关；内核仅留：传输/会话/调度/资产/加载器/host info。
- **验收**：体积与依赖树下降、模块清单收敛、无功能回归、E2E 场景通过。

### WS-F · 行为层强化（先测量、后升级）

| ID | 任务 | 验收 |
|---|---|---|
| F1 | 建基线：EDR 试用（Defender/Elastic 等）+ Sysmon + ETW-TI 采集 + Moneta/pe-sieve/Hunt-Sleeping-Beacons + Atomic Red Team/ATT&CK T1055 用例；产出“动作→告警”矩阵 | 矩阵可复现 |
| F2 | 全量调用栈伪造（所有 indirect syscall + 高风险 Win32）+ `.pdata` 注册（Unwinder/SilentMoonwalk/WithSecure 栈模板） | EDR 下栈帧全程模块背书 |
| F3 | Shelter 类 ROP 睡眠（无 timer/APC/HWBP、去执行权限、整 PE 加密；或 hypnus 过渡） | 内存扫描无明文；soak 稳定 |
| F4 | fresh ntdll / KnownDlls unhook | hook 检测不报 |
| F5 | module-backed 执行（BOF/插件：`NtCreateSection`+`NtMapViewOfSection` + `.pdata`） | 无“private RX”命中 |
| F6 | 注入后端可插拔（APC / 线程池 / 回调 + 栈形状）——**只对 BOF `inject.o` 覆盖的路径** | 目标 EDR 实测对比 |
| F7 | ETW-TI 感知的 OPSEC profile（能力开关/降噪） | 默认 profile 告警最少 |

> 明确不做：AMSI/ETW 用户态 patch（已删）；内核 driver/BYOVD。
> 参考：Unwinder、Shelter、hypnus、CallStackSpoofer、HellHall、PoolParty、RefinedPool、LibTPLoadLib、KaplaStrike、
> Moneta、pe-sieve、Hunt-Sleeping-Beacons、Atomic Red Team、MITRE T1055。

### WS-G · 卫生收尾

| ID | 任务 |
|---|---|
| G1 | 删除 no-op：`AmsiEtwMode`/`--amsi-etw`、`pe_stomp.rs`、过期 execute-assembly/hwbp 文档注释 |
| G2 | 重编 com-stub：改 INI 名、strip PDB 名；同步 `app/assets/com_stub.dll` 与 master 常量（CLSID 一致） |
| G3 | 默认 UA/回连地址：改配置必填或中性值，不在 release 写死 |
| G4 | 更新静态门脚本（导入表、内嵌资产、敏感字符串）与文档 |
| G5 | `git push origin main`（需 GitHub 凭据） |

## 4. 执行波次

| 波次 | 内容 | 依赖 | 估算 |
|---|---|---|---|
| W1 | WS-A（A1→A2→A3→A4） | — | 1–2 天 |
| W2 | WS-B（B1→B4） | 与 A2 同钩子 | 2–4 天 |
| W3 | WS-G G1–G3 + C3 门脚本 | 可并行 | 0.5 天 |
| W4 | WS-C（C1→C2） | 可并行 | 2–3 天 |
| W5 | WS-D（D1–D4） | B | 3–5 天 |
| W6 | WS-E（按模块滚动） | D | 5–10 天 |
| W7 | WS-F（F1 先做；F2/F3 可提前与 W4 并行） | 真实 EDR 环境 | 持续 |

> F1 基线测量建议尽早（可与 W1 并行），因为 F2/F3 的收益需要前后对比。
> 每个波次结束：跑质量门、更新本文件进度、独立提交。

## 5. 质量门与验收

- 每条：`cargo fmt --all -- --check`；`cargo clippy -p <crate> --lib`；`cargo check -p <crate> --all-targets`；
  `cargo test -p <crate> --lib -- --test-threads=1`（Windows 单线程）。
- 当前基线：specter 639 passed / 1 既有 WTS 环境失败 / 5 ignored；smartlink-app 150 passed；red-cell-common 565 passed。
- 涉及屏幕/传输的改动加跑 E2E：场景 30/31/37/38/39（含 30 分钟 soak）。
- 交付前跑 `scripts/verify-bof-hardening.ps1`（并将扩展为导入表/资产检查）。本机无 MSVC，仅用 w64devkit + Rust GNU 工具链；
  正式发版在 MSVC 机重跑同一质量门。

## 6. 风险登记

| 风险 | 缓解 |
|---|---|
| 协议升级把旧 agent 弄挂 | 所有新字段放尾部、带版本；先加字段后启用；A4/C4 收紧放在最后 |
| 资产通道增加一次往返 / 依赖顺序 | 每个资产按 hash 缓存；仅在缺失时拉取；发命令前检查 |
| 插件 ABI 不稳定 | 版本化 HostApi + manifest `min_agent_version`；试点先 token |
| 动态解析破坏 CFG/ACG 或性能 | 统一走 `dynapi` 缓存 + 逐个 API 灰度；debug 保留静态导入对比 |
| 行为层升级导致不稳定 | F1 基线先建；F2/F3 各自独立提交 + soak；不达标回滚 |
| 本机无 MSVC / 无 GitHub 凭据 | 质量门用 GNU 工具链；push 待用户凭据（G5） |
| 改动面大 | 每波次独立提交；先做低风险（A/B/G），再做 C/D/E，最后 F |

## 7. 未完成清单（汇总）

- [ ] WS-A 持久化 spec（A1–A4）
- [ ] WS-B 资产通道 + 7 个 BOF 外置（B1–B4）
- [ ] WS-C 动态 API 解析 + 导入表最小化（C1–C3）
- [ ] WS-D 插件宿主 + 试点（D1–D4）
- [ ] WS-E 迁移与瘦身
- [ ] WS-F1 基线测量；F2–F7 行为层升级
- [ ] WS-G 卫生（G1–G5）
- [ ] 扩展静态门 + E2E；MSVC 机复验
