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
