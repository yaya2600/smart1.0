//! 屏幕底栏紧凑格式化单测：锁定 Mbps 折算与编解码短文案。
import assert from "node:assert/strict";
import test from "node:test";
import {
  formatBitrateCompact,
  formatEncodeCompact,
  formatEncodeDetail,
} from "./screenFooterFormat.ts";

test("formatBitrateCompact：小于 1000 显示 kbps，达到 1000 切 Mbps", () => {
  assert.equal(formatBitrateCompact(0), "0 kbps");
  assert.equal(formatBitrateCompact(480), "480 kbps");
  assert.equal(formatBitrateCompact(1000), "1.0 Mbps");
  assert.equal(formatBitrateCompact(9785), "9.8 Mbps");
});

test("formatEncodeCompact：压缩为单行短文案并保留 H.264 标识", () => {
  assert.equal(formatEncodeCompact("avc1.640033", "hardware", "硬件"), "H.264 硬件/硬件");
  assert.equal(formatEncodeCompact("avc1.4d0028", "software", "自动"), "H.264 软件/自动");
  assert.equal(formatEncodeCompact("avc1.640033", null, "硬件"), "H.264/硬件");
  assert.equal(formatEncodeCompact(null, null, "--"), "--");
});

test("formatEncodeDetail：保留完整 Profile@Level 供悬停提示", () => {
  assert.equal(formatEncodeDetail("avc1.640033", "hardware"), "H.264 硬件 (High@5.1)");
  assert.equal(formatEncodeDetail(null, "software"), "H.264 软件");
});
