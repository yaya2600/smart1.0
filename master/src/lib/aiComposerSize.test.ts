// 输入框自动增高的单测。
//
// 高度算错的典型表现是「写到第三行突然跳一下」，或在窄侧栏里把消息区挤没；
// 这里把夹紧区间和滚动切换的边界钉死，钩子只负责把结果写进 style。

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  COMPOSER_BORDER_PX,
  COMPOSER_MAX_HEIGHT_PX,
  COMPOSER_MIN_HEIGHT_PX,
  clampComposerHeight,
  composerNeedsScroll,
} from "../pages/ai/chat/composerSize.ts";

test("单行内容夹到最小高度", () => {
  assert.equal(clampComposerHeight(18), COMPOSER_MIN_HEIGHT_PX);
});

test("中间高度补上边框后原样返回", () => {
  assert.equal(clampComposerHeight(100), 100 + COMPOSER_BORDER_PX);
});

test("超过上限夹到最大高度", () => {
  assert.equal(clampComposerHeight(5000), COMPOSER_MAX_HEIGHT_PX);
});

test("非法自然高度退回最小高度", () => {
  for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 0, -12]) {
    assert.equal(clampComposerHeight(bad), COMPOSER_MIN_HEIGHT_PX, `输入 ${bad}`);
  }
});

test("边框参数非法时按 0 处理，不产生 NaN", () => {
  assert.equal(clampComposerHeight(18, Number.NaN), COMPOSER_MIN_HEIGHT_PX);
  assert.equal(clampComposerHeight(100, -2), 100);
});

test("恰好等于上限时不进入内部滚动", () => {
  const exact = COMPOSER_MAX_HEIGHT_PX - COMPOSER_BORDER_PX;
  assert.equal(composerNeedsScroll(exact), false);
  assert.equal(composerNeedsScroll(exact + 1), true);
});

test("非法自然高度不判定为滚动", () => {
  assert.equal(composerNeedsScroll(Number.NaN), false);
});
