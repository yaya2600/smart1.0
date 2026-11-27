// 轮询节奏的锁定测试：快档、退避、封顶三条线不能被顺手改坏。
// 运行：node --experimental-strip-types --test src/lib/framePollSchedule.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import {
  FRAME_POLL_ACTIVE_MS,
  FRAME_POLL_IDLE_MAX_MS,
  FRAME_POLL_IDLE_START_MS,
  FRAME_POLL_RESUME_MS,
  nextFramePollDelay,
} from "./framePollSchedule.ts";

// 快档必须最快、退避上限必须最慢，否则组件里的名字会骗人。
test("常量顺序合理：快档 < 静止首档 < 退避上限", () => {
  assert.ok(FRAME_POLL_ACTIVE_MS < FRAME_POLL_IDLE_START_MS);
  assert.ok(FRAME_POLL_IDLE_START_MS < FRAME_POLL_IDLE_MAX_MS);
  assert.equal(FRAME_POLL_RESUME_MS, 0);
});

// 远端一动就要立刻跟手，不能还留在退避档上。
test("拿到新帧立刻回到快档", () => {
  assert.equal(nextFramePollDelay(FRAME_POLL_IDLE_MAX_MS, true), FRAME_POLL_ACTIVE_MS);
  assert.equal(nextFramePollDelay(FRAME_POLL_ACTIVE_MS, true), FRAME_POLL_ACTIVE_MS);
  assert.equal(nextFramePollDelay(FRAME_POLL_RESUME_MS, true), FRAME_POLL_ACTIVE_MS);
});

// 连续空帧必须逐级退避，最后稳定在封顶值，不能无限翻倍。
test("连续空帧按 2 倍退避并封顶", () => {
  let delayMs = FRAME_POLL_IDLE_START_MS;
  const seen: number[] = [];
  for (let index = 0; index < 6; index += 1) {
    delayMs = nextFramePollDelay(delayMs, false);
    seen.push(delayMs);
  }
  assert.deepEqual(seen, [132, 264, 500, 500, 500, 500]);
});

// 快档之后只空了 1 帧时，应该退到静止首档，而不是直接跳到上限。
test("快档之后一个空帧只退到静止首档", () => {
  assert.equal(nextFramePollDelay(FRAME_POLL_ACTIVE_MS, false), FRAME_POLL_IDLE_START_MS);
});

// 后台恢复传 0，按快档起算，得到静止首档；同时防止 0 变成忙等。
test("传入 0 或异常小值时不会算出 0", () => {
  assert.equal(nextFramePollDelay(FRAME_POLL_RESUME_MS, false), FRAME_POLL_IDLE_START_MS);
  assert.equal(nextFramePollDelay(1, false), FRAME_POLL_IDLE_START_MS);
  assert.equal(nextFramePollDelay(-100, false), FRAME_POLL_IDLE_START_MS);
});
