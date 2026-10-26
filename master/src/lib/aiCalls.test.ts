// AI 运行面板纯函数测试：状态文案、耗时格式与写工具过滤。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  callStatusLabel,
  filterCallsByWriteTools,
  formatDuration,
  isWriteCall,
} from "./aiCalls.ts";
import type { ApiCallRecord } from "./aiCallTypes.ts";

/** 造一条最小调用记录，只覆盖被测字段。 */
function call(overrides: Partial<ApiCallRecord>): ApiCallRecord {
  return {
    call_id: "call_1",
    tool: "agent_list",
    target: "",
    risk: "read",
    write: false,
    status: "ok",
    duration_ms: 3,
    truncated: false,
    operator: "tester",
    session_id: "mcp_test",
    created_unix: 1_700_000_000,
    created_at: "2023-11-14T22:13:20Z",
    ...overrides,
  };
}

test("call status labels cover ok and error", () => {
  assert.equal(callStatusLabel("ok"), "成功");
  assert.equal(callStatusLabel("error"), "失败");
  assert.equal(callStatusLabel("weird"), "weird");
  assert.equal(callStatusLabel(""), "未知");
});

test("duration keeps milliseconds under one second and switches to seconds", () => {
  assert.equal(formatDuration(0), "0 ms");
  assert.equal(formatDuration(999), "999 ms");
  assert.equal(formatDuration(1000), "1.0 s");
  assert.equal(formatDuration(1500), "1.5 s");
  assert.equal(formatDuration(12_345), "12.3 s");
});

test("duration clamps negative and non-finite values", () => {
  assert.equal(formatDuration(-5), "0 ms");
  assert.equal(formatDuration(Number.NaN), "0 ms");
  assert.equal(formatDuration(Number.POSITIVE_INFINITY), "0 ms");
});

test("write calls are detected from the write flag", () => {
  assert.equal(isWriteCall(call({ write: true })), true);
  assert.equal(isWriteCall(call({ write: false })), false);
});

test("write tool switch hides write calls without mutating input", () => {
  const calls = [call({ call_id: "call_a" }), call({ call_id: "call_b", write: true })];
  const hidden = filterCallsByWriteTools(calls, false);
  assert.deepEqual(hidden.map((item) => item.call_id), ["call_a"]);
  assert.equal(calls.length, 2, "过滤不得修改原数组");
  assert.deepEqual(filterCallsByWriteTools(calls, true), calls);
});
