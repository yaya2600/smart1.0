// 对话滚动几何的单测。
//
// 这些用例只喂三个数字，不需要 DOM：贴底判定一旦写错，
// 表现是「流式输出时自动跟随失效」或「用户上翻后被强行拽回底部」，
// 两种都不好复现，所以把边界钉死在单测里。

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  BOTTOM_THRESHOLD_PX,
  countUnseenTurns,
  distanceToBottom,
  isPinnedToBottom,
} from "../pages/ai/chat/scrollMetrics.ts";

test("距底部为 0 时贴底", () => {
  assert.equal(isPinnedToBottom({ scrollTop: 900, scrollHeight: 1500, clientHeight: 600 }), true);
});

test("阈值以内仍算贴底，恰好等于阈值不算", () => {
  const near = { scrollTop: 900 - (BOTTOM_THRESHOLD_PX - 1), scrollHeight: 1500, clientHeight: 600 };
  assert.equal(isPinnedToBottom(near), true);
  const edge = { scrollTop: 900 - BOTTOM_THRESHOLD_PX, scrollHeight: 1500, clientHeight: 600 };
  assert.equal(isPinnedToBottom(edge), false);
});

test("内容不足一屏按 0 处理并判为贴底", () => {
  const metrics = { scrollTop: 0, scrollHeight: 300, clientHeight: 600 };
  assert.equal(distanceToBottom(metrics), 0);
  assert.equal(isPinnedToBottom(metrics), true);
});

test("上翻到历史中部不再贴底，滚回底部恢复", () => {
  const scrolled = { scrollTop: 120, scrollHeight: 2400, clientHeight: 600 };
  assert.equal(isPinnedToBottom(scrolled), false);
  const back = { scrollTop: 1800, scrollHeight: 2400, clientHeight: 600 };
  assert.equal(isPinnedToBottom(back), true);
});

test("滚动位置超出极限时不返回负距离", () => {
  assert.equal(distanceToBottom({ scrollTop: 5000, scrollHeight: 1500, clientHeight: 600 }), 0);
});

test("贴底时不累计未读", () => {
  assert.equal(countUnseenTurns(7, null), 0);
});

test("上翻后每到达一轮加一", () => {
  assert.equal(countUnseenTurns(10, 7), 3);
});

test("轮次回退时不返回负数", () => {
  assert.equal(countUnseenTurns(4, 7), 0);
});
