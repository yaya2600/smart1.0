# Automated Test Harness（automatic-test）

黑盒回归 harness：起停单二进制 `SmartLink.exe`，等待 agent 回连，解析端口与日志，
把失败落成可复查的证据。测试口径以 `docs/test-plan.md` 为准，v2 重构计划见
`docs/refactor/PLAN-V2-COMPLETE.md` §11.5。

本仓库不使用托管 CI（禁止 `.github/workflows/`），所有验证在检出本仓库的 VM 上跑。

## Structure

```
automatic-test/
  test.py                     # 主入口：--unit / --scenario / --dry-run / --app-path
  soak_test.py                # 30 分钟长跑衰老压测入口（--duration-minutes，默认 30）
  m1_acceptance.py            # 10 分钟 M1 损伤链路自动验收入口（默认 10 分钟）
  check_known_failures.py     # 校验 KNOWN_FAILURES.md 里 bead 的当前状态
  screen_udp_acceptance.py    # 手工版屏幕 UDP M1 验收编排与日志判定
  ui-smoke/                   # 真点界面的 UI 冒烟：launch.py 起壳 + ui-smoke-cdp.mjs 点断言
  requirements.txt            # 运行时前置清单（纯标准库，无 pip 依赖）
  config/
    env.toml                  # SmartLink 实例地址 + 靶机回调地址 — GITIGNORED
    env.toml.example          # 模板，占位值
    targets.toml              # 测试机 SSH 明细 — GITIGNORED
    targets.toml.example      # 模板，占位值
  config-autotest/
    env.toml.example          # 自动回归专用配置模板（SmartLink :40156，listener 191xx）
    README.md                 # 自动回归配置说明
  scenarios/
    30_single_exe_boot.py     # 起停 SmartLink.exe：端口、日志、退出码
    31_agent_checkin.py       # 部署 agent → 等待回连 → 清理
    37_screen_udp_recover.py  # 屏幕 UDP 出帧 + 200ms RTT/3% 丢包损伤 + 10s 断链恢复（自带动态桌面窗口）
    38_screen_webview.py      # 真实 WebView 屏幕页：WebCodecs/WebGL + 保温二次打开
    39_screen_udp_ipv6.py     # 纯 IPv6 回连 + 屏幕 UDP 出帧（[::1] 回环 + IPv6 中继）
    40_screen_soak.py         # 30 分钟长跑衰老压测（LONG_RUNNING：不随 all 自动执行）
    41_m1_impairment_acceptance.py  # 10 分钟 M1 损伤链路自动验收（LONG_RUNNING）
  lib/
    __init__.py
    agent_checkin.py          # 等待 agent 回连
    app_boot.py               # 单 exe 启停与 profile 注入
    app_resource_monitor.py   # 单 exe CPU / RSS 采样
    soak_monitor.py           # 长跑参数校验、Windows 句柄/GDI/USER 采样、SQLite 体积、CSV
    soak_report.py            # 长跑趋势分析（阈值 + 单调上涨）与 Markdown/JSON 报告
    screen_session.py         # 场景 40/41 复用的屏幕会话启动 / 回连 / 清理夹具
    screen_view_control.py    # WebView2 CDP 打开/关闭/探测屏幕视图（长跑周期开关）
    m1_acceptance.py          # M1 自动验收参数、帧汇补充指标与 stats.md 资源章节
    config.py                 # env.toml / targets.toml schema 校验
    deploy.py                 # SSH / SCP helpers（Linux + Windows）
    failure_diagnostics.py    # 失败时收集日志与端口快照（latest 支持 symlink/junction）
    kerberos_checks.py        # Kerberos 相关断言
    screen_webview_cdp.mjs    # 场景 38 的 CDP 页面操作与渲染断言
    dxgi_dynamic_window.ps1   # 场景 37/38/39 的动态桌面动画窗口夹具
    openssl_probe.py          # openssl 可执行文件探测
    wait.py                   # poll helpers：wait_for_agent / wait_for_output
  tests/                      # harness 自身单元测试
  ai/                         # AI 工具直调素材：golden 用例、knowledge、报告
  PROMPTS/
    AGENT_TEST_PROMPT.md      # AI-agent 驱动测试的提示词
  KNOWN_FAILURES.md           # 已知失败速查（先查这里，再排查）
  SCREEN-UDP-ACCEPTANCE.md    # 屏幕 UDP 验收操作手册
  SOAK-AND-M1.md              # 30 分钟长跑衰老压测与 10 分钟 M1 自动验收操作说明
```

## Running

```powershell
cd automatic-test

# 只跑 harness 自身单元测试（不需要任何配置）
python test.py --unit

# 校验配置并列出场景，不启动任何进程
python test.py --dry-run

# 跑全部黑盒场景（二进制默认取 target/release 或 target/debug 里较新的一个）
python test.py --scenario all

# 只跑单 exe 启动与 agent 回连
python test.py --scenario 30 31

# 显式指定二进制
python test.py --scenario 30 31 --app-path D:\claude\smart1.0\target\release\SmartLink.exe

# 走自动回归配置（SmartLink :40156，listener 191xx）
python test.py --config-dir config-autotest --scenario all

# 30 分钟长跑衰老压测（默认 30 分钟；参数与报告说明见 SOAK-AND-M1.md）
python soak_test.py --duration-minutes 30 --out runs/soak-20261226

# 10 分钟 M1 损伤链路自动验收（200ms RTT + 3% 丢包，自动归档 stats.md）
python m1_acceptance.py --duration-minutes 10 --out runs/m1-20261226

# 参数自检（不启动进程）
python soak_test.py --dry-run
python m1_acceptance.py --dry-run
```

- `--scenario` 接受两位场景号或 `all`；`--config-dir` 默认 `automatic-test/config/`。
- 场景 40（30 分钟长跑）与 41（10 分钟 M1 验收）标记 `LONG_RUNNING=True`，不会随
  `--scenario all` 自动执行；请显式 `--scenario 40/41` 或用 `soak_test.py` / `m1_acceptance.py`。
- 场景开跑前会先执行 `tests/` 单元测试；`--skip-unit` 可跳过。
- `--unit` 不要求 `env.toml` / `targets.toml` 存在。
- 当前单元测试基线：**590 passed**（2026-12；其中本批长跑 / M1 新增 69 条）。

## 配置与前置

首次运行 `test.py` 会从 `env.toml.example` 生成 `config/env.toml`，但
`[server].callback_host` 必须手工填成目标机可见的本机地址，否则部署类场景无法回连。
`config/targets.toml` 同理（缺失时部署类场景跳过）。

单 exe 场景额外需要：

- **SmartLink.exe**：默认在 `target/release/SmartLink.exe`（缺失时回退 `target/debug`），
  可用 `--app-path` 覆盖；
- **profile**：默认 `profiles/autotest.yaotl`，可用 `--app-profile` 覆盖。

`[server].url` 只用于推导 hostname（判断 SmartLink 跑在本机还是远端），v2 没有
REST / WebSocket 控制面，脚本不会调用任何 HTTP API。

## Target machines

| Target | OS | Deploy method |
|--------|----|---------------|
| `linux-test` | Ubuntu Desktop (latest LTS) | SSH + SCP |
| `windows-test` | Windows 11 | SSH (OpenSSH for Windows) |

Connection details live in `automatic-test/config/targets.toml` (gitignored).
See `automatic-test/config/targets.toml.example` for the required fields.

For test-machine SSH setup (Ubuntu / Windows 11), see `docs/setup.md` §6.

## Manual test plan

A checklist-style test plan for manual validation lives in `docs/test-plan.md`.
It covers listeners, payload generation, agent check-in, command dispatch, events,
loot / audit, stability limits, and screen-stream performance.