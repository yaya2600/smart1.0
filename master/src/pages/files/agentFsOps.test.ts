//! Agent 文件管理纯函数单测：名称校验、远端大小/时间排序解析。
//! 运行：node --experimental-strip-types --test src/pages/files/agentFsOps.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import {
  parseRemoteModifiedMs,
  parseRemoteSize,
  validateSingleEntryName,
} from "./agentFsOps.ts";

test("validateSingleEntryName 接受合法文件名并裁剪首尾空白", () => {
  assert.equal(validateSingleEntryName("  notes.txt  "), "notes.txt");
  assert.equal(validateSingleEntryName("子目录_01"), "子目录_01");
});

test("validateSingleEntryName 拒绝空串、相对路径与分隔符", () => {
  assert.throws(() => validateSingleEntryName("   "));
  assert.throws(() => validateSingleEntryName("."));
  assert.throws(() => validateSingleEntryName(".."));
  assert.throws(() => validateSingleEntryName("a/b"));
  assert.throws(() => validateSingleEntryName("a\\b"));
});

test("parseRemoteSize 正确解析千分位数字与占位符", () => {
  assert.equal(parseRemoteSize("1,234,567"), 1234567);
  assert.equal(parseRemoteSize("4096"), 4096);
  assert.equal(parseRemoteSize("—"), 0);
  assert.equal(parseRemoteSize(""), 0);
});

test("parseRemoteModifiedMs 正确解析 MM/DD/YYYY HH:mm 并保持单调序", () => {
  const earlier = parseRemoteModifiedMs("01/05/2026 09:30");
  const later = parseRemoteModifiedMs("12/12/2026 15:45");
  assert.ok(earlier > 0);
  assert.ok(later > earlier);
  assert.equal(parseRemoteModifiedMs("invalid"), 0);
});
