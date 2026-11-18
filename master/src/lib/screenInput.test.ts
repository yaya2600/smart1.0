//! 2600 输入通道字节层的单元测试。
//!
//! 为什么必须逐字节断言：线上格式由 Rust 侧 `common/src/input/codec.rs`
//! 固定解析，前端多写/少写一个字节都会让整批事件被拒绝；而 tsc 只能
//! 检查类型，查不出字段顺序或字节宽度错误。
//!
//! 期望值不是拍脑袋写的，而是按 Rust 解码器的读取顺序手工推导：
//! `[seq u32][count u8][tag][载荷]`，多字节整数一律大端。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenInput.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  INPUT_BATCH_MAX_EVENTS,
  INPUT_COORD_MAX,
  INPUT_TEXT_MAX_BYTES,
  INPUT_WIRE,
  base64FromBytes,
  chunkInputEvents,
  encodeInputBatch,
  protocolButtonFromDom,
  splitTextEvents,
  type InputEvent,
} from "./screenInput.ts";

/** 把字节数组转成小写十六进制，断言失败时人眼可读。 */
function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(" ");
}

test("绝对移动：批次头 + 标签 1 + 大端坐标", () => {
  const bytes = encodeInputBatch(1, [{ kind: "move-abs", x: 0x1234, y: 0x5678 }]);
  // seq=1(count 前 4 字节) count=1 tag=1 x=0x1234 y=0x5678
  assert.equal(hex(bytes), "00 00 00 01 01 01 12 34 56 78");
});

test("键盘：标签 4 + u16 虚拟键码 + down 标志", () => {
  const bytes = encodeInputBatch(2, [{ kind: "key", vk: 0x41, down: true }]);
  assert.equal(hex(bytes), "00 00 00 02 01 04 00 41 01");
});

test("滚轮：标签 3 + i16，正数表示向上", () => {
  const bytes = encodeInputBatch(3, [{ kind: "wheel", delta: 120 }]);
  assert.equal(hex(bytes), "00 00 00 03 01 03 00 78");
  // 负增量按补码写：-120 = 0xff88
  const down = encodeInputBatch(3, [{ kind: "wheel", delta: -120 }]);
  assert.equal(hex(down), "00 00 00 03 01 03 ff 88");
});

test("鼠标键：标签 2 + 协议按钮号 + down 标志", () => {
  const bytes = encodeInputBatch(4, [
    { kind: "button", button: 2, down: true },
    { kind: "button", button: 2, down: false },
  ]);
  // count=2，两条事件连续排列
  assert.equal(hex(bytes), "00 00 00 04 02 02 02 01 02 02 00");
});

test("文本：标签 5 + u16 字节长度 + UTF-8 正文", () => {
  const bytes = encodeInputBatch(5, [{ kind: "text", text: "中" }]);
  // "中" 的 UTF-8 是 e4 b8 ad，长度 3
  assert.equal(hex(bytes), "00 00 00 05 01 05 00 03 e4 b8 ad");
});

test("多条事件共享一个批次头，事件顺序原样保留", () => {
  const events: InputEvent[] = [
    { kind: "move-abs", x: 0, y: 0 },
    { kind: "key", vk: 0x41, down: true },
    { kind: "key", vk: 0x41, down: false },
  ];
  const bytes = encodeInputBatch(0xffffffff, events);
  assert.equal(
    hex(bytes),
    "ff ff ff ff 03 01 00 00 00 00 04 00 41 01 04 00 41 00",
  );
});

test("空批次、超 32 条、非法序号一律抛 RangeError", () => {
  assert.throws(() => encodeInputBatch(1, []), RangeError);
  const tooMany: InputEvent[] = Array.from({ length: INPUT_BATCH_MAX_EVENTS + 1 }, () => ({
    kind: "wheel" as const,
    delta: 120,
  }));
  assert.throws(() => encodeInputBatch(1, tooMany), RangeError);
  // 序号是 u32：-1、小数、2^32 都不合法
  assert.throws(() => encodeInputBatch(-1, [{ kind: "wheel", delta: 120 }]), RangeError);
  assert.throws(() => encodeInputBatch(1.5, [{ kind: "wheel", delta: 120 }]), RangeError);
  assert.throws(
    () => encodeInputBatch(0x100000000, [{ kind: "wheel", delta: 120 }]),
    RangeError,
  );
});

test("空文本与超长文本都被拒绝", () => {
  assert.throws(() => encodeInputBatch(1, [{ kind: "text", text: "" }]), RangeError);
  // 65536 字节超过 u16 长度上限（65535）
  const tooLong = "a".repeat(INPUT_TEXT_MAX_BYTES + 1);
  assert.throws(() => encodeInputBatch(1, [{ kind: "text", text: tooLong }]), RangeError);
});

test("chunkInputEvents 按 32 条切批且保持顺序", () => {
  const events: InputEvent[] = Array.from({ length: 33 }, (_unused, index) => ({
    kind: "key" as const,
    vk: index,
    down: true,
  }));
  const chunks = chunkInputEvents(events);
  assert.equal(chunks.length, 2);
  assert.equal(chunks[0].length, 32);
  assert.equal(chunks[1].length, 1);
  // 顺序不能乱：首批第一条是 vk=0，末批唯一一条是 vk=32
  assert.deepEqual(chunks[0][0], { kind: "key", vk: 0, down: true });
  assert.deepEqual(chunks[1][0], { kind: "key", vk: 32, down: true });
  // 空输入切出空数组，调用方据此跳过发送
  assert.deepEqual(chunkInputEvents([]), []);
});

test("splitTextEvents 按字节上限切分，不破多字节字符", () => {
  // 每个汉字 3 字节：65535 / 3 = 21845 个字符正好用满，剩余 15 个字符另起一段
  const text = "中".repeat(21860);
  const events = splitTextEvents(text);
  assert.equal(events.length, 2);
  const first = events[0] as { kind: "text"; text: string };
  const second = events[1] as { kind: "text"; text: string };
  assert.equal(first.kind, "text");
  assert.equal([...first.text].length, 21845);
  assert.equal(new TextEncoder().encode(first.text).length, 21845 * 3);
  // 拼接回来必须与原文完全一致，不能丢字或出现乱码
  assert.equal(first.text + second.text, text);
  assert.equal(Array.from(second.text).length, 15);
});

test("splitTextEvents 对空串返回空数组", () => {
  assert.deepEqual(splitTextEvents(""), []);
});

test("DOM 按钮号显式映射到协议号（中键与右键不同号）", () => {
  // DOM: 0=左 1=中 2=右 3=X1 4=X2；协议: 1=左 2=右 3=中 4=X1 5=X2
  assert.equal(protocolButtonFromDom(0), 1);
  assert.equal(protocolButtonFromDom(1), 3);
  assert.equal(protocolButtonFromDom(2), 2);
  assert.equal(protocolButtonFromDom(3), 4);
  assert.equal(protocolButtonFromDom(4), 5);
  // 浏览器可能报 5 以上（厂商自定义键），一律忽略
  assert.equal(protocolButtonFromDom(5), null);
});

test("base64FromBytes 逐字节编码，不做 UTF-8 解释", () => {
  // 0x00 0xff 0x80 不是合法 UTF-8 文本，必须原样按字节编码
  const bytes = Uint8Array.from([0x00, 0xff, 0x80]);
  assert.equal(base64FromBytes(bytes), "AP+A");
  assert.equal(base64FromBytes(new Uint8Array(0)), "");
  // 与已知批次字节对拍：seq=1 单条移动的 base64
  const batch = encodeInputBatch(1, [{ kind: "move-abs", x: 0x1234, y: 0x5678 }]);
  assert.equal(atob(base64FromBytes(batch)).length, batch.length);
});

test("线上常量与 Rust 解码器保持一致", () => {
  assert.equal(INPUT_WIRE.tagMouseMoveAbs, 1);
  assert.equal(INPUT_WIRE.tagMouseButton, 2);
  assert.equal(INPUT_WIRE.tagWheel, 3);
  assert.equal(INPUT_WIRE.tagKey, 4);
  assert.equal(INPUT_WIRE.tagText, 5);
  assert.equal(INPUT_WIRE.headerBytes, 5);
  assert.equal(INPUT_WIRE.u16Mask, 0xffff);
  assert.equal(INPUT_COORD_MAX, 65535);
  assert.equal(INPUT_BATCH_MAX_EVENTS, 32);
});
