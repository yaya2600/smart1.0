// 屏幕渲染门控的锁定测试。
//
// 为什么必须测：门控决定「哪些帧能进解码器」。一旦判定错误，轻则画面卡死，
// 重则把参考链断掉的 delta 帧继续送进 H.264 解码器，直接花屏。这里用注入
// 的假时钟精确控制「提交到上屏」的耗时，避免真实定时器抖动导致用例偶发。
//
// 运行：node --experimental-strip-types --test src/lib/screenRenderGate.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import { ScreenRenderGate } from "./screenRenderGate.ts";

/** 假时钟：由测试代码手动推进，单位毫秒。 */
function fakeClock(): { clock: () => number; advance: (deltaMs: number) => void } {
  let now = 0;
  return {
    clock: () => now,
    advance: (deltaMs: number) => {
      now += deltaMs;
    },
  };
}

// 初始状态必须是 idle：第一帧不应被任何门控条件拦住。
test("空闲状态放行第一帧，票据从 1 开始递增", () => {
  const { clock } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  assert.equal(gate.state, "idle");
  const first = gate.beginFrame(false);
  assert.equal(first.admit, true);
  assert.equal(first.requestKeyframe, false);
  assert.equal(first.ticket, 1);
  assert.equal(gate.state, "pending");

  gate.frameRendered(first.ticket);
  assert.equal(gate.state, "idle");

  const second = gate.beginFrame(false);
  assert.equal(second.admit, true);
  assert.equal(second.ticket, 2);
});

// 上一帧还没上屏时，普通帧必须丢弃，并在第一次丢帧时请求关键帧。
test("在途帧未完成时丢弃 delta 帧，只请求一次关键帧", () => {
  const { clock, advance } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  const first = gate.beginFrame(false);
  assert.equal(first.admit, true);
  advance(5);

  const blocked = gate.beginFrame(false);
  assert.equal(blocked.admit, false);
  assert.equal(blocked.requestKeyframe, true);
  assert.equal(blocked.ticket, 0);
  assert.equal(gate.state, "frozen");

  // 第二次丢帧仍然丢弃，但不再重复请求，避免刷爆控制面。
  const blockedAgain = gate.beginFrame(false);
  assert.equal(blockedAgain.admit, false);
  assert.equal(blockedAgain.requestKeyframe, false);

  const stats = gate.stats;
  assert.equal(stats.droppedFrames, 2);
  assert.equal(stats.frozenEpisodes, 1);
});

// 冻结期间连续收到 delta 帧：全部丢弃，且不会重复计数冻结次数。
test("冻结状态持续丢弃 delta 帧且不重复计次", () => {
  const { clock } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  gate.beginFrame(false);
  assert.equal(gate.beginFrame(false).requestKeyframe, true);
  for (let index = 0; index < 5; index += 1) {
    const decision = gate.beginFrame(false);
    assert.equal(decision.admit, false);
    assert.equal(decision.requestKeyframe, false);
  }
  assert.equal(gate.stats.droppedFrames, 6);
  assert.equal(gate.stats.frozenEpisodes, 1);
});

// 关键帧可以穿透在途帧：它是自包含的，不依赖之前的参考帧。
test("关键帧可穿透 pending 状态", () => {
  const { clock } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  const first = gate.beginFrame(false);
  assert.equal(first.ticket, 1);

  const keyframe = gate.beginFrame(true);
  assert.equal(keyframe.admit, true);
  assert.equal(keyframe.ticket, 2);
  assert.equal(gate.state, "pending");
  assert.equal(gate.stats.keyframeRecoveries, 1);

  // 新关键帧取代旧在途帧，旧票据不能清掉新帧状态。
  gate.frameRendered(first.ticket);
  assert.equal(gate.state, "pending");
  gate.frameRendered(keyframe.ticket);
  assert.equal(gate.state, "idle");
});

// 冻结后收到关键帧：恢复放行，并在完成上屏后回到 idle。
test("冻结状态靠关键帧恢复", () => {
  const { clock } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  gate.beginFrame(false);
  gate.beginFrame(false); // 进入冻结
  assert.equal(gate.state, "frozen");

  const recovery = gate.beginFrame(true);
  assert.equal(recovery.admit, true);
  assert.equal(gate.state, "pending");
  assert.equal(gate.stats.keyframeRecoveries, 1);

  gate.frameRendered(recovery.ticket);
  assert.equal(gate.state, "idle");
});

// 页面绘制失败或画布不存在时必须释放门控，否则整条流会永久停在 pending。
test("frameDropped 释放当前票据，错误票据被忽略", () => {
  const { clock } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  const first = gate.beginFrame(false);
  gate.frameDropped(999); // 不存在的票据
  assert.equal(gate.state, "pending");

  gate.frameDropped(first.ticket);
  assert.equal(gate.state, "idle");
  assert.equal(gate.stats.admittedFrames, 1);
});

// 解码器报错 / 分辨率变化时，上层调用 invalidate：之后只吃关键帧。
test("invalidate 后 delta 全部丢弃，关键帧恢复", () => {
  const { clock } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  gate.beginFrame(false);
  gate.frameRendered(1);
  assert.equal(gate.state, "idle");

  gate.invalidate();
  assert.equal(gate.state, "frozen");
  assert.equal(gate.stats.frozenEpisodes, 1);

  assert.equal(gate.beginFrame(false).admit, false);
  const recovery = gate.beginFrame(true);
  assert.equal(recovery.admit, true);
  assert.equal(gate.stats.keyframeRecoveries, 1);
});

// 统计与 reset：reset 清空统计，但票据编号必须继续单调，防止旧连接迟到的
// 回调与新连接撞号。
test("统计累计与 reset 语义", () => {
  const { clock, advance } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  const first = gate.beginFrame(false);
  advance(40);
  gate.frameRendered(first.ticket);
  assert.equal(gate.stats.maxPendingMs, 40);

  advance(10);
  gate.beginFrame(false); // 在途（ticket 2）
  advance(5);
  gate.beginFrame(false); // 丢 delta，进入冻结
  const recovery = gate.beginFrame(true); // ticket 3
  advance(15);
  gate.frameRendered(recovery.ticket);
  assert.equal(gate.stats.maxPendingMs, 40);

  const before = gate.stats;
  assert.equal(before.admittedFrames, 3);
  assert.equal(before.droppedFrames, 1);
  assert.equal(before.frozenEpisodes, 1);
  assert.equal(before.keyframeRecoveries, 1);
  assert.equal(before.pendingMs, 0);

  gate.reset();
  const after = gate.stats;
  assert.equal(after.admittedFrames, 0);
  assert.equal(after.droppedFrames, 0);
  assert.equal(after.frozenEpisodes, 0);
  assert.equal(after.keyframeRecoveries, 0);
  assert.equal(after.maxPendingMs, 0);
  assert.equal(after.pendingMs, 0);
  assert.equal(gate.state, "idle");

  // reset 后票据继续从 4 开始，不回卷到 1。
  const next = gate.beginFrame(false);
  assert.equal(next.ticket, 4);
});

// pendingMs 只反映当前在途帧，没有在途帧时固定为 0。
test("pendingMs 反映当前在途时长", () => {
  const { clock, advance } = fakeClock();
  const gate = new ScreenRenderGate(clock);

  const first = gate.beginFrame(false);
  advance(25);
  assert.equal(gate.stats.pendingMs, 25);
  gate.frameRendered(first.ticket);
  assert.equal(gate.stats.pendingMs, 0);
});

test("多帧流水线模式允许并发在途到 maxInFlight，满载后才冻结", () => {
  const { clock, advance } = fakeClock();
  const gate = new ScreenRenderGate(clock, 3);

  const t1 = gate.beginFrame(true);
  advance(16);
  const t2 = gate.beginFrame(false);
  advance(16);
  const t3 = gate.beginFrame(false);
  assert.equal(t1.admit, true);
  assert.equal(t2.admit, true);
  assert.equal(t3.admit, true);
  assert.equal(gate.inFlightCount, 3);
  assert.equal(gate.state, "pending");

  // 第 4 帧超出流水线深度才丢弃并切冻结。
  const blocked = gate.beginFrame(false);
  assert.equal(blocked.admit, false);
  assert.equal(blocked.requestKeyframe, true);
  assert.equal(gate.state, "frozen");

  // 关键帧恢复后清旧在途并放行新帧。
  const recovery = gate.beginFrame(true);
  assert.equal(recovery.admit, true);
  assert.equal(gate.inFlightCount, 1);
  gate.frameRendered(t1.ticket); // 旧票据忽略
  assert.equal(gate.inFlightCount, 1);
  gate.frameRendered(recovery.ticket);
  assert.equal(gate.inFlightCount, 0);
  assert.equal(gate.state, "idle");
});
