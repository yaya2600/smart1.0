# 长跑衰老压测与 M1 损伤链路自动验收

对应脚本：

- 30 分钟长跑衰老压测：`automatic-test/soak_test.py`（场景 40）
- 10 分钟 M1 损伤链路自动验收：`automatic-test/m1_acceptance.py`（场景 41）

两者都复用现有 harness：`lib/app_boot.py` 启停单 exe、`lib/agent_checkin.py` 等待
Specter 回连、`lib/screen_udp_probe.py` 的 2590 载荷 / UDP 中继 / 帧汇统计，以及
`lib/screen_session.py` 收敛后的屏幕会话启动与清理流程。只改 `automatic-test/**`，
不触碰生产 Rust / 前端代码。

> 场景 40 / 41 标记 `LONG_RUNNING = True`，**不会随 `--scenario all` 自动执行**；
> 需要时显式 `python test.py --scenario 40` / `--scenario 41`，或使用下面两个入口脚本。

## 1. 30 分钟长跑衰老压测（soak_test.py）

### 默认行为

- 持续屏幕推流 30 分钟（`--duration-minutes`，默认 30）；
- 每 1 分钟采样一次（`--sample-interval-minutes`，默认 1）；
- 每 5 分钟做一次断链恢复：暂停本机 UDP 中继 10 秒后恢复（`--disconnect-minutes` /
  `--disconnect-seconds`，10 秒 < keepalive 判死阈值 30 秒）；
- 每 5 分钟开关一次屏幕视图：通过 WebView2 CDP 点击「桌面管理」打开屏幕页，
  关闭 8 秒后在 30 秒管线保温窗口内重新打开（`--view-toggle-minutes` /
  `--view-closed-seconds`）；
- 每分钟记录 SmartLink.exe 的 **RSS 内存、私有内存、Windows 句柄数、GDI 对象数、
  USER 对象数、SQLite 体积（主库 + WAL + SHM）、帧率**，以及 PeerDead 次数。

### 使用命令

```powershell
cd automatic-test

# 正式 30 分钟长跑（报告默认归档 automatic-test/runs/soak-<时间戳>/（相对仓库根））
python soak_test.py

# 显式参数 + 指定报告目录
python soak_test.py --duration-minutes 30 --sample-interval-minutes 1 `
  --disconnect-minutes 5 --disconnect-seconds 10 `
  --view-toggle-minutes 5 --view-closed-seconds 8 `
  --out runs/soak-20261226

# 参数与阈值自检（不启动任何进程）
python soak_test.py --dry-run

# 直接走 test.py（同等默认 30 分钟；可用 SMARTLINK_SOAK_* 环境变量覆盖）
python test.py --scenario 40 --skip-unit --app-path D:\claude\smart1.0\target\release\SmartLink.exe
```

`--disconnect-minutes 0` 关闭断链周期，`--view-toggle-minutes 0` 关闭视图开关周期；
`--min-fps` 可调平均帧率下限（默认 5 fps）。`--disconnect-seconds` 不得超过 25 秒，
`--view-closed-seconds` 不得超过 25 秒，否则参数校验直接返回退出码 2。

### 产物与判定

输出目录包含：

| 文件 | 内容 |
| --- | --- |
| `soak.csv` | 逐采样点明细（长跑中每采一个点即时追加，收尾整表重写） |
| `soak.md` | 中文 Markdown 报告：运行信息、判定、资源趋势摘要、帧率摘要、周期动作、采样明细 |
| `soak.json` | 同一报告的机器可读版本（阈值、指标统计、判定原因、采样与事件） |

判定阈值集中在 `lib/soak_report.py::SoakThresholds`：

| 指标 | 默认硬上限（净增长） | 最小单调泄漏增幅 | 噪声带 |
| --- | --- | --- | --- |
| RSS 内存 | 64 MB | 8 MB | 4 MB |
| 句柄数 | 200 | 20 | 8 |
| GDI 对象 | 100 | 10 | 4 |
| USER 对象 | 100 | 10 | 4 |
| SQLite 体积 | 32 MB | 4 MB | 1 MB |

判定规则：

- 任一资源净增长超过硬上限 → FAIL；
- 有效采样点 ≥ 6 时，序列呈单调上涨（允许噪声带内持平/微降，但无超出噪声带的回落，
  且严格上涨步数占比 ≥ 60%、最小二乘斜率 > 0、净增长 ≥ 最小泄漏增幅）→ FAIL；
- 平均帧率 < `--min-fps` → FAIL；无帧率统计 → FAIL；
- 出现 PeerDead → FAIL；
- 周期动作（断链恢复 / 开关视图）任一失败 → FAIL；
- Windows 上五项资源任一全程无有效采样 → FAIL；个别采样缺失 / 进程采样瞬时失败只告警并在
  采样备注留痕（不伪造数值）。

PID 选择：场景 40 直接使用 `start_session` 拉起的 `app_proc.pid`，不会误采残留旧实例；
`lib/soak_monitor.py` 的 `select_target_pid` 在按映像名发现进程时优先显式 PID，否则选启动时间
最新的同名进程。PowerShell 采样失败（超时 / 进程退出 / GetGuiResources 异常）按缺失处理并
在下一次采样重试。

## 2. 10 分钟 M1 损伤链路自动验收（m1_acceptance.py）

### 默认行为

- 自动拉起 SmartLink + Specter，不需要操作员打开屏幕页或配置 clumsy / netem；
- 本机 UDP 中继全程对双向流量注入 **100ms ± 20ms 延迟 + 3% 丢包**（约 200ms RTT），
  随机种子 37（与场景 37 一致）；
- 持续推流 10 分钟（`--duration-minutes`，默认 10），每 1 分钟采样一次资源；
- 复用 `screen_udp_acceptance.py` 的日志解析、阈值与 `stats.md` 渲染：平均帧率 ≥ 20 fps、
  丢帧率 ≤ 5%、出现 PeerDead 即 FAIL；另核对中继确实触发了注入丢包；
- 产出并归档 `stats.md` 风格报告，包含执行命令、损伤命令、验收时长、平均帧率、丢帧率
  （标注来源）、PeerDead 次数、资源趋势与帧汇补充指标。

### 使用命令

```powershell
cd automatic-test

# 正式 10 分钟 M1 验收（报告默认归档 automatic-test/runs/m1-acceptance-<时间戳>/）
python m1_acceptance.py

# 也兼容显式 run 子命令（与 screen_udp_acceptance.py 用法一致）
python m1_acceptance.py run --duration-minutes 10 `
  --out runs/m1-20261226

# 参数与损伤链路自检（不启动进程）
python m1_acceptance.py --dry-run

# 直接走 test.py（可用 SMARTLINK_M1_* 环境变量覆盖参数）
python test.py --scenario 41 --skip-unit --app-path D:\claude\smart1.0\target\release\SmartLink.exe
```

可调损伤参数：`--impair-delay-ms`（默认 100）、`--impair-jitter-ms`（默认 20）、
`--impair-loss`（默认 0.03）、`--impair-seed`（默认 37）。

### 产物

| 文件 | 内容 |
| --- | --- |
| `stats.md` | M1 验收报告（沿用 `screen_udp_acceptance.py` 的 stats.md 结构，追加「资源趋势」与「帧汇补充指标」章节） |
| `stats.json` | 完整判定结果 + `resources` / `frame_sink_supplement` / `samples` / `relay` |
| `resources.csv` | 验收期间逐采样点资源明细（同 soak.csv 列结构） |

读表说明：

- 「统计摘要」中的丢帧率优先取 ChannelStats 真实值；若当前日志只有 `screen frame sink stats`，
  正式丢帧率显示为不可用并给出警告，此时可参考「帧汇补充指标」里的
  `(Δreceived - Δstored) / Δreceived` 代理值（明确标注为参考，不参与正式判定）；
- 「资源趋势」默认只做记录与告警，不改变 M1 验收阈值；资源泄漏门禁以场景 40 为准；
- 报告「运行信息」会记录实际执行命令（`执行命令`）与损伤链路描述（`网络损伤命令`）。

## 3. 短时 smoke 与未跑满说明

- 单元测试覆盖参数校验、PID 选择、PowerShell JSON 解析、SQLite 体积、CSV 读写、
  单调上涨/阈值判定、Markdown/JSON 渲染、帧汇补充指标、CLI 委托与长跑场景排除规则；
- 真机 30 分钟 / 10 分钟长跑需要在有 SmartLink.exe + specter.exe 的 Windows 主机上执行；
  本仓库不托管 CI，报告归档在本地 `automatic-test/runs/`（gitignored）。
