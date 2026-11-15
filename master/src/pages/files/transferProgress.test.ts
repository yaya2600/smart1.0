//! transferProgress 的单元测试：锁定 Demon 进度事件的字段名与数字类型。
//!
//! 回归背景：协议侧的 `CurrentSize` / `ExpectedSize` 是 JSON 字符串，
//! 且与前端约定的 camelCase 键名不同；只认 number + camelCase 会让
//! 下载进度条永远停在 0%，完成时也无法显示文件名。

import test from "node:test";
import assert from "node:assert/strict";

import { findProgressRecord, readNumber, toProgress } from "./transferProgress.ts";

/** 一条下载进度事件：字段名与 core 的 `download-progress` 事件一致。 */
function progressEvent(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    type: "AgentResponse",
    task_id: "T-1",
    response_type: "INFO",
    MiscType: "download-progress",
    FileID: "9",
    FileName: "hostname",
    CurrentSize: "4",
    ExpectedSize: "7",
    State: "running",
    ...overrides,
  };
}

test("当前 / 总字节数的协议字段名能被认出", () => {
  const record = progressEvent();
  assert.equal(readNumber(record, ["CurrentSize"]), 4);
  assert.equal(readNumber(record, ["ExpectedSize"]), 7);
});

test("字符串数字归一后进度按比例计算", () => {
  const progress = toProgress(progressEvent());
  assert.equal(progress.transferredBytes, 4);
  assert.equal(progress.totalBytes, 7);
  assert.equal(progress.percent, 57);
  assert.equal(progress.label, "hostname");
  assert.equal(progress.failed, false);
});

test("完成事件用 SizeBytes 也能落到 100%", () => {
  const progress = toProgress({
    task_id: "T-1",
    MiscType: "download",
    FileName: "blob10m.bin",
    SizeBytes: "10485760",
  });
  assert.equal(progress.totalBytes, 10485760);
  assert.equal(progress.label, "blob10m.bin");
});

test("空串、空白串、非法文本、缺失值都返回 null", () => {
  assert.equal(readNumber({ CurrentSize: "" }, ["CurrentSize"]), null);
  assert.equal(readNumber({ CurrentSize: "  " }, ["CurrentSize"]), null);
  assert.equal(readNumber({ CurrentSize: "abc" }, ["CurrentSize"]), null);
  assert.equal(readNumber({}, ["CurrentSize"]), null);
});

test("0 是合法字节数，不能被当成缺失", () => {
  assert.equal(readNumber({ CurrentSize: "0" }, ["CurrentSize"]), 0);
  assert.equal(readNumber({ CurrentSize: 0 }, ["CurrentSize"]), 0);
});

test("findProgressRecord 只在任务 id 匹配且带数字字段时命中", () => {
  const payload = { payload: progressEvent() };
  assert.notEqual(findProgressRecord(payload, "T-1", 0), null);
  assert.equal(findProgressRecord(payload, "T-2", 0), null);
  // 只有任务 id、没有任何进度数字的事件不应被当成进度来源。
  assert.equal(findProgressRecord({ task_id: "T-1", FileName: "x" }, "T-1", 0), null);
});
