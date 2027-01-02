# Specter EDR 遥测矩阵（WS-F1）

本文件记录 F1 基线框架与 **已取得证据** 的项目；未实际在 EDR 环境采集的行一律标
`UNVERIFIED`，不得推断为“无告警”。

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
  输出 Sysmon/Defender 前后差异 JSON）；当前只验证了非管理员失败路径与语法，
  **提权路径尚未实际执行**。

## 动作 → 遥测 → 告警矩阵（待 EDR 实测）

| 动作 | 主要遥测源 | 当前缓解 | EDR 告警 |
|---|---|---|---|
| 初始回连 / HTTP 心跳 | WFP / 代理日志 / TLS JA3 | ECDH + AEAD、master 烘焙 UA | UNVERIFIED |
| 内存分配/保护切换（BOF 加载） | ETW-TI、内核内存回调 | 分页文件段映射视图（`MEM_MAPPED`）；节映像+近地址 arena 同视图；按节 RX/RO/RW，无 RWX 驻留 | UNVERIFIED |
| 间接 syscall 调用栈 | ETW-TI stack walk、CET | 全部 syscall wrapper 走 uwd 合成栈；LoadLibrary/OpenProcess/注入原语/CreateProcessW 亦走 uwd；高频解析/枚举调用未改 | UNVERIFIED |
| 睡眠遮蔽 | 内存扫描 / timer queue 遥测 | Cronos 堆/rdata XOR + 头页 NOACCESS；Event 技术去 timer queue、头页清零+NOACCESS、60s 窗口；整镜像加密未做 | UNVERIFIED |
| KnownDlls 只读映射 | 镜像加载/区段回调 | 只读映射，仅用于 SSN/诊断 | UNVERIFIED |
| 插件加载（kerberos/token/net/clip-rt/input-rt/persist） | 镜像加载、临时文件写入 | master 资产 SHA-256 校验；临时文件加载后删除；LoadLibraryW 走 uwd 合成栈 | UNVERIFIED |
| 持久化安装 | 注册表/任务/服务/文件回调 | master PSP1 名称随机化 | UNVERIFIED |
| 跨进程注入（BOF `inject.o`） | 进程/线程/句柄/写入回调 | BOF 独占，当前仍经典 API 链 | UNVERIFIED |

## 待办

1. 在隔离 Windows 11 VM 中安装 Sysmon + 目标 EDR 试用版，采集上述动作的原始事件。
2. 将实际告警级别与检测规则名填入矩阵，替换 `UNVERIFIED`。
3. 对告警最高的动作按 WS-F2（合规栈伪造）、WS-F3（Shelter 睡眠）、F6（注入后端）
   逐项实验并保留前后对照。
