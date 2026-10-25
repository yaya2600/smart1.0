//! 2510 截图轮询纯函数的单元测试。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenSnapshot.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  imageMimeFromBase64,
  pickNewestNewLoot,
  type LootListItem,
} from "./screenSnapshot.ts";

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

test("PNG / BMP 的 base64 前缀识别", () => {
  assert.equal(imageMimeFromBase64("iVBORw0KGgoAAAA"), "image/png");
  assert.equal(imageMimeFromBase64("Qk36AAAA"), "image/bmp");
  assert.equal(imageMimeFromBase64("aGVsbG8="), "application/octet-stream");
});
