//! 作业中心纯函数单测：回执容错、分页夹取与查询参数折叠。
//! 运行：node --experimental-strip-types --test src/lib/jobsApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  DEFAULT_JOB_PAGE_SIZE,
  MAX_JOB_PAGE_SIZE,
  jobListArgs,
  parseJobPage,
} from "./jobsApi.ts";

/** 构造一条字段齐全的排队任务回执，测试里按需覆盖。 */
function sampleSummary(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    agent_id: "0000002A",
    command_id: 15,
    request_id: "2A",
    task_id: "0000002A",
    command_line: "ls .",
    created_at: "2026-11-15T00:00:00Z",
    operator: "local",
    payload_size: 4,
    ...overrides,
  };
}

/** 正常回执逐字段转成 camelCase，数字与空 operator 都按契约处理。 */
test("parseJobPage 转换字段并保留分页信息", () => {
  const page = parseJobPage({
    total: 3,
    limit: 2,
    offset: 1,
    items: [sampleSummary(), sampleSummary({ operator: null })],
  });
  assert.equal(page.total, 3);
  assert.equal(page.limit, 2);
  assert.equal(page.offset, 1);
  assert.equal(page.items.length, 2);
  assert.deepEqual(page.items[0], {
    agentId: "0000002A",
    commandId: 15,
    requestId: "2A",
    taskId: "0000002A",
    commandLine: "ls .",
    createdAt: "2026-11-15T00:00:00Z",
    operator: "local",
    payloadSize: 4,
  });
  assert.equal(page.items[1].operator, null);
});

/** 缺 agent 或 request 的行无法定位任务，必须丢弃；其余字段缺省给安全值。 */
test("parseJobPage 丢弃身份缺失的行并容错其余字段", () => {
  const page = parseJobPage({
    total: 5,
    items: [
      sampleSummary({ agent_id: "" }),
      sampleSummary({ request_id: null }),
      sampleSummary({ command_id: "1024", payload_size: -8, task_id: "  ", created_at: 7 }),
    ],
  });
  assert.equal(page.items.length, 1);
  assert.equal(page.items[0].commandId, 1024);
  assert.equal(page.items[0].payloadSize, 0);
  assert.equal(page.items[0].taskId, "");
  assert.equal(page.items[0].createdAt, "");
});

/** 回执不是对象或 items 不是数组时回落成空页，不抛异常。 */
test("parseJobPage 对畸形回执回落空页", () => {
  for (const bad of [null, 42, "x", { items: "nope" }]) {
    const page = parseJobPage(bad);
    assert.equal(page.total, 0);
    assert.equal(page.offset, 0);
    assert.equal(page.limit, DEFAULT_JOB_PAGE_SIZE);
    assert.deepEqual(page.items, []);
  }
});

/** 分页条数越界时夹到 1..200，负数偏移归零。 */
test("parseJobPage 夹取分页边界", () => {
  const zero = parseJobPage({ total: 0, limit: 0, offset: -5, items: [] });
  assert.equal(zero.limit, 1);
  assert.equal(zero.offset, 0);

  const huge = parseJobPage({ total: 0, limit: 9999, offset: 0, items: [] });
  assert.equal(huge.limit, MAX_JOB_PAGE_SIZE);

  const missingTotal = parseJobPage({ items: [sampleSummary()] });
  assert.equal(missingTotal.total, 1);
});

/** 查询参数：空白串不下发，数字只在整数时下发，键名为 camelCase。 */
test("jobListArgs 折叠空白与数字", () => {
  assert.deepEqual(jobListArgs({}), {});

  const args = jobListArgs({
    agentId: " 2a ",
    requestId: "   ",
    operator: " local ",
    command: " ls ",
    taskId: "",
    commandId: 1024,
    limit: 50,
    offset: 0,
  });
  assert.deepEqual(args, {
    agentId: "2a",
    operator: "local",
    command: "ls",
    commandId: 1024,
    limit: 50,
    offset: 0,
  });
  assert.equal("requestId" in args, false);
  assert.equal("taskId" in args, false);
});

/** 非整数数字（浮点）与错误类型不下发，避免服务端反序列化失败。 */
test("jobListArgs 拒绝非整数数字", () => {
  const args = jobListArgs({
    commandId: 1.5 as unknown as number,
    limit: Number.NaN,
    offset: "7" as unknown as number,
  });
  assert.deepEqual(args, {});
});