//! 统一双栏文件浏览器排序 / 筛选纯函数单测。
//! 运行：node --experimental-strip-types --test src/pages/files/unified/sortEntries.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import { nextSortState, sortAndFilter } from "./sortEntries.ts";
import type { EntryView } from "./types.ts";

/** 测试用最小条目。 */
interface TestEntry {
  /** 文件名。 */
  name: string;
  /** 是否目录。 */
  isDir: boolean;
  /** 排序用字节数。 */
  size: number;
  /** 排序用修改时间。 */
  modified: number;
}

/** 只提供 size / modified 访问器的视图桩。 */
const VIEW: Pick<EntryView<TestEntry>, "size" | "modified"> = {
  size: (entry) => entry.size,
  modified: (entry) => entry.modified,
};

/** 测试夹具：目录与文件混排，名称含自然数序号。 */
const ENTRIES: TestEntry[] = [
  { name: "file10.txt", isDir: false, size: 300, modified: 30 },
  { name: "docs", isDir: true, size: 0, modified: 50 },
  { name: "file2.txt", isDir: false, size: 100, modified: 10 },
  { name: "assets", isDir: true, size: 0, modified: 20 },
  { name: "file1.txt", isDir: false, size: 200, modified: 40 },
];

test("名称排序按自然序且目录始终排在文件之前", () => {
  const asc = sortAndFilter(ENTRIES, VIEW, "", "name", "asc").map((entry) => entry.name);
  assert.deepEqual(asc, ["assets", "docs", "file1.txt", "file2.txt", "file10.txt"]);

  const desc = sortAndFilter(ENTRIES, VIEW, "", "name", "desc").map((entry) => entry.name);
  assert.deepEqual(desc, ["docs", "assets", "file10.txt", "file2.txt", "file1.txt"]);
});

test("大小与修改时间排序只在组内反转方向", () => {
  const bySize = sortAndFilter(ENTRIES, VIEW, "", "size", "asc").map((entry) => entry.name);
  assert.deepEqual(bySize, ["docs", "assets", "file2.txt", "file1.txt", "file10.txt"]);

  const byModified = sortAndFilter(ENTRIES, VIEW, "", "modified", "desc").map((entry) => entry.name);
  assert.deepEqual(byModified, ["docs", "assets", "file1.txt", "file10.txt", "file2.txt"]);
});

test("筛选按名称大小写不敏感包含匹配并忽略首尾空白", () => {
  const filtered = sortAndFilter(ENTRIES, VIEW, "  FILE2 ", "name", "asc").map((entry) => entry.name);
  assert.deepEqual(filtered, ["file2.txt"]);
  assert.deepEqual(sortAndFilter(ENTRIES, VIEW, "zzz", "name", "asc"), []);
});

test("nextSortState 同列切换升降序、换列回到升序", () => {
  assert.deepEqual(nextSortState({ key: "name", dir: "asc" }, "name"), {
    key: "name",
    dir: "desc",
  });
  assert.deepEqual(nextSortState({ key: "name", dir: "desc" }, "name"), {
    key: "name",
    dir: "asc",
  });
  assert.deepEqual(nextSortState({ key: "name", dir: "desc" }, "size"), {
    key: "size",
    dir: "asc",
  });
});
