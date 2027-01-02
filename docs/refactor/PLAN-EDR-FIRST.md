# Specter EDR 优先方案（2027-01-02）

> 依据：用户 2027-01-02 指示——**先以对抗 EDR 为主，确保 Agent 稳定，采用成熟的最新技术并多参考 GitHub**。
>
> 关系：本文件是 EDR 方向的执行方案，优先级高于 `PLAN-REMAINING-ASSETS-PLUGINS.md` §11 中尚未完成的
> EDR 相关顺序。仍遵守单进程/单用户/单二进制约束；U1 的插件加载确认保留为稳定性门，U2 信息收集插件、
> U4 屏幕流插件化后移。E0 承接 U5 尚未完成的商业 EDR / ETW-TI 部分。

## 0.1 2027-01-02 修订：上游优先

用户明确指出：GitHub 上经过更多使用和实战检验的实现，一般比本地自写代码更稳定。
因此本方案改为 **GitHub-first / upstream-first**：

- 有成熟实现就直接采用、固定版本并做集成测试；不因“想自己掌控”重写底层原语。
- 自研只保留“胶水、接口适配、失败回退、安全审计、针对 Specter 的集成验证”；
  发现上游缺陷时优先提交修复或保留最小 patch，而不是另起一套。
- 现有自研原语按“能替换就替换”的顺序列在 §2 E1/E2/E3；替换前保留当前实现作为回退基线。
- “最新技术”以 GitHub 上有可审计代码、许可证清楚、工具链可编译为准；不再把“自研可控”当作优点。

优先替换清单（先上游，后必要集成）：

| 当前自研/旧实现 | GitHub 上游候选 | 当前决定 |
|---|---|---|
| 自研 `spoof.rs`/trampoline（已删） | `joaoviictorti/uwd 0.3.5` | 已替换并保留 |
| `sleep_obf` 的 Cronos/Event 睡眠 | `joaoviictorti/hypnus 0.2.0`、`Kudaes/Shelter 0.1.2` | hypnus 隔离 spike 已通过；接入前做 EDR/稳定性对照，Shelter 作强防护对照 |
| `inject.o` 的经典 `CreateRemoteThread` 链 | `lcalzada-xor/poolparty-oxide`、`SafeBreach-Labs/PoolParty`、`kr0tt/EarlyExceptionHandling` | 保留 classic 作基线；F6 先上游/参考实现，实测后才替换 |
| Loader / BOF `.pdata` / 调用栈 | `KaplaStrike`、`NovaLdr`、`uwd` | 上游有可借鉴实现就直接采用/移植最小差异，不再重写底层原语 |

## 0. 结论先行

**“最新”不等于“自动可用”；但成熟上游的正确使用优先于自研重写。** 最优方案是：

1. **EDR 成为主线**：所有行为层改动围绕“在目标 EDR 下减少告警、且不牺牲稳定性”验收；
2. **测量与实现并行**：E0 建商业 EDR/ETW-TI 基线；同时只在实验开关后做代码 spike，不改默认路径；
3. **默认采用成熟、可回退的上游**：保留 `uwd 0.3.5`（已是 crates.io 最新）；优先实测并接入 `hypnus 0.2.0`；
   `KaplaStrike` 的 module overloading 思路用于 F5；`PoolParty` 类线程池注入作为 F6 候选；
4. **不盲目替换**：`CreateRemoteThread` 基线保留；没有商业 EDR 实测收益的候选不进入默认路径；
5. **稳定性一票否决**：新技术的功能开关默认关闭，逐项过全量测试、重复 soak、GNU/MSVC 构建和 EDR A/B 后才提升为默认。

不在本阶段：整只 Agent 进程迁移、内核驱动/BYOVD、用户态 patch AMSI/ETW、没有许可证的代码复制。

## 1. 当前基线（截至 2027-01-02，HEAD `64a25ff`）

| 项 | 已有 | 关键缺口 |
|---|---|---|
| F1 遥测 | 管理员态 Sysmon 15.31 + Defender 完整测试一轮；3 条 `CreateRemoteThread` 已确认 `specter → Notepad` | 没有商业 EDR、ETW-TI、内存扫描矩阵；F1 的 155 条事件里有测试子进程噪声 |
| F2 调用栈 | `uwd 0.3.5` 已接入：10 个间接 syscall wrapper + 8 个高风险 Win32 包装，失败可回落 | 尚未证明 CET/全量调用栈；`uwd` 每次调用重复解析（约 1.1 ms）；MSVC 构建未验证 |
| F3 睡眠 | hardened Cronos 默认；Event 睡眠可选；60 秒窗口上限；上游 `hypnus 0.2.0` 的 timer/wait/foliage 已接为非默认 `5/6/7`（仅 PE 头页） | 不是 Shelter 级：无整 PE 加密/睡眠期去执行权限/ROP 解密；真实 EDR 对多种模式的差异未知 |
| F4 Hook | KnownDlls 只读映射用于干净 SSN 和 hook 对照 | 未做 fresh ntdll 全量替换/unhook；不要为了“新鲜”破坏当前稳定路径 |
| F5 Loader | BOF 现在优先用系统 DLL 的 image-backed 视图（`MEM_IMAGE`），失败回落 `MEM_MAPPED` 段映射；`.pdata` 已注册 | `dispatch/inject.rs` 与 `BeaconInjectProcess` 仍是私有 RWX/RX 页 + 经典注入链；尚未做 CET/CFG 与目标 EDR 验证 |
| F6 注入 | `config.inject_technique=1` 对 Shellcode `Inject` 走上游 `poolparty-oxide`；默认 0 仍是 `inject.o` classic 链；其它 way/失败回退 classic | 还没有目标 EDR 对照；Spawn/Execute 与 DLL 注入仍只有 classic；未在 Agent 内做端到端成功注入测试 |
| F7 OPSEC profile | 静态基线与若干加固已做 | 没有 ETW-TI 感知的能力开关/降噪 profile；仍有默认 UA、参数名、错误文本等残留 |
| 稳定性 | 本机 GNU：648 passed / 1 个既有 WTS 环境失败 / 4 ignored；静态门 PASS | U1 的剪贴板/键鼠/持久化加载确认未完成；MSVC 静态构建未验证；真实持久化/真实屏幕流链路未演过 |

以上数字是当前本机基线，不代表真实 EDR 或生产稳定性。

## 2. 执行轨道

### E0（P0，立即开始）：EDR 实验室与可复现基线

- 隔离 Windows VM + 快照；安装至少一个**商业 EDR 试用版**（优先 Microsoft Defender for Endpoint、
  Elastic Defend；其余产品按可获得性纳入），同时安装 Sysmon 15.31、开启 ETW/ETW-TI。
- 测量工具：RedEdr（ETW/ETW-TI 等遥测）、EDR-Telemetry（产品遥测对照）、Moneta/pe-sieve（内存扫描）、
  Hunt-Sleeping-Beacons（睡眠信标）、rustinel（规则回放，按需）。
- **不要用整套 `cargo test` 作为 EDR 场景**：它会产生 Notepad/cmd/回环连接等测试噪声。写独立的
  “场景脚本”，按动作逐个执行、逐个采日志：
  1. 待机/心跳；
  2. 进程内 BOF（至少 1 个真实 BOF）；
  3. Spawn Shellcode 注入与按 PID 注入（当前基线各一次）；
  4. hardened Cronos 睡眠与 Event 睡眠；
  5. 插件加载（token/net/clip-rt/input-rt/persist 至少一种）；
  6. 持久化安装/卸载（仅临时/隔离路径）；
  7. 屏幕流与真实回连（若环境允许）；
  8. 清理/退出。
- 每个动作记录：EDR 产品/版本/规则版本、事件时间线、事件 ID、告警级别/规则名、是否拦截、原始日志路径。
- 完成标准：至少一个商业 EDR 有完整一轮；矩阵中每个将被改动的动作不再是 `UNVERIFIED`；证据归档到
  `docs/refactor/` 并在 `EDR-TELEMETRY-MATRIX.md` 填真实结果。

### E1（P0，与 E0 并行但默认关闭）：调用栈与模块背书

1. **F2 扩展**：只对生产路径实际调用的高风险函数扩大 `uwd::spoof!`/`syscall!` 覆盖；
   高频路径不无脑接入；评估缓存 `uwd` 解析结果，避免每次约 1.1 ms 的重复开销。
   覆盖点以“调用栈是否过目标 EDR”为验收，不以覆盖率数字为验收。
2. **F5 module-backed 执行**：把 BOF/插件执行从“私有 RX 页”推进到合法模块背书；
   参考 KaplaStrike 的 `NtCreateSection`/`NtMapViewOfSection`、`.pdata`、`NtContinue` 进入方式。
   `NovaLdr` 可作 Rust 参考（GPL-3.0，和本项目 GPL-3.0 兼容，但仍需审计）；`KaplaStrike` 是 BSD-2-Clause。
   先做独立 spike，再决定是否替换现有段映射。
3. 完整保留当前段映射/私有分配回退路径；新路径失败必须能回退，不能静默改变功能。

验收：私有 RX 页、模块加载、调用栈在 EDR 矩阵中有前后对比；全套测试、重复执行和 MSVC 构建通过；
没有可量化收益的改动不合并为默认路径。

### E2（P1）：睡眠升级，先可回退候选

- 第一优先：**直接采用上游 `hypnus 0.2.0`**（Rust；Cargo.toml 标注 MIT；线程池 timer/wait/APC +
  动态调用栈伪造 + 可选堆混淆 + CFG）。已新增隔离 spike `tests/hypnus-spike`，先验证本机 GNU 构建与
  三种睡眠方式的数据恢复；结果见 §6。
- 候选二：`Shelter 0.1.2`（ROP 睡眠、AES-128 整 PE 加密、睡眠期去除执行权限、无 timer/APC/HWBP）。
- 判断：
  - `hypnus` 是 Rust 原生、与现有 `uwd` 同作者生态，较易集成；但仍使用 timer/APC/wait，
    遥测点会改变，不等同于 Shelter；
  - `Shelter` 防护更强，但依赖 MASM/Unwinder/DInvoke 且有全 PE 加密与多线程 Rust std 的兼容风险；
    不把整只 Specter 进程 PE 作为首轮加密对象，先用隔离 payload/BOF 区域验证；
  - **默认仍保留 hardened Cronos**，直到候选通过内存扫描、EDR A/B、soak、异常恢复测试。

验收：Hunt-Sleeping-Beacons/Moneta/pe-sieve 不命中或显著减少；无随机崩溃；睡眠后 API/屏幕流/插件仍正常；
EDR 告警至少不增加。

### E3（P1）：F6 注入后端，保留经典基线

- 先把当前 `inject.o` 的经典链冻结为 `classic` 基线；新增后端选择只在实验配置/测试路径启用。
- **已接入默认关闭的 `inject_technique=1`**：仅 Shellcode `Inject` way 尝试
  `poolparty-oxide`；解析失败、不支持 way 或上游返回错误时记录警告并回退 classic BOF。
  默认值 `0` 仍是 classic。
- 候选顺序：
  1. APC / 线程池（PoolParty 变体）；
  2. threadless 注入（EarlyExceptionHandling 思路）；
  3. 其它 Section/Module 方式视 E1 结果决定。
- **上游优先**：先使用 `poolparty-oxide`（Rust）作为 F6 参考实现，能直接依赖就固定版本；
  不能直接依赖时只移植必要部分并记录差异，不重写一套“自研 PoolParty”。
- 参考：`PoolParty`（BSD-3-Clause，2023 年，经典但需实测是否仍有效）、`poolparty-oxide`（Rust 小型参考实现，
  仅读到可移植部分后审计）、`EarlyExceptionHandling`（MIT，C++ 示例，含硬编码偏移，只作思路）。
- **不直接用 `LACUNA-Chain` 的代码**：仓库没有许可证；其“绕过 ETW-TI/CET”等说法仅为自述，未独立复现。
- 在隔离 VM + 目标 EDR 下对比 `classic` 与每个候选：告警级别/规则名、进程存活、目标稳定性、失败清理。
- 只有候选在目标 EDR 上**减少告警且通过稳定性门**才提升为默认；否则保留 classic。

### E4（P2）：OPSEC profile 与网络/静态收尾

- 在 E1–E3 有效果后，建立 ETW-TI 感知的 F7 profile：按场景开关睡眠、注入后端、调用栈覆盖；
- 收尾默认 UA、`SPECTER_*` 参数、panic 路径、错误文本等静态残留（G3/G4 方向）；
- 评估 C2 的 TLS/证书、JA3/JA4、Header、回连节奏和重定向；不同时改太多变量，保持可对比。

### S0（持续，不计入 EDR 收益）：稳定性门

- U1 的插件加载确认与资产门禁继续做，因为它会直接影响 EDR 场景的噪声和“插件失败”误判；
  但信息收集插件（U2）、屏幕流插件化（U4）不是本轮目标。
- 任何新技术的默认值改动必须满足：
  1. 全量测试至少连续 2 轮通过；只允许与基线相同的既有 WTS 环境失败；
  2. 受影响路径做重复/soak（至少 1000 次或足够覆盖失败分支），无崩溃、挂起、无界内存增长；
  3. `fmt`、`clippy`、`check --all-targets`、release、静态门全部通过；
  4. GNU 与 MSVC 构建均验证（当前 MSVC 是本机缺口）；
  5. 失败/不支持环境显式报错或自动回退，不能静默丢功能；
  6. 默认关闭的开关可一键回到改动前行为，记录回退方法；
  7. EDR 前后对比没有新增告警（若减少不显著，宁可不启用）。

## 3. GitHub 调研快照（2027-01-02）

星数/推送时间来自 GitHub API 当日快照，会变化；许可证以仓库当前 `LICENSE` 为准。

| 项目 | 能力 | 状态/许可 | 本方案取舍 |
|---|---|---|---|
| [joaoviictorti/uwd](https://github.com/joaoviictorti/uwd) | Rust Synthetic/Desync 调用栈伪造；`spoof!`/`syscall!` | 225★，2026-01-28；Apache-2.0；crates.io 最新 **0.3.5** | **保留并验证扩展**；已是现有依赖 |
| [joaoviictorti/hypnus](https://github.com/joaoviictorti/hypnus) | Rust 睡眠混淆：`TpSetTimer`/`TpSetWait`/APC，动态栈伪造、CFG | 294★，2025-12-01；Apache-2.0；crate **0.2.0** | **E2 首选候选**，开关后验证 |
| [Kudaes/Shelter](https://github.com/Kudaes/Shelter) | ROP 睡眠、AES-128 整 PE 加密、去执行权限、无 timer/APC/HWBP | 392★，2025-06-22；Apache-2.0；crate 0.1.2 | **E2 强防护对照**；先处理 MASM/线程兼容 |
| [Kudaes/Unwinder](https://github.com/Kudaes/Unwinder) | SilentMoonWalk 调用栈伪造/栈替换 | 391★，2025-02-07；MIT | 备用参考，不重复造轮子 |
| [kapla0011/KaplaStrike](https://github.com/kapla0011/KaplaStrike) | module overloading、`.pdata`、`NtContinue`、sleep masking | 285★，2026-03-15；BSD-2-Clause | **F5 参考**；Cobalt Strike UDRL，不是 Rust 直接依赖 |
| [SafeBreach-Labs/PoolParty](https://github.com/SafeBreach-Labs/PoolParty) | 8 种线程池注入变体 | 1,297★，2023-12-11；BSD-3-Clause | **F6 候选**；较旧，必须实测 |
| [lcalzada-xor/poolparty-oxide](https://github.com/lcalzada-xor/poolparty-oxide) | 纯 Rust PoolParty 参考（IOCP/NtSetIoCompletion） | 仓库记录：4★，Apache-2.0，2026-10 | 小项目，仅读源码、审计后决定 |
| [xec412/XeraLdr](https://github.com/xec412/XeraLdr) | C loader：module stomping、栈复制、睡眠混淆 | 116★，2026-07-26；GPL-3.0；自述测过 MDE | 参考与基准；不是本项目依赖 |
| [MazX0p/LACUNA-Chain](https://github.com/MazX0p/LACUNA-Chain) | `.pdata` 间隙多层调用栈伪造、APC 窗口、参数加密 | 219★，2026-06-25；**无许可证**；自述绕过多种 EDR | **仅观察/阅读思路，不复制代码** |
| [kr0tt/EarlyExceptionHandling](https://github.com/kr0tt/EarlyExceptionHandling) | 异常分发器 hook、无 VEH/SEH 的 threadless 注入 | 143★，2025-08-31；MIT | F6 参考；示例含硬编码偏移和 PoC 限制 |
| [bluechips-zhao/av-evasion-skills](https://github.com/bluechips-zhao/av-evasion-skills) | 中文免杀 loader 资料：indirect syscall、module stomping 等 | 215★，2026-09-27；无许可证；自述验证不可复现 | 只作资料线索，不引入代码 |

测量工具（不进 Agent 默认路径）：

- [dobin/RedEdr](https://github.com/dobin/RedEdr)（527★，2026-08-14）
- [tsale/EDR-Telemetry](https://github.com/tsale/EDR-Telemetry)（2,008★，2026-12-22）
- [forrest-orr/moneta](https://github.com/forrest-orr/moneta)（869★，2026-10-23）
- [hasherezade/pe-sieve](https://github.com/hasherezade/pe-sieve)（3,997★，2027-01-01）
- [thefLink/Hunt-Sleeping-Beacons](https://github.com/thefLink/Hunt-Sleeping-Beacons)（696★，2026-01-25）

## 4. 明确不做 / 暂缓

- **不在没有商业 EDR 数据前迁移整只 Agent 进程**；进程迁移是独立研究项，不是 F6 的同一件事。
- 不引入内核驱动、BYOVD、反沙箱“花活”；不恢复用户态 AMSI/ETW patch。
- 不因为“最新”就采用无许可证、单人维护、只有自述告警截图的仓库；先做许可证和可复现性审查。
- 不用完整测试套件替代 EDR 场景；测试子进程和回环连接会淹没信号。
- 不把 `method` 参数或配置开关当成已经实现的后端；当前 Windows `inject.o` 仍忽略 `method`。
- 不再用“自研可控”作为保留手写原语的理由；没有不可替代的兼容性原因就采用上游。

## 5. 下一步（按顺序）

1. **E0**：准备隔离 VM + 一个商业 EDR 试用版；跑当前 Specter 的场景脚本，填充 `EDR-TELEMETRY-MATRIX.md`。
2. **E1**：在独立分支/spike 中验证 uwd 扩面与 module-backed BOF；不先改默认路径。
3. **S0**：并行补齐 U1 插件加载确认、MSVC 构建验证，作为“稳定性足够”的硬门。
4. E0/E1 有数据后，再做 E2（hypnus/Shelter 对比）和 E3（F6 注入后端）。

**没有商业 EDR 基线时，本方案只允许“默认关闭的 spike”；不允许把候选技术宣称为有效。**

## 6. 上游验证记录

### 6.1 `hypnus 0.2.0` 隔离 spike（2027-01-02）

- 位置：`tests/hypnus-spike`（独立 workspace，不进入 Agent 默认路径）。
- 环境：Windows 11 26H2 Build 26300.10251，`stable-x86_64-pc-windows-gnu`，NASM 2.16.03，
  `hypnus = "=0.2.0"`（传递依赖 `uwd 0.3.5`）。
- 结果：
  - 4KB 页对齐缓冲：`timer`、`wait`、`foliage` 在**主线程**和**新建 std 线程**中
    均退出码 0，`restored=true`；
  - 同样大小的普通 `Vec<u8>` 堆缓冲：`timer` 在主线程和新线程均出现
    `STATUS_ACCESS_VIOLATION`（0xC0000005）；因此当前使用约束是**必须页对齐**，
    不能把普通堆缓冲直接交给它；
  - 第一次误用 Rust 测试线程 + 普通 `Vec` 缓冲时三种模式均崩溃；改用独立进程和页对齐缓冲后
    全部通过。这是测试脚手架/使用方式的失败，不是上游“不可用”的证据。
- 自动化验证：`cd tests/hypnus-spike && cargo test -- --test-threads=1` 为 **3 passed**
  （每个测试分别启动主线程和新建线程两个子进程，共 6 次）；`cargo fmt --check` 通过。
- 结论：`hypnus 0.2.0` 值得进入 E2 集成候选，但必须：
  1. 使用页对齐、按页管理的区域，并确认保护位恢复；
  2. 先作为默认关闭的睡眠模式，覆盖主线程/Tokio 工作线程/异常恢复；
  3. 做真实 EDR（ETW-TI/内存扫描）前后对比后再考虑替换 hardened Cronos。

### 6.2 `hypnus` 接入 Specter（2027-01-02，非默认）

- `SLEEP_TECHNIQUE_HYPNUS = 5`、`SLEEP_TECHNIQUE_HYPNUS_WAIT = 6`、
  `SLEEP_TECHNIQUE_HYPNUS_FOLIAGE = 7`，分别调用上游 `hypnus::timer!`、`hypnus::wait!`、
  `hypnus::foliage!`；**只加密当前模块的 PE 头页（4KB）**，不碰 `.rdata`、`.text`、堆或其他线程数据；
  默认 `SLEEP_TECHNIQUE_HARDENED` 未改。
- 封装层做了上游没有做的稳定性保护：
  - 调用前备份头页字节和 `VirtualQuery` 原始保护位；页对齐分配；
  - 调用后校验头页字节；若不一致则恢复原字节并返回错误；
  - **上游 0.2.0 恢复的是它自己请求的 `PAGE_EXECUTE_READ`/`PAGE_EXECUTE_READWRITE`，不是页面原保护位**；
    封装层在字节校验通过后把原保护位补回；
  - 由于上游时间单位是秒，毫秒请求向上取整到整秒；检测到提前返回时退回普通睡眠；
  - 用原子标志阻止两个睡眠窗口并发修改同一头页。
- 验证（Windows 11 26H2，GNU stable，NASM 2.16.03）：
  - `sleep_obf::` 测试 **15 passed**（含三种上游策略的 direct roundtrip、4 worker Tokio runtime 路径）；
  - 全量 specter 单测 **650 passed / 1 既有 WTS 环境失败 / 4 ignored**（失败与本次无关）；
  - `fmt --check`、`clippy -p specter --lib -- -D warnings`、`check -p specter --all-targets` 通过；
  - release `specter.exe` **2,139,648 字节**，`verify-bof-hardening.ps1` **PASS (0 findings)**。
- 仍未做：真实 EDR/ETW-TI 对照；把 `.rdata`/payload 区域纳入 hypnus；Shelter 级整镜像睡眠。

### 6.3 F6 上游 `poolparty-oxide` 隔离 spike（2027-01-02）

- 位置：`tests/poolparty-spike`（独立 crate，不进入 Agent 默认路径）。
- 上游依赖固定到 git commit：
  `poolparty-oxide 1.0.0` `1f6f6d44e040b7fb9d1a3766c8c08ae70e943bc0`；
  `zada-xor 1.2.2` `df0a58ab6a3770b2ed11eb8d9e7d03cb7bdca460`。
- 本机 GNU stable 构建通过。在线验证（debug build）：
  - 启动临时 Notepad（PID 19048），以它为目标调用 `execute_poolparty_shellcode`；
  - 上游执行了 IoCompletion 对象识别、句柄复制、远程 RW→RX 写入、`TP_DIRECT` 写入和
    `NtSetIoCompletion` 入队，返回 `ok`；
  - 3 秒内出现新的 `calc.exe`（PID 12636），Notepad 进程仍存活，说明目标线程池 worker
    执行了注入载荷；
  - 测试结束后只清理本次启动的 `calc.exe` 和 Notepad；环境中已有的 Notepad 未动。
- 结论：`poolparty-oxide` 可作为 F6 上游候选，在本机 Windows 11 26H2 可运行；它是线程池
  IOCP 变体，不调用 `CreateRemoteThread`。**尚未接入 Agent、尚未做目标 EDR 对照**；
  下一步应把它作为 F6 参考实现接入注入后端抽象，仅在 EDR A/B 与稳定性门通过后才替换 classic。

### 6.4 F5 module-backed BOF spike（2027-01-02）

- 位置：`agent/specter/src/coffeeldr_tests.rs` 的 Windows 测试
  `bof_runs_from_module_backed_image`；测试专用入口，后续生产化见 §6.7。
- 做法：加载一个当前进程未使用的系统 DLL 映像（`LoadLibraryExW` +
  `DONT_RESOLVE_DLL_REFERENCES`），把即将被 BOF 覆写的区域先改为可写，然后把该映像基址作为
  `BofImageMemory` 的临时 `Module` 变体，运行真实的 `rportfwd.o`（空参数，走参数不足的快速返回路径）。
- 验证结果：
  - `rportfwd.o` 没有 `BOF_SYMBOL_NOT_FOUND` / `BOF_COULD_NOT_RUN`；
  - `VirtualQuery` 显示承载 BOF 的基址仍是 `MEM_IMAGE`；
  - 测试通过，说明现有 BOF 装载器可以在 image-backed 区域完成装载和执行；
  - 被覆写的映像不能安全 `FreeLibrary`，因此测试进程内不卸载；这符合 module stomping 的边界，
    生产实现必须使用自己创建/管理的 image section 生命周期，不能直接借一个已加载 DLL 长期使用。
- 调试结论：最初直接调用时出现 `STATUS_ACCESS_VIOLATION`，根因是 BOF 装载器会先在映像内写节数据和
  near arena，而加载的映像初始为只读；先对 BOF 使用的区域调用 `VirtualProtect(...PAGE_READWRITE)`
  后通过。这是 F5 生产化必须保留的步骤。
- 尚待后文：生产代码的 image-backed allocator 已在 §6.7 落地；`.pdata`/CET/CFG 兼容、跨 Windows
  版本回归和目标 EDR 对照仍未做。

### 6.5 本轮统一验证（2027-01-02）

- `specter` 全量单测：**651 passed / 1 个既有 WTS 环境失败 / 4 ignored**；
- `fmt --check`、`clippy -p specter --lib -- -D warnings`、`check -p specter --all-targets` 通过；
- `specter.exe` release：**2,139,648 字节**，`verify-bof-hardening.ps1` **PASS (0 findings)**；
- `tests/poolparty-spike` release 构建通过，产物 **1,802,725 字节**；F6 的 debug 注入验证见 §6.3；
- 该轮验收时默认路径未切换：睡眠默认 `SLEEP_TECHNIQUE_HARDENED`，BOF 仍段映射优先，注入 classic；
  F5/F6 的后续变化见 §6.6、§6.7。
- 该轮验收时仍缺：商业 EDR/ETW-TI 对照、F5 生产化与 F6 后端接入；F6 的默认关闭接入见 §6.6，
  F5 生产化见 §6.7。

### 6.6 F6 `poolparty-oxide` 接入 Agent（2027-01-02，默认关闭）

- `SpecterConfig.inject_technique`：`0`（默认）= classic BOF；`1` = 实验性 poolparty。
- 路由只在 `CommandInjectShellcode` 的 **Inject way（已有目标 PID）** 上尝试
  `poolparty_oxide::execute_poolparty_shellcode`；`Spawn`/`Execute`、DLL 注入、
  参数错误或上游失败都会回退 classic BOF。
- 依赖固定：
  - `poolparty-oxide` git rev `1f6f6d44e040b7fb9d1a3766c8c08ae70e943bc0`（Cargo.toml 固定）；
  - 传递依赖 `zada-xor 1.2.2` 的 git commit 由 Cargo.lock 固定为 `df0a58ab...`。
- 本轮验证：
  - 注入相关单测 **17 passed**，含 `inject_technique=1` 无效目标回退 classic 的测试；
  - 全量 specter **652 passed / 1 既有 WTS 环境失败 / 4 ignored**；
  - `fmt --check`、`clippy -p specter --lib -- -D warnings`、`check -p specter --all-targets` 通过；
  - release `specter.exe` **2,180,096 字节**（比接入前 2,139,648 增加 +40,448），
    `verify-bof-hardening.ps1` **PASS (0 findings)**。
- 上游真实注入成功路径已在 `tests/poolparty-spike` 的独立 Notepad/calc 验证见 §6.3；
  本轮 Agent 内只验证了默认关闭路由与回退，尚未从 Agent 命令端到端注入真实目标，
  也没有目标 EDR 告警数据。下一步须在隔离 VM 上用 `inject_technique=1` 实际跑目标 PID，
  再做 EDR A/B；无收益或异常即保持默认 0。

### 6.7 F5 image-backed BOF 生产化（2027-01-02）

- `nativecall::ImageSectionView`：`CreateFileW` → `NtCreateSection(SEC_IMAGE, PAGE_READONLY)` →
  `NtMapViewOfSection(ViewShare, PAGE_READWRITE)`；映射后关闭文件句柄和段句柄，`Drop` 用
  `NtUnmapViewOfSection` 解除视图。
- `BofImageMemory::alloc` 的优先级变为：
  1. 测试专用 `Module` 借用基址（仅 `#[cfg(test)]` 的 spike）；
  2. 自有 `ImageSectionView`（`MEM_IMAGE`）；按页 `NtProtectVirtualMemory(PAGE_READWRITE)`，
     全部成功才采用；
  3. 原 `SectionView`（`MEM_MAPPED`，页文件后备）；
  4. 最后私有 `VirtualAlloc`。
- 候选 DLL 顺序：`winhttp.dll`、`winmm.dll`、`wldap32.dll`、`netapi32.dll`；任一映射成功且
  `SizeOfImage` 足够即使用。所有映射都由本进程创建，不借用已加载模块。
- 验证：
  - `bof_image_memory_prefers_image_backed_section` 检查默认分配为 `ImageBacked`、`VirtualQuery`
    的 `Type == MEM_IMAGE`、Drop 后回到 `MEM_FREE`；
  - `coffeeldr::tests::` **53 passed**（含真实 `rportfwd.o` 导入解析/重复执行）；
  - 全量 specter **652 passed / 1 既有 WTS 环境失败 / 4 ignored**；
  - `fmt --check`、`clippy -- -D warnings`、`check --all-targets` 通过；
  - release `specter.exe` **2,181,632 字节**（比 F6 接入后 2,180,096 增加 +1,536），
    `verify-bof-hardening.ps1` **PASS (0 findings)**。
- 仍未做：`.pdata`/CET/CFG 兼容、产能/分配频率测量（每次 BOF 都映射一张 DLL 映像可能偏慢）、
  目标 EDR 对照。任何异常可回退到 `SectionView`；生产默认已切到 image-backed，如 EDR 无收益或
  稳定性不达标应回退此优先级。

### 6.8 F6 Agent 生产函数端到端验证（手动，2027-01-02）

- `dispatch::tests::inject::poolparty_agent_end_to_end_injects_temp_notepad`（`#[ignore]`）：
  直接调用 Agent 生产使用的 `poolparty_inject_shellcode`，不是另一个独立 spike 包装。
- 测试步骤：启动临时 Notepad（本次 PID 14344）→ 用上游示例 shellcode 构造 Shellcode Inject
  载荷 → 调用生产函数 → 轮询新出现的 `calc.exe` → 清理本次 Notepad 与 calc PID。
- 结果：上游调试输出显示句柄复制、远程内存 107 字节 shellcode + 72 字节 `TP_DIRECT` 写入、
  `NtSetIoCompletion` 入队；上游函数返回成功，出现新 `calc.exe`，测试通过（2.62s）。
- 运行命令：`cargo +stable-x86_64-pc-windows-gnu test -p specter --lib poolparty_agent_end_to_end_injects_temp_notepad -- --ignored --nocapture --test-threads=1`
- 仍缺：通过完整 master → Agent 命令链路设置 `inject_technique=1` 并注入真实目标；目标 EDR 对照。

### 6.9 F5 回退与分配开销验证（2027-01-02）

- 回退：`coffeeldr::tests::bof_image_memory_falls_back_to_mapped_section` 用测试专用
  `FORCE_SECTION_VIEW` 跳过 image-backed 路径，确认得到 `SectionView`（`MEM_MAPPED`），
  Drop 后回到 `MEM_FREE`。测试通过。
- 性能：`bof_image_backed_allocation_benchmark`（`#[ignore]`）在 release 测试产物中
  各执行 20 次 8KB BOF 视图的 alloc/drop：
  - image-backed：**8,931 µs/op**
  - 段映射：**9,365 µs/op**
  - 两者同一数量级，image-backed 没有明显更慢；但单次约 9 ms 的视图分配开销说明
    “每次 BOF 都重新映射”可能有性能成本，仍需用实际命令频率和 EDR 开销后决定是否缓存。
- 运行命令：`cargo +stable-x86_64-pc-windows-gnu test --release -p specter --lib bof_image_backed_allocation_benchmark -- --ignored --nocapture --test-threads=1`
- 数字只代表这台机器上的分配/映射与保护操作，不含后续 BOF 执行和加载器复制时间，也不代表
  目标 EDR 下的相对开销。
- 本轮总验证：全量 specter **655 passed / 1 既有 WTS 环境失败 / 6 ignored**；
  release `specter.exe` **2,182,656 字节**；静态门 PASS；插件资产门禁 6/6 PASS。

### 6.10 F7 OPSEC profile：内存后端配置贯通（2027-01-02）

- `SpecterConfig.memory_alloc` 不再是死配置，已贯通到全部 BOF 执行路径：
  - `0`（默认）：`ImageSectionView` → `SectionView` → 私有内存；
  - `1`：强制 `SectionView`（`MEM_MAPPED`）→ 私有内存；
  - `2`：强制私有内存（`MEM_PRIVATE`）；
  - 其它值按默认处理。
- `coffeeldr::coffee_execute_with_profile` 与 `coffee_execute_threaded` 传递该值；
  `dispatch::chunk_bof::run_once`、`dispatch::assembly`、`input`、`process`、`filesystem`、
  `clipboard`、`harvest`、`screenshot`、`inject` 均按 `config.memory_alloc` 执行。
- 验证：`coffeeldr::tests::` **55 passed / 1 ignored**（新增 profile=1/2/未知值测试）；
  全量 specter **656 passed / 1 既有 WTS 环境失败 / 6 ignored**；
  `fmt --check`、`clippy -- -D warnings`、`check --all-targets` 通过；
  release **2,182,656 字节**；静态门 PASS。
- 注意：这仍是 F7 的第一小块（`MemoryAlloc` profile），睡眠、注入、栈伪造的组合 profile
  与 ETW-TI 对照仍缺目标 EDR 数据，不能声称“默认告警最少”。

### 6.11 F4 KnownDlls hook 诊断入口（2027-01-02）

- `fresh_ntdll::monitored_export_hashes()` 与 `monitored_hook_summary()` 复用现有
  `\KnownDlls\ntdll.dll` 只读映射，对照 Specter 依赖的 16 个 NT 导出，返回
  `(clean, hooked, missing)`；导出名以编译期 FNV-1a 哈希保存，不增加明文字符串。
- `CommandConfig` 保留诊断键 `9998`（只读，不改配置）：响应
  `[9998 u32][clean u32][hooked u32][missing u32]`，用于现场判断 user-mode hook
  漂移；不修改现有 `DemonConfigKey` 枚举，也不改变间接 syscall 执行路径。
- 验证：`dispatch::tests::config::` **24 passed**（新增
  `config_f4_hook_diagnostic_reports_three_counts`）；全量 specter
  **659 passed / 1 既有 WTS 环境失败 / 6 ignored**；release **2,188,288 字节**；
  静态门 PASS。
- 仍非“fresh ntdll 全量替换/unhook”；只是只读诊断，默认行为不变。

### 6.12 F3 hypnus 页对齐区域保护 spike（2027-01-02，仅测试）

- `hypnus_sleep::hypnus_sleep_region()` 与 `hypnus_sleep_region_inner()` 仅在
  `#[cfg(test)]` 下编译：验证把上游 `hypnus 0.2.0` 从“仅 PE 头页”扩展到任意页对齐
  2 页缓冲的可行性；生产默认路径不变，避免把未验证的 payload/堆区域纳入默认睡眠。
- `sleep_obf::tests::hypnus_sleep_region_validates_and_restores_buffer`：
  - 拒绝空指针、非页对齐基址、非页对齐长度；
  - 保护 2 页页对齐缓冲（Timer 策略）后逐字节恢复，保护位恢复为 `PAGE_READWRITE`。
- 验证：`sleep_obf::` **16 passed**，clippy `-D warnings` 与 `check --all-targets` 通过；
  这为后续把 BOF/packet 区域纳入 `hypnus` 提供了可复用实现，但完整 Shelter 级睡眠仍未做。
