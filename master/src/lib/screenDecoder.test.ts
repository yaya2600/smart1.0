// H.264 Annex-B → codec 字符串的锁定测试。
//
// 为什么必须测：S7 实测两条编码路径输出的 profile 不同（AMD 硬件 High=100，
// MF 软件 Main=77），codec 字符串写死会让其中一条路径的 VideoDecoder 直接
// 抛 NotSupportedError。这里锁定「从 SPS 解析」的解析规则。
//
// 运行：node --experimental-strip-types --test src/lib/screenDecoder.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import { ScreenDecoder, buildAvcCodecString } from "./screenDecoder.ts";

/**
 * 用十进制数组构造字节序列，避免测试里满屏 0x。
 */
function bytes(...values: number[]): Uint8Array {
  return Uint8Array.from(values);
}

// 4 字节起始码 + SPS：profile_idc=100(0x64)、constraints=0x00、level_idc=40(0x28)。
// 这正是 AMD 硬件编码器的典型输出（High Profile 4.0）。
test("四字节起始码的 High Profile SPS", () => {
  const data = bytes(0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28);
  assert.equal(buildAvcCodecString(data), "avc1.640028");
});

// 3 字节起始码 + Main Profile（77=0x4d）、constraints=0x40、level=30(0x1e)。
// MF 软件 MFT 的典型输出。
test("三字节起始码的 Main Profile SPS", () => {
  const data = bytes(0x00, 0x00, 0x01, 0x67, 0x4d, 0x40, 0x1e);
  assert.equal(buildAvcCodecString(data), "avc1.4d401e");
});

// 只有 IDR 切片（NAL 类型 5），没有 SPS：必须返回 null，等下一个关键帧。
test("没有 SPS 时返回 null", () => {
  const data = bytes(0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00);
  assert.equal(buildAvcCodecString(data), null);
});

// SPS 只到 profile_idc 就截断：字段不全，不能瞎猜。
test("SPS 字段截断时返回 null", () => {
  const data = bytes(0x00, 0x00, 0x01, 0x67, 0x64);
  assert.equal(buildAvcCodecString(data), null);
});

// 关键帧访问单元里 SPS 前面常有 AUD / SEI：必须继续往后找，不能提前放弃。
test("SPS 前有其它 NAL 时仍能找到", () => {
  const data = bytes(
    0x00, 0x00, 0x00, 0x01, 0x09, 0xf0, // AUD（NAL 类型 9）
    0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x33, // SPS，level 51
  );
  assert.equal(buildAvcCodecString(data), "avc1.640033");
});

// 空输入不能崩：现场首帧可能是空负载。
test("空负载返回 null", () => {
  assert.equal(buildAvcCodecString(bytes()), null);
});

// 未 configure 时提交帧必须静默丢弃：页面在首个关键帧到达前会不停送帧，
// 此时抛异常会打断整个接收循环。
test("未配置时 decode 静默丢弃", () => {
  const frames: string[] = [];
  const errors: string[] = [];
  const decoder = new ScreenDecoder(
    () => frames.push("frame"),
    (message) => errors.push(message),
  );
  decoder.decode(bytes(0x00, 0x00, 0x00, 0x01, 0x65, 0x88), true);
  assert.deepEqual(frames, []);
  assert.deepEqual(errors, []);
  assert.equal(decoder.codecString, null);
  assert.equal(decoder.queueSize, 0);
  decoder.close();
});
