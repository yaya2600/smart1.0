// 输出游标纯函数单测：游标只前进、条目去重、尾部截断。
import assert from "node:assert/strict";
import { test } from "node:test";
import type { AgentOutputEntry } from "./agentTypes.ts";
import { mergeOutputEntries, nextCursor } from "./outputCursor.ts";

/** 构造一条最小可用的输出条目；只填本模块用到的字段。 */
function entry(id: number): AgentOutputEntry {
  return {
    id,
    task_id: null,
    command_id: 4112,
    request_id: 0,
    response_type: "OUTPUT",
    message: "",
    output: `line-${id}`,
    command_line: null,
    operator: null,
    received_at: "2026-10-24T00:00:00.000Z",
    exit_code: null,
  };
}

test("游标从 undefined 推进到本批最大值", () => {
  assert.equal(nextCursor(undefined, [entry(3), entry(7), entry(5)]), 7);
});

test("游标只前进，空批次保持原值", () => {
  assert.equal(nextCursor(9, [entry(4)]), 9);
  assert.equal(nextCursor(undefined, []), undefined);
});

test("合并时按 id 去重，不修改入参", () => {
  const previous = [entry(1), entry(2)];
  const merged = mergeOutputEntries(previous, [entry(2), entry(3)]);
  assert.deepEqual(
    merged.map((item) => item.id),
    [1, 2, 3],
  );
  assert.deepEqual(
    previous.map((item) => item.id),
    [1, 2],
  );
});

test("超过上限时只保留尾部一段", () => {
  const previous = [entry(1), entry(2), entry(3)];
  const merged = mergeOutputEntries(previous, [entry(4)], 3);
  assert.deepEqual(
    merged.map((item) => item.id),
    [2, 3, 4],
  );
});
