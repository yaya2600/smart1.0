//! 抓取结果 CSV 导出单测：表头、转义、空值归一。
//! 运行：node --experimental-strip-types --test src/pages/loot/lootCsv.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { escapeCsvField, toLootCsv } from "./lootCsv.ts";
import type { LootItem } from "../../lib/lootApi.ts";

/** 构造一条字段齐全的 loot 条目，测试里按需覆盖。 */
function sampleItem(overrides: Partial<LootItem> = {}): LootItem {
  return {
    id: 7,
    agentId: "0000002A",
    kind: "screenshot",
    name: "Desktop.bmp",
    filePath: "C:/Windows/Temp/Desktop.bmp",
    sizeBytes: 1024,
    capturedAt: "2026-11-15T00:00:00Z",
    storagePath: null,
    metadata: null,
    taskId: null,
    hasData: true,
    hasInlineData: true,
    ...overrides,
  };
}

/** 表头带 BOM，列顺序固定，行尾统一 CRLF。 */
test("toLootCsv writes bom header and crlf", () => {
  const csv = toLootCsv([sampleItem()]);
  assert.ok(csv.startsWith("\uFEFF"));
  const lines = csv.slice(1).split("\r\n");
  assert.equal(lines[0], "ID,Agent,类型,名称,大小(字节),抓取时间,原始路径,存储路径,任务");
  assert.equal(
    lines[1],
    "7,0000002A,screenshot,Desktop.bmp,1024,2026-11-15T00:00:00Z,C:/Windows/Temp/Desktop.bmp,,",
  );
  // 末尾保留一个空串：文本以换行结束
  assert.equal(lines[lines.length - 1], "");
});

/** 逗号、引号、换行都要触发加引号与双写。 */
test("escapeCsvField quotes special characters", () => {
  assert.equal(escapeCsvField("plain"), "plain");
  assert.equal(escapeCsvField("a,b"), '"a,b"');
  assert.equal(escapeCsvField('say "hi"'), '"say ""hi"""');
  assert.equal(escapeCsvField("line1\nline2"), '"line1\nline2"');
});

/** null 字段导出成空串，不出现字面量 null。 */
test("toLootCsv maps null fields to empty cells", () => {
  const csv = toLootCsv([sampleItem({ sizeBytes: null, storagePath: null, taskId: null })]);
  const row = csv.slice(1).split("\r\n")[1];
  assert.equal(row, "7,0000002A,screenshot,Desktop.bmp,,2026-11-15T00:00:00Z,C:/Windows/Temp/Desktop.bmp,,");
  assert.ok(!row.includes("null"));
});

/** 空列表只导表头，仍然带 BOM 与结尾换行。 */
test("toLootCsv keeps header when empty", () => {
  const csv = toLootCsv([]);
  assert.equal(csv, "\uFEFFID,Agent,类型,名称,大小(字节),抓取时间,原始路径,存储路径,任务\r\n");
});
