//! 2600 输入通道语义层的单元测试：坐标、滚轮、VK 表与按键记账。
//!
//! 这些换算错了不会报错，只会让目标端出现「点偏一点」「滚反方向」
//! 「松手后按键粘住」这类难查的现场问题，因此逐条锁定。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenInputKeys.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { INPUT_BATCH_MAX_EVENTS, INPUT_WHEEL_UNIT } from "./screenInput.ts";
import {
  INPUT_WHEEL_MAX_STEPS,
  InputTracker,
  codeToVk,
  normalizeCoord,
  normalizeWheel,
  releaseAllBatches,
} from "./screenInputKeys.ts";

test("normalizeCoord 把首尾像素映射到 0 与 65535", () => {
  assert.equal(normalizeCoord(0, 100), 0);
  // 分母是 size-1，最后一个像素正好落在 65535，不会溢出到画布外
  assert.equal(normalizeCoord(99, 100), 65535);
  // 中点四舍五入
  assert.equal(normalizeCoord(50, 101), 32768);
});

test("normalizeCoord 对越界值与退化尺寸做保护", () => {
  assert.equal(normalizeCoord(-10, 100), 0);
  assert.equal(normalizeCoord(5000, 100), 65535);
  // 画布尺寸 ≤1 时返回 0，避免除零产生 NaN 写进 u16
  assert.equal(normalizeCoord(0, 1), 0);
  assert.equal(normalizeCoord(0, 0), 0);
  assert.equal(normalizeCoord(Number.NaN, 100), 0);
  assert.equal(normalizeCoord(10, Number.NaN), 0);
});

test("normalizeWheel 符号取反：DOM 向下 = 协议负", () => {
  assert.equal(normalizeWheel(100), -INPUT_WHEEL_UNIT);
  assert.equal(normalizeWheel(-100), INPUT_WHEEL_UNIT);
  // 0 不产生事件，调用方据此跳过
  assert.equal(normalizeWheel(0), 0);
});

test("normalizeWheel 不足一格按一格，超过上限截断", () => {
  // 触控板常见 1..3 像素的小增量也要能滚起来
  assert.equal(normalizeWheel(1), -INPUT_WHEEL_UNIT);
  assert.equal(normalizeWheel(-1), INPUT_WHEEL_UNIT);
  // 长滑一次最多 20 格，防止一条事件推成上千格
  assert.equal(normalizeWheel(10000), -INPUT_WHEEL_MAX_STEPS * INPUT_WHEEL_UNIT);
  assert.equal(normalizeWheel(-10000), INPUT_WHEEL_MAX_STEPS * INPUT_WHEEL_UNIT);
  // 250 像素 ≈ 2.5 格，四舍五入到 3 格
  assert.equal(normalizeWheel(250), -3 * INPUT_WHEEL_UNIT);
});

test("codeToVk 覆盖字母、数字、小键盘与功能键", () => {
  assert.equal(codeToVk("KeyA"), 0x41);
  assert.equal(codeToVk("KeyZ"), 0x5a);
  assert.equal(codeToVk("Digit0"), 0x30);
  assert.equal(codeToVk("Digit9"), 0x39);
  assert.equal(codeToVk("Numpad0"), 0x60);
  assert.equal(codeToVk("Numpad9"), 0x69);
  assert.equal(codeToVk("F1"), 0x70);
  assert.equal(codeToVk("F12"), 0x7b);
});

test("codeToVk 覆盖方向键、编辑键与修饰键", () => {
  assert.equal(codeToVk("ArrowLeft"), 0x25);
  assert.equal(codeToVk("ArrowDown"), 0x28);
  assert.equal(codeToVk("Enter"), 0x0d);
  assert.equal(codeToVk("Backspace"), 0x08);
  assert.equal(codeToVk("Tab"), 0x09);
  assert.equal(codeToVk("Escape"), 0x1b);
  // 左右修饰键必须分开，否则目标端会把 Shift 状态锁死
  assert.equal(codeToVk("ShiftLeft"), 0xa0);
  assert.equal(codeToVk("ShiftRight"), 0xa1);
  assert.equal(codeToVk("ControlLeft"), 0xa2);
  assert.equal(codeToVk("ControlRight"), 0xa3);
  assert.equal(codeToVk("AltLeft"), 0xa4);
  assert.equal(codeToVk("MetaLeft"), 0x5b);
});

test("codeToVk 对未收录的键返回 null", () => {
  assert.equal(codeToVk("Unidentified"), null);
  assert.equal(codeToVk("IntlRo"), null);
  assert.equal(codeToVk(""), null);
});

test("InputTracker 对重复按下只认第一次", () => {
  const tracker = new InputTracker();
  assert.equal(tracker.keyDown(0x41), true);
  // 同一次按下被浏览器重复上报时不能发第二条 keydown
  assert.equal(tracker.keyDown(0x41), false);
  assert.equal(tracker.keyUp(0x41), true);
  assert.equal(tracker.keyUp(0x41), false);
  assert.equal(tracker.hasPressed(), false);
  // vk=0 不是合法键码，直接忽略
  assert.equal(tracker.keyDown(0), false);
});

test("releaseAllEvents 先按 VK 升序释放键盘，再按按钮升序释放鼠标", () => {
  const tracker = new InputTracker();
  // 故意乱序登记：回车先于 A，右键先于左键
  tracker.keyDown(0x0d);
  tracker.keyDown(0x41);
  tracker.buttonDown(3);
  tracker.buttonDown(1);
  assert.equal(tracker.hasPressed(), true);

  const events = tracker.releaseAllEvents();
  assert.deepEqual(events, [
    { kind: "key", vk: 0x0d, down: false },
    { kind: "key", vk: 0x41, down: false },
    { kind: "button", button: 1, down: false },
    { kind: "button", button: 3, down: false },
  ]);
  // 释放后记账必须清空，否则下一次释放会重复发送
  assert.equal(tracker.hasPressed(), false);
  assert.deepEqual(tracker.releaseAllEvents(), []);
});

test("releaseAllBatches 在没有任何按下键时返回空数组", () => {
  const tracker = new InputTracker();
  assert.deepEqual(releaseAllBatches(1, tracker), []);
});

test("releaseAllBatches 超过 32 条时拆批，序号连续递增", () => {
  const tracker = new InputTracker();
  // 按住 40 个不同的键：单批装不下，必须切成 32 + 8
  for (let vk = 0x41; vk < 0x41 + 40; vk += 1) {
    tracker.keyDown(vk);
  }
  const batches = releaseAllBatches(7, tracker);
  assert.equal(batches.length, 2);
  assert.equal(batches[0].seq, 7);
  assert.equal(batches[1].seq, 8);
  // 批次头第 5 字节是事件条数
  assert.equal(batches[0].bytes[4], INPUT_BATCH_MAX_EVENTS);
  assert.equal(batches[1].bytes[4], 8);
  // 首批第一条事件就是 VK 最小的 0x41
  assert.deepEqual(Array.from(batches[0].bytes.slice(5, 9)), [0x04, 0x00, 0x41, 0x00]);
  // 发完即清空，重复调用不会重复抬起
  assert.equal(tracker.hasPressed(), false);
});
