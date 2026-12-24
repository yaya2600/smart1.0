# Known Flaky Tests

**Purpose**: Tests that intermittently fail due to timing, port conflicts, shared resources,
or concurrency — not because of a code bug. Before spending turns diagnosing a test failure,
check here. If the test is listed, the flakiness is a known infrastructure issue, not your code.

This file covers *intermittent* failures. For *persistent* failures (always broken), see
`docs/known-failures.md`.

> **2026-11-15 注**：`teamserver/tests/` 已随 P6c 整树清退，`.cargo/nextest.toml` 已随 D121 删除。
> 下文涉及 `teamserver/tests/*` 的条目仅作历史记录；当前测试一律用
> `cargo test -p <crate> --test <name> -- --test-threads=1`（Windows 必须单线程）。

---

## How to check before diagnosing

```bash
# Quick check — does this test name appear here?
grep -i "<test_name_keyword>" docs/known-flaky-tests.md
```

If it does: re-run the test 2–3 times in isolation before concluding it is your fault.

```bash
cargo test -p <crate> --test <test_file> <test_name> -- --test-threads=1 --nocapture
```

If it passes in isolation but fails in the full suite, it is a resource-conflict flake —
not a regression you introduced.

---

## Category 1 — Port-binding races

These tests bind to a real TCP/UDP port. When run in parallel with other port-binding tests
on the same machine, `EADDRINUSE` causes them to fail.

**Protected by**: 当前测试流程一律串行执行：`cargo test -p <crate> --lib -- --test-threads=1`
（Windows 还必须单线程，否则会触发 os error 193）。已删除的 nextest serial group 配置
（`.cargo/nextest.toml`，随 D121 删除）不再是保护手段。

**What to do if you see EADDRINUSE failures**:
1. 先用 `--test-threads=1` 复跑确认不是并发运行导致的。
2. 如果测试仍在单线程下冲突，检查它是否固定端口；优先改成绑定端口 0 由内核分配
   （参考 `edge/src/listeners/tests/mod.rs` 的 `available_port()`）。
3. 不在本仓库引入外部 issue 系统（beads 已移除）；把观察到的现象与日期记进本文件即可。

**Historical port-binding test groups**（原 nextest 分组已随 teamserver 清退移除）：

| nextest group | Tests covered | Reason |
|---------------|--------------|--------|
| `net_dispatch`（已清退） | `teamserver/tests/net_dispatch*.rs`（P6c 删除） | Bind to listener ports |
| `output_dispatch` binary | `output_dispatch` binary tests | Bind to fixed ports |
| `http_listener_pipeline`（已清退） | `teamserver/tests/http_listener_pipeline.rs`（P6c 删除） | Axum listener on a fixed port |

---

## Category 2 — Shared in-process state

These tests mutate global or static state and must not run concurrently with others in the
same process.

### `rapid_reconnect_callback_cycles`

**File**: `teamserver/tests/`（已随 P6c 清退；条目仅作历史记录，rate limiter 已随 v2 删除）

**Symptom**: Fails when the per-agent reconnect rate limiter from a previous test leaks into
this test's window, causing it to be rate-limited before the expected reconnect cycle completes.

**Tracking**: 历史 beads 编号 `smartlink-dy2ld`（beads 已移除；对应 rate limiter 已随 v2 删除）

**Workaround**: Run in isolation. Do not treat a failure here as a regression unless you
changed rate-limiter code.

---

## Category 3 — Timing / sleep-dependent tests

Tests that use `sleep` or `timeout` to wait for async events. They pass on fast machines
but time out on loaded VMs (e.g. during a concurrent `cargo test` run).

**General rule**: If a test times out but passes in isolation, it is a flake. Do not widen
the timeout in the test — file an issue to replace the `sleep` with a proper poll loop using
`tokio::time::timeout` + a channel or condition variable.

---

## Category 4 — Build lock / resource exhaustion

### lld SIGBUS during linking

**Tests**: `mock_demon_agent_checkin`, `load_and_chaos`（均已随 P6c 清退；条目仅作历史记录）

**Symptom**: `rust-lld` crashes with SIGBUS during the link phase after a full workspace
build has exhausted RAM. Non-deterministic — only occurs under memory pressure.

**See also**: `docs/known-failures.md` → "lld Bus error (SIGBUS) during linking"

**What to do**: Free RAM (kill unneeded processes), then re-run. Not your code.

---

## How to add a new entry

When you confirm a test is intermittently flaky (passes in isolation, fails in the full suite
or on repeated runs):

1. Add an entry to this file under the appropriate category.
2. Include: test file path, symptom, repro command, first observed date（不引入外部 issue 系统）。
3. Commit the update as part of the session that discovered the flake.

```bash
git add docs/known-flaky-tests.md
git commit -m "docs: add <test_name> to known-flaky-tests"
```

---

## Maintenance

When a flaky test is fixed (state isolation fixed, port changed to ephemeral, etc.):
- Remove it from this file.
- Add a one-line entry to the "Resolved" section of `docs/known-failures.md` for 7 days.
