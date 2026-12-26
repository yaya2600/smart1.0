# SmartLink 屏幕 UDP M1 验收操作手册

对应脚本：`automatic-test/screen_udp_acceptance.py`（手工版编排与日志解析）
自动版本：`automatic-test/m1_acceptance.py`（自动拉起 SmartLink + Specter，通过本机 UDP 中继注入 200ms RTT + 3% 丢包并归档 `stats.md`，详见 `SOAK-AND-M1.md`；场景 41）

---

## 1. 目的与验收标准

M1 验收目标：在 **200ms RTT + 3% 丢包** 的链路条件下，1080p30 屏幕流连续推流
**10 分钟**，SmartLink 与 agent 不崩溃、通道不被判死，且统计指标合理。

脚本内置阈值（模块级常量，见 `screen_udp_acceptance.py` 顶部）：

| 指标 | 阈值 | 说明 |
| --- | --- | --- |
| 丢帧率 | **≤ 5%** 判 PASS | `DROP_RATE_PASS_MAX = 0.05`；优先用 ChannelStats 的 `frames_dropped / (frames_delivered + frames_dropped)`，没有完整统计时退回 hub 代理值并标注来源 |
| 平均帧率 | **≥ 20 fps** 判 PASS | `MIN_AVG_FPS = 20.0`；优先用多条 ChannelStats 的 `frames_delivered` 差分，退回 hub 每 5 秒打印的 `fps` 均值 |
| PeerDead | **出现即 FAIL** | `PEER_DEAD_IS_FATAL = True`；日志出现 `peer considered dead` 说明链路已被判死 |
| ProtocolError | 仅记录警告 | 可恢复错误，不单独判死，但需人工确认画面是否受影响 |

> 注意：桌面完全静止时编码器会主动降帧到约 6.7–7.8 fps（见 `docs/test-plan.md` 10.5），
> 这是节能行为，不是失败。验收时必须让目标桌面**持续有画面变化**（播放视频、
> 拖动窗口、滚动网页等），否则平均帧率会低于阈值。

退出码约定：

| 退出码 | 含义 |
| --- | --- |
| 0 | PASS |
| 1 | FAIL（指标不达标或出现 PeerDead） |
| 2 | 环境/参数错误（日志不存在、profile 不存在、参数非法、操作员取消） |

> 自动化回归：`python automatic-test/test.py --scenario 37 --skip-unit --target windows`
> 会自动拉起动态桌面窗口、SmartLink 与 Specter，在本机 UDP 中继上验证屏幕出帧、
> 20 秒损伤链路（单方向 100ms ± 20ms、3% 丢包，约 200ms RTT）与 10 秒断链恢复；
> `--scenario 38` 通过 WebView2 CDP 打开真实屏幕页，校验 WebCodecs 解码、WebGL 绘制、
> BT.709 limited 色彩空间、首帧耗时、截图与 30 秒管线保温后的二次打开延迟。
> 10 分钟自动 M1 验收：`python automatic-test/m1_acceptance.py --duration-minutes 10`
> （或 `python automatic-test/test.py --scenario 41 --skip-unit`），产物归档到
> `automatic-test/runs/m1-acceptance-<时间戳>/stats.md`（含资源趋势与帧汇补充指标）。

---

## 2. 前置条件

1. SmartLink 已构建并运行（`cargo build --release` 产出 `target/release/SmartLink.exe`），
   profile 默认 `profiles/havoc.yaotl`，可用 `--profile` 指定其他路径；
   二进制不在默认位置时用 `--app-path` 覆盖。
2. target agent 已上线，并且能在 SmartLink 的 agent 列表里看到其 agent id。
3. SmartLink 开启 INFO 级别日志，并建议**显式指定日志文件**：

   ```powershell
   python automatic-test/screen_udp_acceptance.py run `
     --agent-id <ID> `
     --duration 600 `
     --teamserver-log <SmartLink 日志路径>
   ```

   不指定 `--teamserver-log` 时，脚本会在 exe 同级 `logs/` 下查找最新的 `SmartLink-*.log`。若 profile 未启用 `Logging.File`，可能找不到日志，
   此时脚本以退出码 2 结束。

4. 屏幕 UDP 收端默认监听 **2601** 端口（`--screen-udp-bind` 或环境变量
   `SCREEN_UDP_BIND` 可覆盖）。确保 DUT 防火墙放行该 UDP 端口。
5. 注入网络损伤需要管理员/root 权限：
   - Linux：`sudo tc`
   - Windows：clumsy（需管理员运行，并安装 WinPcap/Npcap）

---

## 3. 注入 200ms RTT + 3% 丢包

脚本**不注入网络损伤**，只打印对应命令并等待操作员确认。`--yes` 可跳过确认。

### 3.1 Linux（netem）

先确认默认路由网卡：

```bash
ip route show default
# 输出示例：default via 192.168.1.1 dev ens33 proto dhcp
```

注入单方向 100ms ± 20ms 延迟、3% 丢包（往返约 200ms RTT）：

```bash
sudo tc qdisc add dev <if> root netem delay 100ms 20ms loss 3%
```

若该网卡已有 qdisc（报 `RTNETLINK answers: File exists`），改用：

```bash
sudo tc qdisc replace dev <if> root netem delay 100ms 20ms loss 3%
```

确认规则已生效：

```bash
tc qdisc show dev <if>
```

验收结束务必清理：

```bash
sudo tc qdisc del dev <if> root
```

### 3.2 Windows（clumsy）

1. 以管理员身份启动 clumsy。
2. 选择承载 SmartLink/agent 流量的网卡（屏幕 UDP 默认端口 2601）。
3. 勾选 **Lag**，延迟填 `200ms`；如果同时勾选双向注入，则每方向填 `100ms`，
   合计约 200ms RTT。
4. 勾选 **Drop**，丢包率填 `3%`。
5. 点击 **Start**，用 `ping` / `tcping` / 抓包确认延迟与丢包确实生效。
6. 验收结束后点击 **Stop**，关闭 clumsy。

> 网络损伤只应作用在 DUT（SmartLink 或 agent 所在主机）上，不要误伤办公网。

---

## 4. 启动验收

### 4.1 开启屏幕流

屏幕帧落在每 agent 的快照槽里（`core/src/frame_sink.rs`），单 exe 内的 Tauri
四视图直接读取 `FrameSink` 取帧，没有 HTTP 端点：

- 在 SmartLink UI 中打开该 agent 的屏幕页面，保持页面打开直到验收结束。

确认 agent id（十六进制，可带 `0x` 前缀），并让目标桌面持续有画面变化。

### 4.2 运行脚本

```powershell
python automatic-test/screen_udp_acceptance.py run `
  --agent-id <ID> `
  --duration 600 `
  --width 1920 `
  --height 1080 `
  --fps 30 `
  --teamserver-log <SmartLink 日志路径>
```

脚本会：

1. 校验参数与 profile；
2. 打印当前平台的网络损伤命令（Linux netem / Windows clumsy）；
3. 等待操作员输入 `y` 确认（已有损伤时用 `--yes` 跳过）；
4. 记录日志当前偏移，只采集**本次验收新产生**的日志，避免旧 `PeerDead` 污染结果；
5. 按 `--duration` 轮询日志，每 30 秒打印一次进度；
6. 结束后写出 `stats.json` / `stats.md` 并打印 PASS/FAIL。

结果目录默认 `automatic-test/runs/screen-<时间戳>`，可用 `--out` 指定。

### 4.3 仅解析已有日志

```powershell
python automatic-test/screen_udp_acceptance.py parse `
  --teamserver-log <日志路径> `
  --agent-id <ID> `
  --out automatic-test/runs/screen-parse-manual
```

`parse` 只读日志，不启停任何进程，适合事后复盘或把旧日志重新判定。

---

## 5. 如何读 `stats.md`

报告结构：

1. **运行信息**：生成时间、模式（run/parse）、日志路径、agent id、profile、
   验收时长、分辨率/帧率、DUT 平台、实际使用的网络损伤命令。
2. **判定阈值**：脚本内置的三条阈值。
3. **判定**：`PASS` / `FAIL`，下面列出失败原因与警告。
4. **统计摘要**：
   - 快照数量（ChannelStats / hub 各多少条）；
   - 观测时长；
   - 平均帧率及其来源（`channel_delta` = ChannelStats 差分，`hub` = hub fps 均值）；
   - 丢帧率及其来源（`channel` = 通道层真实值，`hub_proxy` = hub 代理近似值）；
   - `frames_sent` / `frames_delivered` / `frames_dropped`；
   - `fec_recoveries` / `nacks_sent` / `retransmits_sent`；
   - `idr_requests_sent` / `idr_requests_received`；
   - `datagrams_sent` / `datagrams_received` / `datagrams_rejected`；
   - PeerDead / ProtocolError / frame dropped / channel established / session released 次数。
5. **统计快照**：逐条列出日志中的统计行，便于对照时间线。
6. **事件**：PeerDead、ProtocolError、IDR 请求、通道建立/释放等事件。
7. **读表说明**：字段含义与已知限制。

关键判读：

- 摘要里的指标是**会话内累计值**，`frames_delivered` 已包含 FEC 救回的帧。
- 若「通道快照（ChannelStats）」为 0，且日志里只有 hub 级
  `screen stream stats`，FEC/NACK/重传/IDR 指标不可用，
  帧率与丢帧率来自 hub 代理，报告会给出警告。
- `drop_rate` 的 `hub_proxy` 值只用于兜底，不能替代通道层真实丢帧率；
  正式验收应确认存在 ChannelStats 快照。

---

## 6. 复跑

1. 清理上一轮网络损伤（`sudo tc qdisc del ...` 或关闭 clumsy）。
2. 若复跑同一日志文件，`run` 会从新的文件偏移开始采集，不会重复统计旧内容。
3. 换一个 `--out` 目录，保留上一轮证据：

   ```powershell
   python automatic-test/screen_udp_acceptance.py run `
     --agent-id <ID> --duration 600 `
     --teamserver-log <日志路径> `
     --out automatic-test/runs/screen-rerun-1
   ```

4. 只想重新判定旧日志时用 `parse`，不要重跑整轮 10 分钟。

---

## 7. 常见失败与排查

| 现象 | 可能原因 | 处理 |
| --- | --- | --- |
| 退出码 2，提示日志不存在 | 路径错误或 profile 未启用文件日志 | 用 `--teamserver-log` 显式指定；检查 profile 的 `Logging.File` |
| 退出码 2，提示 profile 不存在 | `--profile` 相对路径不在当前目录或仓库根目录 | 传绝对路径，或从仓库根目录运行 |
| 快照数为 0 | agent id 不匹配、日志级别过高、屏幕流未开启 | 确认 agent id；把日志调到 INFO/DEBUG；确认拉取端点在持续取帧 |
| 平均帧率 < 20 fps | 桌面静止导致编码器降帧；或链路带宽不足 | 让画面持续变化；检查码率与网络损伤是否符合预期 |
| 丢帧率 > 5% | 丢包超出 FEC 恢复能力，或队列拥塞 | 检查 netem/clumsy 是否为 3%；查看 `fec_recoveries`、`nacks_sent`、`retransmits_sent` |
| 出现 PeerDead | 心跳超时，链路中断或对端退出 | 检查 agent 是否存活、UDP 端口是否被防火墙拦截；清理损伤后重跑 |
| 出现 ProtocolError | 报文被破坏或版本不匹配 | 保留日志与抓包，按 `docs/SCREEN-STREAM-PROTOCOL.md` 排查 |
| Windows 上延迟不生效 | clumsy 选错网卡或未以管理员运行 | 重新选择网卡，确认规则状态为 Started |

---

## 8. 职责边界与已知限制

- `run` **只做编排与判定**：不注入网络损伤、不启停 SmartLink、不自动向
  SmartLink 发命令。网络损伤与屏幕流开启由操作员完成。
- `run` 只统计启动之后新增的日志；如需覆盖历史，用 `parse`。
- 解析器兼容三种日志形态：
  1. JSON tracing（字段在 `fields` 下或顶层）；
  2. pretty 文本（`时间 级别 target: 消息 key=value ...`）；
  3. Rust Debug 形式 `ChannelStats { ... }`。

  统计来源除完整 `ChannelStats` 与旧 hub `screen stream stats` 外，也识别当前 core 的
  `screen frame sink stats`（`received` / `stored` / `malformed` / `fps`），用其 `fps`
  作为帧率兜底；该行不含通道层丢帧字段，丢帧率会标记为不可用。
- 若出现 hub 级 `screen stream stats`（实现位于 `core/src/screen_udp.rs`）；
  完整 `ChannelStats` 逐字段日志落地后，
  脚本无需修改即可自动使用通道层指标。
- 仅使用 Python 标准库（argparse/json/logging/re/subprocess/time 等），
  无第三方依赖。