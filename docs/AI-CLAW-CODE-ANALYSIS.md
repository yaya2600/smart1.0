# claw-code 借鉴记录（M2）

- 上游仓库：<https://github.com/ultraworkers/claw-code>
- 许可证：MIT
- 参考提交：`8aab1d4`
- 本地只读副本：`target/refs/claw-code`（不提交、不参与构建）
- 记录日期：2026-10-26

## 1. 判断前提

上游自述“非生产产品”，主体在 `rust/crates/`，约 12 个 crate、12 万行。
因此本次采取的策略是：

1. **借设计，不借结构**：SmartLink 按自己的 `ai-core` 分层重写，不引入它的 crate 依赖；
2. **借算法，必配测试**：每个移植点都补本仓库风格的单元测试；
3. **不借业务面**：git lane、team cron、stale branch、dogfood、GitHub Action 一律不抄；
4. **保留归属**：所有借鉴文件头写明来源链接、MIT 与提交号。

## 2. 已落地模块

| SmartLink 文件 | 上游对应 | 吸收的能力 | 单测 |
|---|---|---|---|
| `ai-core/src/budget.rs` | `runtime/src/usage.rs`、`runtime/src/compact.rs` | 上下文窗口预算、token 保守估算（CJK 1:1 / ASCII 4:1）、三档预算状态、按百万单价算成本 | 6 |
| `ai-core/src/compress.rs` | `runtime/src/summary_compression.rs` | 摘要折叠空白、大小写不敏感去重、按优先级（结论 > 小节 > 细节）选行、超预算省略提示 | 9 |
| `ai-core/src/context.rs` | `runtime/src/compact.rs`、`runtime/src/conversation.rs` | 四层上下文（系统提示 / 摘要 / 近期原文 / 工具句柄）、抽取式折叠、工具调用与结果不拆散、句柄渲染 | 12 |
| `ai-core/src/loop_guard.rs` | `runtime/src/conversation.rs` | 迭代上限、连续相同调用检测、粘性中断、插话（steering）队列与统一收尾判定 | 13 |
| `ai-core/src/workspace.rs` | `claw-analog/src/lib.rs`（`validate_rel_path` L1616、`assert_workspace_path` L1640） | 相对路径语法白名单、`..`/绝对路径/反斜杠拒绝、符号链接逃逸检测；`file_upload` 源路径限制（`RC_AI_WORKSPACE`，fail-closed） | 17 |
| `ai-core/src/scope.rs` | `runtime/src/approval_tokens.rs` | 审批凭证作用域精确匹配、`max_uses`、执行者绑定、委托只能收窄、固定校验顺序 | 14 |
| `ai-core/src/command_risk.rs` | `runtime/src/bash_validation.rs`（`classify_command`、`check_destructive`、`extract_first_command`） | exec 命令语义分类（只读/写/破坏性/网络/进程/包管理/系统管理/未知）、风险信号分级、删根精确判定、带值选项跳过；exec 审批单展示意图/最高风险，Critical 强制 `--confirm` 复述 agent ID | 24 |
| `ai-core/src/permission_rules.rs` | `runtime/src/permissions.rs`（`authorize_with_context`、`PermissionRule`、`find_matching_rule`） | 规则语法 `tool` / `tool(*)` / `tool(exact)` / `tool(prefix:*)`、转义、固定判定顺序（allow 不绕过 ask）；TOML 规则文件加载（未知字段报错）与 `run_write_tool` 拒绝接线 | 30 |
| `ai-core/src/glob.rs` | `claw-analog/src/lib.rs`（`glob_workspace_collect` L1697、`assert_safe_glob_pattern`） | 段级 glob（`*` `?` `[...]` `**`）+ 工作区文件收集（深度/数量上限、跳过构建目录、不跟随符号链接）；已接入 `file_upload` 的 `source_glob` 参数（唯一命中才放行） | 21 |
| `ai-core/src/line_range.rs` | `runtime/src/line_range_selector.rs`（`parse_selector`、`parse_single_range`、`merge_ranges`） | 行选择器（单行 / `a-b` / `a+n` / 多段合并 / `raw` / 冲突块）、按上限截断并标记；已接入 `result_read` 的 `lines` 参数 | 27 |
| `ai-core/src/recovery.rs` | `runtime/src/recovery_recipes.rs`（`recipe_for`、`attempt_recovery`、`RecoveryLedgerEntry`） | 8 类失败场景 → 恢复配方、只自动试一次、步骤失败即停、状态与结构化记录 | 18 |

合计新增 201 个单元测试（第一轮 68 + 第二轮 71 + 第三轮 45 + 接线补测 17）。

### 2.1 与上游的刻意差异

这些差异不是“抄错”，是适配本仓库的取舍，逐条记录以便复核：

| 位置 | 上游行为 | 本项目行为 | 原因 |
|---|---|---|---|
| `compress.rs` | 省略提示放不下就直接丢 | 先牺牲低优先级行给提示腾位置，核心行（结论/待办）绝不让位 | 让模型知道“信息被截断过”，同时不让待办被吃掉 |
| `context.rs` | `preserve_recent_messages = 0` 时靠 `saturating_sub` 兜底 | 强制至少保留 1 条最新消息 | 上下文被清空后模型无法继续，属于可用性缺陷 |
| `context.rs` | 工具调用/结果配对由消息结构保证 | 边界落在工具结果上时向左回退到调用消息 | 本仓库消息是扁平结构，需要显式保护 |
| `workspace.rs` | 逐组件校验 | 额外拒绝反斜杠（先于组件解析） | Windows/POSIX 对 `a\..\b` 解释不一致，是实际绕过点 |
| `scope.rs` | 自定义错误码 | 复用 `ErrorCode::ApprovalDenied` / `ApprovalExpired` | 保持 CLI/MCP 对外错误码稳定，不新增分支 |
| `budget.rs` | 内置模型价格表 `pricing_for_model` | 价格由调用方传入 | 价格会变，写死会变成误导数据 |
| `command_risk.rs` | `first_command("sudo -u root systemctl …")` 返回 `root`；`git -C /repo log` 把 `/repo` 当子命令 | 统一跳过 `sudo` / `git` 的带值选项，取真正的可执行名与子命令 | 上游按“第一个非选项词”取名，遇到带值选项就会错位 |
| `command_risk.rs` | `rm -rf /var/tmp/x` 也可能按删根处理 | `deletes_root()` 只在规范化后目标恰为 `/` 时升级为删根 | 误判会无谓拉满审批档位，降低审批信噪比 |
| `glob.rs` | 依赖 `globset` + `ignore`（含 `.gitignore` 语义） | 自己实现四种语法的段级匹配，只跳过固定构建目录，不解析 `.gitignore` | 少两个重型依赖；半套 gitignore 语义比不实现更危险 |
| `line_range.rs` | 只负责解析，取文本由调用方写 | 同一模块提供 `apply()`，一次返回选中文本、命中行数与截断标记 | 调用方少写一遍切片逻辑，截断标记也不会漏传 |
| `line_range.rs` | `:conflicts` 依赖 git | 只按 `<<<<<<<` / `>>>>>>>` 标记截取，不调用 git | 远程 agent 上的任意文本文件都能用，不必是 git 仓库 |
| `recovery.rs` | 场景是 git lane / trust prompt / worker 启动 | 换成本项目 8 类失败（teamserver / 鉴权 / agent / 超时 / 审批 / 上下文 / MCP / 模型） | git 分支场景在本项目不存在，抄过来只是死代码 |
| `recovery.rs` | 库内用 `fail_at_step` 模拟执行 | 调用方传执行闭包，库不执行任何命令或请求 | 便于 CLI / MCP 各自接线，也让单测不依赖网络 |

## 3. 尚未落地（按价值排序）

> 2026-10-28 注：`ai-core` crate 已在 `9817a4c` 删除，下列第 5–7 条引用的 `recovery.rs`、`run_turn`、`prompt_or_deny` 在当前仓库已不存在。recovery 接线由 `red-cell-c2-5bkze` 跟踪，循环护栏由 `red-cell-c2-wtn5s.14` 跟踪。

1. **`runtime/src/permissions.rs` 的接线（已完成拒绝语义）**
   `run_write_tool` 现在会在创建审批单之前先查规则表：命中 `denied_tools` 或 `deny` 规则立即返回 `POLICY_DENIED`，不建审批、不消耗 consent token。
   规则文件由 `RC_AI_PERMISSION_RULES` 指定，未设置时读 `<config_dir>/red-cell-cli/ai-rules.toml`；文件不存在 = 不启用规则，读取或解析失败 = 告警后停用规则（写工具仍需人工审批）。
   **只接入了拒绝语义**：`allow` 不会绕过人工审批，`ask` 与默认审批流程等价。放开 `allow` 属于降低安全下限，需要单独立项 + 全量审批回归（issue `red-cell-c2-rmpuo`）。
   规则文件格式（未知字段直接报错，避免拼写错误静默失效）：

   ```toml
   # ~/.config/red-cell-cli/ai-rules.toml
   denied_tools = ["agent_kill"]
   deny = ["agent_exec(rm -rf:*)"]
   ask = []
   allow = []
   ```
2. **`command_risk` 的接线（已完成）**
   `agent_exec` 现在先做语义评估，审批摘要写成 `意图=…；最高风险=…；信号=…`，只含分类与信号名、不含命令正文（命令里可能带口令）。
   `Critical` 会强制把 `agent_id` 写入 `WritePlan.target`，操作员批准时必须 `--confirm <agent_id>` 原样复述；旧关键词表保留并与语义判定取并集，避免 Windows 专有工具（`wevtutil`、`bcdedit`）漏判。
   语义评估只决定“审批信息 + 档位”，仍然不能跳过人工审批。
3. **`glob` 的接线（已完成）**
   `file_upload` 新增可选参数 `source_glob`，与 `source_path` 二选一：同给或都不给直接 `INVALID_ARGS`。
   glob 必须在工作区内、恰好命中 1 个文件才放行；零命中、多命中、命中数达到 500 被截断都拒绝，并在错误消息里列出最多 5 个候选，由调用方收窄模式而不是让工具猜目标。
   展开结果还会再走一遍 `workspace::assert_within_workspace`（纵深防御）。`GlobError` 映射：模式类错误 → `INVALID_ARGS`，根目录不可用 → `POLICY_DENIED`，全部发生在创建审批单之前。
   同时 `workspace.rs` 继续负责 `source_path` 的限制：根目录由 `RC_AI_WORKSPACE` 指定，未设置时取当前目录，设置但无效（空串 / 不存在 / 不是目录）时 fail-closed；越界与父目录穿越均在创建审批单前拒绝。
4. **`line_range` 的接线（已完成）**
   `result_read` 新增可选参数 `lines`（绝对行号选择器：`10-20`、`100+20`、`1,5-8`、`raw`、`conflicts`），与 `offset` / `limit` / `mode` 二选一；同时给直接 `INVALID_ARGS`，不做优先级猜测。
   响应带回 `total_lines` / `matched_lines` / `returned_lines` / `truncated` / `next_line`，模型不会把“只返回一页”误当成文件只有这么长；单区间被行数上限截断时 `next_line` 指向下一页起始行，多区间被截断则置空并让调用方收窄选择器。
   16 KiB 单页字节上限仍然兜底：窗口内能容纳整行就截到最后一个换行，并把 `ranges` 重算为实际返回区间；首行本身就超页时按字符边界切分，在 `note` 里提示改用 `offset` / `limit`。
   每次读取仍校验全文 SHA-256，审计只记元数据与字节数，不复制正文。
5. **`recovery` 的接线**：配方与账本已具备，尚未接进 CLI / MCP 的失败分支；接线的第一步是给每个失败点标注 `FailureScenario`。
6. **`run_turn` 的断流分类**：区分“用户中断”和“真实失败”，避免把人为停止记成错误。
   当前 `loop_guard.rs` 已提供 `LoopViolation::Interrupted`，还差调用侧接线。
7. **`prompt_or_deny` 的 fail-closed 兜底**：无审批交互方时直接拒绝，而不是默认放行。
   `ai-core` 现有实现已是 fail-closed，此条主要影响未来的 master 内嵌执行路径。

## 4. 明确不抄

| 上游能力 | 不抄原因 |
|---|---|
| git lane（分支/worktree 自动管理） | 与本项目 zone + 手工提交流程冲突，且 `br` 已覆盖 |
| team cron / 定时任务 | 属于产品功能，不是 AI 操作员基础能力 |
| stale branch 清理 | 有破坏性，且与本仓库“绝不自动删分支”的约定相反 |
| dogfood 自测流水线 | 本项目用 `automatic-test/` + 真实 VPS 联测 |
| GitHub Action | 仓库 CI 策略明确禁止 |
| 扁平大文件（单文件数千行） | 违反本仓库拆分规范与 `Large Task Policy` |

## 5. 验收方式

```bash
cargo fmt --check
cargo test -p ai-core --lib -- --test-threads=1
cargo test -p red-cell-mcp -- --test-threads=1
cargo clippy -p red-cell-mcp --all-targets --no-deps -- -D warnings
cargo clippy -p ai-core --all-targets --no-deps
```

基线（改动前）：`ai-core` 133 passed。
第一轮后：133 + 68 = 201 passed。
第二轮后：201 + 71 = 272 passed。
第三轮后：272 + 45 = 317 passed；`clippy` 在新增文件上零告警（其余文件的既有告警不在本次范围）。
接线后：317 + 3 = 320 passed；`red-cell-mcp` 39 + 3 = 42 passed（含越界 / 父目录穿越 / 工作区不可用 3 条负向用例）。
规则接线后：320 + 4 = 324 passed；`red-cell-mcp` 42 + 2 = 44 passed（拒绝规则在审批前生效、`allow` 不绕过审批 2 条用例）。
命令风险接线后：324 + 2 = 326 passed；`red-cell-mcp` 44 + 2 = 46 passed（critical 升 danger 并精确确认、只读保持 confirm 2 条用例）。
glob 接线后：326 + 4 = 330 passed；`red-cell-mcp` 46 + 5 = 51 passed（多命中 / 零命中 / 非法模式 / 唯一命中建审批 / 两种源参数冲突 5 条用例）。
line_range 接线后：330 + 8 = 338 passed；`red-cell-mcp` 51 + 3 = 54 passed（按行选区、重叠区间合并、非法选择器、行数截断 next_line、首行超页、字节截断后 ranges、篡改拒绝、审计无正文 8 条；MCP 端按行读取、参数冲突、非法选择器 3 条）。
`red-cell-mcp` 的 clippy 为零告警；`ai-core` 全包仍有历史告警（`approval.rs` / `policy.rs` / `result.rs` / `tool.rs` 的预存位置），本次新增文件与新增代码零告警。

## 6. 许可证与归属

上游为 MIT 许可。所有借鉴文件均在文件头注明：

```text
来源：<https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 8aab1d4。
```

若后续整体分发，需在 `NOTICE` / 第三方许可清单中一并列出该 MIT 声明。