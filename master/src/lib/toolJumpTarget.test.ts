//! AI 工具轨迹跳转目标提取与面板宽度档位切换单测（WP-2.2）。
//! 运行：node --experimental-strip-types --test src/lib/toolJumpTarget.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import { extractToolSessionTarget } from "./toolJumpTarget.ts";
import {
  AI_PANEL_ACTIVITY_HEIGHT_EXPANDED,
  AI_PANEL_COMFORT_WIDTH,
  AI_PANEL_DEFAULT_STATE,
  AI_PANEL_DEFAULT_WIDTH,
  AI_PANEL_STORAGE_KEY,
  loadAiPanelState,
  nextAiPanelWidth,
} from "./panel.ts";

test("AI_PANEL_DEFAULT_STATE：首次启动默认收起，把宽度留给主工作区", () => {
  assert.equal(AI_PANEL_DEFAULT_STATE.open, false);
  assert.equal(AI_PANEL_STORAGE_KEY, "ui.aiPanel.v3");
});

test("loadAiPanelState：从 v2 迁移时保留宽度与活动条高度，但默认收起面板", () => {
  const store = new Map<string, string>([
    [
      "ui.aiPanel.v2",
      JSON.stringify({
        open: true,
        fullscreen: true,
        width: 380,
        activityHeight: AI_PANEL_ACTIVITY_HEIGHT_EXPANDED,
      }),
    ],
  ]);
  const prevWindow = (globalThis as { window?: unknown }).window;
  (globalThis as { window?: unknown }).window = {
    localStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, val: string) => {
        store.set(key, val);
      },
    },
  };
  try {
    const migrated = loadAiPanelState();
    assert.equal(migrated.open, false);
    assert.equal(migrated.fullscreen, false);
    assert.equal(migrated.width, 380);
    assert.equal(migrated.activityHeight, AI_PANEL_ACTIVITY_HEIGHT_EXPANDED);
  } finally {
    if (prevWindow === undefined) {
      delete (globalThis as { window?: unknown }).window;
    } else {
      (globalThis as { window?: unknown }).window = prevWindow;
    }
  }
});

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
