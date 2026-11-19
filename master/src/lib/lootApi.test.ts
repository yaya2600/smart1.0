//! loot 纯函数单测：查询归一、回执容错、标签、文件名、体积与预览。
//! 运行：node --experimental-strip-types --test src/lib/lootApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  DEFAULT_LOOT_PAGE_SIZE,
  MAX_LOOT_PAGE_SIZE,
  base64SizeBytes,
  bytesLookLikeText,
  hexPreview,
  isImageLike,
  isTextLike,
  kindLabel,
  lootFileName,
  normalizeLootQuery,
  parseLootPage,
  textPreview,
  type LootItem,
} from "./lootApi.ts";

/** 构造一条字段齐全的 loot 回执，测试里按需覆盖。 */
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

test("查询归一：trim 后落 snake_case，空白键丢弃", () => {
  const params = normalizeLootQuery({
    kind: " screenshot ",
    agentId: " 2A ",
    name: "   ",
    filePath: "",
  });
  assert.deepEqual(params, { kind: "screenshot", agent_id: "2A" });
  // 全部空白时不产生任何键，服务端按「不过滤」处理。
  assert.deepEqual(normalizeLootQuery({ kind: "  ", agentId: "\t" }), {});
});

test("查询归一：limit 夹到 [1, 200]，offset 不落负数", () => {
  assert.equal(normalizeLootQuery({ limit: 0 }).limit, 1);
  assert.equal(normalizeLootQuery({ limit: 999 }).limit, MAX_LOOT_PAGE_SIZE);
  assert.equal(normalizeLootQuery({ limit: 50.9 }).limit, 50);
  assert.equal(normalizeLootQuery({ offset: -5 }).offset, 0);
  assert.equal(normalizeLootQuery({ offset: 40.7 }).offset, 40);
});

test("回执解析：snake_case 转 camelCase，坏条目丢弃不抛错", () => {
  const page = parseLootPage({
    total: 3,
    limit: 50,
    offset: 10,
    items: [
      {
        id: 9,
        agent_id: "0000002A",
        kind: "credential",
        name: "CORP\\jdoe",
        file_path: "",
        size_bytes: 6,
        captured_at: "2026-11-15T00:00:00Z",
        storage_path: null,
        metadata: { pattern: "password" },
        task_id: "0000002A",
        has_data: true,
        has_inline_data: true,
      },
      { id: "11", agent_id: "0000000B", kind: "download" },
      { agent_id: "没有 id 的脏数据" },
      null,
    ],
  });
  assert.equal(page.total, 3);
  assert.equal(page.limit, 50);
  assert.equal(page.offset, 10);
  assert.equal(page.items.length, 2);
  assert.equal(page.items[0].agentId, "0000002A");
  assert.equal(page.items[0].storagePath, null);
  assert.equal(page.items[0].taskId, "0000002A");
  assert.equal(page.items[1].id, 11);
  // 缺省布尔与大小按 false / null 兜底。
  assert.equal(page.items[1].hasData, false);
  assert.equal(page.items[1].sizeBytes, null);
});

test("回执解析：非对象与缺失分页字段走默认值", () => {
  const empty = parseLootPage(null);
  assert.equal(empty.total, 0);
  assert.equal(empty.limit, DEFAULT_LOOT_PAGE_SIZE);
  assert.equal(empty.offset, 0);
  assert.deepEqual(empty.items, []);

  const noTotal = parseLootPage({ items: [{ id: 1 }] });
  // total 缺失时退化成当前页条数，避免页脚出现 undefined。
  assert.equal(noTotal.total, 1);
});

test("类型标签大小写不敏感，未知值回落原文", () => {
  assert.equal(kindLabel("screenshot"), "截图");
  assert.equal(kindLabel(" Credential "), "凭据");
  assert.equal(kindLabel("download"), "文件下载");
  assert.equal(kindLabel("custom-kind"), "custom-kind");
  assert.equal(kindLabel("  "), "未知");
});

test("下载文件名优先 name，再回退路径末段与 id", () => {
  assert.equal(lootFileName(sampleItem()), "Desktop.bmp");

  const noName = sampleItem({ name: "", filePath: "C:\\Windows\\Temp\\shot.bmp" });
  assert.equal(lootFileName(noName), "shot.bmp");

  const badChars = sampleItem({ name: 'a/b:c*d?"e".bin', filePath: "" });
  assert.equal(lootFileName(badChars), "a_b_c_d__e_.bin");

  const none = sampleItem({ id: 42, name: "   ", filePath: "" });
  assert.equal(lootFileName(none), "loot-42.bin");
});

test("base64 体积按分组换算并扣除 padding", () => {
  assert.equal(base64SizeBytes(""), 0);
  assert.equal(base64SizeBytes("QQ=="), 1);
  assert.equal(base64SizeBytes("QUI="), 2);
  assert.equal(base64SizeBytes("QUJD"), 3);
  // 空白字符先剔除，换行不影响结果。
  assert.equal(base64SizeBytes("QUJD\nRA=="), 4);
});

test("文本 / 图片判定看 kind 与扩展名", () => {
  assert.equal(isTextLike(sampleItem({ kind: "credential", name: "jdoe" })), true);
  assert.equal(isTextLike(sampleItem({ kind: "download", name: "notes.txt" })), true);
  assert.equal(isTextLike(sampleItem({ kind: "download", name: "shell.bin" })), false);

  assert.equal(isImageLike(sampleItem({ kind: "screenshot", name: "x" })), true);
  assert.equal(isImageLike(sampleItem({ kind: "download", name: "cat.PNG" })), true);
  assert.equal(isImageLike(sampleItem({ kind: "download", name: "cat.bin" })), false);
});

test("字节文本判定：NUL 与控制字符占比", () => {
  assert.equal(bytesLookLikeText(new Uint8Array(0)), true);
  assert.equal(bytesLookLikeText(new TextEncoder().encode("hello\n世界")), true);
  assert.equal(bytesLookLikeText(new Uint8Array([0x4d, 0x5a, 0x00, 0x01])), false);
  // 一半是控制字符，超过三成阈值。
  assert.equal(bytesLookLikeText(new Uint8Array([0x01, 0x02, 0x41, 0x42])), false);
});

test("文本预览截断，十六进制预览带偏移与 ASCII 栏", () => {
  const text = new TextEncoder().encode("0123456789");
  assert.equal(textPreview(text, 4), "0123");
  assert.equal(textPreview(new TextEncoder().encode("ok")), "ok");

  const hex = hexPreview(new Uint8Array([0x4d, 0x5a]), 16);
  assert.match(hex, /^00000000  4d 5a/);
  assert.match(hex, /\|MZ\|$/);
  assert.equal(hexPreview(new Uint8Array(0)), "");
});
