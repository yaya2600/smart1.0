# 剩余工作总方案（2026-12-31）

> 目标：把 agent 收敛为「最小内核 + 资产/插件运行时」，持久化参数与资产由 master 决定并下发；
> 同时收尾行为层强化与静态指纹残留。本文按依赖顺序列出所有未完成事项，作为后续开工依据。

## 0. 已完成基线（截至本文件）

- BOF 加固：Beacon/Sl API 名字哈希、`Nt*` 名字哈希、release tracing off、VEH 静默/单次注册、
  `.o` 掩码打包、无 RWX、BOF 强制不回退。
- 间接 syscall 统一出口 `nativecall`（BOF 加载器 / shellcode 注入内存路径接入）；`OpenProcess` 调用栈伪造。
- 睡眠遮蔽 `SLEEP_TECHNIQUE_HARDENED`（堆加密 + PE 头页 NOACCESS），已设为默认。
- AMSI/ETW 高信号模块（`bypass.rs` / `hwbp.rs`）已删除，默认模式改为 `none`。
- 五个 dispatch 模块的原生实现 `cfg` 排除出 Windows 非测试构建；保留 fs Download/Upload、proc Create、KCP 实时 input/clipboard。
- com-stub 外置（阶段 A）：资产从 `agent/specter/assets/` 移到 `app/assets/com_stub.dll`，
  master 在 `CommandPersist` COM 劫持安装时把 `[len u32][dll bytes]` 追加到 payload 尾部；agent 从 payload 解析。
- 静态清理：`SPECTER_*` 环境变量名 / CLI 参数 / `Nt*` 名字哈希化；panic 路径已 remap；KCP 域分隔常量已更换；
  持久化/服务名去品牌化（WinSync 系列）。

## 1. P1 · 持久化 spec（master 决定名称与随机化）

### 线格式（`CommandPersist(3000)`，向后兼容）

```
[method u32][op u32]
  install: [cmd_len u32][command utf8]
  (install 且 method=7 时：COM stub DLL 追加在最后 [stub_len u32][stub bytes])
[spec_len u32][spec bytes]     ← 新增，install/remove 都带

spec := [version u8 = 1] { [tag u8][len u16 LE][utf8] }*
```

TLV tags（缺失字段 = agent 默认值，作为首版兼容）：

| tag | 字段 | 当前默认 |
|---:|---|---|
| 1 | run_value | `WinSync` |
| 2 | startup_file | `WinSync.cmd` |
| 3 | ps_marker | `# win-sync:managed` |
| 4 | task_user | `WinSync` |
| 5 | task_system | `WinSyncSystem` |
| 6 | service_name | `WinSync` |
| 7 | service_display | `Windows Sync Service` |
| 8 | data_dir | `WinSync` |
| 9 | sct_name | `WinSync.sct` |
| 10 | stub_dll_name | `winstub.dll` |
| 11 | stub_ini_name | `com_stub.ini` |
| 12 | com_clsid | `{42aedc87-2188-41fd-b9a3-0c966feabec1}` |

### 步骤

1. **agent 解析 + 使用**：`PersistSpec` 结构 + TLV 解析；`persist_paths()` 与各 `persist_*` 函数改用 spec 字段
   （缺省兜底保留）；单测覆盖 TLV 解析/往返/缺省。涉及 `dispatch/persist.rs`、`tests/persist.rs`。
2. **master 生成/保存/下发**：`app::agent_send_raw` 的 COM-stub 注入点扩展为「追加 spec +（method=7）追加 stub」；
   安装时为各名称生成随机后缀并写入 `ts_agents.persistence`（或新字段），卸载读取同一 spec 重发；
   `master/src/lib/persistenceAgent.ts` 的 `buildPersistPayload` 支持 spec。
3. **卸载 3010**：`uninstall.rs` 解析尾部可选 spec，清理逻辑使用 spec（不再依赖常量）。
4. **删除默认兜底**：所有 master 路径都发送 spec 后，移除 agent 中的 `WinSync*` 等常量与默认值。

### 验收

- 同一 `install_id` 的安装/卸载使用同一名称；随机名安装后 agent 产物的 `WinSync` 字符串为 0；
- `fmt / clippy / check / test` 全绿；持久化单测覆盖安装/卸载/幂等/相对路径拒绝。

## 2. P2（阶段 B）· 所有 BOF 资产外置

- 新增资产通道：`CommandAsset`（命令号在 `DemonCommand` 预留，新增子命令 `Put`/`Ack`/`Get`），
  或复用 `CommandMemFile` 约定；资产以 `sha256` 标识。
- master 资产库：`bofs/*/*.o`（clipboard/fs/harvest/inject/input/proc/screenshot）作为资源；
  发送 `CommandFs/Proc/Inject/Screenshot/Harvest/Clipboard/Input` 前确保对应资产已写入 agent 缓存。
- agent：新增 `AssetStore`（内存 + 可选磁盘 LRU，按 hash 索引）；`dispatch/*.rs` 的 `include_bytes!` 常量改为
  `asset_store.get(hash)`，缺失直接报错（不回退，延续 BOF 优先原则）。
- 删除：`build.rs` 的 `.o` 掩码循环、`agent/specter/bofs` 内嵌构建路径；`bof_blob.rs` 如无其他用途一并清理。
- 改动面：`common`（枚举/编码）、`core`/`app`/`master`（发送前下发资产）、`agent/specter/src/dispatch/*`、
  `automatic-test` 配置与断言。

### 验收

- agent release 中无原始 `.o` 指纹与其独有字符串；
- 无资产时对应命令确定性报错；资产下发后 BOF 命令与现状一致（E2E 场景通过）。

## 3. P3（阶段 C）· 插件宿主（native plugin）

- `agent/specter/src/plugin/`：manifest（name/version/arch/sha256/entry/commands）、
  版本化 `HostApi` C 表（alloc/free、emit/chunk、register_command、log、sleep、memfile）、
  入口 `specter_plugin_init / specter_plugin_handle / specter_plugin_shutdown`。
- 加载链：master 经资产通道（P2）下发 DLL → agent 校验 sha256 → `NtCreateSection`/`NtMapViewOfSection`
  （或反射映射）→ 调用 init 注册命令；支持 unload。
- 试点插件：**token** 或 **kerberos**（多步状态、Win32 调用多）；屏幕流拆成后续「大插件」。

### 验收

- 插件 DLL 仅经 master 下发，agent 无内嵌插件资产；命令与现状等价；退出/卸载可回收；
- 插件 ABI 有版本号与至少 2 个兼容性单测；`fmt/clippy/check/test` 全绿。

## 4. P4（阶段 D）· 瘦身收尾

- 按优先级迁移：token、kerberos、network 枚举、持久化细节、KCP 实时 input/clipboard、屏幕流（最大模块，单独里程碑）。
- 迁移完成后删除 agent 内对应原生模块、依赖与开关；仅保留最小内核（传输/会话/调度/资产/加载器/基础 host info）。
- 重建并跑全量测试与 E2E（场景 30/31/37/38/39 等）。

### 验收

- release 体积、模块清单、依赖树均收缩；无功能回归；文档同步。

## 5. P5 · 行为层强化（挂起项）

| 项 | 说明 | 验收 |
|---|---|---|
| 全量调用栈伪造 | 将所有间接 syscall 的返回栈套用 Unwinder/SilentMoonwalk 式模板（现在仅 `OpenProcess`）；`.pdata`/`RtlAddFunctionTable` 辅助栈展开 | 目标 EDR 下敏感调用栈全程模块背书 |
| Shelter 类睡眠 | ROP 解密链、无 timer/APC/HWBP、睡眠期去执行权限、整区/整 PE 加密；或接 `hypnus` crate 过渡 | Moneta/pe-sieve 无明文；soak 稳定 |
| fresh ntdll / KnownDlls | 使用前取干净 ntdll 副本（或从 KnownDlls 映射）做 unhook | 钩子检测工具不报 user-mode hook |
| module-backed 执行 | BOF/插件代码页从私有内存改为合法模块背书（module stomping/overloading + `.pdata`） | 内存扫描不报无背书可执行页 |
| 注入后端 | 线程池/APC 回调 + 调用栈清理（若保留注入功能） | 目标 EDR 实测对比记录 |
| ETW-TI 感知 | 不追求 patch ETW-TI；改为 OPSEC profile + 行为降噪 | 真实 EDR 遥测矩阵 |

## 6. P6 · 静态残留与配置卫生

- 删除 no-op 的 `AmsiEtwMode` / `--amsi-etw` 与 `pe_stomp.rs` 死代码；
- 重编 com-stub（改名 INI、去掉 `specter_com_stub.pdb` 内部名）并同步 master 资产；
- 默认 UA / 默认回连地址改为必须配置（或中性值）；
- 清理过时文档（execute-assembly/dotnet/hwbp 描述）；
- 复查 `SPECTER_`/`agent\specter\src`/`specter_com_stub` 等残留为 0；
- 更新 `verify-bof-hardening.ps1` 覆盖新增约束（无内嵌 BOF、无 com-stub 原始字节、无原生实现符号等）。

## 7. 交付顺序与门禁

1. P1（持久化 spec，1–2 天）
2. P2（BOF 资产外置，2–3 天）
3. P6 快赢（死代码/配置/文档，半天）
4. P3（插件宿主 + 试点，3–5 天）
5. P4（迁移 + 瘦身，按模块滚动）
6. P5（行为层强化 + 真实 EDR 验证）

每一步：`cargo fmt --all -- --check` → `cargo clippy -p <crate> --lib` → `cargo check -p <crate> --all-targets` →
`cargo test -p <crate> --lib -- --test-threads=1`（Windows 必须单线程）→ 相关 E2E → 文档更新 → 独立提交。

## 8. 已确认未完成（清单）

- [ ] P1 持久化 spec 全链（agent/master/uninstall/默认值删除）
- [ ] P2 七个 BOF `.o` 资产外置 + 资产通道
- [ ] P3 插件宿主 ABI/loader + 试点插件
- [ ] P4 非 BOF 能力迁移与 agent 瘦身
- [ ] P5 全量栈伪造、Shelter 类睡眠、fresh ntdll、module-backed 执行、注入后端、ETW-TI 验证
- [ ] P6 no-op 配置/死代码/文档/默认 UA/回连地址/com-stub 重编
- [ ] 验证门扩展（`verify-bof-hardening.ps1`）与 E2E
- [ ] `git push origin main`（本机无 GitHub 凭据，待解决）

## 9. AMSI / ETW / EDR 技术面深入（2026-12-31 补充）

### 9.1 谁在产生遥测（先认清检测面）

| 层 | 产生方 | 能看到的 | 用户态能否绕过 |
|---|---|---|---|
| AMSI | amsi.dll / AMSI provider；PowerShell、.NET、VBA、JScript/WMI 等在进程内调用 | 将要执行/加载的脚本、程序集、宏内容 | 只影响“进程内内容扫描”；进程外执行不在其范围 |
| ETW 用户 provider | 业务/运行时（.NET、PowerShell、Defender 提供者等） | 进程内事件 | 可 patch，但补丁本身是强行为特征 |
| ETW-TI（Threat-Intelligence） | 内核提供者，EDR 专用 | 内存分配/保护、句柄、线程、注入链等内核事件 | **不能**从用户态可靠绕过 |
| 内核回调/过滤驱动 | 进程/线程/镜像加载/注册表/文件/网络回调、WFP、minifilter | 行为本身 | **不能** |
| 内存扫描/完整性 | EDR 定期扫内存、比对 ntdll/amsi 代码页、扫可执行私有页、扫字符串 | 补丁、无背书可执行页、sleep 前后差异 | 只能降低异常度 |

结论：**边界在“进程内解释型内容的扫描 + 用户态 API hook”**；越靠后的内核遥测越不可能靠 user-mode 技巧消除。

### 9.2 AMSI 技术面

| 技术 | 机理 | 价值/时效 |
|---|---|---|
| 内联 patch `AmsiScanBuffer`（返回 `E_INVALIDARG` 或直接返回干净） | 改 `.text` 前几个字节 | 经典、强信号；本项目已删（`bypass.rs`）——不建议恢复 |
| patch `AmsiOpenSession` / `AmsiInitialize` / `AmsiScanString` 等相邻导出 | 改变返回/会话状态 | 同上，补丁痕迹明显 |
| HWBP（Dr0–Dr7 + VEH）拦截 AMSI/ETW 返回值 | 调试寄存器改写 | 已删（`hwbp.rs`）；EDR 对 `SetThreadContext`/DR 写有遥测，属高信号 |
| 重新加载干净 `amsi.dll` 副本（unhooking 思路） | 绕开已被 patch 的代码页 | 理论可行；EDR 有模块完整性检查，收益有限 |
| AMSI provider 滥用（改 AmsiProvider/CLSID 指向自建 provider） | 让 AMSI 不报或报错 | 持久化式改动，AV/EDR 直接监控，不建议 |
| .NET 反射/代理篡改（仅 in-proc .NET 场景） | 改托管层委托/回调 | 与运行时版本强绑定、脆弱 |
| **进程外化**：PowerShell/.NET 不在 agent 进程内执行（spawn 子进程 / 独立 host） | 宿主进程不做内容扫描；AMSI 只覆盖真正执行内容的进程 | **现代首选**；本项目 .NET execute-assembly 已删，只剩 BOF/原生路径 |
| **不用会被 AMSI 扫的载体**（BOF/原生 API/LOLBins） | 不把内容交给 AMSI | 推荐；与 BOF 优先策略一致 |

现状判断：Specter 的 AMSI 绕过已全部移除，进程内 .NET 也已删除；**除非未来恢复 in-process .NET/PowerShell，否则 AMSI 面基本为空**。需要清理的只是 no-op 的 `AmsiEtwMode`/`--amsi-etw` 配置与残留文档。

### 9.3 ETW 技术面

| 技术 | 说明 | 判断 |
|---|---|---|
| patch `EtwEventWrite` / `NtTraceEvent`（返回 0） | 掐断用户态事件写入 | 本项目已删；补丁本身强信号，且对 ETW-TI 无效 |
| 关停/遮挡特定 provider（`EtwEventUnregister` / 改 provider 状态） | 降低事件量 | 依赖运行时细节，EDR 对异常 provider 状态敏感 |
| HWBP/VEH hook ETW 函数 | 同上 | 已删；高信号 |
| 不去 patch，改为 **ETW-TI 感知的行为降噪** | 减少内核可见动作（少用高风险 API/链、控频、模板化调用栈） | **唯一可持续方向** |
| 用真实 EDR 的 ETW-TI 遥测做自测（Sysmon、ETW TI 采集、EDR 试用版） | 量化“哪个动作触发什么” | 必做，见 9.9 |

结论：**ETW 用户态补丁属于过时层面**；现代 EDR 的核心遥测（ETW-TI）在用户态不可绕过。保留 `bypass/hwbp` 反而增加告警面，删除是正确决定；后续价值在检测验证与行为降噪，不在补丁。

### 9.4 用户态 hook / syscall / 调用栈

| 技术 | 说明 | 本项目状态 | 建议 |
|---|---|---|---|
| ntdll unhook（干净副本 / KnownDlls 映射 / 手动加载） | 绕开 EDR 在 ntdll 入口挂的 hook | 未做 | P1 增加 |
| direct syscall（代码段内自带 `syscall` 指令） | 绕 hook，但 syscall 来自无背书页 | 未用（当前是 indirect） | 保持 indirect；direct 反成特征 |
| indirect syscall（SSN + 跳 ntdll 内 `syscall` 指令） | 绕 hook 且执行点干净 | **已实现并接入**（`nativecall`） | 扩展到更多 API |
| SSN 解析变体：Hell's Gate / Halo's Gate / Tartarus Gate / HellHall / FreshyCalls | 应对被 hook 的 stub / 版本差异 | `syscall/invoke.rs` 已做 stub 扫描 + 邻接推断；名字已哈希 | 保留，增加跨版本回归测试 |
| 调用栈伪造（SilentMoonwalk / Vulcan / ThreadStackSpoofer，模板参考 WMI/RPC/svchost） | 让栈的中间帧落在合法模块 | 仅 `OpenProcess` 走 `spoof_call_4` | **P0：全量覆盖间接 syscall 与高风险 Win32 调用** |
| `.pdata`/`RtlAddFunctionTable` | 让 JIT/generated code 可被正确展开（栈回溯不“断”） | 未做 | 与栈伪造一起做 |
| 动态 API 解析（DInvoke_rs） | 敏感 API 不走静态导入表 | 部分（哈希表 + 运行时 lookup） | 继续扩展到剩余静态导入 |

### 9.5 睡眠 / 内存 / 加载

| 技术 | 代表 | 状态/判断 |
|---|---|---|
| 定时器队列睡眠加密 | **Cronos**（本项目 `bypass` 之外，是当前实现） | 已做 hardened：堆/`.rdata` XOR、PE 头 `NOACCESS`；但 timer queue 回调是已知检测面，且多线程时降级 |
| ROP 睡眠（无 timer/APC/HWBP，睡眠期去执行权限，整 PE 加密） | **Shelter**（Kudaes，2025）、hypnus（joaoviictorti，2025） | **未做；P0 建议升级** |
| 原版 Ekko / Foliage | 早期 ROP 计时器方案 | 参考即可 |
| module stomping / overloading（`NtCreateSection`+`NtMapViewOfSection`） | PlantyStrike / KaplaStrike | 未做；BOF 仍执行于私有 RX 页 |
| 反射映射/手动 PE 加载 | 各种 loader | 未做（BOF loader 是 COFF） |
| PE 头抹除 | `pe_stomp.rs` | 已禁用（对落盘 agent 属于负收益）→ 死代码，删 |
| 内存加密/字符串加密 | 项目已做 API 名/哈希、`.o` 掩码、部分字面量 | 继续收口（见 §6） |

### 9.6 注入 / 执行

| 技术 | 代表 | 本项目状态/判断 |
|---|---|---|
| `VAllocEx`+`WriteProcessMemory`+`CreateRemoteThread` | 经典链 | BOF 版 `inject.o` 内部仍走这套（`CreateProcessW`/`CreateRemoteThread` 导入仍可见）——强信号 |
| APC early bird / `NtQueueApcThread` | 更隐蔽的调度 | 未做；可作为注入插件后端 |
| 线程池/回调注入 | PoolParty（2023）、RefinedPool（2026）、LibTPLoadLib | 未做；历史已公开，EDR 规则已覆盖一部分，需要按目标实测 |
| 进程 ghosting/doppelganging / transacted hollowing | 无文件/事务空洞 | 未做；部分已过时（补丁多） |
| 调用栈清理/模板化 | Vulcan / stack spoofing | 仅 OpenProcess；注入路径未覆盖 |
| 旧 .NET/C# 注入路径 | — | 已删除，不再考虑 |

### 9.7 项目内「已过时 / 建议清理」清单

| 项 | 位置 | 处理动作 |
|---|---|---|
| `AmsiEtwMode` / `--amsi-etw` 已无实现（no-op） | `config.rs`、`agent/mod.rs` | 删除枚举/参数/帮助文本；或显式报 “unsupported” |
| `pe_stomp.rs` 已禁用 | `agent/specter/src/pe_stomp.rs`、`main.rs` 注释 | 删除文件与注释 |
| 旧 `.NET execute-assembly` / hwbp / bypass 的文档与注释 | docs、源码注释 | 清理，更新为当前架构 |
| 内嵌 BOF `.o` 与 com-stub DLL 在 agent 中 | `build.rs`、`agent/specter/bofs` | P2/P1 资产外置后删除 |
| 固定持久化名称（WinSync 等） | `persist.rs` | P1 改为 master 下发 spec + 随机名 |
| `com_stub.ini` 硬编码 + com-stub 内 PDB 名 | `com-stub/src/lib.rs`、`app/assets/com_stub.dll` | 重编 stub（改名 INI、strip 调试信息）并替换资产 |
| 默认 UA / 默认回连地址写死在 agent | `config.rs` | 改为必填/由 master 下发/中性值 |
| 默认弹窗确认缺失（AI 工具直调 `Arc<Core>`） | AI/MCP | 单独安全评审（提示注入面） |

### 9.8 建议增加的先进项（按优先级）

| 优先级 | 项 | 参考 | 解决什么 |
|---|---|---|---|
| **P0** | 全量调用栈伪造（所有 indirect syscall + 高风险 Win32 调用） + `.pdata` 注册 | Kudaes/Unwinder、SilentMoonwalk、WithSecureLabs/CallStackSpoofer、KaplaStrike | 栈回溯不再出现私有内存帧 |
| **P0** | Shelter 类 ROP 睡眠（无 timer/APC/HWBP、去执行权限、整 PE 加密）或 hypnus crate 过渡 | Kudaes/Shelter、joaoviictorti/hypnus | 对抗内存扫描与睡眠检测 |
| **P0** | shellcode/BOF 资产彻底外置（P2） + 持久化 spec（P1） | 本方案 §1–§2 | 静态指纹 + 可按目标变化 |
| **P1** | fresh ntdll / KnownDlls unhook | 公开 Unhooking 实践 | 绕 user-mode hook |
| **P1** | module-backed 执行（`NtCreateSection`/`NtMapViewOfSection` + `.pdata`） | KaplaStrike、PlantyStrike | 去掉“private RX”信号 |
| **P1** | 注入后端可插拔（APC / 线程池 / 回调 + 栈形状控制） | PoolParty、RefinedPool、LibTPLoadLib | 替换经典注入链 |
| **P1** | ETW-TI 感知的 OPSEC profile + 真实 EDR 自测矩阵 | MITRE ATT&CK T1055、Atomic Red Team、Moneta、pe-sieve、Hunt-Sleeping-Beacons | 用测量替代猜测 |
| **P2** | 插件宿主 + 非 BOF 能力插件化（P3/P4） | 本方案 §3–§4 | agent 最小内核 |
| **不推荐** | kernel driver / BYOVD / 反沙箱花活 | — | 成本、风险与项目定位不符 |

### 9.9 验证参考（检测侧工具与来源）

- 内存：**Moneta**、**pe-sieve**、**Hunt-Sleeping-Beacons**
- 遥测/行为：Sysmon（sysmon-modular 配置）、ETW-TI 采集（Sealighter 等）、Defender for Endpoint / Elastic Defend / LimaCharlie 试用环境
- 基线与用例：MITRE ATT&CK **T1055**（Process Injection）、**Atomic Red Team**
- 代码参考（GitHub 已核验，2026-12-31）：Kudaes/Unwinder、Kudaes/Shelter、joaoviictorti/hypnus、WithSecureLabs/CallStackSpoofer、Maldev-Academy/HellHall、Kudaes/DInvoke_rs、SafeBreach-Labs/PoolParty、Vith0r/RefinedPool、AlmondOffSec/LibTPLoadLib、kapla0011/KaplaStrike、hakaioffsec/coffee、trustedsec/COFFLoader、rasta-mouse/Crystal-Kit、BishopFox/sliver、its-a-feature/Mythic、Adaptix-Framework/AdaptixC2

### 9.10 对 P5 的落点重排

1. 先做能「可测」的：EDR 试用环境 + Sysmon/ETW-TI + Moneta/pe-sieve 基线，测出当前 Specter 的告警矩阵。
2. 再上 P0：全量栈伪造、Shelter 类睡眠（先 `hypnus` 或 Shelter 单点验证）。
3. 再上 P1：fresh ntdll、module-backed、注入后端、ETW-TI 感知 profile。
4. P2（插件宿主/瘦身）按 §1–§4 独立推进。

## 10. 动态 API 解析与静态特征最小化（补充，2026-12-31）

### 10.1 为什么需要（现状缺口）

- 我们已把敏感内存/线程调用部分转成 indirect syscall（`nativecall`），并把 `Nt*`、Beacon API、
  环境变量名、CLI 参数等改成了编译期哈希；但 `windows-sys` 的**静态导入表**仍会把
  `OpenProcess`、`CreateRemoteThread`、`WriteProcessMemory`、`VirtualAllocEx`、`CreateProcessW`、
  `GetProcAddress`、`LoadLibraryA`、`GetModuleHandleA`、`VirtualAlloc`、`VirtualProtect` 等
  写进 PE 的导入目录（IAT / 导入名表）。静态扫描器、YARA、`strings` 都能直接命中。
- 目前 `nativecall` 的兜底路径、BOF 导入解析（`GetProcAddress`/`GetModuleHandleA` 调用）、
  `dispatch/*` 的 Win32 调用仍有大量静态导入。
- 动态解析（DInvoke_rs / DInvoke 风格）的目标：**导入表里不出现敏感 API 名**，运行时从 PEB/导出表
  按哈希解析函数指针，再配合 indirect syscall 调用。

### 10.2 设计（in-tree 实现，不引入外部 crate）

新增 `agent/specter/src/dynapi.rs`：

1. **PEB walk**：`gs:[0x60]` → `PEB.Ldr` → `InMemoryOrderModuleList` 遍历已加载模块，按模块名哈希
   匹配 `kernel32.dll` / `ntdll.dll`（不保存明文字符串，或只在 const 里做哈希）。
2. **导出解析**：解析 PE 导出目录（AddressOfNames / AddressOfNameOrdinals / AddressOfFunctions），
   对导出名做 FNV-1a 64 比较（`const` 折叠，和 `strhash.rs` 同一套），返回函数指针。
3. **缓存**：`OnceLock<HashMap<u64, u64>>` 按哈希缓存，避免重复扫描；不要缓存失败结果。
4. **调用方式**：
   - NT 函数走现有 `syscall::` 间接 syscall（SSN + 跳 ntdll `syscall` 指令，**不使用**这里解析的地址）；
   - 其他 Win32 函数走已解析的函数指针；
   - 需要加载额外 DLL 时，用解析到的 `LoadLibraryA`/`GetProcAddress` 指针，而不是静态导入。
5. **替换清单（按实际使用排序）**：
   - 进程/线程：`OpenProcess`、`CreateRemoteThread`、`CreateProcessW`、`TerminateProcess`
   - 内存：`VirtualAllocEx`、`WriteProcessMemory`、`VirtualProtectEx`、`VirtualAlloc`、`VirtualProtect`、`VirtualFree`
   - 解析/加载：`GetModuleHandleA/W`、`LoadLibraryA/W`、`GetProcAddress`
   - 枚举：`CreateToolhelp32Snapshot`、`Process32FirstW/NextW`、`Module32FirstW/NextW`、`Thread32First/Next`
   - 其他：`GlobalAlloc`/`GlobalLock`、`HeapAlloc`/`HeapFree`（按使用情况）
6. **兜底**：`#[cfg(debug_assertions)]`/测试构建允许走 Win32 静态导入以便调试；release 走动态解析。
7. **不引入 DInvoke_rs 外部依赖**：参考其思路（dynamic invoke + API hashing），在本地实现，控制体积与
   供应链风险（项目 GPL-3.0，若将来引入需确认许可证）。

### 10.3 其他静态特征最小化（剩余项）

| 类 | 现状 | 动作 |
|---|---|---|
| 导入表 API 名 | 仍有大量 windows-sys 静态导入 | 10.2 动态解析后逐一移除；用 PE 导入表解析脚本验收 |
| `com_stub.ini`、stub 内 PDB 名 | agent 常量 + com-stub DLL 内部 | 重编 com-stub（改名 INI、strip PDB）并同步 master 资产 |
| 固定持久化名 `WinSync*` | `persist.rs` 常量 | P1 持久化 spec + 随机化 |
| 默认 UA / 默认回连地址 | `config.rs` 写死 | 改为配置必填或中性值，构建期注入 |
| 错误/提示文本、debug 用法帮助 | release 仍有部分 `Command*` 文案 | 归并为通用文案；帮助文本仅 debug 构建 |
| `SPECTER_*` 环境变量 / CLI 参数 | 已哈希匹配 | 已清理（release 扫描应为 0）；新增帮助文本时注意 |
| `agent\specter\src\...` panic 路径 | `--remap-path-prefix` 已把 `specter` 去掉 | 可选：再 remap 成更短的通用前缀 |
| `Nt*` / Beacon / Sl 名字 | 已哈希（编译期 const） | 保持 |
| 内嵌 `.o` / com-stub DLL | 阶段 A 已外置 com-stub；BOF 仍内嵌 | P2 BOF 资产外置 |
| PE 资源/版本信息/图标 | windows-sys/rustc 默认元数据 | 检查 ProductName/CompanyName/OriginalFilename 等，去品牌或置空 |
| PDB/调试信息 | release `strip = true`、`lto = fat`、`codegen-units = 1` | 保持；核查 exe 内 `.pdb` 字符串为 0 |
| Rust 编译器哈希路径 `/rustc/<hash>/...` | 标准库 panic 路径自带 | 属通用特征，不必强行处理 |

### 10.4 优先级与验收

- **P1**：`dynapi.rs` + `nativecall` 兜底路径改动态解析；先替换内存/进程/线程高危导入。
- **P1**：`verify-bof-hardening.ps1` 增加 PE 导入表解析检查（不依赖 `strings` 误报）：
  敏感导入名清单（`OpenProcess`,`CreateRemoteThread`,`WriteProcessMemory`,`VirtualAllocEx`,
  `VirtualProtectEx`,`CreateProcessW`,`GetProcAddress`,`LoadLibraryA`,`GetModuleHandleA` 等）
  在 release 导入表中为 0 或仅剩允许项。
- **P2**：其余运行时字符串/默认配置/资源元数据收口（与 P6 合并）。
- 验收：`strings` + PE 导入表 + YARA（`scripts/yara`）三层扫描为 0；功能与 E2E 回归通过。
- 限制：API 哈希只能去掉明文（名字空间公开仍可被离线枚举还原哈希），**不是加密**；动态解析会留下
  “遍历 PEB/导出表”的行为痕迹，需要与调用栈伪造一起评估。不要把它当成万能隐身。
