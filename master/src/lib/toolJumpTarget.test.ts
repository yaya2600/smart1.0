//! AI 工具轨迹跳转目标提取与面板宽度档位切换单测（WP-2.2）。
//! 运行：node --experimental-strip-types --test src/lib/toolJumpTarget.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import { extractToolSessionTarget } from "./toolJumpTarget.ts";
import { AI_PANEL_COMFORT_WIDTH, AI_PANEL_DEFAULT_WIDTH, nextAiPanelWidth } from "./panel.ts";

test("nextAiPanelWidth：在 240px 默认档与 380px 舒适档之间切换", () => {
  assert.equal(nextAiPanelWidth(AI_PANEL_DEFAULT_WIDTH), AI_PANEL_COMFORT_WIDTH);
  assert.equal(nextAiPanelWidth(AI_PANEL_COMFORT_WIDTH), AI_PANEL_DEFAULT_WIDTH);
  assert.equal(nextAiPanelWidth(280), AI_PANEL_COMFORT_WIDTH);
  assert.equal(nextAiPanelWidth(420), AI_PANEL_DEFAULT_WIDTH);
});

test("extractToolSessionTarget：识别 remote_* 回执中的 sessionId 与 agent_* 入参中的 agentId", () => {
  assert.deepEqual(
    extractToolSessionTarget({
      name: "remote_ssh_open",
      input: { targetId: 3 },
      content: JSON.stringify({ sessionId: 12, host: "10.0.0.5" }),
    }),
    { kind: "session", sessionId: 12 },
  );

  assert.deepEqual(
    extractToolSessionTarget({
      name: "agent_exec",
      input: { agent_id: "00001234", command: "whoami" },
      content: "root",
    }),
    { kind: "agent", agentId: "00001234" },
  );

  // 无会话标识的工具返回 null
  assert.equal(
    extractToolSessionTarget({
      name: "memory_search",
      input: { query: "ports" },
      content: "[]",
    }),
    null,
  );
});
