//! SSH 终端尺寸护栏单测（W15）。
//!
//! 运行：node --experimental-strip-types --test src/lib/sshTerminalSize.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import { canMeasureTerminalHost, TerminalSizeTracker } from "../components/remote/sshTerminalSize.ts";

test("canMeasureTerminalHost：隐藏或未布局容器（0×0 / 负值 / NaN）一律拒绝上报假尺寸", () => {
  assert.equal(canMeasureTerminalHost(0, 0), false);
  assert.equal(canMeasureTerminalHost(800, 0), false);
  assert.equal(canMeasureTerminalHost(0, 400), false);
  assert.equal(canMeasureTerminalHost(-10, 400), false);
  assert.equal(canMeasureTerminalHost(Number.NaN, 400), false);
  assert.equal(canMeasureTerminalHost(800, 400), true);
});

test("TerminalSizeTracker：相同尺寸去重，失败回滚后允许重试且不覆盖新尺寸", () => {
  const tracker = new TerminalSizeTracker();
  assert.equal(tracker.beginReport(0, 80), false);
  assert.equal(tracker.beginReport(24, 80), true);
  assert.equal(tracker.beginReport(24, 80), false);

  // 上报失败后回滚，同尺寸可立即重试
  tracker.rollbackFailure(24, 80);
  assert.equal(tracker.beginReport(24, 80), true);

  // 如果已有更新的尺寸上报成功，旧失败回滚不能把新槽位清掉
  assert.equal(tracker.beginReport(40, 120), true);
  tracker.rollbackFailure(24, 80);
  assert.equal(tracker.beginReport(40, 120), false);
});
