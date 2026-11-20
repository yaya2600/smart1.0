//! 屏幕能力判定的单元测试。
//!
//! 锁定「只有 Specter 能接 2590」这条契约：一旦新增支持家族，
//! 这里必须先改测试再改实现，避免屏幕页把 2590 发给不认识的 agent。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenCapability.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  clipboardUnavailableReason,
  screenStreamUnavailableReason,
  supportsClipboard,
  supportsScreenInput,
  supportsScreenStream,
} from "./screenCapability.ts";
import type { AgentKind } from "./sessionTypes.ts";

test("Specter 支持实时屏幕流", () => {
  assert.equal(supportsScreenStream("Specter"), true);
  assert.equal(screenStreamUnavailableReason("Specter"), null);
});

test("Archon / Demon / Phantom 不支持实时屏幕流", () => {
  const unsupported: AgentKind[] = ["Archon", "Demon", "Phantom"];
  for (const agent of unsupported) {
    assert.equal(supportsScreenStream(agent), false, `${agent} 不应被判定为支持 2590`);
    // 原因必须能直接展示，不能是空串
    assert.ok((screenStreamUnavailableReason(agent) ?? "").length > 0, `${agent} 缺少提示文案`);
  }
});

test("Archon 的提示明确指出只有单张截图", () => {
  const reason = screenStreamUnavailableReason("Archon") ?? "";
  assert.match(reason, /2510/);
  assert.match(reason, /截图/);
});

test("Specter / Phantom 支持 2600 键鼠注入", () => {
  assert.equal(supportsScreenInput("Specter"), true);
  assert.equal(supportsScreenInput("Phantom"), true);
});

test("Archon / Demon 没有 2600 输入通道", () => {
  assert.equal(supportsScreenInput("Archon"), false);
  assert.equal(supportsScreenInput("Demon"), false);
});

test("推流能力与输入能力互不替代：Phantom 只能输入不能推流", () => {
  // Phantom 没有 2590，但已经实现 XTest + uinput 注入；两处判定必须分开，
  // 否则屏幕页会把「不能出画面」误当成「不能控制」。
  assert.equal(supportsScreenStream("Phantom"), false);
  assert.equal(supportsScreenInput("Phantom"), true);
});
test("Specter / Phantom 支持 2610 剪切板", () => {
  assert.equal(supportsClipboard("Specter"), true);
  assert.equal(supportsClipboard("Phantom"), true);
  assert.equal(clipboardUnavailableReason("Specter"), null);
  assert.equal(clipboardUnavailableReason("Phantom"), null);
});

test("Archon / Demon 没有 2610，且提示文案非空", () => {
  const unsupported: AgentKind[] = ["Archon", "Demon"];
  for (const agent of unsupported) {
    assert.equal(supportsClipboard(agent), false, `${agent} 不应被判定为支持 2610`);
    assert.ok((clipboardUnavailableReason(agent) ?? "").length > 0, `${agent} 缺少提示文案`);
  }
});

test("剪切板能力与推流能力独立：Phantom 能读写剪切板但不能推流", () => {
  assert.equal(supportsScreenStream("Phantom"), false);
  assert.equal(supportsClipboard("Phantom"), true);
});
