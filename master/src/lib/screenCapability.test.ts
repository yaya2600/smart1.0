//! 屏幕能力判定的单元测试。
//!
//! 锁定「只有 Specter 能接 2590」这条契约：一旦新增支持家族，
//! 这里必须先改测试再改实现，避免屏幕页把 2590 发给不认识的 agent。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenCapability.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { screenStreamUnavailableReason, supportsScreenStream } from "./screenCapability.ts";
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
