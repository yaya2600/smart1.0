# Specter EDR 遥测矩阵（WS-F1）

本文件记录 F1 基线框架与 **已取得证据** 的项目；未实际在 EDR 环境采集的行一律标
`UNVERIFIED`，不得推断为“无告警”。

EDR 方向的当前执行方案（E0 基线、E1 调用栈/模块背书、E2 睡眠、E3 注入后端及稳定性门）见
[PLAN-EDR-FIRST.md](PLAN-EDR-FIRST.md)。

## 可复现静态基线

运行：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\collect-opsec-baseline.ps1 `
  -Exe target\release\specter.exe -OutFile redteam\results\specter-opsec-baseline.json
```

脚本输出 PE 导入表计数、禁止导入命中、运行时白名单命中、敏感字符串命中、
SHA-256/体积，以及运行时设计预期。每次 release 构建后重跑即可比较漂移。

## 本机有限实测（2027-01-02，仅 Windows Defender）

> 本节只是本机 Windows Defender 的可观察结果，**不是** Sysmon、商业 EDR 或
> ETW-TI 的告警矩阵，不能据此推断“对 EDR 不可见”。

**环境与权限**

- Windows 11 专业工作站版 26H2，Build 26300.10251，主机 `minipc`，用户 `yaya2`
- 当前会话为 **Medium integrity（非管理员）**；UAC 配置 `EnableLUA=1`、
  `ConsentPromptBehaviorAdmin=5`、`PromptOnSecureDesktop=1`
- Windows Defender：Antivirus、实时保护、行为监控均开启；签名 `1.469.79.0`
  （2027-01-02 03:39 更新）；`root/SecurityCenter2` 只列出 Windows Defender
- **Sysmon 未安装**；`Get-WinEvent -LogName Security` 被拒绝；
  `auditpol /get /category:*` 提示缺少权限；`logman start ... -ets` 返回 Access is denied；
  `logman query -ets` 只能查询（无会话）
- 我曾两次通过 `Start-Process powershell -Verb RunAs` 尝试提权运行 F1 采集脚本，
  Windows 均返回“操作已被用户取消（The operation was canceled by the user）”，
  **UAC 未通过，因此没有安装 Sysmon，也没有改任何 Defender 配置**

**已执行动作**

- 时间：2027-01-02 10:25:03 ～ 10:27:24（本地时间）
- 命令：`cargo +stable-x86_64-pc-windows-gnu test -p specter --lib -- --test-threads=1`
  （在 Defender 实时/行为监控开启下运行）
- 结果：648 passed / 1 既有 WTS 环境失败 / 4 ignored
- 覆盖到的真实动作：COFF/BOF 加载与执行（`rportfwd.o`）、syscall/uwd 内存与自进程
  注入原语测试（VirtualAllocEx → WriteProcessMemory → VirtualProtectEx →
  CreateRemoteThread）、插件真实 DLL 加载（token/net/clip-rt/input-rt/persist 至少
  加载/错误路径）、睡眠混淆相关单测。持久化真实安装/卸载、KCP 真实网络链路没有执行。

**观测结果**

- Defender `Microsoft-Windows-Windows Defender/Operational` 日志：
  - 测试前：1074 条；测试后：1075 条
  - 新增 1 条：事件 ID **2010**（信息级，时间 10:25:33，内容为 Defender 使用云保护获取
    额外安全信息）
  - 新增 **1116（恶意软件检测）/ 1117（处置动作）等告警：0 条**
- Sysmon：未安装，无事件
- 安全审计日志/ETW：当前权限不可读/不可开，无数据

**结论与边界**

- 在 **Windows Defender（实时+行为监控开启）** 下跑完整 specter 测试，没有记录到
  1116/1117 检出事件；只多了一条信息级 2010。
- 这只说明 Defender 的检测日志没有报；**不能说明没有行为可见性**（Defender 日志
  不是进程/内存行为日志），也不能替代 Sysmon、ETW-TI 或商业 EDR 的告警矩阵。
- 需管理员权限或隔离测试机：安装 Sysmon（并采集 ProcessAccess/CreateRemoteThread
  等事件），开启 ETW/ETW-TI，再跑一遍相同动作并填入上表；未完成前对应行仍是
  `UNVERIFIED`。
- 已准备提权采集脚本 `scripts/f1-elevated-collect.ps1`（需管理员；下载并校验
  Microsoft Sysmon 签名、默认装 Sysmon、尝试应用 F1 采集配置、跑全量测试、
  输出 Sysmon/Defender 前后差异 JSON）。后续已在管理员会话完成 Sysmon + Defender
  实测，见下一节。

## Sysmon + Defender 实测（2027-01-02，管理员，本机）

**环境与方法**

- Windows 11 专业工作站版 26H2，Build 26300.10251，主机 `minipc`，用户 `yaya2`（管理员）
- Sysmon **15.31.0.0**，`Sysmon64` 服务运行中；配置只采集 6 类事件：
  `ProcessCreate`、`NetworkConnect`、`ProcessTerminate`、`DriverLoad`、
  `CreateRemoteThread`、`RawAccessRead`（明确排除 ImageLoad/FileCreate/Registry/
  DnsQuery/ProcessAccess，避免日志和内存膨胀）；测试前已清空 Sysmon 操作日志
- Defender 实时保护、行为监控开启；签名 `1.469.79.0`
- 命令：`cargo +stable-x86_64-pc-windows-gnu test -p specter --lib -- --test-threads=1`
  测试窗口 2027-01-02 14:12:36.60 ～ 14:14:30.73；结果 648 passed / 1 既有 WTS 环境失败 /
  4 ignored
- 证据文件：`f1-elevated-2027-01-02.json`（汇总）、`f1-elevated-events-detail.json`
  （测试后导出的 Sysmon 详情）、`f1-artifacts-2027-01-02/`（transcript 与测试日志）

**Sysmon 观测结果**

- 脚本统计测试窗口内 **155** 条事件（按详情文件按起止时间重算为 156，差 1 条为边界）：
  - `NetworkConnect`（ID 3）：46
  - `ProcessCreate`（ID 1）：37
  - `RawAccessRead`（ID 9）：35
  - `ProcessTerminate`（ID 5）：34
  - **`CreateRemoteThread`（ID 8）：3**
  - `DriverLoad`（ID 6）：0
- 归因到测试进程树（源 PID 10168，`specter-9e9f3d565fffa648.exe --test`）：
  - 进程创建：树内共 15 个进程 = 测试程序本身 + 3 个 `Notepad.exe`（PIDs
    10324 / 12844 / 15160）+ 6 个 `cmd.exe`（echo/stderr/reg query/exit 测试）+
    `conhost.exe` + `cmd` 派生的 `reg.exe` + 3 个由 `Notepad.exe` 派生的 `WerFault.exe`；
    其余 22 条进程创建为系统/背景进程（Edge、svchost、WSL、magpie 等）
  - **`CreateRemoteThread` 3 条全部来自测试进程 PID 10168，目标为上述 3 个 Notepad**
    子进程（新线程 TID 2436 / 2480 / 4600）；随后这些 Notepad 启动了 `WerFault.exe`
    崩溃上报（`wermgr -upload`）
  - 网络连接：树内 10 条（4 组 127.0.0.1 临时端口 TCP 58548–58555，另 2 条 UDP
    `::1:50669/50670`）；其余 34 条为背景网络活动
  - `RawAccessRead`：**树内 0 条**；35 条全为背景（`System` 32、`lsass.exe` 2、
    `cargo.exe` 1）
  - Defender：测试前 1083 条、测试后 1083 条，新增 0 条，1116/1117 告警 0 条

**结论与边界**

- **Sysmon 真实看到了当前测试动作**：子进程创建、3 次 `CreateRemoteThread`
  （specter 测试进程 → Notepad）、对应进程崩溃上报、以及 10 次本地回环网络连接。
  这说明现有基于 `CreateRemoteThread` 的注入测试路径在 Sysmon 下是可见的，不能把
  “测试通过”当成“行为隐藏成功”；F6 注入后端若要改，已有 Sysmon 侧证据，但仍需
  目标 EDR 的告警名/级别确认。
- 本轮没有采集/没有结论：内存保护切换、uwd 调用栈、KnownDlls 映射、插件 ImageLoad、
  持久化安装（测试未真实执行）、睡眠内存扫描、真实远程目标回连；这些行继续
  `UNVERIFIED`，不能用 Defender 的 0 告警掩盖。
- 仍缺商业 EDR 试用版 + ETW/ETW-TI 的对照；后续在隔离 VM 中采集。

## 动作 → 遥测 → 告警矩阵（待 EDR 实测）

| 动作 | 主要遥测源 | 当前缓解 | EDR 告警 |
|---|---|---|---|
| 初始回连 / HTTP 心跳 | WFP / 代理日志 / TLS JA3 | ECDH + AEAD、master 烘焙 UA | UNVERIFIED |
| 内存分配/保护切换（BOF 加载） | ETW-TI、内核内存回调 | 现在优先系统 DLL 的 `MEM_IMAGE` 视图（`ImageSectionView`），失败回落 `MEM_MAPPED` 段映射/私有内存；节映像+近地址 arena 同视图；按节 RX/RO/RW，无 RWX 驻留 | UNVERIFIED |
| 间接 syscall 调用栈 | ETW-TI stack walk、CET | 全部 syscall wrapper 走 uwd 合成栈；LoadLibrary/OpenProcess/注入原语/CreateProcessW 亦走 uwd；高频解析/枚举调用未改 | UNVERIFIED |
| 睡眠遮蔽 | 内存扫描 / timer queue 遥测 | Cronos 堆/rdata XOR + 头页 NOACCESS；Event 技术去 timer queue、头页清零+NOACCESS、60s 窗口；新增上游 hypnus 0.2.0 的 timer/wait/foliage 为默认关闭的 `SLEEP_TECHNIQUE_HYPNUS=5/6/7`（仅 PE 头页）；整镜像加密未做 | UNVERIFIED |
| KnownDlls 只读映射 | 镜像加载/区段回调 | 只读映射，仅用于 SSN/诊断 | UNVERIFIED |
| 插件加载（kerberos/token/net/clip-rt/input-rt/persist） | 镜像加载、临时文件写入 | master 资产 SHA-256 校验；临时文件加载后删除；LoadLibraryW 走 uwd 合成栈 | UNVERIFIED |
| 持久化安装 | 注册表/任务/服务/文件回调 | master PSP1 名称随机化 | UNVERIFIED |
| 跨进程注入（BOF `inject.o`） | 进程/线程/句柄/写入回调 | 默认 classic `CreateRemoteThread` 链；`inject_technique=1` 的 Shellcode `Inject` 已接入上游 `poolparty-oxide`（默认关闭，失败回退 classic）；Agent 内成功注入与 EDR 对照未做 | UNVERIFIED |

## 待办

1. 2027-01-02 已在本机管理员会话完成 Sysmon 15.31 + Defender 实测（见上节）；
   下一步在隔离 Windows 11 VM 中安装目标 EDR 试用版并采集 ETW/ETW-TI，补齐内存、
   调用栈、ImageLoad、持久化等事件。
2. 将商业 EDR 的实际告警级别与检测规则名填入矩阵，替换 `UNVERIFIED`。
3. 对告警最高的动作按 WS-F2（合规栈伪造）、WS-F3（Shelter 睡眠）、F6（注入后端）
   逐项实验并保留前后对照；F6 先看目标 EDR 对 CreateRemoteThread 链的结果。
4. 下一轮 Sysmon 若补 ImageLoad/ProcessAccess/Registry，必须带精确 include/exclude
   过滤，不得再用无条件全量规则（本轮曾因 ImageLoad/FileCreate/Registry 全量导致
   日志与 PowerShell 内存被撑爆；已移除这些事件并清空日志后重跑成功）。
