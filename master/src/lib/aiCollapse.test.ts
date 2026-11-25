// 长回答折叠判定测试：阈值边界、合法高度、非法高度。
// 判定抽成纯函数，组件只负责量高度，回归时不必跑 DOM。
import assert from "node:assert/strict";
import { test } from "node:test";
import { COLLAPSED_MAX_HEIGHT, COLLAPSE_SLACK, shouldCollapse } from "../pages/ai/chat/collapse.ts";

test("超过可见高度加余量才折叠", () => {
  assert.equal(shouldCollapse(COLLAPSED_MAX_HEIGHT + COLLAPSE_SLACK + 1), true);
});

test("刚好等于阈值不折叠，避免边界上反复抖动", () => {
  assert.equal(shouldCollapse(COLLAPSED_MAX_HEIGHT + COLLAPSE_SLACK), false);
});

test("短回答与非法高度都不折叠", () => {
  assert.equal(shouldCollapse(120), false);
  assert.equal(shouldCollapse(Number.NaN), false);
  assert.equal(shouldCollapse(Number.POSITIVE_INFINITY), false);
});
