# AGENTS.md 规矩 vs 代码实况 · 全面对账

日期：2026-11-19
范围：`D:\claude\smart1.0`，`HEAD = 415b46c` 之后的工作区
性质：只读审计 + 文档纠错，不改业务代码、不跑 Rust 构建

## 一句话结论

`AGENTS.md` 里能机械核对的 23 条硬规矩，**11 条是真的，12 条是假的或严重过时**。
不是"差几个字"，是"照着文档做会做错"：端口少了说一个、目录表里有七个目录根本不存在、
组件库规矩里的库从来没装过、FEC 参数和实现完全是两套数。

## 怎么查的

每条规矩都换成一条可执行检查（grep / 文件枚举 / 计数），只看代码和配置，
不看文档里的自述。命令附在文末，任何人都能重跑。

## 总账

| 状态 | 条数 | 含义 |
|---|---|---|
| ✅ 真 | 11 | 文档与代码一致 |
| ❌ 假 / 过时 | 12 | 照文档做会做错，或文档承诺了不存在的状态 |
| ⚠️ 流程类 | 其余 | "先确认再写测试""提交前跑 fmt"这类，机器验不了，不算进 23 条 |

---

## 一、验真的 11 条（先划清，别再重复怀疑）

| # | 规矩 | 证据 |
|---|---|---|
| T1 | 不用 GitHub Actions | `.github/workflows` 不存在 |
| T2 | v2 删除项已清 | 根目录无 `api/ websocket/ auth/ rbac/ service/ webhook/ plugins/ mcp/ metrics/ rate_limiter/ session_ws/ client/ client-cli/ prompts/ .beads` |
| T3 | edition 2024 / resolver 3 / phantom 不进 default-members | `Cargo.toml:1-24` |
| T4 | workspace 层 `unsafe_code = "forbid"` | `Cargo.toml` 的 `[workspace.lints.rust]` |
| T5 | 不用编译期 `sqlx::query!()` | 全仓 0 命中 |
| T6 | 前端禁 fetch / XHR / WebSocket | `master/src/**` 0 命中 |
| T7 | 日志 50 MB 滚动、保留 `01..20` | `core/src/logging/file_writer.rs:23` `MAX_FILE_BYTES = 50 * 1024 * 1024`；`core/src/logging/config.rs:42-43` 注释一致 |
| T8 | Demon magic `0xDEADBEEF` | `core/src/agent_events.rs:172` 等多处 |
| T9 | 屏幕 keepalive 10 s | `common/src/screen/keepalive.rs:25` `SCREEN_KEEPALIVE_INTERVAL_US = 10_000_000` |
| T10 | Toast 三色、无第 4 色 | `master/src/index.css:629-632`：success/info 绿 `#6fd8a8`、warn 黄 `#f0c36a`、error 红 `#ff8f8f` |
| T11 | 分层：L5 不直连 DB、L3 不依赖 Tauri、L4 不碰 socket | `master/src-tauri/src` 0 处 `sqlx::`；`core/src` 0 处 `tauri::`；`core/src/ai` 唯一 socket 命中在 `provider/tests.rs:22`，是测试用 mock server |

---

## 二、假的 / 过时的 12 条（按严重度排）

### F1（最严重）对外端口不止一个：文档说只有 agent 回连口，实际还有 UDP 2601

- 文档：`AGENTS.md:14`「对外端口：只有 agent 回连口（HTTP / HTTPS）」
- 实际：`core/src/screen_udp.rs:42` `pub const DEFAULT_SCREEN_UDP_PORT: u16 = 2601;`，`:267` 附近 `UdpSocket::bind(addr).await?`
- 后果：部署时只放行 HTTP 口，屏幕流直接不通；防火墙/端口审计会漏一个入口。

### F2 `teamserver/` 根本没删，还带着 40 个重复迁移

- 文档：`AGENTS.md:33`「无 teamserver 独立进程」、`AGENTS.md:45` 删除项清单
- 实际：`teamserver/` 下 **171 个文件**仍在，含 `Cargo.toml`、`build.rs`、`examples/`、`migrations/`
- 它不在 workspace（`Cargo.toml` grep `teamserver` 0 命中），所以不会被编译，但会一直占仓库体积
- `teamserver/migrations/*` 与 `core/migrations/*`：40 个文件名相同，SHA-256 **逐个比对 40/40 完全一致**
- 后果：新人以为有两套后端；改迁移时容易改错副本。

### F3 目录职责表大面积失效：7 个目录不存在，edge 结构写错

- 文档：`AGENTS.md:96-100`
- 说 `core/src/{database,logging,config,events,crypto}` 是 L2 —— 其中 `config` / `crypto` **不在 core**（在 `common/src/config`、`common/src/crypto`），`events` 是单文件 `core/src/events.rs`
- 说 L3 有 `listeners` / `screen` / `kb` / `jobs` / `audit` 五个目录 —— **五个全部不存在**
- 实际 `core/src` 顶层：`agent_liveness, agent_tasks, agents, ai, database, demon, dispatch, logging, payload_builder, sockets` + 12 个 `.rs` 文件
- 说 `edge/src/{http,demon,udp_screen}.rs` —— 实际 `edge/src` 只有 `lib.rs`（11 行）、`api_error.rs`，传输在 `edge/src/listeners/{http,manager,opsec.rs,tests}`
- 屏幕 UDP 实际在 **`core/src/screen_udp.rs`（872 非空行）**，不在 edge
- 后果：按表找代码找不到，改错层（比如去 edge 找屏幕逻辑）。

### F4 Repo structure 漏了 `app/` 和两个 Rust agent

- 文档：`AGENTS.md:34` 只列 `core/ edge/ master/src-tauri common/ ai-core/`
- 实际 `Cargo.toml` members：`master/src-tauri, app, common, ai-core, core, edge, agent/specter, agent/phantom`
- `app/`（`smartlink-app`）是 v2 单进程装配层，`app/src/core/boot/*` 负责读 profile、开库、起 listener、挂屏幕 UDP —— 这是 P3 的核心，文档里一个字没有
- 后果：接手的人不知道进程从哪启动。

### F5 FEC 参数写的是另一套数

- 文档：`AGENTS.md:43`「FEC(K=8, M=1..4)」
- 实际 `common/src/screen/fec.rs`：
  - P 帧 `RS(11,2)`（:79）
  - P 帧激进 `RS(11,3)`（:84）
  - I 帧 `RS(104,21)`（:89）
  - I 帧激进 `RS(104,31)`（:94）
- 后果：按 K=8 去算带宽、算冗余、写测试，全部对不上。

### F6 "四视图"是 v1 的说法，现在是 8 个页面

- 文档：`AGENTS.md:41`、`:79`
- 实际 `master/src/pages/`：`ai, events, files, listeners, logs, loot, screen, scripts` = 8 个
- 后果：UI 验收清单会漏 4 个页面。

### F7 shadcn/ui 从来没装过（规矩是空头支票）

- 文档：`AGENTS.md:77`「统一组件库 shadcn/ui：禁止裸 HTML 控件」
- 实际：
  - `master/package.json`：零 `@radix-ui/*`、零 `lucide-react`，无 `components.json`
  - `git log -S "@radix-ui" --all` 全历史 0 命中 —— 不是删了，是从没装过
  - Tailwind 4.1 装了（`vite.config.ts` 有 `@tailwindcss/vite`，`index.css:1` 是 `@import "tailwindcss"`），但全仓 **1390 个 className，Tailwind 工具类 0 个**
  - `master/src/**/*.tsx` 里有 **145 处**裸 `<button|<input|<select|<textarea>`
  - 实际实现：`index.css` 设计 token + 自写 `od-*` 原语 + 自写 `toast.tsx`
- 来源：`docs/PLAN-RUST-REWRITE.md:111` 是「待拍板」建议表里的一行，被抄成了 v2 硬规矩
- 后果：所有 UI 评审都在这条假规矩上打架。

### F8 注释 ≥30% 全仓未达标

- 文档：`AGENTS.md:64`
- 实测（6 个主 crate 的 462 个 `.rs`）：**平均 15.5%**，**402 个文件低于 30%**
- 最大的几个：`core/src/ai/run.rs` 3469 非空行 / 18.0%；`core/src/ai/memory.rs` 1960 / 16.0%；`core/src/ai/kb/index.rs` 1144 / 13.5%
- 注：这是"注释行 / 非空行"的粗口径，块注释里的空行也算非空行，所以真实值只会更低，不会更高。

### F9 "注释一律中文"没做到，edge 接近八成是英文

- 文档：`AGENTS.md:64`
- 实测注释行里不含任何中文的比例：
  - `core/src` 9608 行注释，4993 行无中文 = **52.0%**
  - `common/src` 4348 行，2141 行无中文 = **49.2%**
  - `edge/src` 903 行，718 行无中文 = **79.5%**
  - `app/src` 14.1%、`master/src-tauri/src` 15.0%、`ai-core/src` 8.5%
- 例子：`edge/src/listeners/opsec.rs:1-6` 整段英文；`edge/src/listeners/http/body.rs:1` 英文。

### F10 pub 字段中文注释：348/1001 缺失（34.8%）

- 文档：`AGENTS.md:67`
- 抽样规则：`    pub 字段: 类型` 行，上一行没有 `///` 或 `//`
- 缺的例子：`core/src/agents/packet_ring.rs:32-34`（`pub direction` / `pub seq` / `pub bytes`）、`core/src/ai/knowledge.rs:152-161`（`pub kind/title/content/tags`）

### F11 死依赖 4 个（拖构建时间 + 扩大供应链面）

| crate | 依赖 | 源码引用数 |
|---|---|---|
| `core` | `reqwest` | 0 |
| `edge` | `reqwest` | 0 |
| `edge` | `sqlx` | 0 |
| `edge` (dev) | `tokio-tungstenite` | 0（含 `edge/tests` 不存在） |

- `edge` 依赖 `smartlink-core`，用不到 sqlx；reqwest 同理
- 后果：每次改依赖都要编译这些树，冷构建更慢；`cargo deny` / 供应链清单里多四个不该有的条目
- **注意**：删依赖必须本机 `cargo check` 验证，本轮机器不构建 Rust，所以我没动 `Cargo.toml`。

### F12 打包产物名会变成 `SmartLink Master.exe`

- 文档：`AGENTS.md:35`「只产出一个 `SmartLink.exe`」
- `master/src-tauri/Cargo.toml` 有 `[[bin]] name = "SmartLink"` ✓
- 但 `master/src-tauri/tauri.conf.json:3` `"productName": "SmartLink Master"`，Tauri 打包默认按 productName 命名
- 修复：已加 `"mainBinaryName": "SmartLink"`（Tauri 2 schema 支持，见 `master/node_modules/@tauri-apps/cli/config.schema.json:26`）

---

## 三、根因（不是"不小心"，是流程缺一环）

1. **v1 的"建议"被抄成 v2 的"硬规矩"**：`docs/PLAN-RUST-REWRITE.md` §7 是"待拍板"，里面写的是"建议 shadcn/ui"；搬到 `AGENTS.md` 时变成了"统一组件库 shadcn/ui"。
2. **代码迁移只搬实现，不回头改文档**：`app/` 加进来了、屏幕 UDP 从 edge 挪到 core 了、页面从 4 个长到 8 个了，`AGENTS.md` 一次都没跟。
3. **没有"文档对账"这个动作**：规矩写了就没人验，假规矩会一直假下去，直到有人照着做踩坑。

## 四、修复清单

### 已在本轮做掉（只改文档 + 一个构建配置）

- [x] `AGENTS.md:14` 对外端口改成两条，写明 UDP 2601
- [x] `AGENTS.md:34` Repo structure 补 `app/`、`agent/specter`、`agent/phantom`
- [x] `AGENTS.md:35` Binaries 补 `mainBinaryName`
- [x] `AGENTS.md:41` / `:79` "四视图"改成实际 8 个页面
- [x] `AGENTS.md:43` FEC 参数改成 RS(11,2)/(11,3)/(104,21)/(104,31)
- [x] `AGENTS.md:45` 删除项补"teamserver 未删"的事实
- [x] `AGENTS.md:64` 注释规矩补实测值，标明"未达标是待办，不是既成事实"
- [x] `AGENTS.md:77` 组件库规矩改成"现状 + 待拍板"，不再假装 shadcn 已落地
- [x] `AGENTS.md:96-100` 目录表按真实结构重写
- [x] `master/src-tauri/tauri.conf.json` 加 `"mainBinaryName": "SmartLink"`

### 需要你拍板（我不替你定）

| # | 决策 | 选项 A | 选项 B | 代价 |
|---|---|---|---|---|
| D1 | 组件库 | 真引入 shadcn/ui，重写全部页面控件 | 文档改成 token + `od-*` 原语，删 Tailwind 三个依赖 | A：UI 全量返工；B：接受现状，文档诚实 |
| D2 | `teamserver/` | 整个 `git rm -r` | 保留但移出主树 / 加说明 | 删：历史参考没了；留：仓库多 171 文件 |
| D3 | 注释标准 | 保留 ≥30% + 中文，排期补 | 改成"讲清 why 即可，不设百分比" | 补：几千行工作量；改：标准降级 |
| D4 | 死依赖 | 现在就删，本机 `cargo check` 验证 | 排进下次构建窗口 | 删：需一次完整构建验证 |

## 五、复现命令

```powershell
# F1 端口
Select-String -Path core\src\screen_udp.rs -Pattern 'DEFAULT_SCREEN_UDP_PORT'

# F2 teamserver
(Get-ChildItem teamserver -Recurse -File | Measure-Object).Count

# F3 目录表
Get-ChildItem core\src | Select-Object Name
Get-ChildItem edge\src -Recurse -Directory | Select-Object FullName

# F5 FEC
Select-String -Path common\src\screen\fec.rs -Pattern 'data_shards:|parity_shards:'

# F7 shadcn
Select-String -Path master\package.json -Pattern 'radix|lucide|tailwind'
(Select-String -Path master\src\**\*.tsx -Pattern '<button|<input|<select|<textarea' | Measure-Object).Count

# F9 中文注释比例
Get-ChildItem -Recurse -Filter *.rs -Path core\src | ForEach-Object {
  $lines = Get-Content $_.FullName | Where-Object { $_ -match '^\s*(//|/\*|\*)' }
  foreach ($l in $lines) { if ($l -notmatch '[\u4e00-\u9fff]') { $l } }
} | Measure-Object
```

## 决策落定（2026-11-19，第 38 棒）

用户拍板，四项全部执行，不再列为待定：

| 编号 | 结论 | 落地证据 |
| --- | --- | --- |
| D1 组件库 | 真引入 shadcn/ui | `master/components.json`；`master/src/components/ui/` 保留 9 个原语（button/checkbox/dialog/input/radio-group/select/table/textarea/toast）；删除 10 个 0 引用原语；全部表格/弹窗/表单改走原语 |
| D2 `teamserver/` | 整目录删除 | `git rm -r teamserver`，171 个文件；前端文案里的 teamserver 统一改成「本机 Core」，`lib/eventFeed.ts` 的 `"teamserver"` family 与 `TeamserverLog` 事件码是代码契约，保留不改 |
| D3 注释标准 | 改成「讲清即可」 | `AGENTS.md` 代码规范第 1 条已改，删除 ≥30% 比例要求 |
| D4 死依赖 | 已删 | `master/package.json` 删 9 个 `@radix-ui/*`（`pnpm install` 输出 `Packages: -10`）；`edge/Cargo.toml` 删 10 个运行期 + 3 个 dev 零引用依赖 |

原表（D1–D4）保留在上面，作为决策前的历史记录。

