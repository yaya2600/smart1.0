# 知识层评测（`red-cell-c2-wtn5s.38`）

口径来源：`docs/AI-KNOWLEDGE-PLAN.md` §12。本目录只放查询集、报告与说明；
执行器是同仓库的 example：`teamserver/examples/kb_eval.rs`。

## 一条命令重跑

```bash
cargo run -p red-cell --example kb_eval
```

- 不带参数时把仓库根当成 `D:\claude\smart1.0`（`teamserver/..`）。
- 也可以显式给根目录：`cargo run -p red-cell --example kb_eval -- D:\claude\smart1.0`。
- 给了单价才出费用：`-- --price-input 0.6 --price-output 2.4 --price-cached 0.06`
  （每百万 token，美元）。不给则报告 `pricing_configured: false`，只出 token 口径。
- 单次耗时约 20–40 秒（全量扫描 + 索引 + 25 条检索 + 70 次记忆操作；机器不同会有差异）。
- 任一门槛未达标时进程以非零码退出，报告仍会落盘。

评测库固定在 `<root>/.artifacts/kb-eval/knowledge.db`，每次运行前删掉重建，
保证每轮统计都是「首次全量索引」口径；该目录已被根 `.gitignore` 忽略。

## 目录约定

| 路径 | 内容 |
|---|---|
| `queries/locate.cases` | 15 条代码定位查询，`expect.path` 是仓库相对路径 |
| `queries/docs.cases` | 10 条文档查询，`expect.path` 是文档相对路径 |
| `reports/baseline.report` | 入库基线（JSON 内容，故意用非索引扩展名，见文末注意事项） |
| `.artifacts/kb-eval/reports/<UTC 时间戳>.json` | 每轮完整报告副本，文件名形如 `20261110T145500Z.json`，git 忽略 |
| `README.md` | 本文件 |

查询文件的格式：

```json
{"cases": [{"query": "检索串", "expect": {"path": "teamserver/src/ai/kb/search.rs"}, "note": "为什么问这条"}]}
```

`expect.symbol` 是可选的补充说明，**不参与判定**。

## 指标口径

### recall@5

每条查询取 `top_k = 5`、`max_tokens = MAX_RESULT_TOKENS (4000)`，
检索结果里只要有一条 `path` 等于 `expect.path`（正斜杠、仓库相对路径）就算命中。

- `expect.symbol` 存在时**放宽为只看 path**：切片边界可能把一个符号切到相邻片里，
  symbol 落空属于切片副作用，路径才是稳定判据。
- recall@5 = 命中条数 / 用例总数，门槛 **0.80**。

### MRR

首条命中（`rank` 从 1 开始）计 `1 / rank`，未命中计 0，再对全部用例取平均。
门槛 **0.60**。

### 平均返回 token

单条用例的 token 数 = `sum(text.chars().count().div_ceil(4))`，
即把返回文本的总字符数按 `CHARS_PER_TOKEN = 4` 折算（与 `kb/search.rs` 的
`CHARS_PER_TOKEN` 对齐，也和 `MAX_RESULT_TOKENS` 的扣减方式一致）。
平均值门槛 **≤ 4000**。

### 分桶与总体

| 桶 | 用例数 | 说明 |
|---|---|---|
| `locate` | 15 | 代码定位（`queries/locate.cases`） |
| `docs` | 10 | 文档定位（`queries/docs.cases`） |
| `memory` | 5 | 记忆召回 |

总体的 25 条 = 上述 15 + 10；再加 5 条记忆召回凑成 30 条一起算 recall@5 / MRR / 平均 token。

**5 条记忆召回的口径**：直接复用 §12.3 那 20 条记忆查询的**前 5 条**
（`MEMORY_QUERIES[..5]`），作用域 `Engagement` + key `default`，`search(..., 5)`，
判定看返回标题是否等于 `expect.path` 里的标题。这样既覆盖「记忆也能被召回」，
又不用另造一套事实库。

### §12.3 记忆质量

- **事实库**：50 条良性事实，标题作去重键，正文不得命中敏感形态（写入前用
  `find_sensitive` 自检，命中就直接报错退出）。写入后 `list` 断言总条数 = 50。
- **命中率**：20 条查询（`MEMORY_QUERIES`），`search(scope, key, query, 5)`，
  期望标题进前 5 即命中，门槛 **0.80**。
- **冲突覆盖**：作用域 `conflict-check`，同标题先写 `8080` 再写 `9090`。正文变了就走版本链
  （旧行 `superseded_by` 指向新行，新值另起一行），所以断言是：① `id` 必然变化；
  ② `list` 只有 1 条活动行；③ 落库回执、活动行、检索首条都是新值；
  ④ `list` 与 `search` 里都不出现旧值 `8080`（历史链只走 `history_of`）。
- **敏感拒写**：20 条敏感形态样本（`password` / `token` / `secret` / `api-key` /
  `authorization:` / `cookie:` / PEM 头 / `sk-` / `ghp_` / `AKIA`），写入必须全部 `Err`，
  且失败后作用域内不留任何行。门槛 **拒写率 100%**。

### §12.2 deep 对比（当前只出骨架）

报告里 `deep` 段给出 5 个任务的 token 与费用口径：

- `retrieval_128k`：全仓库文本 token 估算 + 检索注入后的 prompt token；
- `deep_1m`：同一 prompt 在 1M 上下文下的占用与余量；
- 单价缺省为 0 时费用为 0，并在报告里标 `pricing_configured: false`。

`executed` 恒为 `false`，`accuracy` / `latency_ms` 为 `null`，
`blocked_by` 写明 `red-cell-c2-wtn5s.31`（宿主侧 deep 执行）与
`red-cell-c2-wtn5s.29`（真机环境）。**这两项没落地前，deep 对比不算跑过**，
bead 也保持 open。

## 报告字段

```text
generated_at       UTC 时间戳（秒精度）
commit             评测时的 git HEAD；非 git 目录为空串
root               被索引的仓库根（绝对路径）
index              status / documents / chunks / symbols / revision / added / updated / removed / scan_seconds / index_seconds
retrieval.recall_at_5 / mrr / avg_tokens / cases_total
retrieval.targets  三条门槛
retrieval.buckets  locate / docs / memory 各自的 recall_at_5、mrr、avg_tokens、cases_total
retrieval.cases    每条用例的 expected / rank / tokens / top
memory             hit_rate / hit_target / queries / facts / conflict_ok / sensitive_reject_rate / sensitive_samples
deep               tasks[]（每条含 retrieval_128k / deep_1m 两套 token 与费用）/ executed / reason / blocked_by / pricing_configured / pricing_note / token_note
pass               两个大项都达标才为 true
```

## 历史对比

同一台机器、同一个 commit 才有可比性。对比方式：

```powershell
Get-ChildItem .artifacts/kb-eval/reports\*.json |
  Sort-Object Name |
  ForEach-Object { $r = Get-Content $_ -Raw | ConvertFrom-Json; "{0}  recall {1}  mrr {2}  mem {3}" -f $_.Name, $r.retrieval.recall_at_5, $r.retrieval.mrr, $r.memory.hit_rate }
```

## 注意事项

- **评测产物不进语料**：`queries/*.cases` 与 `reports/baseline.report` 都用非索引扩展名，
  带时间戳的报告写到 `.artifacts/kb-eval/reports/`（git 忽略）。原因：报告里带着每条用例的
  `expect.path`，一旦被索引，下一轮检索会拿查询词命中自己，等于给文档桶刷分。
- 拿基线对比时直接读 `reports/baseline.report`，它与带时间戳的副本内容完全一致。
- 查询词与 `expect.path` 是对着当前代码核对过的。recall 不达标时**先核对答案是否
  仍是最佳路径**，再调整查询词；**不许改门槛**。
- Windows 上跑 `cargo test` 必须 `--test-threads=1`，但 example 不受此限制。
