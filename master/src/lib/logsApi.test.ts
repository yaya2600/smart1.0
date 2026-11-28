//! 运行日志纯函数单测：级别识别、过滤、裁剪、跨块半行拼接。
//! 运行：node --experimental-strip-types --test src/lib/logsApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { filterLines, formatBytes, lineLevel, parseLogLine, splitChunk, trimToLimit } from "./logsApi.ts";

/** 一条 tracing JSON 日志行，字段顺序与真实输出一致。 */
const JSON_INFO =
  '{"timestamp":"2026-11-16T12:00:00.000000Z","level":"INFO","fields":{"message":"listener started"},"filename":"x.rs","line_number":1}';

/** 一条普通文本日志行（Pretty 格式或调试构建）。 */
const PLAIN_WARN = "2026-11-16T12:00:00.000000Z  WARN smartlink_edge::http: retry in 2s";

test("JSON 行的 level 字段优先于正文里的级别词", () => {
  // 正文里带 ERROR，但声明级别是 INFO，必须按 INFO 算。
  const line = JSON_INFO.replace("listener started", "ERROR counter reset");
  assert.equal(lineLevel(line), "INFO");
  assert.equal(lineLevel(JSON_INFO), "INFO");
});

test("JSON 级别大小写不敏感，未知值归 OTHER", () => {
  assert.equal(lineLevel(JSON_INFO.replace('"INFO"', '"warn"')), "WARN");
  assert.equal(lineLevel(JSON_INFO.replace('"INFO"', '"NOTICE"')), "OTHER");
});

test("普通文本行按整词识别级别", () => {
  assert.equal(lineLevel(PLAIN_WARN), "WARN");
  assert.equal(lineLevel("2026-11-16 12:00:00 ERROR 连接失败"), "ERROR");
  // 单词内部不构成级别：monitoring 里没有整词 INFO。
  assert.equal(lineLevel("2026-11-16 12:00:00 monitoring started"), "OTHER");
});

test("关键词与级别可以叠加过滤", () => {
  const lines = [
    JSON_INFO,
    JSON_INFO.replace('"INFO"', '"ERROR"').replace("listener started", "connect failed"),
    PLAIN_WARN,
  ];
  assert.equal(filterLines(lines, { query: "", level: "ALL" }).length, 3);
  assert.deepEqual(filterLines(lines, { query: "", level: "ERROR" }), [lines[1]]);
  // 关键词大小写不敏感。
  assert.deepEqual(filterLines(lines, { query: "RETRY", level: "ALL" }), [PLAIN_WARN]);
  assert.deepEqual(filterLines(lines, { query: "listener", level: "ERROR" }), []);
});

test("裁剪缓冲区丢头保尾", () => {
  const lines = ["a", "b", "c", "d"];
  assert.deepEqual(trimToLimit(lines, 2), ["c", "d"]);
  assert.deepEqual(trimToLimit(lines, 10), lines);
  assert.deepEqual(trimToLimit(lines, 0), []);
  // 返回新数组，调用方可安全追加。
  const copy = trimToLimit(lines, 10);
  copy.push("e");
  assert.equal(lines.length, 4);
});

test("跨块半行保留到 pending，下一块拼回整行", () => {
  const first = splitChunk('{"level":"INFO"', "");
  assert.deepEqual(first.lines, []);
  assert.equal(first.pending, '{"level":"INFO"');

  const second = splitChunk(',"fields":{}}\nsecond line\n', first.pending);
  assert.deepEqual(second.lines, ['{"level":"INFO","fields":{}}', "second line"]);
  assert.equal(second.pending, "");
});

test("CRLF 行尾剥掉回车，空块保持 pending 不变", () => {
  const result = splitChunk("alpha\r\nbeta", "");
  assert.deepEqual(result.lines, ["alpha"]);
  assert.equal(result.pending, "beta");

  const empty = splitChunk("", "beta");
  assert.deepEqual(empty.lines, []);
  assert.equal(empty.pending, "beta");

  // 恰好以换行结束：不留下半行。
  const ended = splitChunk("\ndone\n", "beta");
  assert.deepEqual(ended.lines, ["beta", "done"]);
  assert.equal(ended.pending, "");
});

test("字节数格式化按 KiB / MiB 进位", () => {
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(2048), "2.0 KiB");
  assert.equal(formatBytes(3 * 1024 * 1024), "3.0 MiB");
});

test("JSON 行拆成时间 / 级别 / 正文三段", () => {
  const parts = parseLogLine(JSON_INFO);
  assert.equal(parts.structured, true);
  assert.equal(parts.time, "11-16 12:00:00");
  assert.equal(parts.level, "INFO");
  assert.equal(parts.message, "listener started");
});

test("JSON 的附加字段按 key=value 附在正文后", () => {
  const line =
    '{"timestamp":"2026-11-16T12:00:00.000000Z","level":"ERROR","fields":{"message":"connect failed","attempt":3}}';
  const parts = parseLogLine(line);
  assert.equal(parts.level, "ERROR");
  assert.equal(parts.message, "connect failed attempt=3");
});

test("普通文本行只切时间，正文原样保留", () => {
  const parts = parseLogLine(PLAIN_WARN);
  assert.equal(parts.structured, true);
  assert.equal(parts.time, "11-16 12:00:00");
  assert.equal(parts.message, "WARN smartlink_edge::http: retry in 2s");
});

test("无法分段的行整行原文返回", () => {
  const parts = parseLogLine("plain message without timestamp");
  assert.equal(parts.structured, false);
  assert.equal(parts.time, "");
  assert.equal(parts.message, "plain message without timestamp");
  // 不完整的 JSON 不能抛错，退回原文。
  const broken = parseLogLine('{"timestamp":"2026-11-16T12:00:00Z","level":"INFO"');
  assert.equal(broken.structured, false);
  assert.equal(broken.message, '{"timestamp":"2026-11-16T12:00:00Z","level":"INFO"');
});
