# 剩余工作总方案 v2（2026-12-31 优化版）

> 本文替代上一版的编排（原 §1–§10 内容已合并、去重）。目标不变：agent 收敛为最小内核，
> 资产与插件由 master 决定并下发；同时收尾行为层强化与静态特征。
> 约束：单进程/单用户/单二进制；BOF 优先、失败不回退；不使用托管 CI；
> 每个逻辑模块独立提交，并过 `fmt → clippy → check --all-targets → test`（Windows 单线程）。
>
> **2027-01-02 EDR-first 决策**：用户要求先以对抗 EDR 为主、同时以稳定性为硬门。
> EDR 相关执行顺序以 [PLAN-EDR-FIRST.md](PLAN-EDR-FIRST.md) 为准；§11 中 U2 信息收集插件、
> U4 屏幕流插件化后移，U1 保留为稳定性门，U5 的商业 EDR/ETW-TI 部分由 E0 承接。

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

- [x] WS-A 持久化 spec（A1–A4，2026-12-31 完成，见下方实现记录）
- [x] WS-B 资产通道 + 7 个 BOF 外置（B1–B4，2026-12-31 完成，见下方实现记录）
- [x] WS-C 动态 API 解析 + 导入表最小化（C1–C3，2026-12-31 完成，见下方实现记录）
- [x] WS-D 插件宿主 + 试点（D1–D4，2026-12-31 完成，见下方实现记录）
- [ ] WS-E 迁移与瘦身（已迁：kerberos/token/net、KCP 2610 剪贴板、KCP 2600 键鼠、持久化+卸载；**收尾未完成，见 §11**：实时插件预加载确认、persist/uninstall 真实插件链路 E2E、网络插件改名“信息收集”并增加杀软/拦截工具检测、屏幕流独立里程碑）
- [ ] WS-F1 基线测量；F2–F7 行为层升级（静态基线与 F4/F5/F7 已做；**F2 uwd 保留（用户决定）**；**F1 真实遥测前置，F3 完整版/F6/F7 暂缓，见 §11**）
- [x] WS-G 卫生（G1–G5，2027-01-01 完成）
- [ ] 扩展静态门 + E2E；MSVC 机复验

### 7.1 WS-A 实现记录（2026-12-31）

- **A1**：`agent/specter/src/dispatch/persist.rs` 增加 `PersistNames` + `PSP1` TLV 解析；
  所有持久化函数与 `persist_paths` 改为运行期名称；解析要求 12 个字段全部存在、版本必须为 1。
- **A2**：`app/src/core/dispatch/persist_names.rs` 按 agent_id 的 FNV-1a 后缀生成名称 spec，
  在 `agent_send_raw` 中对 **Specter** 的 3000/3010 自动追加 `[len][spec]`；
  COM 劫持安装随后再追加 stub DLL。**偏差**：未把 spec 写进 agent 记录，而是从 agent_id
  稳定派生，因此安装、单项移除与 3010 卸载天然使用同一套名称，且不改数据库 schema。
- **A3**：`handle_uninstall` 从偏移 8 解析尾部 spec；缺 spec / 版本错误直接报错，不再默认清理。
- **A4**：生产构建 `WinSync*` 默认常量全部 `#[cfg(test)]`，`handle_persist` 缺 spec 直接报错；
  测试 helper 自动携带等价的缺省 spec。`com_stub.ini` 文件名与 COM CLSID 仍为 master 固定字段
  （com-stub DLL 内部硬编码，重编 DLL 前不能随机化）。

### 7.2 WS-B 实现记录（2026-12-31）

- **B1**：`common/src/asset.rs` 定义版本 1 的 `CommandAsset(3020)` 线格式：
  `[version u8][op u8][name_len u16][name][sha256 32][data_len u32][data]`；
  `op=1 Put`、`op=2 Get`，单资产上限 1 MiB；解析校验槽位名字符集、长度、尾字节与 SHA-256。
  下发成功以 `CommandOutput` 文本回执（Ack）。
- **B2**：`agent/specter/src/dispatch/asset.rs` 实现进程内 `AssetStore`（按槽位名索引 +
  SHA-256 绑定，LRU 上限 32 条 / 16 MiB），`dispatch` 新增 `CommandAsset` 分支。
  `#[cfg(test)]` 的 7 个内置 `.o` 只用于既有单测，不进入 release。
- **B3**：`app/src/core/dispatch/asset_library.rs` 把 7 个 `.o`（仍在
  `agent/specter/bofs/` 作为构建产物）嵌进 SmartLink；`agent_send_raw` 对 Specter 的
  fs/proc/inject/harvest/screenshot/input/clipboard 命令先下发资产，按
  `(agent_id, process_pid, 槽位)` 去重。实时 KCP 的输入/剪贴板走原生路径不依赖资产，
  只有回落 HTTP 队列时才预下发；PID 变化视为新进程并重新下发。
- **B4**：7 个 dispatch handler 全部改为 `asset::object("<slot>")`，缺失时返回明确错误、
  不再内嵌或回退原生实现；删除 `build.rs` 的 `.o` 掩码循环与 `bof_blob.rs`。
  release 体积由 2,272,768 降到 2,125,824 字节，`verify-bof-hardening.ps1` PASS（7 个
  raw BOF 指纹均缺席）。质量门：specter 649 passed / 1 既有 WTS 环境失败 / 5 ignored，
  app 159 passed，common asset 单测 6 passed。

### 7.3 WS-C 实现记录（2026-12-31）

- **C1**：新增 `agent/specter/src/dynapi.rs`：`GS:[0x60]` → `PEB.Ldr` →
  `InMemoryOrderModuleList`（模块名 UTF-16 哈希）→ PE 导出目录（函数名 FNV-1a 哈希）；
  支持 `DLL.Function` 转发导出（深度上限 8），只缓存成功解析结果。
  `Module` 仅暴露 Kernel32/KernelBase/Ntdll 三个编译期哈希，不在 release 中保留模块名字面量。
- **C2**：以下调用改为 dynapi 解析出的函数指针：`nativecall` 全部 Win32 兜底
  （VirtualAlloc/Protect/Free、AllocEx/ProtectEx、WriteProcessMemory、OpenProcess；
  OpenProcess 栈伪造目标也改为动态地址）；`syscall::invoke::ntdll_base`；
  BOF 加载器的 GetModuleHandleA/LoadLibraryA/GetProcAddress；`dispatch/input` 的 sas.dll；
  `beacon_api` 的 CreateProcessW/OpenProcess/VirtualAllocEx/WriteProcessMemory/CreateRemoteThread；
  `platform` 的 Toolhelp 与 GetModuleHandleW；剪贴板 GlobalAlloc/Lock/Unlock；
  `sleep_obf/cronos` 的 VirtualProtect/CreateToolhelp32Snapshot/GetModuleHandleW；
  token 模块的 OpenProcess。NT 函数本身仍走既有间接 syscall（SSN + ntdll syscall 指令）。
- **C3**：`scripts/verify-bof-hardening.ps1` 增加 x64 PE 导入表解析。业务禁止导入
  OpenProcess、CreateRemoteThread、WriteProcessMemory、VirtualAllocEx/ProtectEx、
  LoadLibraryA/W、VirtualAlloc/Free、Process32FirstW/NextW、GlobalAlloc/GlobalLock/GlobalUnlock，
  release 全部为 0；Rust std/分配器仍产生的 CreateProcessW、CreateToolhelp32Snapshot、
  GetModuleHandleA/W、GetProcAddress、VirtualProtect、HeapAlloc/HeapFree 列为显式运行时白名单，
  出现任何新的禁用导入即 FAIL。release 2,129,408 字节；dynapi 4 个运行期测试通过
  （含真实 VirtualAlloc/Free 往返）；specter 651 passed / 1 既有 WTS 环境失败 / 5 ignored，
  clippy --lib 0 警告，静态门 PASS。

### 7.4 WS-D 实现记录（2026-12-31）

- **D1**：新增 workspace crate `agent/specter/plugin-api`（`specter-plugin-api`）：
  `#[repr(C)] HostApi`（alloc/free/log/sleep_ms/register_command/emit_chunk）与
  `PluginManifest`（abi_version/name/version/arch/commands），全部跨 DLL 只传 C 类型；
  地址用 `usize` 表达，避免 Rust 裸指针破坏 `Send/Sync`。
- **D2**：`agent/specter/src/plugin.rs` 从 `AssetStore` 取 DLL（`CommandAsset` 已校验
  SHA-256），校验 manifest ABI=1、架构 x86-64、名字、命令集与 `register_command` 一致后
  调用 `specter_plugin_init`。**偏差**：试点采用临时文件 + 动态解析的 `LoadLibraryW`，
  不是纯反射映射；这是为了先稳定验证 ABI/生命周期，后续可用 `NtCreateSection/NtMapViewOfSection`
  替换加载器而不改插件。
- **D3**：插件命令表来自 manifest，`specter_plugin_handle` 返回 host 分配的缓冲区
  （成功或错误文本），`HostApi` 回调同时支持 emit_chunk；`specter_plugin_shutdown` +
  `FreeLibrary` 在 `CommandExit` / `RespondThenExit` 时执行。
- **D4**：试点 **kerberos**：`agent/specter/plugins/kerberos-plugin` 编译为
  `specter_kerberos_plugin.dll`（239,104 字节，静态 CRT），实现现有四个子命令
  Luid/Klist/Purge/Ptt；生产 Windows 构建的 `CommandKerberos` 经 `plugin::handle_kerberos`
  路由，agent 内原 kerberos 实现仅在单测和非 Windows 构建编译（`cfg(any(test, not(windows)))`）。
  master `asset_library.rs` 把 `CommandKerberos` 映射到 `kerberos` DLL 槽位，
  经 `ensure_specter_asset` 自动预下发。
- **验证**：插件宿主测试真实加载 DLL、init/register_command、Luid、shutdown 通过；
  plugin crate 4 测试、common 571、app 160、specter 652 passed / 1 既有 WTS 环境失败 /
  5 ignored；release 2,132,480 字节，未嵌入插件（`kerberos.dll` 字符串 0），静态门 PASS。
  **限制/后续**：临时 DLL 在加载期间可能留在 `%TEMP%`（退出时删）；反射加载、更多插件
  （token/屏幕流）和 master 插件管理 UI 留待后续波次。

### 7.5 WS-E 进度记录（2027-01-01）

- **token 插件化**：新增 `agent/specter/plugins/token-plugin`（`specter-token-plugin`），
  把 token 的 Windows 原生实现、`TokenVault`、命令编解码整体搬进 DLL；vault 由插件
  进程内 `LazyLock<Mutex<TokenVault>>` 持有，`shutdown` 时关闭句柄并 revert。
  master `asset_library.rs` 把 `CommandToken` 映射到 `token` 插件 DLL；生产 Windows
  `CommandToken` 经 `dispatch/token_entry.rs` → `plugin::handle_token` 路由。agent 侧
  token 原生实现仅在 `cfg(all(windows, test))` 编译，旧 dispatch 只在 test/non-Windows
  编译；release 仍保留很小的 `TokenVault`/类型以兼容 dispatch 函数签名，后续可继续
  收缩。插件宿主测试新增真实 token DLL 的 List 分发通过；token 插件单测 15 passed。
- **network 插件化**：新增 `agent/specter/plugins/net-plugin`（`specter-net-plugin`），
  network 的 handlers/platform/types 整体迁入 DLL；生产 Windows `CommandNet` 经
  `dispatch/network_entry.rs` → `plugin::handle_net` 路由，master 把 `CommandNet`
  映射到 `net` 资产。插件 WTS 用户名测试在本机因短用户名/UPN 差异标记 ignored。
- **验证**：token plugin 15、net plugin 19 passed / 1 ignored、plugin host 3 tests、
  app 162 passed、common 571 passed、payload-builder 313 passed；specter 649 passed /
  1 既有 WTS 环境失败 / 5 ignored；
  五个 crate 的 `clippy --lib` 均为 0 警告；release 从 2,132,480 降到 2,103,808 字节，
  `token.dll` 与 `net.dll` 均未嵌入，静态门 PASS。下一步继续清理 agent 内核签名/依赖，
  评估屏幕流插件化。

### 7.6 WS-G 进度记录（2027-01-01）

- **G1**：删除 `pe_stomp.rs` 与主入口注释（提交 `1af2931`）；删除 Specter 的
  `AmsiEtwMode`、`--amsi-etw`、`SPECTER_AMSI_ETW`、编译期烘焙与旧测试（提交 `d260223`）。
  Archon 自身的 AMSI/ETW 代码未动。
- **G2**：`agent/specter/com-stub` 的 INI 名改为 `winstub.cfg`、`[lib] name` 改为 `winstub`；
  用 GNU 静态 CRT + `strip=symbols` + `-s` 重编，DLL 内 `com_stub.ini` / `specter_com_stub` /
  `.pdb` 字符串均为 0，仅保留 `winstub.cfg` 与内部模块名 `winstub.dll`。
  同步更新 agent 默认名、master `persist_names.rs` 的 `COM_STUB_INI_NAME`、资产说明与旧文档注记；
  新 DLL 已替换 `app/assets/com_stub.dll`。
- **G4**：静态门已扩展 PE 导入表解析（WS-C）；持续在每次提交前运行。
- **G3**：Specter 的生产默认 `callback_url` / `user_agent` 改为空，`validate()` 要求二者非空；
  master 的 `rust_agent_env_vars` 对 Specter 总是烘焙 `SPECTER_CALLBACK_URL`，未配置 UA 时下发
  中性 `Mozilla/5.0`。测试构建保留 `https://127.0.0.1:40056/` 与 `specter-test-agent` 占位值；
  release 静态门新增 `Chrome/136`、`127.0.0.1:40056` 标记，均为 0。
- **G5**：每个工作流独立提交后推送 `origin/main`。

### 7.7 WS-F 阶段记录（2027-01-01）

- **F2 尝试与限制**：将 `spoof_call_4/6` 接入全部间接 syscall 包装器的尝试在本机 Windows
  触发 `STATUS_STACK_BUFFER_OVERRUN` / `STATUS_ACCESS_VIOLATION`。已定位为现有
  `spoof_trampoline` 的 10 参调用帧仅适用于 `OpenProcess` 单点路径，不能泛化到 4/5/6 参
  `sys_invoke_*`；已回滚到稳定间接 syscall 路径，`nativecall`/`syscall` 单测恢复通过。
  后续如要全量栈伪造，需按 Unwinder/uwd 实现独立的、符合 Win64 ABI 与 CET 的 trampoline，
  并先在诊断模式验证，不可直接复用现有 trampoline。
- **F4 第 1 步（已落地）**：新增 `agent/specter/src/fresh_ntdll.rs`，通过
  `NtOpenSection` / `NtMapViewOfSection` 只读映射 `\KnownDlls\ntdll.dll`，
  提供 `fresh_base()`、`compare_export(hash)` 与 `hook_summary(hashes)`，
  用干净副本对照进程内 ntdll 的 NT stub SSN，检测用户态 hook 漂移；只读映射不改变
  当前间接 syscall 执行路径，失败时返回 `Missing`/`None` 并保留原路径。
  **F4 第 2 步（已落地）**：`fresh_ssn(hash)` 从 KnownDlls 只读副本解析权威 SSN，
  `SyscallTable::resolve` 优先采用干净 SSN，失败才回退现有 live stub/邻接扫描；
  `syscall::init` 预热映射。新增 Wdk 特性 `Wdk_System_Memory`、`Wdk_Foundation`；
  `fresh_ntdll` 3 个运行期测试与 `nativecall` 往返测试通过，specter
  652 passed / 1 既有 WTS 环境失败 / 5 ignored，clippy 0 警告，release 2,105,856 字节，
  静态门 PASS。

- **F3 尝试与限制**：将 Cronos 加密回调的 PE 头保护切换从
  `PAGE_EXECUTE_READWRITE → PAGE_NOACCESS` 改为直接 `PAGE_NOACCESS` 后，
  `cronos_sleep_respects_duration_on_windows` 触发 `STATUS_ACCESS_VIOLATION`
  （回调恢复期需要可写窗口），已回滚。Shelter 类 ROP 睡眠需要独立的无 timer
  设计，不应在现有 Cronos 上做局部保护位调整。

- **F4 第 3 步尝试与限制**：尝试把 `indirect_addr` 也取自 KnownDlls 干净副本时
  `nativecall` 往返触发 `STATUS_ACCESS_VIOLATION`；原因是 KnownDlls 视图与 live ntdll
  基址不同，干净副本的 `syscall` 绝对地址不能作为 live 间接跳转目标。保留
  `fresh_syscall_gadget()` 作诊断/基线工具，实际 `SyscallTable::resolve` 继续从 live ntdll
  解析 `syscall` 地址；干净 SSN 仍从 KnownDlls 读取。已回滚并验证通过。

- **F1 第 1 步（已落地）**：新增 `scripts/collect-opsec-baseline.ps1`（PE 导入表 +
  字符串指纹 + SHA-256/体积 + 运行时设计预期的 JSON 基线）与
  `docs/refactor/EDR-TELEMETRY-MATRIX.md`（动作→遥测→告警表；所有 EDR 告警均为
  `UNVERIFIED`，待隔离 Windows VM + Sysmon/EDR 实测）。在 release 2,105,856 字节上
  采集结果：249 个命名导入、14 个禁止导入命中 0、8 个 std/运行时白名单命中、
  12 个敏感字符串标记全部 0；脚本退出码 0。真正的 EDR/Sysmon/ETW-TI 告警矩阵
  仍待外部靶场实测，不得将静态基线当作无告警证明。

### 7.8 WS-E MemFile 瘦身（2027-01-01）

- 由于 `CommandAsset` 已承接 BOF/插件下发、`CommandMemFile` 只服务小的
  `CommandFs/Upload` 暂存，删除 `MemFile` 的磁盘后端（临时文件、rename 复制、
  `is_on_disk`、8 MiB 阈值）与对应 4 个磁盘暂存单测；纯内存暂存上限保持安全边界
  （单文件 16 MiB、累计 32 MiB）。
- 验证：specter 649 passed / 1 既有 WTS 环境失败 / 5 ignored，clippy 0，
  release 从 2,105,856 降到 2,101,760 字节，静态门 PASS，OPSEC 基线重新采集。
- **边界说明**：`core::UPLOAD_MEMFILE_CHUNK_BYTES` 当前为 8 MiB；为避免把正常
  `CommandFs/Upload` 拆成超限声明，agent 的 `MAX_MEM_FILE_SIZE` 为 16 MiB、
  累计 32 MiB，能容纳单块 8 MiB 的分块序列；新增
  `memfile_rejects_declared_size_above_limit` 锁定超限拒绝行为。

### 7.9 WS-E 遗留 assembly 路径排除（2027-01-01）

- 生产 Windows 构建的 `CommandInlineExecute` / `CommandPsImport` 不再进入
  `dispatch/assembly.rs`：`assembly` 模块仅在 `cfg(any(test, not(windows)))`
  编译，release 返回明确 `unsupported command`；`PsScriptStore` 在 release 收缩为
  `()`，不再持有脚本状态，`MemFile::into_data` 也只编译到测试/非 Windows 路径。
- 依据：前端与 AI 工具未发现 `CommandInlineExecute`/`CommandPsImport` 运行时入口，
  Specter 的 BOF 已改为 `CommandAsset` 按名获取 + 7 个 handler 直接调用。
- 验证：specter 650 passed / 1 既有 WTS 环境失败 / 5 ignored，clippy 0，
  release 从 2,101,760 降到 **2,092,544 字节**，静态门 PASS，OPSEC 基线重采。

### 7.10 WS-F5 .pdata unwind 表注册（2027-01-01）

- `coffeeldr_plan.rs` 为 `CachedSection` 保留节名前缀（`name_chars`/`name_len`）；
  `coffeeldr.rs` 在执行 BOF 前把 `.pdata` 中的 `IMAGE_RUNTIME_FUNCTION_ENTRY`
  （已由 `IMAGE_REL_AMD64_ADDR32NB` 重定位为相对 `__ImageBase` 的 RVA）通过
  `RtlAddFunctionTable(image_base)` 注册到系统 unwind 目录，执行结束立即
  `RtlDeleteFunctionTable`。这让栈回溯/异常处理能穿过 BOF，而不是将其视为
  “无 unwind 信息的私有代码页”；不改变现有内存布局与 RX 保护策略。
- 验证：coffeeldr 51 tests passed、specter 650 passed / 1 既有 WTS 环境失败 /
  5 ignored、clippy 0、release 2,092,544 字节、静态门 PASS。

### 7.11 WS-F3 过渡技术：Event PE-header 睡眠（2027-01-01）

- 新增 `SLEEP_TECHNIQUE_EVENT = 4` 与 `sleep_obf/event_sleep.rs`：用单个
  `CreateEventW` + `WaitForSingleObject` 替代 Cronos 的 timer-queue 回调，
  对 PE 头页做短窗口 `PAGE_READWRITE → 清零 → PAGE_NOACCESS → 恢复`；
  不触碰 `.rdata` 或堆分配，多线程 Tokio 运行时下安全，`HeaderGuard` 保证异常路径
  仍恢复 PE 头。默认 `SLEEP_TECHNIQUE_HARDENED` 未改变，命令切换接口
  （`DemonConfigKey::ImplantSleepTechnique`）已支持该 ID。
- 验证：event_sleep 2 tests（含真实 PE MZ 恢复）、specter 652 passed /
  1 既有 WTS 环境失败 / 5 ignored、clippy 0、release 2,100,224 字节、静态门 PASS。
  真实 EDR 下相对 Cronos 的告警差异仍标 `UNVERIFIED`，待 F1 靶场采集。

### 7.12 WS-F7 睡眠窗口上限（2027-01-01）

- `obfuscated_sleep` 将超过 `MAX_SLEEP_WINDOW_MS = 60_000` 的睡眠拆为有界窗口，
  避免工作小时等待等长睡眠把 PE 头/堆长时间保持在加密或 NOACCESS 状态；
  不改变默认睡眠技术，窗口间恢复也为后续 kill-date/退出检查留出机会。
- 验证：sleep_obf 13 tests passed、specter 652 passed / 1 既有 WTS 环境失败 /
  5 ignored、clippy 0、release 2,100,736 字节、静态门 PASS。

### 7.13 WS-F2 第二轮尝试与明确结论（2027-01-01）

- 设计了专用 `syscall_spoof_entry_4/5/6` 汇编入口：保留 `rsp` 与 Win64 栈参数、
  显式传入 `SyscallEntry*` 到 `r11`、把返回地址替换为 kernel32 的 `jmp [rbx]` gadget，
  并通过 `syscall_spoof_fixup` 返回。单测单独运行 5/5 通过，但全量测试下
  `spoofed_syscall_alloc_protect_free_roundtrip` 仍出现 `STATUS_ACCESS_VIOLATION`
  （`-1073741819`），说明 gadget 返回帧与当前 Windows 构建/运行时环境不兼容。
- 结论：**不接入生产路径**，已删除实验文件并恢复 652 passed / 1 既有 WTS 环境失败 /
  5 ignored 基线。F2 后续应直接采用成熟的 uwd / Unwinder（见 §9.2）并做独立 EDR 实测，
  不再在现有 `spoof_trampoline` 上自行扩展。

### 7.14 WS-F2 正式接入 uwd 0.3.5（2027-01-01）

- `agent/specter/src/syscall/uwd_syscall.rs` 新增四个包装（`NtAllocateVirtualMemory`、
  `NtWriteVirtualMemory`、`NtFreeVirtualMemory`、`NtProtectVirtualMemory`），通过
  `uwd::syscall!` 走成熟库的合成栈；`uwd` 解析/设置失败时用已解析的 `SyscallEntry`
  回退现有 `sys_set_config + sys_invoke_N`。
- `syscall/wrappers.rs` 四个高频内存 wrapper 已改走上述包装（其余 wrappers 的覆盖见 §7.15）。
- 验证：`cargo check -p specter --all-targets` 0 错误 0 警告；`syscall::` 15 tests passed；
  原先自研 trampoline 崩溃的 `nativecall::tests` 连续 3 轮通过；全量 specter 测试连续 2 轮
  **653 passed / 1 既有 WTS 环境失败 / 5 ignored**；`clippy --lib` 0 发现；release 2,139,136
  字节（比接入前 +38,400，来自 uwd/dinvk）；静态门 PASS（249 个具名导入，敏感导入 0）。
- 构建约束：GNU 路径的 `uwd` build.rs 调 NASM（已装便携 NASM 2.16.03）；MSVC 路径由
  `cc` 调 MASM，当前机器未安装 MSVC 链接器/MASM，故生产脚本 `build-msvc-static.ps1`
  的编译路径**尚未在本机实测**，需在有 VS Build Tools 的构建机验证。
- 已知代价：`uwd::syscall!` 每次调用都会重新解析目标/gadget，比现有 `SyscallTable`
  直接查表有额外开销；四个内存 syscall 属低频路径，暂接受，若 profiling 显示热点再评估缓存。

### 7.15 WS-F2 收尾：全部 wrappers + OpenProcess 改用 uwd，删除自研 spoof（2027-01-01）

- `syscall/uwd_syscall.rs` 补齐剩余 6 个 wrapper（`NtReadVirtualMemory`、`NtCreateThreadEx`、
  `NtOpenProcess`、`NtTerminateProcess`、`NtClose`、`NtWaitForSingleObject`），全部经
  `uwd::syscall!` 合成栈，失败时回退原 `sys_set_config + sys_invoke_N`。至此
  `syscall/wrappers.rs` 的 10 个间接 syscall 全部走 uwd。
- `nativecall::open_process` 改用 `uwd::spoof!` 合成栈（不再依赖自研 `spoof_call_4`），
  随后删除整个 `agent/specter/src/spoof.rs`（含自研 `spoof_trampoline` 汇编与
  `SpoofEngine`）及 `lib.rs` 的 `pub mod spoof`，从代码库彻底移除两轮失败的自研路径；
  `nativecall::init` 不再预热 gadget。
- 新增真实调用测试：11 参 `NtCreateThreadEx` 启动线程（`AtomicBool` 验证 worker 执行）、
  `NtWaitForSingleObject` 等待、`NtClose` 关闭；`spoofed_open_process_current_pid_returns_handle`
  用当前 PID 验证 uwd 合成栈的 `OpenProcess` 返回有效句柄并 `CloseHandle`。
  修正了原有 uwd 内存往返测试在未初始化表时会“提前成功返回”的空通过，现先显式
  `syscall::init()` 并断言表存在。
- 验证：`cargo check -p specter --all-targets` 0 错误 0 警告、`clippy --lib` 0；
  全量 specter 测试连续 2 轮 **644 passed / 1 既有 WTS 环境失败 / 5 ignored**
  （比 §7.14 少 11 个用例＝删除 `spoof.rs` 的 11 个自研 trampoline 单测，新增 2 个 uwd 用例）；
  `syscall::uwd_syscall` 2/2、`nativecall::tests` 2/2、`fresh_ntdll::tests` 4/4 通过；
  release 2,139,136 字节（体积不变）；静态门 PASS。
- 风险备注：`NtCreateThreadEx` 等 6 个 wrapper 在当前 Specter 生产路径暂无调用方，测试已覆盖
  其真实 syscall 返回值；后续若在其他模块启用，仍需在 F1 靶场复测。`uwd::spoof!` 每次
  `OpenProcess` 都重新解析 kernelbase/解析 unwind 表，若 profiling 显示热点需评估缓存。

### 7.16 WS-F5 BOF 节映像改为段映射（2027-01-01）

- 新增 `nativecall::SectionView`：用 `uwd::syscall!` 调
  `NtCreateSection(SEC_COMMIT, 分页文件后备)` + `NtMapViewOfSection`，返回 `MEM_MAPPED`
  视图；`Drop` 时 `NtUnmapViewOfSection` + `NtClose`。`nativecall::tests` 用 `VirtualQuery`
  断言类型为 `MEM_MAPPED`、可写、可 `VirtualProtect` 到 RX、Drop 后回到 `MEM_FREE`。
- 实测到的内核约束：视图后续可切换的保护位由**映射时的保护位**封顶（段页保护 RWX、
  但视图按 RW 映射时，`NtProtectVirtualMemory` 升到 RX 返回 `0xC000004E`
  `STATUS_SECTION_PROTECTION`；按 RX 映射后也无法降到 RW）。因此 `SectionView::alloc`
  先按 RWX 映射（此刻视图是刚创建的空白页），**立刻**把整个视图降为 RW 返回；此后
  装载器按节/arena 切到 RX 或 RO。alloc 返回后不残留可写可执行页；但
  `NtCreateSection`/`NtMapViewOfSection` 遥测里仍会看到 RWX 上限请求（见风险）。
- `coffeeldr` 的 BOF 映像内存改为 `BofImageMemory`：优先 `Mapped(SectionView)`，仅当
  段映射失败才 `warn` 并回落私有 RW 分配（`MEM_PRIVATE`，保持可用性）。节映像区与
  近地址 arena（指针槽/跳板，长度按外部符号数 ×16 字节向上取整到页）放在**同一块视图**
  里，原 `virtual_alloc_hint` 的近页扫描/释放路径整段删除；`.pdata` 注册与
  节保护逻辑不变，执行结束由 Drop 解除映射/释放。
- 验证：`nativecall::tests` 3/3、`coffeeldr` 55 passed（含真实 `rportfwd.o` 解析导入 +
  连续 5 次重复执行 + `bof_image_memory_prefers_mapped_section`）；全量 specter
  **646 passed / 1 既有 WTS 环境失败 / 5 ignored**；`clippy --lib` 0；release
  2,138,624 字节（比 §7.15 少 512）；静态门 PASS。
- 仍未覆盖：`dispatch/inject.rs` 与 `beacon_api::beacon_inject_process` 的远程进程
  注入仍是 `VirtualAllocEx` + RWX/RX 私页（F6 范围，待 EDR 遥测证明被点名后再改）；
  本节的段映射只覆盖 BOF 本地装载器。F1 靶场需对照“段映射 vs 原私有分配”的告警差异与
  创建时 RWX 上限请求的命中情况。

### 7.17 WS-F2 扩展：高风险 Win32 的合成栈覆盖（2027-01-01）

- `dynapi` 的 8 个高风险 Win32 包装改为先用 `uwd::spoof!` 合成栈调用，失败才回落直接调用：
  `LoadLibraryA`、`LoadLibraryW`、`OpenProcess`、`VirtualAllocEx`、`VirtualProtectEx`、
  `WriteProcessMemory`、`CreateRemoteThread`、`CreateProcessW`。这些包装覆盖生产路径：
  BOF 导入解析的 `LoadLibraryA`、插件宿主的 `LoadLibraryW`、`beacon_api` 的注入/启动兼容 API，
  以及 `nativecall` 的 Win32 回退分支。
- 验证：`dynapi::tests` 7/7（新增 3 个：`LoadLibraryA/W` 返回同一模块句柄；自进程
  `VirtualAllocEx → WriteProcessMemory → VirtualProtectEx → CreateRemoteThread` 执行 6 字节
  shellcode 并以退出码 42 验证；`CreateProcessW` 启动 `cmd.exe /c exit 0` 并等待退出）；
  `plugin::tests` 3/3（真实 token/net/kerberos DLL 经 spoofed `LoadLibraryW` 加载）；
  `coffeeldr::tests` 52/52（真实 BOF 导入解析经 spoofed `LoadLibraryA`）；全量 specter
  **649 passed / 1 既有 WTS 环境失败 / 5 ignored**；`clippy --lib` 0；
  release 2,139,136 字节；静态门 PASS（249 个具名导入，敏感导入 0）。
- 未覆盖：`dispatch/inject.rs` 的原生注入实现位于 `cfg(all(windows, test))`，生产 Windows
  走 BOF `inject.o`，本轮未改；远程注入后端仍是 `inject.o` 的 CreateRemoteThread 链
  （F6，待 EDR 遥测证明被点名）。`dynapi::get_proc_address`/`GetModuleHandle*`/Toolhelp
  等高频调用未改为 uwd，避免逐调用解析开销；`Sleep`/Cronos 用的 `VirtualProtect` 也未改，
  因为其可能运行在堆已加密的 timer 回调里，uwd 解析会分配内存。

### 7.18 WS-E KCP 实时剪贴板插件化（2027-01-01）

- 新插件 `agent/specter/plugins/clipboard-plugin`（`specter-clipboard-plugin`，manifest
  名 `clip-rt`）：通过可选导出 `specter_plugin_realtime` 承接 KCP 通道 2610（2610 请求
  解码 → 原生 Win32 剪贴板 Get/Set → 2610 回执编码）；同时实现 `specter_plugin_handle`
  的 2610 原生路径，便于后续把 HTTP `CommandClipboard` 也切到插件。
- 插件 ABI 增补 `PluginRealtimeFn` / `EXPORT_REALTIME`（**可选导出**，ABI 版本仍为 1，
  既有 token/net/kerberos 插件不受影响）。宿主新增 `plugin::handle_realtime` 与
  `RealtimeOutcome::{Unavailable, Handled(Option<Vec<u8>>)}`：按需加载插件、用
  host alloc/free 取回回执；`Unavailable` 表示插件未加载/不支持/调用失败。
- `agent/specter/src/agent/screen_udp.rs` 的 2610 分支只调用插件，删除原生兜底；
  `dispatch/clipboard.rs` 删除 `apply_raw_clipboard_request` 与 Windows 原生 `imp`
  （398 → 168 行），只保留 HTTP `CommandClipboard` 的 BOF 路径与非 Windows 桩。
- master `asset_library` 把 `CommandScreenStream(2590)` 映射到 `clip-rt` 资产：
  `ensure_specter_asset` 在 2590 入队前先经 HTTP 队列下发插件，agent 处理 2590 前已缓存
  该资产，首次 2610 实时消息到达时宿主懒加载即可成功。插件 DLL 用静态 CRT 构建：
  `RUSTFLAGS='-C target-feature=+crt-static' cargo build -p specter-clipboard-plugin
  --release --target x86_64-pc-windows-gnu`，产物放在 `app/assets/plugins/clip-rt.dll`。
- 验证：`specter-clipboard-plugin` 3 passed / 1 ignored（超限请求拒绝、manifest；
  ignored 为手工真实写剪贴板往返）；`plugin::tests` 4/4（真实 DLL 加载 + KCP 2610
  Get → 回执解码；未知通道/非法载荷返回 Unavailable；既有 token/net/kerberos 加载仍过）；
  `screen_udp::tests::clipboard_downlink_is_answered_by_realtime_plugin` 通过（完整
  KCP v2 帧 → 插件 → `decode_response` Ok，request_id 保留）；`smartlink-app --lib`
  163 passed（新增 2590 → clip-rt 资产映射测试）；全量 specter **650 passed / 1 既有
  WTS 环境失败 / 4 ignored**；`clippy --lib` 0；release **2,136,576 字节**（比 §7.17
  少 3,072）；静态门 PASS。
- 边界/风险：实时 2610 现在依赖插件已下发并加载成功；插件缺失时请求被丢弃并记 debug
  （无原生兜底）。正常顺序是 master 先推资产再启动屏幕流；若 CommandAsset 下发/校验
  失败，实时剪贴板会无回执（HTTP `CommandClipboard` 仍可用 clipboard.o BOF，不受影响）。
  输入通道 2600 的迁移见 §7.19（采用宿主上下文头传递显示器矩形）。本轮以单测覆盖消息
  路由与真实插件调用，未做真实 KCP/网络 E2E；F1 遥测仍需验证 clip-rt 的临时文件加载行为。

### 7.19 WS-E KCP 2600 实时键鼠输入插件化（2027-01-01）

- 新插件 `agent/specter/plugins/input-plugin`（`specter-input-plugin`，manifest 名
  `input-rt`）：`specter_plugin_realtime` 承接通道 2600。宿主在 2600 批次前加 17 字节
  上下文头 `[has_rect u8][left/top/right/bottom i32 LE]`；插件解码后按当前采集显示器矩形把
  画布归一化坐标换算到虚拟桌面坐标，再分片调用 `SendInput`；`Ctrl+Alt+Del` 仍通过
  `sas.dll!SendSAS`；成功不回包（输入批以 8～16 ms 合批下发）。`specter_plugin_handle`
  也实现无上下文的 `CommandInput` 原生路径，HTTP 路径仍走 BOF `input.o`。
- Agent：`dispatch/input.rs` 删除 Windows 原生 `imp`（SendInput 实现与 6 个单测）与
  `apply_raw_input_batch`，只保留 `set_active_monitor_rect`/`active_monitor_rect` 状态与
  `realtime_envelope` 组装（约 590 → 215 行）；`screen_udp` 的 2600 分支改为调用
  `plugin::handle_realtime(INPUT_RT_PLUGIN, channel, &envelope)`，插件缺失时记录 debug 并
  丢弃（无原生兜底）；新增 `plugin::INPUT_RT_PLUGIN = "input-rt"`。
- Master：`asset_library` 新增 `preload_assets(command_id)`（主资产 + 附加预加载插件）；
  2590 `CommandScreenStream` 预下发 `clip-rt` + `input-rt` 两个资产。`ensure_specter_asset`
  改为循环 `preload_assets`，逐个按 `(agent_id, pid, name)` 的 SHA-256 去重后入队，确保
  两个插件都在 2590 之前进入 HTTP 队列。`input-rt.dll`（236,032 字节，静态 CRT）放入
  `app/assets/plugins/`。
- 验证：`specter-input-plugin` 8/8 通过（manifest、短/坏包络拒绝、文本按下/抬起与代理对、
  多屏坐标映射、Ctrl+Alt+Del 识别、侧键 mouseData、混合批次展开）；`plugin::tests` 5/5
  （新增真实 input-rt DLL 加载 + KCP 2600 上下文包络消费零位移鼠标批次并返回
  `Handled(None)`；错通道与裸包络返回 Unavailable；既有 clip-rt/token/net/kerberos 仍过）；
  `smartlink-app --lib` **164 passed**（`preload_assets(2590) == ["clip-rt", "input-rt"]`）；
  全量 specter **645 passed / 1 既有 WTS 环境失败 / 4 ignored**（删除的 6 个 SendInput
  逻辑单测已迁到插件 crate 并扩充为 8 个）；`clippy --lib` 0（agent 与 input 插件）；
  release **2,134,528 字节**（比 §7.18 少 2,048）；静态门 PASS。
- 边界/风险：2600 实时路径依赖 input-rt 资产成功下发并加载成功；缺失时该批输入被丢弃并记
  debug（没有原生 SendInput 兜底）。自动化只验证插件对零位移批次的真实消费，未向桌面注入
  有副作用的键盘/点击；多屏坐标换算由插件的纯函数单测覆盖。HTTP `CommandInput` 仍走 BOF
  `input.o`，不受影响。F1 遥测仍需验证 input-rt 的临时文件加载行为。

### 7.20 WS-F2 扩展：模块探测与 Toolhelp 快照的合成栈（2027-01-01）

- `dynapi::get_module_handle_a` / `get_module_handle_w` / `create_toolhelp32_snapshot`
  改为先用 `uwd::spoof!` 合成栈调用，失败回落直接调用。
- 未转换 `process32_first_w` / `process32_next_w`：实测 `uwd::spoof!` 每次约 **26.5 ms**
  （debug 构建；每次都重新解析 kernelbase 的 `.pdata` 与 gadget），放进逐进程枚举循环
  不可接受。调用方 `platform.rs` 的进程枚举与 `cronos` 的线程数探针都是每次操作/每个
  睡眠窗口只调一次 `CreateToolhelp32Snapshot`，该开销相对操作本身可接受。
- 验证：`dynapi::tests` 8/8（新增真实 `GetModuleHandleW` + `CreateToolhelp32Snapshot`
  + `Process32First/Next` 枚举到当前 PID 的往返）；全量 specter **646 passed / 1 既有
  WTS 环境失败 / 4 ignored**；`clippy --lib` 0；release 2,135,040 字节（比 §7.19 多 512，
  来自新增 uwd 内联代码）；静态门 PASS。
- 备注：`get_module_handle_w` 也被 `cronos_sleep` / `event_sleep` 每窗口调用一次，26.5 ms
  （debug，release 更低）相对 60 s 睡眠窗口可忽略；若后续 profiling 显示热点，可评估给
  uwd 的解析结果做缓存（uwd 0.3.5 本身不缓存）。

### 7.21 WS-E 持久化子系统插件化（2027-01-02）

- 新插件 `agent/specter/plugins/persist-plugin`（`specter-persist-plugin`，manifest 名
  `persist`，commands = `CommandPersist` 3000 + `CommandUninstall` 3010）：把
  `dispatch/persist.rs`（七种持久化安装/移除）与 `dispatch/uninstall.rs`（逐项清理、
  自删除、退出）整体迁入 DLL。插件结果编码为 `[kind u8][UTF-8 text]`：
  `0` = 成功文本、`1` = 错误文本、`2` = 成功文本且回包后退出；宿主适配器把它翻译回原有
  `CommandOutput` / `BeaconOutput` / `RespondThenExit` 语义，因此无需改动插件 ABI。
- Agent：`dispatch/mod.rs` 把 `mod persist` / `mod uninstall` 改为
  `#[cfg(any(test, not(windows)))]`（release Windows 不再编译原生实现，测试与非 Windows
  保留）；生产 Windows 经新增 `persist_entry.rs` / `uninstall_entry.rs` 路由到
  `plugin::handle_persist` / `handle_uninstall`；`plugin.rs` 增加 `call_plugin_raw` 与
  `persist_result_response` 适配器，`dispatch::text_output_response` 提为 `pub(crate)`。
- Master：`asset_library` 把 `CommandPersist` / `CommandUninstall` 映射到 `persist` 插件
  资产，沿用 `ensure_specter_asset` 在下发命令前先推送的机制；`persist.dll`（371,200 字节，
  静态 CRT）已放入 `app/assets/plugins/`。
- 验证：`specter-persist-plugin` 5 passed（manifest、结果编码、3 个 name-spec 解析测试）；
  `plugin::tests` 7/7（新增真实 persist DLL 的解析错误 → `BeaconOutput` 包装；`kind=0` →
  `CommandOutput`、`kind=2` → `RespondThenExit` 的适配器单测）；`smartlink-app --lib`
  **165 passed**（新增 persist/uninstall 资产映射）；全量 specter **648 passed / 1 既有
  WTS 环境失败 / 4 ignored**；`clippy --lib` 0（agent 与 persist 插件）；release
  **2,096,128 字节**（比 §7.20 少 **38,912**，来自 release 移除原生 persist/uninstall）；
  静态门 PASS。
- 边界/风险：生产 Windows 的持久化与卸载现在依赖 `persist` 资产成功下发并加载；资产缺失
  时命令返回 `BeaconOutput` 错误，不会执行任何持久化动作（失败即停）。本轮验证了错误包装
  与 `kind=2` 的退出信号映射，但**没有**在真实机器上执行会改动注册表/计划任务/服务/文件的
  成功路径安装或真实卸载（沿用原测试的路径重定向/stub 覆盖）。真实 F1 遥测需重新采集
  persist.dll 加载与持久化动作的事件。

## 8. 附录 · 行为特征与 API 选择策略（2026-12-31）

### 8.1 先校正认识

- 行为检测看的是**内核可见的事实**：进程/线程创建、句柄访问掩码、内存分配与保护位变化、镜像加载、
  注册表/文件/网络操作、令牌操作等。换一个更冷门的 API **不会让这些事实消失**，只是换了调用路径。
- 冷门/未公开 API 能帮到的层面只有：静态导入表特征、用户态 hook 特征、便宜的 API 序列规则；
  对 ETW-TI / 内核回调 / 内存扫描无效。**稀有 API 组合本身也是异常特征**（"为什么这个进程只调这些冷门函数"）。
- 因此原则是：**换行为，而不是只换 API 名**；API 选择只是第二层。

### 8.2 真正有效的优先级

| 优先级 | 策略 | 说明 |
|---|---|---|
| 1 | **减少观测面本身** | 能在进程内 BOF 完成的就不做跨进程注入；能用自身令牌就不 OpenProcess/AdjustTokenPrivileges；能读已有对象就不新建 |
| 2 | **让调用栈可信** | indirect syscall + 全量调用栈伪造（F2）；代码页走合法模块背书（F5），避免私有 RX 页 |
| 3 | **走更底层调用路径** | ntdll 的 `Nt*`/`Zw*` 直接 syscall，绕开 Win32 包装与用户态 hook（已有 `nativecall`/`syscall`，继续扩展到 F2/F5） |
| 4 | **选用低噪声机制** | 优先复用现有进程/线程/句柄；减少高风险操作（见 8.4）；控制频率与时间窗（低慢、抖动、批量） |
| 5 | **冷门 API 只是第 5 层** | 躲静态导入名单、旧式 hook；需要兼容性矩阵 + 实测，不作为主策略 |

### 8.3 可作为"更底层路径"的 API 类别（不是"安全 API"，EDR 同样在看）

| 能力 | 可考虑的低层调用 | 备注 |
|---|---|---|
| 内存 | `NtAllocateVirtualMemory`、`NtProtectVirtualMemory`、`NtFreeVirtualMemory`、`NtMapViewOfSection`、`NtCreateSection` | 已有间接 syscall；改保护位仍会被内核记录 |
| 线程/执行 | `NtCreateThreadEx`、`NtQueueApcThread`、`NtSetContextThread`、`NtContinue`、`RtlCreateUserThread`、线程池回调（`TpAllocWork`/`TpPostWork`、`RtlRegisterWait`） | 线程创建/APC 投递仍是高价值遥测 |
| 进程 | `NtCreateUserProcess`（+ `RtlCreateProcessParametersEx`）、`NtResumeProcess`、`NtTerminateProcess` | 比 `CreateProcessW` 少一层用户态路径，但内核进程创建回调照旧 |
| 枚举 | `NtQuerySystemInformation`（SystemProcessInformation / SystemModuleInformation / SystemHandleInformation）、`NtQueryInformationProcess`、PEB/Ldr 遍历 | 比 Toolhelp32 少一些特征，但仍可被枚举遥测看到 |
| 令牌/权限 | `NtOpenProcessToken`、`NtAdjustPrivilegesToken`、`NtSetInformationToken`、`NtImpersonateThread` | 提权语义本身是强信号 |
| 对象/注册表/文件 | `NtOpenDirectoryObject`、`NtQuerySymbolicLinkObject`、`NtCreateFile`/`NtOpenFile`/`NtSetInformationFile`、`NtOpenKey`/`NtSetValueKey` | 覆盖范围广，兼容性需矩阵验证 |
| 模块加载 | `LdrLoadDll`、`LdrGetProcedureAddress`、`LdrRegisterDllNotification` | 比 LoadLibrary/GetProcAddress 少用户态包装；加载行为本身有遥测 |
| 同步/等待 | `NtDelayExecution`、`NtCreateEvent`、`NtWaitForSingleObject` | 睡眠/定时器模式本身是特征（sleep obfuscation 相关） |

**不要误以为"用了 Nt* 就隐身"**：这些正是 EDR 主要 hook/采集的对象；`NtSetInformationThread(ThreadHideFromDebugger)`、
`NtQueueApcThread`、`NtMapViewOfSection` 等早已是公开的告警点。

### 8.4 高信号 API / 行为（尽量避免出现在同一条链里）

- 跨进程组合拳：`OpenProcess` → `VirtualAllocEx` → `WriteProcessMemory` → `VirtualProtectEx` → `CreateRemoteThread`
  （当前 BOF `inject.o` 仍在走这套）；
- `SetWindowsHookEx`、`QueueUserAPC`、`NtSetInformationThread(hide from debugger)`、`MiniDumpWriteDump`、
  `AdjustTokenPrivileges`/`DuplicateTokenEx` 组合；
- 进程内 `VirtualAlloc(RWX)` / 私有 RX 执行页 / 无背书线程起点；
- 高频句柄扫描（`CreateToolhelp32Snapshot` 循环）、短时间大量网络连接、注册表/服务/计划任务写入。

### 8.5 兼容性与验证要求

- 未公开 API 随 Windows 版本变化：一律 `dynapi`（哈希解析）+ 版本探测 + 文档化回退；每个新 API 记录
  `min build` 与验证过的 build 范围；Win10 21H2 / Win11 各版本 + Server 至少要测一套。
- 每个替换都要进 **F1 遥测矩阵**：同一行为用旧 API vs 新 API 在目标 EDR 下的告警差异，才决定是否替换。
- 不要为了"冷门"引入不稳定：稳定性/兼容性回归优先于减少一条 strings 特征。

### 8.6 对方案的落点

- **WS-F1** 里增加"API 选择对照"：同一操作用 Win32/`Nt*`/冷门调用各测一次，记录告警差异；
- **WS-C（dynapi）** 负责"能以哈希/动态方式拿到任意 Nt*/Ldr*/Tp* 指针"，不预设白名单；
- **WS-F2/F5** 先做调用栈与模块背书，再评估具体 API 替换——这是"行为层"的主收益
  （把 `OpenProcess` 这类当前仅栈伪造的调用也统一纳入）。

## 9. 推荐组合（2026-12-31 GitHub 二轮调研后的最佳实践）

### 9.1 判断标准

- **可测量** > 理论隐蔽；先用本地遥测记录器看到"我们的行为长什么样"，再决定改什么。
- **行为降噪** > 冷门 API；栈伪造/模块背书/加密睡眠/减少跨进程操作 才是主收益。
- **Rust 原生可集成**（项目是 Rust agent）；优先能作为 crate 依赖或直接参考实现的项目。
- **可维护/可回滚**：自研在树外只选少量成熟依赖；每个都有兼容性与许可证检查。

### 9.2 最佳组合（直接对应工作流）

| 层 | 首选（调研结论） | 备选/参考 | 落地到 |
|---|---|---|---|
| **遥测基线（先做）** | **RedEdr**（524★，2026-08；抓 ETW/ETW-TI/内核回调/ntdll hook/调用栈，本地 UI/JSON）、**EDR-Telemetry**（2,008★，2026-12；EDR 遥测矩阵，CC BY-NC 4.0）、**rustinel**（570★，2026-12；Rust 开源 EDR，Sigma/YARA） | Moneta、pe-sieve、Hunt-Sleeping-Beacons、Atomic Red Team、MITRE T1055 | **WS-F1** |
| **调用栈伪造** | **joaoviictorti/uwd**（225★，2026-01，Rust，SilentMoonwalk 风格动态栈伪造 crate，MIT/Apache） | Kudaes/Unwinder（390★，2025-02，宏式 `call_function!`/`indirect_syscall!`）、WithSecureLabs/CallStackSpoofer（真实栈模板）、**CET-Enum-CallStack-Spoofer**（74★，2026-07，CET 合规新方向，先做 spike） | **WS-F2** |
| **系统调用** | 现有 `syscall/` + 继续扩面（哈希 SSN 解析/间接 syscall 已做） | CallGhost（10★，2026-06，Rust 直接 syscall 框架）、rust_syscalls（238★）、RustVEHSyscalls（167★）、HellHall | WS-C/F2 |
| **睡眠遮蔽** | **Kudaes/Shelter**（392★，2025-06；无 timer/APC/HWBP、去执行权限、整 PE 加密）或 **hypnus**（294★，2025-12，Rust crate，线程池定时器/等待/APC + 动态栈伪造 + CFG） | Ekko/Foliage/Cronos（旧） | **WS-F3** |
| **加载器 / module-backed** | **NovaLdr**（267★，2024-06，Rust module stomping 思路）、**SweetDreams**（236★，2023）、**KaplaStrike**（285★，2026-03，module overloading + `.pdata` + `NtContinue`） | 自研 `NtCreateSection`/`NtMapViewOfSection` + `RtlAddFunctionTable` | **WS-F5** |
| **动态 API 解析** | 自研 `dynapi.rs`（PEB/导出表哈希，见 §10/附录 §8） | DInvoke_rs（369★）、Doge-Gabh（330★，2024）、CallGhost | WS-C |
| **注入** | 仅作候选，先测量：PoolParty（1,297★）、RefinedPool（8★，2026-02）、LibTPLoadLib（89★，2025-11） | 现阶段 BOF `inject.o` 保持 | WS-F6 |
| **C2 架构参考** | Sliver（12,631★，2026-12-30）、Mythic（5,016★，2026-12-30）、AdaptixC2（4,085★） | — | WS-D/E 的架构与插件化参考 |

### 9.3 调研结论（"最好的方式"）

1. **先测后改**：把 RedEdr + EDR-Telemetry 作为 WS-F1 的必选工具，输出"动作→遥测→告警"矩阵；
   没有它，任何"更冷门 API"都无法证明收益。
2. **栈 + 系统调用是第一优先**：采用 uwd（或 Unwinder）做全量 indirect syscall 调用栈伪造；
   CET 合规版本（CET-Enum-CallStack-Spoofer）作为 Windows 11 CET 环境下的 spike，默认不动。
3. **睡眠升级到 Shelter 级**（或先用 hypnus 过渡），替换现有 hardened Cronos；先单点验证再替换。
4. **module-backed 执行**（NovaLdr / SweetDreams / KaplaStrike 思路）优先于"换冷门 API"，因为它直接去掉
   "私有 RX 页"这一强特征。
5. **动态 API 解析自研在树内**（体积/可控性/许可证），只参考 DInvoke_rs / Doge-Gabh / CallGhost 的做法；
   先替换高危导入（WS-C2），并用 PE 导入表门禁验收。
6. **冷门/未公开 API 是最后一层**：只在"高信号 API 必须用到且无低层替代"时使用，必须进 F1 矩阵与版本兼容矩阵（见 §8）。
7. 注入后端（PoolParty/RefinedPool/LibTPLoadLib）**只在测量显示现状被点名时**再引入；不要默认上。

### 9.4 对波次的调整

- W1 之前加 **W0（半天）**：接 RedEdr + EDR-Telemetry，跑一遍当前 Specter，产出基线矩阵；
- W7 的 F2/F3 依据 9.2 的"首选"实施，并把 uwd/Unwinder 的引入方式（crate 依赖 vs 树内）作为第一个决策点；
- 其余波次（W1–W6）不变。

### 9.5 GitHub 三轮调研与工具链硬约束（2027-01-01）

| 项目 | 版本/许可/活跃 | 能力 | 导入可行性（本机 GNU + 无 NASM/无 MASM） |
|---|---|---|---|
| `joaoviictorti/uwd` | 0.3.5，MIT/Apache-2.0，2026-01 | `spoof!`/`syscall!`，Synthetic/Desync；仅 x64，支持 GNU 与 MSVC | **GNU 构建需 NASM**（`nasm-rs`）；本机无 NASM，若引入需先装 NASM 或裁剪/替换其 asm；依赖 `dinvk` |
| `joaoviictorti/hypnus` | 0.2.0，MIT/Apache-2.0，2025-12 | TpSetTimer/TpSetWait/APC 睡眠 + 栈伪造 + CFG 注册，基于 `uwd` | 同样受 `uwd` 的 NASM 约束；可作为有 timer/APC 遥测时的过渡方案，不是 Shelter 级 |
| `Kudaes/Shelter` | 0.1.2，Apache-2.0，2025-06 | AES-128 全 PE 加密、ROP 睡眠、去执行权限、无 timer/APC/HWBP | `src/stub.asm` 是 **MASM 语法**（`STRUCT`/`PROC`/`.code`），且依赖 `dinvoke_rs`/`unwinder`；GNU 构建需移植该 asm 为 GAS/NASM |
| `Kudaes/Unwinder` | 0.1.1，MIT，2025-02 | SilentMoonWalk `call_function!`/`indirect_syscall!` + 栈替换 | `build.rs` 用 `cc` 编译 `gateway.asm`（MASM），同样需 MSVC/masm 或移植 |
| `MrTiz/CET-Enum-CallStack-Spoofer` | 74★，GPL-3.0，2026-07 | CET 合规线程池枚举回调栈伪造，全帧属于签名模块 | 仅 PoC；GPL-3.0 与本项目 GPL-3.0-only 兼容但需彻底审计与适配； unsuitable 直接依赖 |
| `lcalzada-xor/poolparty-oxide` | 4★，Apache-2.0，2026-10 | 纯 Rust PoolParty IOCP/NtSetIoCompletion 注入，无外部 Win32 crate | 依赖 `zada-xor`（未上 crates.io），可直接读源码移植；**只在 F1 实测证明 `inject.o` 被点名后引入** |
| `Karib0u/rustinel` | 571★，Apache-2.0，2026-12 | Rust 开源 EDR（Sigma/YARA/IOC，跨三平台） | 适合 F1 靶场遥测回放，非 agent 依赖 |

**决策更新**：
1. 不再自研 WS-F2 trampoline（两轮实验均在全量测试下失败，见 §7.13）。
2. F2 首选 **uwd**，但引入前必须先解决 GNU/NASM 约束：在 MSVC 环境编译验证，或安装 NASM 后验证 `uwd` 0.3.5 的 GNU 路径；若两者都不可行，则把 `uwd::spoof`/`syscall` 的 asm 逻辑移植到现有 `global_asm!`（工作量显著，应单独立项）。
3. F3 首选 **Shelter** 的 ROP 全 PE 加密设计；本机无 MASM，直接依赖不可行，需先移植 `stub.asm` 或在 MSVC 工具链验证。当前已落地的 `SLEEP_TECHNIQUE_EVENT`（§7.11）与 60s 有界窗口（§7.12）作为过渡，默认 HARDENED 不变。
4. F6 注入后端以 `poolparty-oxide` 为参考实现，不在无遥测证据时直接切换 `inject.o`。
5. F1 真实 EDR 矩阵优先引入 `rustinel` + `RedEdr` + `EDR-Telemetry` 做本地事件采集与规则回放。

### 9.6 NASM 与 uwd 隔离 spike（2027-01-01）

- 已下载便携 NASM 2.16.03 到 `C:\Users\yaya2\tools\nasm\nasm-2.16.03`（不进仓库），解除
  `uwd` 0.3.5 GNU 构建的 NASM 约束。
- 新增独立隔离包 `tests/uwd-spike`（`[workspace]` 独立，不进主 workspace）：
  - `uwd::syscall!("NtAllocateVirtualMemory" / "NtFreeVirtualMemory")` 往返；
  - `uwd::spoof!(Sleep)` Win32 调用；
  - 50 次重复 syscall 压力测试。
  连续 3 轮全通过（每轮 3 tests passed），证明成熟库在 GNU 工具链下**稳定可行**。
- 正式接入已完成（见 §7.14）：`syscall/uwd_syscall.rs` + `syscall/wrappers.rs` 四个
  高频内存 syscall，全量两轮通过、clippy 0、静态门 PASS；GNU 路径已实测，MSVC 构建路径
  待有 MASM 的机器验证。

## 10. 工期与里程碑估算（单人、顺序推进）

| 波次 | 内容 | 估算 | 完成标志 |
|---|---|---|---|
| **W0** | 遥测基线（RedEdr + EDR-Telemetry + Moneta/pe-sieve/Hunt-Sleeping-Beacons，跑一遍 Specter） | 0.5–1 天 | 动作→遥测→告警矩阵 |
| **W1** | WS-A 持久化 spec（agent TLV + master 生成/保存/下发 + 3010 卸载 + 删默认值） | 1–2 天 | 随机名称生效、WinSync* 归零 |
| **W2** | WS-B 资产通道 + 7 个 BOF 外置（`CommandAsset`、AssetStore、master 资产库） | 2–4 天 | agent 无 `.o` 指纹、BOF E2E 通过 |
| **W3** | WS-G 快赢（no-op 配置/pe_stomp/文档/门脚本） | 0.5 天 | 死代码清零、门脚本扩展 |
| **W4** | WS-C 动态 API 解析 + 导入表最小化 | 2–3 天 | 敏感导入 0、dynapi 单测 |
| **W5** | WS-D 插件宿主 + token/kerberos 试点 | 3–5 天 | 插件可装卸、命令等价 |
| **W6** | WS-E 迁移与瘦身（token→kerberos→network→KCP 实时→屏幕流） | 5–10 天 | 体积/依赖收缩、E2E 通过 |
| **W7** | WS-F 行为层（F1 基线已做则 F2 栈伪造、F3 Shelter 睡眠、F5 模块背书、F4/F6/F7） | 5–10 天（可与 W4 并行） | EDR 实测矩阵改善 + soak 通过 |

**总计**：单人约 **4–6 周**（W0 可并行；W7 的 F2/F3 可与 W4 并行；其余按顺序 W1→W2→W4→W5→W6）。
关键路径：**W1 → W2 → W5 → W6**（持久化 spec 与资产通道是插件化的前置条件）。

**每个波次的出口门**：`cargo fmt --all -- --check` → `cargo clippy -p <crate> --lib` →
`cargo check -p <crate> --all-targets` → `cargo test -p <crate> --lib -- --test-threads=1` →
相关 E2E → 文档更新 → 独立提交。

## 11. 未完成事项重排方案（2027-01-02，稳定优先）

> 本节覆盖 §4/§10 中尚未完成的部分；原 §10 工期表保留作历史参考，优先级以本节为准。

### 11.1 当前事实

- 仓库干净，`main = 5d26a15`，与 `origin/main` 同步。
- release：**2,096,128 字节**（引入 uwd 前的基线为 2,100,736，净少 4,608）。
- 当前插件资产合计 **1,589,760 字节**（kerberos/net/token + clip-rt/input-rt/persist）；
  master 侧包体因此增加约 844 KB。**Agent exe 大小与 master 总交付字节必须分开报告。**
- 测试：specter **648 passed / 1 既有 WTS 环境失败 / 4 ignored**；smartlink-app
  **165 passed**；clippy 0；静态门 PASS。以上只是本机单测/集成测试，**不等于真实 EDR、
  真实持久化、真实屏幕流链路的稳定性**。

### 11.2 新原则（硬约束）

1. **稳定优先于功能数量**。影响高频路径、关键退出流程的东西必须在主程序，或插件失败
   时能显式报错、绝不静默丢。
2. **插件必须可回退或可确认加载成功**；没有“加载失败时怎么办”的插件迁移不算完成。
3. **先测量后改行为**：F1 真实遥测没出数据前，不再扩大 F2/F3/F6/F7 的实现。
4. **每个改动独立提交、逐项验收；失败就回退**，不把半成品留在默认路径。
5. **插件化不是瘦身手段**：Agent 缩小与 master 总包变大是两本账，不能用前者冒充后者。

### 11.3 未完成事项（按执行顺序）

#### U1 插件基础稳定性收尾（先做，不新增功能）

- **U1.1 实时剪贴板/键鼠的加载确认**：屏幕流启动命令（2590）处理时，主程序先确认
  `clip-rt`、`input-rt` 已成功加载；失败要显式报错（并自动停止启动屏幕流），不能等
  第一条 2600/2610 消息才发现没反应，也不能静默丢弃。
- **U1.2 持久化/卸载的资产确认**：收到 3000/3010 时先确认 `persist.dll` 加载成功；
  失败返回明确错误、**不执行任何清理或安装**。补一条真实链路 E2E：真实加载 DLL →
  插件返回 `kind=2` → 宿主映射为 `RespondThenExit`（无副作用参数或隔离环境）。
- **U1.3 插件二进制一致性门禁**：master 用 `include_bytes!` 嵌入 `.dll`，必须加门禁/
  构建步骤，防止源码更新而提交的 DLL 是旧的（否则测试过了、实际发的是旧代码）。
- **U1.4 伴生测试**：缺资产、加载失败、错误入口三种场景都要有可观察结果（明确报错/
  不启动），不再只测成功路径。

**U1 进度（2027-01-02）**

- U1.1 已实现：`plugin::ensure_realtime_plugins()` 在 2590 启动前强制加载并确认
  `clip-rt`、`input-rt` 都导出 `specter_plugin_realtime`；`start_screen_stream` 改为
  `Result`，失败时由 `ecdh_loop` 通过 `handle_ecdh_dispatch_result` 发送错误回包，
  不再静默启动或等首条 2600/2610 消息才发现。
- U1.2 已实现加载确认：`handle_persist`/`handle_uninstall` 在调用插件前先执行
  `ensure_plugin_loaded(PERSIST_PLUGIN)`；失败直接返回错误，不进入任何安装/清理。
  真实 `kind=2`/RespondThenExit 场景的隔离环境 E2E 仍待补。
- U1.3 已加门禁：[check-plugin-assets.ps1](</D:/HK/smart1.0/scripts/check-plugin-assets.ps1>)
  对比 `app/assets/plugins/*.dll` 与 `target/x86_64-pc-windows-gnu/release` 构建产物
  SHA-256；本轮 6/6 PASS，`-Build` 可按静态 CRT 重建后复验。
- U1.4 已有：`plugin::tests::` 9 passed（真实插件加载/实时入口/错误输入），新增
  `realtime_plugins_are_confirmed_with_realtime_export` 与
  `missing_plugin_returns_asset_error_without_partial_load`。缺资产/加载失败的屏幕流
  回包 UI 显示和真实 `kind=2` 隔离 E2E 仍待验证。
- 本轮总验证：全量 specter **654 passed / 1 既有 WTS 环境失败 / 4 ignored**；
  release 2,182,656 字节；静态门 PASS；插件资产一致性 PASS (6/6)。

#### U2 插件边界（已确认）

- **网络枚举保留插件（不再回主程序）**。按用户要求把它改造并改名为**“信息收集”**：
  - 线协议沿用 `CommandNet`（2100）及既有 1–9 子命令，先保证旧调用不坏；新增子命令
    u32 值（10 起）由 core 追加解析。插件/资产内部名建议 `recon`、显示名“信息收集”；
    若要求资产名也用中文，在实现前确认（资产名走 CommandAsset UTF-8 字符串，理论上可用）。
  - 新增只读收集项：
    - 安全软件：杀毒 / EDR / 防火墙 / 主机安全产品（Windows SecurityCenter2 的
      AntiVirusProduct/FirewallProduct/AntiSpywareProduct、Defender 状态、已知厂商
      服务与卸载注册表项交叉核对）；
    - 拦截/代理相关：系统代理（WinHTTP/WinINET）、已知抓包/代理/过滤驱动与相关服务、
      防火墙状态（只读，不修改任何配置）；
    - 系统信息：OS 版本/内部版本/架构、主机名、域/工作组、当前用户、启动时长、
      已安装软件清单（注册表 Uninstall 项，截断保护）。
  - 输出必须区分“已确认/疑似/未检测到”，写清来源；非 Windows 返回平台不支持；
    所有检测只读、低噪声、不得调用会触发拦截/弹窗的主动探测。
  - 测试：现有 9 子命令不回归 + 新子命令在测试机/无产品环境两条路径可复现。

**U2 进度（2027-01-02，第一版）**

- 插件 manifest 内部名已改为 `recon`，宿主/资产库槽位同步为 `recon`；文件名仍沿用
  `app/assets/plugins/net.dll` 与 `specter-net-plugin`，避免一次性改动文件与构建脚本。
- `CommandNet`（2100）1–9 子命令保持兼容；新增只读子命令：
  - `10`：安全产品（SecurityCenter2 + Defender 状态 + 已知服务/注册表交叉）
  - `11`：代理/过滤（WinINET/WinHTTP + 已知抓包/过滤服务）
  - `12`：系统信息（OS、架构、主机名、域/工作组、当前用户、启动时长）
  - `13`：已安装软件（Uninstall 注册表，最多 200 项，单字段截断 256 字符）
- 输出为制表符分隔文本 `[subcmd u32][len-prefixed UTF-8 report]`，每条含
  `category / confidence / source / name / detail`，`confidence` 区分 `confirmed`、
  `suspected`、`not_detected`、`unsupported`；全部只读、无主动探测、无配置修改。
- 重建静态 CRT DLL 后已更新 `app/assets/plugins/net.dll`；
  `plugin::tests::` 9 passed，`specter-net-plugin` 19 passed / 1 ignored，
  `smartlink-app` 165 passed，插件资产门禁 6/6 PASS，静态门 PASS。
- 仍待：core 回调解析对 10–13 的独立展示与 UI“信息收集”命名；无产品环境路径复现；
  真实 EDR 产品清单交叉核对。

**U2 只读探针验证（2027-01-02）**

- `specter-net-plugin` 新增 2 个单测：
  - `format_findings_uses_classified_columns_and_truncates_detail` 锁定分类列、
    来源列与 256 字符截断；
  - `live_recon_probes_do_not_panic_and_are_read_only` 在本机真实执行 10–13
    四类只读探针，确认均有输出、软件清单 ≤200、每条含合法置信度与来源。
- 验证：`specter-net-plugin` **21 passed / 1 ignored**；clippy 0；
  specter 全量 **660 passed / 1 既有 WTS / 6 ignored**；core 1007 passed；
  release 2,188,288 字节；静态门与 7 插件资产门禁 PASS。

**U2 core 回调进度（2027-01-02）**

- `core/src/dispatch/network/recon.rs` 已接管 `CommandNet` 子命令 10–13，按
  `ReconSecurityProducts`、`ReconProxyFilters`、`ReconSystemInfo`、
  `ReconInstalledSoftware` 生成 `AgentResponse` 事件，`output` 为插件原始只读报告，
  `Message` 标注类别与字节数；缺报告字节按无效回调载荷拒绝。
- 测试：`core::dispatch::network::tests::recon::` 4 passed；`smartlink-core` 全量
  **1006 passed**；`smartlink-app` 全量 **165 passed**。
- 仍待：前端 UI 中文显示名与专门展示视图；无产品环境路径与真实 EDR 清单交叉核对。

**U2 前端任务入口进度（2027-01-02）**

- `master/src/lib/agentApi.ts` 新增 `RECON_SUBCOMMANDS`、`RECON_SUBCOMMAND_LABELS` 与
  `taskReconWith()`：以 `CommandID=2100`、`PayloadBase64=[subcommand u32 LE]` 下发
  10–13 只读收集；base64 用纯 TypeScript 实现，不依赖 `btoa`/`Buffer`。
- `agentApi.test.ts` 增加子命令任务体与越界拒绝测试；本机当前未安装 `node.exe`，
  **前端单测与 tsc 未执行**，需在具备 Node 的构建机上验证后纳入默认 UI。
- 实时剪贴板/实时键鼠/持久化+卸载/屏幕流按已确认方向维持插件；token/Kerberos 维持插件。
  以上都要求 U1 的加载确认机制。

#### U3 uwd 保留（已确认）与后续约束

- **`uwd` 保留（用户决定），不撤回现有覆盖**（syscall wrappers、LoadLibrary/OpenProcess/
  注入原语/CreateProcessW、模块探测/Toolhelp、OpenProcess 合成栈）。
- 不再“无脑扩面”：新增 uwd 覆盖点前要有 F1 真实遥测或明确热点论证；高频循环
  （如逐进程 `Process32First/Next`）不接（实测每次约 1.1 ms，release）。
- 删除自研 `spoof.rs`/`spoof_trampoline` 是确定收益，继续保持删除。
- 当前每次约 1.1 ms 的解析开销记为后续优化点（缓存等），不作为回退理由；
  若 F1 实测发现稳定性问题，再按具体路径回退。

#### U4 WS-E 屏幕流插件（独立里程碑，先设计再写）

当前状态：`screen_bridge.rs` / `screen_udp.rs` / `screen_udp_kcp.rs` / `screen/stream/**`
全部仍在 Agent，**本里程碑尚未开始**。现有插件 ABI 只有同步请求-响应和单次实时回调，
不足以迁移屏幕流（长驻、60fps、要收键鼠/剪贴板/控制事件、要与既有 UDP/KCP 会话协作）。

步骤：

1. **设计流式插件接口**：启动/停止、插件→宿主的帧与状态回传、宿主→插件的键鼠/剪贴板/
   停止事件、错误上报、加载确认、ABI 版本。先写文档和空白实现，不碰现有屏幕实现。
2. **试点只迁采集+编码**：传输、会话调度、UDP/KCP 仍在 Agent；插件失败时继续走现有
   实现。验收：本机回环真实推流、键鼠/剪贴板联动、断流/重连、插件缺失时明确失败。
3. **稳定后再迁生命周期/调度**：只有试点通过多轮全量测试与真实推流 soak 后才切换。
4. **验收门**：真实推流 E2E、多轮 soak、静态门、release、Agent/插件/总字节报告；

**U4 阶段 1 进度（2027-01-02，接口与骨架，未切换默认路径）**

- 设计文档：[PLAN-U4-STREAM-PLUGIN.md](PLAN-U4-STREAM-PLUGIN.md)。
- 新增 workspace crate `specter-screen-capture-plugin`（资产名 `screen-capture`）：
  仅做采集+编码试点，通过 `CommandNet` 子命令 20/21/22 返回
  `[subcmd u32][width u32][height u32]` / `[subcmd u32][frame_count u32][ScreenFrame::encode()...]`
  / 空停止响应；参数有上界与 Windows-only 保护。
- 宿主 `plugin::ensure_screen_capture_plugin()` 提供缺资产的可读错误；
  `core::dispatch::network::recon` 已能解析 20/21/22 并生成
  `ScreenCaptureInit` / `ScreenCapturePump` / `ScreenCaptureStop` 事件。
- 验证：`specter-screen-capture-plugin` 2 passed（debug/release），
  `core::dispatch::network::tests::recon` 5 passed，`plugin::tests::` 10 passed，
  `smartlink-core` 全量 **1007 passed**，specter 全量 **657 passed / 1 既有 WTS / 6 ignored**；
  `fmt`、`clippy -- -D warnings`、`check --all-targets` 通过；release 2,182,656 字节；静态门 PASS。
- 已嵌入静态 CRT 产物 `app/assets/plugins/screen-capture.dll`（350,208 字节，
  SHA256 前缀 290E8061B6F9）；master `preload_assets(CommandScreenStream)` 在原有
  `clip-rt`、`input-rt` 之后追加 `screen-capture`；资产门禁已升级为 7/7 PASS。
- 仍待：将 2590 采集循环可选切换到该插件；真实推流、断流/重连、键鼠/剪贴板联动与 soak；
  默认路径未切换。

**U4 宿主控制 API 进度（2027-01-02）**

- `agent/specter/src/plugin.rs` 新增 `screen_capture_init` / `screen_capture_pump` /
  `screen_capture_stop`，统一封装 `CommandNet` 20/21/22 控制帧与子命令回显校验；
  `pump` 返回 `(frame_count, concatenated encoded ScreenFrame bytes)`，由调用方逐帧解码。
- 测试 `screen_capture_pilot_control_paths` 验证越界参数被拒绝、stop 在 init 前调用安全；
  `plugin::tests::` 11 passed，全量 specter **658 passed / 1 既有 WTS / 6 ignored**，
  release 2,182,656 字节，静态门与 7 插件资产门禁 PASS。
- 仍待：在 2590 可选路径调用上述 API 并接入真实推流/回环 E2E；默认路径未切换。

**U4 可选 2590 接线进度（2027-01-02，默认关闭）**

- `screen_bridge.rs` 已接入 `memory_execute == 1` 开关（复用 `MemoryExecute` 配置键）：
  无 UDP 加速通道时 `start_screen_stream` 先加载并初始化 `screen-capture`，失败直接报错；
  `pump_and_send_screen` 在插件模式逐个 `ScreenFrame::decode()` 后按现有 TCP 2590
  回调发送；`stop_screen_stream` 调 `screen_capture_stop()`。
- 默认 `memory_execute = 0`，原生采集/UDP/KCP 路径保持原样；UDP 加速通道存在时也不走插件分支。
- 仍待：真实回环推流、键鼠/剪贴板联动、断流/重连、多轮 soak 后决定是否把开关设为默认。
   不通过立即回退。

#### U5 WS-F1 真实遥测基线（所有行为层改动的前置）

- 在隔离的 Windows 测试机（VM）安装 Sysmon（或目标 EDR 试用版），并在授权范围内开启
  ETW/ETW-TI 采集。
- 用当前 Specter 实际跑一遍：BOF 加载、进程内内存操作、跨进程注入、Harded/Event 睡眠、
  插件加载、持久化（仅临时路径）、屏幕流。
- 产出：把 `docs/refactor/EDR-TELEMETRY-MATRIX.md` 的 `UNVERIFIED` 行替换为真实
  “动作 → 事件 → 告警级别/规则名”，并保留原始日志路径。
- 没有这张表：F3 完整版、F6、F7 不做；F2/uwd 只当候选，不声称有效。
- **2027-01-02 进展（有限）**：本机非管理员、仅 Windows Defender（实时/行为监控开启）
  下跑完整 specter 测试（648 passed/1 既有 WTS/4 ignored），Defender Operational 日志
  只新增 1 条 2010 信息事件，1116/1117 告警 0 条。Sysmon 未安装；Security 日志、
  auditpol、ETW `-ets` 会话均因无管理员被拒。两次自动 `RunAs` 均被 UAC 取消，未做任何
  系统改动。已准备 `scripts/f1-elevated-collect.ps1`（非管理员失败路径已验证，提权路径
  未执行）。
- **2027-01-02 管理员跟进（Sysmon + Defender 已完成首次实测）**：管理员会话安装
  Sysmon 15.31.0.0（服务运行中），应用 6 类事件配置（ProcessCreate/NetworkConnect/
  ProcessTerminate/DriverLoad/CreateRemoteThread/RawAccessRead）并在测试前清空日志；
  跑完整 specter 测试（648 passed/1 既有 WTS/4 ignored）。Sysmon 记录 155 条
  （NetworkConnect 46、ProcessCreate 37、RawAccessRead 35、ProcessTerminate 34、
  CreateRemoteThread 3、DriverLoad 0）。归因：测试进程树 15 个进程（含 3 个
  Notepad 子进程、6 个 cmd 测试子进程、3 个 Notepad 派生的 WerFault）；3 条
  CreateRemoteThread 全为测试进程→3 个 Notepad；10 条本地回环网络；RawAccessRead
  35 条均为 System/lsass/cargo 背景（测试树 0）。Defender 前后均 1083 条、新增 0、
  1116/1117 告警 0。证据：`docs/refactor/f1-elevated-2027-01-02.json`、
  `f1-elevated-events-detail.json`、`f1-artifacts-2027-01-02/`；采集脚本
  `scripts/f1-elevated-collect.ps1`、导出脚本 `scripts/f1-export-sysmon-details.ps1`。
- **U5 仍未完成**：Sysmon 已证明当前测试的 CreateRemoteThread/子进程/回环网络可见；
  商业 EDR 告警、ETW-TI、内存/调用栈/ImageLoad/持久化/真实回连仍未测。下一步是隔离
  VM + 目标 EDR 试用版；在补齐前 F3 完整版、F6 后端切换仍不默认为“已证明有效”。

#### U6 已做行为层的收尾验证

- **F5 段映射**：用全部真实 BOF 反复跑本机验证 + 受限环境验证 + 多轮 soak；确认真实
  EDR 对照结果；异常就保留私有分配回退或回退该特性。
- **F3 Event 睡眠**：保持可选、非默认；完整 Shelter 类整镜像睡眠不在 F1 数据前开工，
  也不在不具备 out-of-image 代码/线程安全条件时硬做。
- **F4/F5 .pdata/F7 窗口**：保留现有测试并纳入回归；除非 F1 显示问题，不再改动。

#### U7 工程交付收尾

- 用装有 VS Build Tools/MASM 的机器验证 `build-msvc-static.ps1`（本机只验证了 GNU）。
- 本机 2027-01-02 检查：`cargo +stable-x86_64-pc-windows-msvc --version` 可运行，但
  `cl.exe`、`link.exe`、`ml64.exe` 均不在 PATH，常见 VS Build Tools 目录不存在；
  因此 MSVC 静态构建验证仍被工具链安装阻塞。
- 每次迁移后重新跑 `fmt`/`clippy`/`check`/全量测试/release/静态门，并记录 **Agent
  exe、插件资产、总字节** 三个数字。
- 任何回退或改动同步更新 §7 记录；删除不再使用的插件资产和 workspace 成员。

### 11.4 验收口径（任何一项完成前必须满足）

- 有可复现的本机测试或 E2E；失败场景（缺资产/加载失败/错误输入）有明确可见行为。
- `cargo fmt --all -- --check`、`clippy -p <crate> --lib`、`check -p <crate>
  --all-targets`、全量测试（Windows 加 `--test-threads=1`）通过；release 与静态门通过。
- 独立提交并推送；报告 Agent exe / 插件资产 / 总字节与剩余风险。
