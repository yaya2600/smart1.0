# master UI 启动约定（v0.3，2026-10-21 定稿）

## 一条命令启动

```powershell
D:\claude\smart1.0\master\scripts\start-master.ps1
```

脚本按序完成：确保 vite(1420) 就绪 -> 触发 SmartLink.exe -> 等待进程起来 -> 打印 pid。退出码 0 表示成功。

## 为什么必须是两步

`master\src-tauri\tauri.conf.json` 同时声明了两者：

```json
"devUrl": "http://localhost:1420",
"frontendDist": "../dist"
```

Tauri 2 的 **debug 构建只认 devUrl，不加载 frontendDist**。因此漏起 vite 时 SmartLink.exe 会启动成功但页面是
`ERR_CONNECTION_REFUSED` 白屏（进程在跑，内存 ~28MB，没有加载前端资源）。

实测判据：vite 缺失时 SmartLink.exe 内存 28.6MB 且窗口空白；vite 就绪后重启同样 exe 内存 34.2MB 且页面完整。
`master\dist\` 虽已构建且比源码新，但在 debug 构建下不会被读取。

## 托管方式（关键坑，2026-10-21 实测）

本机上**由计划任务拉起的进程树里，用 `Start-Process` 派生的孙进程会随父脚本一起被清理**。

| 做法 | 结果 |
|---|---|
| 计划任务跑 start-vite.ps1，脚本内 `Start-Process` 再拉 vite | 子进程被清理，vite 起不来（1420 不通） |
| 计划任务跑 start-vite.ps1，脚本内前台 `& node vite.js` | 正常，1420 返回 200 |
| 计划任务跑 start-master.ps1，脚本内 `Start-Process` 拉 SmartLink.exe | SmartLink.exe 起不来（"did not stay running"） |
| 计划任务**直接**执行 SmartLink.exe | 正常，进程稳定运行 |
| 我的 exec 工具用 `Process.Start` 直接跑 SmartLink.exe | 正常 |

结论：**vite 与 SmartLink.exe 各自由独立计划任务托管，start-master.ps1 只负责按序触发与等待，自身不派生任何业务进程。**

## 计划任务清单

| 任务名 | 动作 | 说明 |
|---|---|---|
| `SmartLink-TeamServer-40056` | powershell -> `target\debug\red-cell.exe --profile profiles\havoc.yaotl` | teamserver，40056 + 19081 |
| `SmartLink-Vite-1420` | powershell -> `master\scripts\start-vite.ps1` | vite dev server，幂等（端口已通则直接退出） |
| `SmartLink-Master-WebView` | 直接执行 `target\debug\SmartLink.exe` | master UI，无 trigger，手动触发 |

三个任务均为 `InteractiveToken` + `HighestAvailable`，无触发器，需手动触发：

```powershell
Start-ScheduledTask -TaskName "SmartLink-Vite-1420"
Start-ScheduledTask -TaskName "SmartLink-Master-WebView"
```

或者只跑 `start-master.ps1`，它会自动处理 vite。

## 日志

- vite：`master\logs\vite-YYYYMMDD.log`
- 启动过程：`master\logs\start-master-YYYYMMDDHHMMSS.log`（每次启动一个文件）

## 相关

- teamserver API key：`changeme-api-key`（见 `profiles\havoc.yaotl`）
- CLI 连接必须带 `--ca-cert D:\claude\smart1.0\profiles\havoc.tls.crt`，否则报 TLS 信任失败
- `agent\demon\` 为 FROZEN，任何情况下不得修改
