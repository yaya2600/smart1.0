//! 2510 截图轮询纯函数的单元测试。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenSnapshot.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { imageMimeFromBytes, pickNewestNewLoot, type LootListItem } from "./screenSnapshot.ts";

test("只返回基线之后新增的截图", () => {
  const items: LootListItem[] = [
    { id: 7, name: "old.bmp" },
    { id: 9, name: "new.bmp" },
    { id: 8, name: "mid.bmp" },
  ];
  assert.deepEqual(pickNewestNewLoot(items, 7), { id: 9, name: "new.bmp" });
});

test("没有新增截图时返回 null", () => {
  assert.equal(pickNewestNewLoot([{ id: 7, name: "old.bmp" }], 7), null);
  assert.equal(pickNewestNewLoot([], 0), null);
});

test("列表乱序也取 id 最大的一条", () => {
  const items: LootListItem[] = [
    { id: 12, name: "a.bmp" },
    { id: 15, name: "b.bmp" },
    { id: 13, name: "c.bmp" },
  ];
  assert.equal(pickNewestNewLoot(items, 10)?.id, 15);
});

test("PNG / BMP / JPEG 的原始文件头识别", () => {
  assert.equal(imageMimeFromBytes(new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])), "image/png");
  assert.equal(imageMimeFromBytes(new Uint8Array([0x42, 0x4d, 0x36, 0x00])), "image/bmp");
  assert.equal(imageMimeFromBytes(new Uint8Array([0xff, 0xd8, 0xff, 0xe0])), "image/jpeg");
  assert.equal(imageMimeFromBytes(new Uint8Array([0x68, 0x65, 0x6c, 0x6c, 0x6f])), "application/octet-stream");
});
