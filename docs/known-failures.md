# Known Test Failures

**Purpose**: Before filing any bug about a failing test, check this file. If the test is
listed here, the bug is already tracked — do not create a duplicate issue.

This file is maintained by the QA loop and human operators. When a known failure is fixed,
remove it. When a new persistent failure is confirmed, add it.

---

## How to check before filing

```bash
grep -i "<test_name_or_keyword>" docs/known-failures.md
```

If you get a match, link your work to the existing issue instead of creating a new one:

```bash
br dep add <existing-issue-id> <your-current-issue-id>
```

---

## Active Known Failures

（当前无已知未解决失败项。以下条目已于 2026-10-23 核查后移入 Resolved，关闭依据逐条附在
Resolved 区对应小节内：bead 已 closed + 对应测试/代码在当前 HEAD 上已不存在或已迁移。）

## Resolved (keep for 7 days, then remove)

### http_listener_pipeline — rejects_duplicate_init_preserves_original_key

**Closed**: 2026-10-23 — bead `red-cell-c2-uru8k` closed 2026-03-25. 当前 HEAD
(`4272d855`) 上 `grep duplicate_init` 在 `teamserver/tests/` 与 `teamserver/src/` 均无命中，
该测试函数已从代码库移除，不再构成可观测失败。

---

### payload_builder — concurrent_put_and_get_does_not_panic (flaky)

**Closed**: 2026-10-23 — bead `red-cell-c2-ef4gw` closed 2026-03-25。 当前 HEAD 上
`grep concurrent_put_and_get` 在 `teamserver/src/` 无命中，用例已不存在。

---

### auth — authenticate_login_rejects_when_global_cap_reached (slow/hanging)

**Closed**: 2026-10-23 — bead `red-cell-c2-swpxr` closed 2026-03-24。 文档原路径
`teamserver/src/auth.rs` 已不存在；该测试现位于
`teamserver/src/auth/tests/session.rs:47`，挂起问题随 auth 模块拆分迁移后未复现。
文档引用路径已过时，故条目移入 Resolved。

---

### red-cell (mock_demon_agent_checkin / load_and_chaos) — lld SIGBUS during linking

**Closed**: 2026-10-23 — bead `red-cell-c2-n11sv` closed 2026-04-07。 缓解措施已落地于
`.cargo/config.toml`（`jobs = 4` + `link-arg=--threads=2`）。 条目保留说明但不再列为
Active，因该失败依赖宿主机 RAM 余量、非代码缺陷。

---


### listener_lifecycle — agent_reconnects_after_listener_restart

**Fixed**: 2026-03-25 — root cause was degenerate key/IV rejection (fixed in e22fa417).
Test now passes consistently (41/41 passes across 10 full-suite runs with 8 threads).

**Was tracked as**: red-cell-c2-4wg1w (canonical), duplicates: red-cell-c2-rc51m, red-cell-c2-loti5, red-cell-c2-9ncol, red-cell-c2-rtk8g, red-cell-c2-1djk4, red-cell-c2-17v44

---

### smb_listener — 6 of 9 tests timing out

**Fixed**: 2026-03-23 — tests used degenerate AES keys rejected by server validation and
incorrect non-zero CTR offsets incompatible with legacy Demon CTR mode.

**Was tracked as**: red-cell-c2-3d6s5
