// 分页纯函数单测：覆盖页数、末页回收与切片边界，不依赖 React。
import assert from "node:assert/strict";
import { test } from "node:test";
import { clampOffset, pageCountOf, slicePage } from "./pagerMath.ts";

test("空列表也保留 1 页", () => {
  assert.equal(pageCountOf(0, 20), 1);
  assert.equal(clampOffset(0, 20, 100), 0);
  assert.deepEqual(slicePage([], 20, 0), []);
});

test("整除与非整除的页数计算", () => {
  assert.equal(pageCountOf(40, 20), 2);
  assert.equal(pageCountOf(41, 20), 3);
  assert.equal(pageCountOf(1, 20), 1);
});

test("offset 收敛到末页起点", () => {
  // 41 条、每页 20 条：末页起点是 40，不是 60。
  assert.equal(clampOffset(41, 20, 60), 40);
  assert.equal(clampOffset(41, 20, -5), 0);
  assert.equal(clampOffset(41, 20, 20), 20);
});

test("切片只返回当前页且不越界", () => {
  const items = Array.from({ length: 41 }, (_, index) => index);
  assert.deepEqual(slicePage(items, 20, 0), items.slice(0, 20));
  assert.deepEqual(slicePage(items, 20, 20), items.slice(20, 40));
  assert.deepEqual(slicePage(items, 20, 40), items.slice(40));
  // 越界 offset 自动落回末页，不会返回空数组。
  assert.deepEqual(slicePage(items, 20, 999), items.slice(40));
});

test("每页条数上限超过总数时只返回一页", () => {
  const items = ["a", "b", "c"];
  assert.equal(pageCountOf(items.length, 100), 1);
  assert.deepEqual(slicePage(items, 100, 0), items);
});
