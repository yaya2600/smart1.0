//! remoteListing 的单元测试：锁定 core 目录回执的收口语义与固定列宽解析。
//!
//! 回归背景：core 的统计行带 15 个前导空格，且 fs dir 不产生 EXIT；
//! 旧正则只认行首数字，导致远端目录界面一直等到 120 s 超时。

import test from "node:test";
import assert from "node:assert/strict";

import { awaitFileListWith, parseDirectoryTable } from "./remoteListing.ts";
import type { TransferEventSource } from "../../lib/fileTransfer.ts";

/** core `directory.rs` 的统计行原文：15 个前导空格必须保留在样例里。 */
const STATS_LINES = [
  "               8 File(s)     169 B",
  "               17 Folder(s)",
];

/** 按 core 固定列宽拼一行，避免测试字符串自己错位。 */
function dirLine(modified: string, type: string, size: string, name: string): string {
  return `${modified.padEnd(17)}    ${type.padEnd(5)}  ${size.padEnd(12)}   ${name}`;
}

/** 一段与 core 输出同形的目录表。 */
function sampleOutput(path: string): string {
  return [
    ` Directory of ${path}`,
    "",
    dirLine("27/10/2026  14:38", "<DIR>", "", "."),
    dirLine("27/10/2026  14:38", "<DIR>", "", ".."),
    dirLine("27/10/2026  14:38", "", "169 B", "a.txt"),
    ...STATS_LINES,
  ].join("\n");
}

/** 订阅时立即投递一条回执的假事件源。 */
function once(payload: unknown): TransferEventSource {
  return {
    subscribe(handler) {
      handler(payload);
      return () => {};
    },
  };
}

test("parseDirectoryTable 解析固定列宽并忽略带前导空格的统计行", () => {
  const listing = parseDirectoryTable(sampleOutput("/tmp"));
  assert.equal(listing.path, "/tmp");
  assert.deepEqual(
    listing.entries.map((entry) => [entry.name, entry.isDir, entry.size]),
    [
      [".", true, ""],
      ["..", true, ""],
      ["a.txt", false, "169 B"],
    ],
  );
});

test("awaitFileListWith 认 Info / Directory listing completed 收口", async () => {
  const source = once({
    task_id: "task-1",
    response_type: "Info",
    message: "Directory listing completed",
    output: sampleOutput("/tmp"),
  });

  const listing = await awaitFileListWith(source, "task-1", 50, { sleep: async () => {} });
  assert.equal(listing.entries.length, 3);
});

test("awaitFileListWith 认带前导空格的统计行收口（无显式完成文案时）", async () => {
  const source = once({
    task_id: "task-2",
    response_type: "Info",
    message: "",
    output: sampleOutput("/"),
  });

  const listing = await awaitFileListWith(source, "task-2", 50, { sleep: async () => {} });
  assert.equal(listing.entries.length, 3);
});

test("awaitFileListWith 认空目录完成文案，不空等超时", async () => {
  const source = once({
    task_id: "task-3",
    response_type: "Info",
    message: "No file or folder was found",
    output: "No file or folder was found",
  });

  const listing = await awaitFileListWith(source, "task-3", 50, { sleep: async () => {} });
  assert.deepEqual(listing.entries, []);
});