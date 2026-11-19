//! transferSelection 的单元测试：锁定三种点击规则与边界行为。
//!
//! 重点覆盖「看起来差不多其实不一样」的组合：
//! - Shift 向上点与向下点结果一致（区间是对称的）；
//! - Ctrl 单击不移动锚点，因此可以「Ctrl 选两个 + Shift 点终点」逐段扩展；
//! - 目录刷新后锚点消失时，Shift 不得把已有选区清空。
//!
//! 运行：node --experimental-strip-types --test src/lib/transferSelection.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  applySelectionClick,
  isSelected,
  pruneSelection,
  selectableKeys,
  toggleSelectAll,
} from "./transferSelection.ts";

const KEYS = ["a", "b", "c", "d", "e"] as const;

/** 构造一次普通单击。 */
function plainClick(key: string) {
  return { key, ctrl: false, shift: false };
}

test("普通单击只选中一行，并清空之前的选区", () => {
  const first = applySelectionClick({
    selected: new Set<string>(),
    visibleKeys: KEYS,
    anchorKey: null,
    click: plainClick("b"),
  });
  assert.deepEqual([...first.selected], ["b"]);
  assert.equal(first.anchorKey, "b");

  const second = applySelectionClick({
    selected: first.selected,
    visibleKeys: KEYS,
    anchorKey: first.anchorKey,
    click: plainClick("d"),
  });
  assert.deepEqual([...second.selected], ["d"]);
  assert.equal(second.anchorKey, "d");
});

test("再次单击同一行会取消选中", () => {
  const once = applySelectionClick({
    selected: new Set<string>(),
    visibleKeys: KEYS,
    anchorKey: null,
    click: plainClick("c"),
  });
  const twice = applySelectionClick({
    selected: once.selected,
    visibleKeys: KEYS,
    anchorKey: once.anchorKey,
    click: plainClick("c"),
  });
  assert.equal(twice.selected.size, 0);
  assert.equal(twice.anchorKey, null);
});

test("Ctrl 单击保留其它选区，只切换当前行", () => {
  const start = new Set<string>(["a"]);
  const result = applySelectionClick({
    selected: start,
    visibleKeys: KEYS,
    anchorKey: "a",
    click: { key: "c", ctrl: true, shift: false },
  });
  assert.deepEqual([...result.selected].sort(), ["a", "c"]);
  // 锚点不移动，后续 Shift 仍从 a 开始扩展。
  assert.equal(result.anchorKey, "a");
});

test("Ctrl 单击已选中的行会把它取消", () => {
  const result = applySelectionClick({
    selected: new Set<string>(["a", "c"]),
    visibleKeys: KEYS,
    anchorKey: "a",
    click: { key: "c", ctrl: true, shift: false },
  });
  assert.deepEqual([...result.selected], ["a"]);
});

test("Shift 向下单击选中锚点到终点之间的整段", () => {
  const result = applySelectionClick({
    selected: new Set<string>(),
    visibleKeys: KEYS,
    anchorKey: "b",
    click: { key: "d", ctrl: false, shift: true },
  });
  assert.deepEqual([...result.selected].sort(), ["b", "c", "d"]);
  // Shift 不移动锚点，便于连续扩展。
  assert.equal(result.anchorKey, "b");
});

test("Shift 向上单击与向下单击结果一致（区间对称）", () => {
  const down = applySelectionClick({
    selected: new Set<string>(),
    visibleKeys: KEYS,
    anchorKey: "b",
    click: { key: "d", ctrl: false, shift: true },
  });
  const up = applySelectionClick({
    selected: new Set<string>(),
    visibleKeys: KEYS,
    anchorKey: "d",
    click: { key: "b", ctrl: false, shift: true },
  });
  assert.deepEqual([...down.selected].sort(), [...up.selected].sort());
});

test("Shift 区间选保留此前已选中的其它行", () => {
  const result = applySelectionClick({
    selected: new Set<string>(["e"]),
    visibleKeys: KEYS,
    anchorKey: "a",
    click: { key: "b", ctrl: false, shift: true },
  });
  assert.deepEqual([...result.selected].sort(), ["a", "b", "e"]);
});

test("锚点已不在可见行时 Shift 退化为普通单击，不清空选区", () => {
  const result = applySelectionClick({
    selected: new Set<string>(["a", "e"]),
    visibleKeys: KEYS,
    // 目录刚刷新，原来的锚点行已经消失。
    anchorKey: "gone",
    click: { key: "c", ctrl: false, shift: true },
  });
  assert.deepEqual([...result.selected], ["c"]);
  assert.equal(result.anchorKey, "c");
});

test("点击不在可见行里的 key 时选区保持不变", () => {
  const selected = new Set<string>(["a"]);
  const result = applySelectionClick({
    selected,
    visibleKeys: KEYS,
    anchorKey: "a",
    click: plainClick("missing"),
  });
  assert.deepEqual([...result.selected], ["a"]);
  assert.equal(result.anchorKey, "a");
});

test("Ctrl 先选两行再 Shift 点终点，可从各自锚点逐段扩展", () => {
  let selected = new Set<string>();
  let anchorKey: string | null = null;

  // Ctrl 选 a。
  let step = applySelectionClick({
    selected,
    visibleKeys: KEYS,
    anchorKey,
    click: { key: "a", ctrl: true, shift: false },
  });
  selected = step.selected;
  anchorKey = step.anchorKey;

  // Ctrl 选 d，锚点仍是 a。
  step = applySelectionClick({
    selected,
    visibleKeys: KEYS,
    anchorKey,
    click: { key: "d", ctrl: true, shift: false },
  });
  selected = step.selected;
  anchorKey = step.anchorKey;
  assert.deepEqual([...selected].sort(), ["a", "d"]);
  assert.equal(anchorKey, "a");

  // Shift 点 b：扩展 a..b。
  step = applySelectionClick({
    selected,
    visibleKeys: KEYS,
    anchorKey,
    click: { key: "b", ctrl: false, shift: true },
  });
  assert.deepEqual([...step.selected].sort(), ["a", "b", "d"]);
});

test("isSelected 反映集合成员关系", () => {
  const selected = new Set<string>(["a"]);
  assert.equal(isSelected(selected, "a"), true);
  assert.equal(isSelected(selected, "b"), false);
});

test("全选后再点全选会清空", () => {
  const all = toggleSelectAll(new Set<string>(), KEYS);
  assert.equal(all.selected.size, KEYS.length);
  const none = toggleSelectAll(all.selected, KEYS);
  assert.equal(none.selected.size, 0);
  assert.equal(none.anchorKey, null);
});

test("可见行为空时全选不产生幽灵选区", () => {
  const result = toggleSelectAll(new Set<string>(), []);
  assert.equal(result.selected.size, 0);
  assert.equal(result.anchorKey, null);
});

test("目录刷新后 pruneSelection 剔除不可见行", () => {
  const pruned = pruneSelection(new Set(["a", "gone"]), KEYS);
  assert.deepEqual([...pruned], ["a"]);
});

test("pruneSelection 在无需剔除时返回原集合引用（防自激重渲染）", () => {
  const selected = new Set(["a", "b"]);
  const pruned = pruneSelection(selected, KEYS);
  // 引用必须相同：调用方把它写回 React state，新建对象会触发无意义重渲染，
  // 文件页曾因此陷入 effect 自激循环（PLAN §11.27）。
  assert.equal(pruned, selected);
});

test("pruneSelection 剔除后返回新集合，不影响入参", () => {
  const selected = new Set(["a", "gone"]);
  const pruned = pruneSelection(selected, KEYS);
  assert.notEqual(pruned, selected);
  // 入参保持原样，纯函数不改调用方的旧状态。
  assert.deepEqual([...selected], ["a", "gone"]);
});

test("selectableKeys 把目录排到文件之后，目录不参与实际传输", () => {
  const entries = [
    { key: "dir1", isDir: true },
    { key: "f1", isDir: false },
    { key: "dir2", isDir: true },
    { key: "f2", isDir: false },
  ];
  const result = selectableKeys(new Set(["dir1", "f1", "dir2", "f2"]), entries);
  // 文件在前、目录在后，调用方据此判断「是否全是目录」。
  assert.deepEqual(result, ["f1", "f2", "dir1", "dir2"]);
});
