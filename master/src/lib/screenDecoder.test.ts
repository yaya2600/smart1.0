// H.264 Annex-B → WebCodecs 解码封装的锁定测试。
//
// 为什么必须测：S7 实测两条编码路径输出的 profile 不同（AMD 硬件 High=100，
// MF 软件 Main=77），codec 字符串写死会让其中一条路径的 VideoDecoder 直接
// 抛 NotSupportedError。这里锁定「从 SPS 解析」的解析规则，以及 M2/U4 引入的
// reset 重配、分辨率变化恢复和关键帧请求回调。
//
// 运行：node --experimental-strip-types --test src/lib/screenDecoder.test.ts

import test from "node:test";
import assert from "node:assert/strict";

import { ScreenDecoder, buildAvcCodecString, formatCodecLabel } from "./screenDecoder.ts";
import type { KeyframeRequestReason } from "./screenDecoder.ts";

/**
 * 用十进制数组构造字节序列，避免测试里满屏 0x。
 */
function bytes(...values: number[]): Uint8Array {
  return Uint8Array.from(values);
}

/**
 * Node 里没有 WebCodecs 的 EncodedVideoChunk 构造器。
 *
 * ScreenDecoder.decode() 会 new 一个块对象交给底层解码器，因此测试必须提供
 * 最小占位实现；它只记录参数，不参与任何真实解码。
 */
class FakeEncodedVideoChunk {
  /** 帧类型：关键帧或增量帧。 */
  readonly type: string;
  /** 解码时间戳，单位微秒。 */
  readonly timestamp: number;
  /** Annex-B 负载。 */
  readonly data: Uint8Array;

  constructor(init: { type: string; timestamp: number; data: Uint8Array }) {
    this.type = init.type;
    this.timestamp = init.timestamp;
    this.data = init.data;
  }
}

// 在模块加载阶段挂到全局，测试结束后不再恢复：本文件只跑解码器用例。
Object.defineProperty(globalThis, "EncodedVideoChunk", {
  value: FakeEncodedVideoChunk,
  configurable: true,
  writable: true,
});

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
    0x00,
    0x00,
    0x00,
    0x01,
    0x09,
    0xf0, // AUD（NAL 类型 9）
    0x00,
    0x00,
    0x01,
    0x67,
    0x64,
    0x00,
    0x33, // SPS，level 51
  );
  assert.equal(buildAvcCodecString(data), "avc1.640033");
});

// 空输入不能崩：现场首帧可能是空负载。
test("空负载返回 null", () => {
  assert.equal(buildAvcCodecString(bytes()), null);
});

/**
 * 假解码器：Node 没有 WebCodecs，用它记录 configure / reset 调用。
 *
 * `failHardware = true` 时，带 `prefer-hardware` 的配置直接抛异常，
 * 用来验证「硬解不可用 → 一次性降级到 auto」的分支。
 */
class FakeVideoDecoder {
  /** 全部构造出来的实例，按创建顺序排列。 */
  static instances: FakeVideoDecoder[] = [];
  /** 最近一次构造出来的实例，供单实例断言读取。 */
  static last: FakeVideoDecoder | null = null;
  /** 是否模拟「硬件解码配置被拒绝」。 */
  static failHardware = false;

  /** 测试间重置静态状态。 */
  static resetAll(): void {
    FakeVideoDecoder.instances = [];
    FakeVideoDecoder.last = null;
    FakeVideoDecoder.failHardware = false;
  }

  /** 构造时传入的回调，由用例主动触发 output / error。 */
  init: VideoDecoderInit;
  /** 依次收到的 configure 参数。 */
  configs: VideoDecoderConfig[] = [];
  /** 收到的解码块数量。 */
  decodedChunks: unknown[] = [];
  /** reset() 被调用的次数。 */
  resetCount = 0;
  /** close() 被调用的次数。 */
  closeCount = 0;
  /** 接口要求的最小状态字段。 */
  state: "unconfigured" | "configured" | "closed" = "unconfigured";
  /** 接口要求的最小队列字段。 */
  decodeQueueSize = 0;

  constructor(init: VideoDecoderInit) {
    this.init = init;
    FakeVideoDecoder.instances.push(this);
    FakeVideoDecoder.last = this;
  }

  configure(config: VideoDecoderConfig): void {
    if (FakeVideoDecoder.failHardware && config.hardwareAcceleration === "prefer-hardware") {
      throw new Error("hardware decode unsupported");
    }
    this.configs.push(config);
    this.state = "configured";
  }

  decode(chunk: unknown): void {
    this.decodedChunks.push(chunk);
    this.decodeQueueSize += 1;
  }

  reset(): void {
    this.resetCount += 1;
    this.state = "unconfigured";
    this.decodeQueueSize = 0;
  }

  close(): void {
    this.closeCount += 1;
    this.state = "closed";
  }

  /** 模拟解码器吐出一帧；尺寸单位为像素。 */
  emitFrame(displayWidth: number, displayHeight: number): void {
    const frame = {
      displayWidth,
      displayHeight,
      close: () => {},
    } as unknown as VideoFrame;
    this.init.output(frame);
  }

  /** 模拟解码器异步报错。 */
  emitError(error: DOMException): void {
    this.init.error(error);
  }
}

/** 构造一个带 SPS 的关键帧（High Profile 4.0）。 */
function keyframeWithSps(): Uint8Array {
  return bytes(0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x28);
}

/** 构造一个 Main Profile 的关键帧，用于触发 codec 变化。 */
function keyframeWithMainProfile(): Uint8Array {
  return bytes(0x00, 0x00, 0x00, 0x01, 0x67, 0x4d, 0x40, 0x1e);
}

/** 构造被测解码器，并收集回调结果。 */
function createDecoder() {
  const frames: Array<{ width: number; height: number }> = [];
  const errors: string[] = [];
  const keyframeRequests: KeyframeRequestReason[] = [];
  const decoder = new ScreenDecoder(
    (frame) => frames.push({ width: frame.displayWidth, height: frame.displayHeight }),
    (message) => errors.push(message),
    (init) => new FakeVideoDecoder(init) as unknown as VideoDecoder,
    (reason) => keyframeRequests.push(reason),
  );
  return { decoder, frames, errors, keyframeRequests };
}

// 未 configure 时提交帧必须静默丢弃：页面在首个关键帧到达前会不停送帧，
// 此时抛异常会打断整个接收循环。
test("未配置时 decode 静默丢弃", () => {
  FakeVideoDecoder.resetAll();
  const { decoder, frames, errors } = createDecoder();
  assert.equal(decoder.decode(bytes(0x00, 0x00, 0x00, 0x01, 0x65, 0x88), true), false);
  assert.deepEqual(frames, []);
  assert.deepEqual(errors, []);
  assert.equal(decoder.codecString, null);
  assert.equal(decoder.queueSize, 0);
  decoder.close();
});

// 默认策略必须是硬件解码：第一次 configure 就带 prefer-hardware。
test("默认向浏览器请求硬件解码", () => {
  FakeVideoDecoder.resetAll();
  const { decoder } = createDecoder();
  assert.equal(decoder.decodeAcceleration, "hardware");
  assert.equal(decoder.configureFromKeyframe(keyframeWithSps()), true);
  const fake = FakeVideoDecoder.last;
  if (fake === null) throw new Error("解码器没有被构造");
  assert.equal(fake.configs[0]?.hardwareAcceleration, "prefer-hardware");
  assert.equal(fake.configs[0]?.codec, "avc1.640028");
  assert.deepEqual(fake.configs[0]?.colorSpace, {
    primaries: "bt709",
    transfer: "bt709",
    matrix: "bt709",
    fullRange: false,
  });
  assert.equal(decoder.decodeAcceleration, "hardware");
  decoder.close();
});

// 配置成功后 decode 必须返回 true：调用方据此得知「已提交，等 output 回调」。
test("配置成功后 decode 提交并返回 true", () => {
  FakeVideoDecoder.resetAll();
  const { decoder } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  const fake = FakeVideoDecoder.last;
  if (fake === null) throw new Error("解码器没有被构造");
  assert.equal(decoder.decode(bytes(0x00, 0x00, 0x00, 0x01, 0x65, 0x88), true), true);
  assert.equal(fake.decodedChunks.length, 1);
  decoder.close();
});

// 硬解配置被拒绝时必须自动降级一次，且之后不再反复要求硬解。
test("硬解配置被拒绝时降级到自动选择", () => {
  FakeVideoDecoder.resetAll();
  FakeVideoDecoder.failHardware = true;
  try {
    const { decoder } = createDecoder();
    assert.equal(decoder.configureFromKeyframe(keyframeWithSps()), true);
    const fake = FakeVideoDecoder.last;
    if (fake === null) throw new Error("解码器没有被构造");
    assert.equal(fake.configs.length, 1);
    assert.equal(fake.configs[0]?.hardwareAcceleration, "no-preference");
    assert.equal(decoder.decodeAcceleration, "auto");
    decoder.close();
  } finally {
    FakeVideoDecoder.failHardware = false;
  }
});

// reset() 必须把解码器打回未配置状态：codec 清空、旧实例收到 reset + close，
// 且此时提交帧只能返回 false，绝不能继续喂旧解码器。
test("reset 清空配置并停止接收帧", () => {
  FakeVideoDecoder.resetAll();
  const { decoder } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  const fake = FakeVideoDecoder.last;
  if (fake === null) throw new Error("解码器没有被构造");

  decoder.reset("recovery");

  assert.equal(fake.resetCount, 1);
  assert.equal(fake.closeCount, 1);
  assert.equal(decoder.codecString, null);
  assert.equal(decoder.queueSize, 0);
  assert.equal(decoder.decode(bytes(0x00, 0x00, 0x00, 0x01, 0x65, 0x88), false), false);
  // reset 本身不请求关键帧：由触发方明确原因后自行请求，避免重复。
  assert.equal(FakeVideoDecoder.instances.length, 1);
  decoder.close();
});

// reset() 之后的下一个关键帧必须新建解码器并重新 configure，
// 这是丢包恢复 / 花屏恢复的唯一路径。
test("reset 后由下一个关键帧重建解码器", () => {
  FakeVideoDecoder.resetAll();
  const { decoder, errors } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  decoder.reset("render-freeze");
  assert.equal(decoder.configureFromKeyframe(keyframeWithSps()), true);

  assert.equal(FakeVideoDecoder.instances.length, 2);
  const rebuilt = FakeVideoDecoder.last;
  if (rebuilt === null) throw new Error("解码器没有被重建");
  assert.equal(rebuilt.configs.length, 1);
  assert.equal(rebuilt.configs[0]?.codec, "avc1.640028");
  assert.deepEqual(errors, []);
  decoder.close();
});

// 编码参数变化（硬编切软编）必须自动 reset 后重建，且只重建一次，
// 否则每个关键帧都会抖动出一对新实例。
test("codec 变化自动 reset 并只重建一次", () => {
  FakeVideoDecoder.resetAll();
  const { decoder } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  const first = FakeVideoDecoder.last;
  if (first === null) throw new Error("解码器没有被构造");

  assert.equal(decoder.configureFromKeyframe(keyframeWithMainProfile()), true);

  assert.equal(first.resetCount, 1);
  assert.equal(first.closeCount, 1);
  assert.equal(FakeVideoDecoder.instances.length, 2);
  const second = FakeVideoDecoder.last;
  if (second === null) throw new Error("解码器没有被重建");
  assert.equal(second.configs[0]?.codec, "avc1.4d401e");
  assert.equal(decoder.codecString, "avc1.4d401e");
  decoder.close();
});

// codec 没变时（每个 GOP 都带 SPS）必须复用现有实例，不能反复重建。
test("codec 相同时复用现有解码器", () => {
  FakeVideoDecoder.resetAll();
  const { decoder } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  decoder.configureFromKeyframe(keyframeWithSps());
  decoder.configureFromKeyframe(keyframeWithSps());
  assert.equal(FakeVideoDecoder.instances.length, 1);
  assert.equal(FakeVideoDecoder.last?.configs.length, 1);
  decoder.close();
});

// 解码器报错意味着参考链已断：必须降级到 auto 并请求 recovery 关键帧。
test("解码错误触发 recovery 关键帧请求", () => {
  FakeVideoDecoder.resetAll();
  const { decoder, errors, keyframeRequests } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  const fake = FakeVideoDecoder.last;
  if (fake === null) throw new Error("解码器没有被构造");

  fake.emitError(new DOMException("decode boom", "EncodingError"));

  assert.equal(errors.length, 1);
  assert.match(errors[0] ?? "", /decode boom/);
  assert.deepEqual(keyframeRequests, ["recovery"]);
  assert.equal(decoder.decodeAcceleration, "auto");
  assert.equal(decoder.codecString, null);
  decoder.close();
});

// 分辨率变化：新尺寸首帧先交付给页面，再 reset 解码器并请求新关键帧，
// 避免旧尺寸参考帧继续污染后续解码。
test("分辨率变化触发 reset 并请求 resolution 关键帧", () => {
  FakeVideoDecoder.resetAll();
  const { decoder, frames, keyframeRequests } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  const fake = FakeVideoDecoder.last;
  if (fake === null) throw new Error("解码器没有被构造");

  fake.emitFrame(1920, 1080);
  assert.deepEqual(frames, [{ width: 1920, height: 1080 }]);
  assert.equal(fake.resetCount, 0);
  assert.deepEqual(keyframeRequests, []);

  fake.emitFrame(1280, 720);
  assert.deepEqual(frames, [
    { width: 1920, height: 1080 },
    { width: 1280, height: 720 },
  ]);
  assert.equal(fake.resetCount, 1);
  assert.deepEqual(keyframeRequests, ["resolution"]);
  assert.equal(decoder.codecString, null);
  decoder.close();
});

// 尺寸未知（0）时不能误判成分辨率变化：某些平台首帧拿不到 displayWidth。
test("尺寸为 0 时不触发分辨率 reset", () => {
  FakeVideoDecoder.resetAll();
  const { decoder, keyframeRequests } = createDecoder();
  decoder.configureFromKeyframe(keyframeWithSps());
  const fake = FakeVideoDecoder.last;
  if (fake === null) throw new Error("解码器没有被构造");

  fake.emitFrame(0, 0);
  fake.emitFrame(1280, 720);
  fake.emitFrame(1280, 720);

  assert.equal(fake.resetCount, 0);
  assert.deepEqual(keyframeRequests, []);
  decoder.close();
});

test("formatCodecLabel 将 avc1 字符串转为人类可读 H.264 文案", () => {
  assert.equal(formatCodecLabel("avc1.640032"), "H.264 High@5.0");
  assert.equal(formatCodecLabel("avc1.4d401e"), "H.264 Main@3.0");
  assert.equal(formatCodecLabel("avc1.42e01f"), "H.264 Baseline@3.1");
  assert.equal(formatCodecLabel("vp09.00.10.08"), "vp09.00.10.08");
  assert.equal(formatCodecLabel(null), "--");
});
