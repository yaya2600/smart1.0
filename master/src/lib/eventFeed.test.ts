//! 事件流数据层单测：两种载荷形状、族与级别归类、摘要字段、坏形状降级与裁剪。
//! 运行：node --experimental-strip-types --test src/lib/eventFeed.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  MAX_EVENT_ROWS,
  describeEvent,
  trimEvents,
  type EventRow,
} from "./eventFeed.ts";

/** 固定时间戳：便于断言 id 前缀，避免测试依赖真实时钟。 */
const AT = 1_700_000_000_000;

/** 构造 Havoc 信封 `{ Head:{Event}, Body:{SubEvent,Info} }`。 */
function envelope(event: number, subEvent: number, info: unknown): unknown {
  return { Head: { Event: event }, Body: { SubEvent: subEvent, Info: info } };
}

/**
 * 解析并断言结果非空。
 * node:assert 的 ok 声明在当前类型版本里不带断言签名，单独包一层以便后续字段访问通过 strict 检查。
 */
function must(payload: unknown, at: number = AT): EventRow {
  const row = describeEvent(payload, at);
  assert.notEqual(row, null, "合法载荷应解析出事件行");
  return row as EventRow;
}

test("监听器新增归入 listener 族，摘要带名称与传输", () => {
  const row = must({
    Head: { Event: 0x2 },
    Body: {
      SubEvent: 0x1,
      Info: {
        Name: "http-80",
        Protocol: "HTTP",
        HostBind: "0.0.0.0",
        PortBind: "80",
      },
    },
  });
  assert.equal(row.family, "listener");
  assert.equal(row.kind, "ListenerNew");
  assert.equal(row.level, "info");
  assert.match(row.summary, /http-80/);
  assert.match(row.summary, /HTTP/);
  // id 以接收时间开头，同一毫秒内的多行靠序号区分。
  assert.ok(row.id.startsWith(`${AT}-`));
});

test("监听器错误升级为 error 级别", () => {
  const row = must(envelope(0x2, 0x5, { Name: "smb", Error: "端口被占用" }));
  assert.equal(row.kind, "ListenerError");
  assert.equal(row.level, "error");
  assert.match(row.summary, /端口被占用/);
});

test("拍平的任务回执按 response_type 决定级别", () => {
  const row = must({
    type: "AgentResponse",
    task_id: "t-1",
    response_type: "ERROR",
    message: "命令不存在",
    output: "",
    demon_id: "d-1",
    command_id: "42",
  });
  assert.equal(row.family, "session");
  assert.equal(row.kind, "AgentResponse");
  assert.equal(row.level, "error");
  assert.match(row.summary, /d-1/);
  assert.match(row.summary, /#42/);
  assert.match(row.summary, /命令不存在/);
  // detail 保留原始载荷，点击行时展开。
  assert.match(row.detail, /"task_id":"t-1"/);
});

test("会话上线摘要包含主机名、内网地址与用户名", () => {
  const row = must(
    envelope(0x7, 0x1, {
      AgentID: "abc123",
      Hostname: "WIN-DEV",
      InternalIP: "10.0.0.8",
      Username: "administrator",
    }),
  );
  assert.equal(row.family, "session");
  assert.equal(row.kind, "AgentNew");
  assert.match(row.summary, /WIN-DEV/);
  assert.match(row.summary, /10\.0\.0\.8/);
  assert.match(row.summary, /administrator/);
});

test("服务端日志取 Text 字段，数据库降级为 warn", () => {
  const log = must(envelope(0x10, 0x1, { Text: "profile loaded" }));
  assert.equal(log.family, "teamserver");
  assert.equal(log.kind, "TeamserverLog");
  assert.equal(log.level, "info");
  assert.equal(log.summary, "profile loaded");

  const degraded = must(
    envelope(0x10, 0x3, { Message: "连续 3 次失败", ConsecutiveFailures: 3 }),
  );
  assert.equal(degraded.kind, "DatabaseDegraded");
  assert.equal(degraded.level, "warn");
  assert.match(degraded.summary, /连续 3 次失败/);
});

test("未登记的事件族落在 other，子码按十六进制标注", () => {
  const row = must(envelope(0x3, 0x2, { Message: "新增一条凭据" }));
  assert.equal(row.family, "other");
  assert.equal(row.level, "info");
  assert.match(row.summary, /凭据/);
  assert.match(row.summary, /0x2/);
});

test("无法识别的形状一律返回 null，不抛错", () => {
  const bad: unknown[] = [
    null,
    undefined,
    42,
    "text",
    [],
    {},
    { Head: {} },
    { Body: { SubEvent: 1 } },
    // Event 必须是数字：字符串形式的 "7" 同样判为未知形状。
    { Head: { Event: "7" }, Body: { SubEvent: 1 } },
  ];
  for (const payload of bad) {
    assert.equal(describeEvent(payload, AT), null);
  }
});

test("超长回执截断 detail，序列化失败降级为占位文案", () => {
  const long = must(envelope(0x10, 0x1, { Text: "x".repeat(5000) }));
  assert.ok(long.detail.length < 5000);
  assert.match(long.detail, /已截断/);

  // 循环引用无法 JSON.stringify，detail 必须降级而不是让整页崩掉。
  const cyclic: Record<string, unknown> = { Note: "loop" };
  cyclic.self = cyclic;
  const row = must({ Head: { Event: 0x7 }, Body: { SubEvent: 0x1, Info: cyclic } });
  assert.equal(row.detail, "[无法序列化的载荷]");
});

test("trimEvents 丢头保尾，且不修改原数组", () => {
  const rows = [1, 2, 3, 4, 5]
    .map((sub) => describeEvent(envelope(0x7, sub, {}), AT + sub))
    .filter((row): row is EventRow => row !== null);
  assert.equal(rows.length, 5);

  const trimmed = trimEvents(rows, 2);
  assert.deepEqual(
    trimmed.map((row) => row.id),
    rows.slice(-2).map((row) => row.id),
  );
  // 未超限时原样返回，调用方可以直接复用。
  assert.equal(trimEvents(rows, MAX_EVENT_ROWS), rows);
  assert.deepEqual(trimEvents(rows, 0), []);
});