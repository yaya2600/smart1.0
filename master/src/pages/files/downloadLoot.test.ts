//! downloadLoot 的单元测试：锁定「完成事件 → loot 记录」的匹配口径。
//!
//! 回归背景：v2 的 `agent_download` 不返回文件正文，旧前端据此报
//! 「已完成但没有返回文件内容」；正文实际落在 `ts_loot`，只能按
//! `metadata.task_id` 摊平后的顶层 `task_id` 找回。

import test from "node:test";
import assert from "node:assert/strict";

import { LOOT_POLL_ATTEMPTS, pickLootForTask, waitForLootForTask } from "./downloadLoot.ts";

/** 一条最简 loot 记录；`undefined` 字段表示该记录没有这个键。 */
function item(
  id: number,
  taskId: string | number | undefined,
  sizeBytes?: number | null,
): Record<string, unknown> {
  return {
    id,
    kind: "download",
    task_id: taskId,
    size_bytes: sizeBytes,
  };
}

test("按 task_id 命中并带回字节数", () => {
  const page = { total: 2, items: [item(31, "T-2", 1024), item(28, "T-1", 7)] };
  assert.deepEqual(pickLootForTask(page, "T-1"), { id: 28, taskId: "T-1", sizeBytes: 7 });
});

test("数字任务 id 归一成文本后仍能比对", () => {
  assert.deepEqual(pickLootForTask([item(5, 4242, null)], "4242"), {
    id: 5,
    taskId: "4242",
    sizeBytes: null,
  });
});

test("裸数组与分页回执两种形状都接受", () => {
  assert.equal(pickLootForTask([item(1, "T-9", 0)], "T-9")?.id, 1);
  assert.equal(pickLootForTask({ items: [item(2, "T-9", 0)] }, "T-9")?.id, 2);
});

test("没有匹配、空任务 id、坏形状都返回 null", () => {
  assert.equal(pickLootForTask([item(1, "T-1")], "T-2"), null);
  assert.equal(pickLootForTask([item(1, "T-1")], "  "), null);
  assert.equal(pickLootForTask(null, "T-1"), null);
  assert.equal(pickLootForTask({ items: "nope" }, "T-1"), null);
  assert.equal(pickLootForTask([{ id: "3", task_id: "T-1" }], "T-1"), null);
});

test("轮询到命中即停，不再多取一轮", async () => {
  const pages = [{ items: [] }, { items: [item(8, "T-8", 64)] }];
  let calls = 0;
  const found = await waitForLootForTask(async () => pages[calls++], "T-8", 5, 0);
  assert.deepEqual(found, { id: 8, taskId: "T-8", sizeBytes: 64 });
  assert.equal(calls, 2);
});

test("次数用尽返回 null，调用次数等于配置值", async () => {
  let calls = 0;
  const found = await waitForLootForTask(
    async () => {
      calls += 1;
      return { items: [] };
    },
    "T-x",
    3,
    0,
  );
  assert.equal(found, null);
  assert.equal(calls, 3);
});

test("默认轮询次数是常量本身，避免调用方误传 0", async () => {
  assert.ok(LOOT_POLL_ATTEMPTS >= 1);
  let calls = 0;
  await waitForLootForTask(
    async () => {
      calls += 1;
      return { items: [] };
    },
    "T-x",
    0,
    0,
  );
  assert.equal(calls, 1);
});
