//! payloadFormat / payloadActions 的单元测试：锁定展示格式化与构建请求体。
//!
//! 这些行为无法靠类型检查发现：字节单位换算错会让 1 MB 显示成 1000 KB，
//! agent 前缀识别错会把 Specter 载荷标成 Demon，请求体多带一个 `sleep: undefined`
//! 又会让 teamserver 的 serde 反序列化失败。
//!
//! 运行：node --experimental-strip-types --test src/lib/payloadFormat.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  archLabel,
  formatBytes,
  formatLabel,
  jobStatusLabel,
  payloadAgentFromName,
  payloadAgentLabel,
} from "./payloadFormat.ts";
import { buildPayloadBody } from "./payloadActions.ts";

test("formatBytes 按 1024 进制换算并保留一位小数", () => {
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(1023), "1023 B");
  assert.equal(formatBytes(1024), "1.0 KB");
  assert.equal(formatBytes(1536), "1.5 KB");
  assert.equal(formatBytes(1024 * 1024), "1.0 MB");
  assert.equal(formatBytes(150 * 1024 * 1024), "150 MB");
});

test("formatBytes 对空值与非法值返回占位符", () => {
  assert.equal(formatBytes(null), "—");
  assert.equal(formatBytes(-1), "—");
  assert.equal(formatBytes(Number.NaN), "—");
});

test("payloadAgentFromName 按文件名前缀识别 agent", () => {
  assert.equal(payloadAgentFromName("demon.x64.exe"), "demon");
  assert.equal(payloadAgentFromName("Archon.x86.dll"), "archon");
  assert.equal(payloadAgentFromName("phantom.x64.exe"), "phantom");
  assert.equal(payloadAgentFromName("specter.x64.exe"), "specter");
  assert.equal(payloadAgentFromName("unknown.x64.exe"), null);
  assert.equal(payloadAgentLabel("unknown.x64.exe"), "未知");
});

test("archLabel / formatLabel 输出界面文案", () => {
  assert.equal(archLabel("x64"), "x64 · 64 位");
  assert.equal(archLabel("x86"), "x86 · 32 位");
  assert.equal(archLabel("arm64"), "arm64");
  assert.equal(formatLabel("exe"), "EXE");
  assert.equal(formatLabel(""), "—");
});

test("jobStatusLabel 区分四态", () => {
  assert.deepEqual(jobStatusLabel("pending"), { label: "排队中", tone: "idle" });
  assert.deepEqual(jobStatusLabel("running"), { label: "正在编译", tone: "idle" });
  assert.deepEqual(jobStatusLabel("done"), { label: "构建完成", tone: "ok" });
  assert.deepEqual(jobStatusLabel("error"), { label: "构建失败", tone: "bad" });
});

test("buildPayloadBody 只在显式提供时发送可选字段", () => {
  const minimal = buildPayloadBody({
    listener: "default",
    arch: "x64",
    format: "exe",
    agent: "demon",
  });
  assert.deepEqual(minimal, {
    listener: "default",
    arch: "x64",
    format: "exe",
    agent: "demon",
  });
  assert.equal("sleep" in minimal, false);
  assert.equal("amsi_etw" in minimal, false);

  const full = buildPayloadBody({
    listener: "default",
    arch: "x64",
    format: "exe",
    agent: "specter",
    sleep: 5,
    amsi_etw: "patch",
  });
  assert.deepEqual(full, {
    listener: "default",
    arch: "x64",
    format: "exe",
    agent: "specter",
    sleep: 5,
    amsi_etw: "patch",
  });

  // Specter 的 hwbp 已落地，前端不能再过滤掉该选项。
  const hwbp = buildPayloadBody({
    listener: "default",
    arch: "x64",
    format: "exe",
    agent: "specter",
    amsi_etw: "hwbp",
  });
  assert.equal(hwbp.amsi_etw, "hwbp");
});