# UI 冒烟（ui-smoke）

真点界面的本机回归：拉起 `SmartLink.exe` 的 WebView，通过 Chrome DevTools Protocol（CDP，
WebView 自带的调试接口）模拟点击侧栏 11 个页面、打开会话抽屉、切换路由，并顺手收集控制台
错误。它防的是"进程活着、页面却白屏 / 路由点不动"这类只有真渲染才会暴露的问题。

## 两个文件

| 文件 | 作用 |
|---|---|
| `launch.py` | 用固定参数拉起 `target/debug/SmartLink.exe`，打开 CDP 端口，日志写进 `automatic-test/runs/ui-smoke/`（该目录已 gitignore） |
| `ui-smoke-cdp.mjs` | 连 CDP 执行点击与断言；全部通过退出码 0，有失败退出码 2 |

## 跑法

```powershell
# 终端 A：起壳（Ctrl+C 会连带关掉 SmartLink；--timeout 900 可让它 15 分钟后自退）
python automatic-test/ui-smoke/launch.py

# 终端 B：等 A 打印出 pid 与 CDP 地址后执行断言
node automatic-test/ui-smoke/ui-smoke-cdp.mjs
```

改端口时两边要一起改（或同时设同一个环境变量）：

```powershell
$env:UI_SMOKE_CDP_PORT = "9334"
```

## 环境变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `UI_SMOKE_CDP_PORT` | `9333` | CDP 端口，`launch.py` 与 `.mjs` 共用 |
| `SMARTLINK_EXE` | 自动挑 `target/debug` 再退 `target/release` | 指定被测二进制 |
| `UI_SMOKE_PROFILE` | `profiles/autotest.yaotl` | 被测 profile |
| `UI_SMOKE_TIMEOUT` | `0`（一直等） | `launch.py` 的最长运行秒数 |

## 判定口径

- 侧栏 11 个页面：`hash` 与预期一致、正文文字量 > 100、没有 vite 错误浮层。
- 会话抽屉：先关掉"仅在线"开关让历史会话露出来（本机库里是 55 条离线会话），再点第一行，
  要求抽屉 `[role=dialog]` 出现。
- 抽屉三个入口：终端可点；文件 / 屏幕对休眠会话必须禁用。
- 文件页 / 屏幕页：必须命中各自的面板根节点（`.files-panel` / `.screen-panel`），
  不能只看"有字"——上一页残留内容会骗过纯文字量判断。
- 路由回归：文件页停 2.5 s 后切屏幕 / 监听 / 再回文件，每步都要在 2 s 内看到目标面板出现。
  这条针对 `docs/refactor/PLAN-V2-COMPLETE.md` §11.27 的自激渲染冻结缺陷。

## 常见坑

- **os error 5（文件被锁）**：重建 `SmartLink.exe` 前先关掉正在跑的实例。
- **端口被占**：`9333` 上还有旧 WebView 时换 `UI_SMOKE_CDP_PORT`，两边一起换。
- **别用 `sleep` 式启动**：`launch.py` 会等子进程退出并删 `pid.txt`；外部别再用固定睡几分钟
  的写法，否则又会出现占住日志文件的孤儿进程。