//! RDP 帧协议与音频头边界校验单测：防止零宽高矩形或越界音频参数在 Tauri Channel 回调里抛异常。
//! 运行：node --experimental-strip-types --test src/lib/rdpGuards.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  FRAME_HEADER_LEN,
  MSG_TYPE_FRAME,
  RECT_FORMAT_RGBA,
  RECT_HEADER_LEN,
  parseFrameUpdate,
} from "../components/remote/rdp/frameProtocol.ts";
import {
  MAX_AUDIO_CHANNELS,
  MAX_AUDIO_SAMPLE_RATE_HZ,
  MIN_AUDIO_CHANNELS,
  MIN_AUDIO_SAMPLE_RATE_HZ,
  parseWaveHeader,
} from "../components/remote/rdp/rdpAudio.ts";
import {
  resolveDomKeyCode,
  shouldPassThroughIme,
} from "../components/remote/rdp/rdpKeyMap.ts";

/** 构造一条带单个矩形的帧二进制消息，便于测试边界值。 */
function buildFrameBuffer(opts: {
  width: number;
  height: number;
  rectX: number;
  rectY: number;
  rectW: number;
  rectH: number;
}): ArrayBuffer {
  const payloadLen = opts.rectW * opts.rectH * 4;
  const buf = new ArrayBuffer(FRAME_HEADER_LEN + RECT_HEADER_LEN + payloadLen);
  const view = new DataView(buf);
  view.setUint8(0, MSG_TYPE_FRAME);
  view.setUint16(2, 1, true);
  view.setUint16(4, opts.width, true);
  view.setUint16(6, opts.height, true);
  view.setBigUint64(8, 1n, true);
  view.setUint16(FRAME_HEADER_LEN, opts.rectX, true);
  view.setUint16(FRAME_HEADER_LEN + 2, opts.rectY, true);
  view.setUint16(FRAME_HEADER_LEN + 4, opts.rectW, true);
  view.setUint16(FRAME_HEADER_LEN + 6, opts.rectH, true);
  view.setUint8(FRAME_HEADER_LEN + 8, RECT_FORMAT_RGBA);
  view.setUint32(FRAME_HEADER_LEN + 10, payloadLen, true);
  return buf;
}

/** 构造 8 字节小端音频块头。 */
function buildWaveHeader(rate: number, channels: number, bits: number): Uint8Array {
  const buf = new ArrayBuffer(8);
  const view = new DataView(buf);
  view.setUint32(0, rate, true);
  view.setUint16(4, channels, true);
  view.setUint16(6, bits, true);
  return new Uint8Array(buf);
}

test("parseFrameUpdate：合法矩形正常解析", () => {
  const buf = buildFrameBuffer({ width: 100, height: 80, rectX: 10, rectY: 20, rectW: 4, rectH: 3 });
  const parsed = parseFrameUpdate(buf);
  if (parsed === null) throw new Error("合法帧不应返回 null");
  assert.equal(parsed.width, 100);
  assert.equal(parsed.height, 80);
  assert.equal(parsed.rects.length, 1);
  assert.equal(parsed.rects[0]?.payload.byteLength, 4 * 3 * 4);
});

test("parseFrameUpdate：拒绝零宽高帧、零宽高矩形与越界矩形", () => {
  assert.equal(
    parseFrameUpdate(buildFrameBuffer({ width: 0, height: 80, rectX: 0, rectY: 0, rectW: 1, rectH: 1 })),
    null,
  );
  assert.equal(
    parseFrameUpdate(buildFrameBuffer({ width: 100, height: 0, rectX: 0, rectY: 0, rectW: 1, rectH: 1 })),
    null,
  );
  assert.equal(
    parseFrameUpdate(buildFrameBuffer({ width: 100, height: 80, rectX: 0, rectY: 0, rectW: 0, rectH: 10 })),
    null,
  );
  assert.equal(
    parseFrameUpdate(buildFrameBuffer({ width: 100, height: 80, rectX: 0, rectY: 0, rectW: 10, rectH: 0 })),
    null,
  );
  assert.equal(
    parseFrameUpdate(buildFrameBuffer({ width: 100, height: 80, rectX: 95, rectY: 0, rectW: 10, rectH: 5 })),
    null,
  );
  assert.equal(
    parseFrameUpdate(buildFrameBuffer({ width: 100, height: 80, rectX: 0, rectY: 75, rectW: 5, rectH: 10 })),
    null,
  );
});

test("parseWaveHeader：合法采样率与声道数放行，越界值一律拒收", () => {
  assert.deepEqual(parseWaveHeader(buildWaveHeader(48_000, 2, 16)), {
    rate: 48_000,
    channels: 2,
    bits: 16,
  });
  assert.deepEqual(parseWaveHeader(buildWaveHeader(MIN_AUDIO_SAMPLE_RATE_HZ, MIN_AUDIO_CHANNELS, 16)), {
    rate: MIN_AUDIO_SAMPLE_RATE_HZ,
    channels: MIN_AUDIO_CHANNELS,
    bits: 16,
  });
  assert.deepEqual(parseWaveHeader(buildWaveHeader(MAX_AUDIO_SAMPLE_RATE_HZ, MAX_AUDIO_CHANNELS, 16)), {
    rate: MAX_AUDIO_SAMPLE_RATE_HZ,
    channels: MAX_AUDIO_CHANNELS,
    bits: 16,
  });

  assert.equal(parseWaveHeader(new Uint8Array(7)), null);
  assert.equal(parseWaveHeader(buildWaveHeader(0, 2, 16)), null);
  assert.equal(parseWaveHeader(buildWaveHeader(MIN_AUDIO_SAMPLE_RATE_HZ - 1, 2, 16)), null);
  assert.equal(parseWaveHeader(buildWaveHeader(MAX_AUDIO_SAMPLE_RATE_HZ + 1, 2, 16)), null);
  assert.equal(parseWaveHeader(buildWaveHeader(48_000, 0, 16)), null);
  assert.equal(parseWaveHeader(buildWaveHeader(48_000, MAX_AUDIO_CHANNELS + 1, 16)), null);
});

test("W8: resolveDomKeyCode 补全导航键与 F1-F12，shouldPassThroughIme 放行 IME 组合输入", () => {
  assert.equal(resolveDomKeyCode({ code: "", key: "ArrowUp", location: 0 }), "ArrowUp");
  assert.equal(resolveDomKeyCode({ code: "", key: "Delete", location: 0 }), "Delete");
  assert.equal(resolveDomKeyCode({ code: "", key: "Home", location: 0 }), "Home");
  assert.equal(resolveDomKeyCode({ code: "", key: "End", location: 0 }), "End");
  assert.equal(resolveDomKeyCode({ code: "", key: "PageDown", location: 0 }), "PageDown");
  assert.equal(resolveDomKeyCode({ code: "", key: "F5", location: 0 }), "F5");
  assert.equal(resolveDomKeyCode({ code: "", key: "F12", location: 0 }), "F12");
  assert.equal(resolveDomKeyCode({ code: "", key: "F13", location: 0 }), "");

  assert.equal(shouldPassThroughIme({ isComposing: true, key: "a" }), true);
  assert.equal(shouldPassThroughIme({ isComposing: false, key: "Process" }), true);
  assert.equal(shouldPassThroughIme({ isComposing: false, key: "a", keyCode: 229 }), true);
  // 中文输入法开启时非组合态物理键与 Ctrl/Meta/Alt 快捷键不得被吞掉。
  assert.equal(
    shouldPassThroughIme({ isComposing: false, key: "Process", keyCode: 229, code: "KeyV", ctrlKey: true }),
    false,
  );
  assert.equal(
    shouldPassThroughIme({ isComposing: true, key: "Process", keyCode: 229, code: "KeyC", ctrlKey: true }),
    false,
  );
  assert.equal(
    shouldPassThroughIme({ isComposing: false, key: "Process", keyCode: 229, code: "KeyA" }),
    false,
  );
  assert.equal(shouldPassThroughIme({ isComposing: false, key: "a", keyCode: 65, code: "KeyA" }), false);
});
