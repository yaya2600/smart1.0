//! AI 面板持久化状态单测：宽度夹取、旧版迁移与全屏页签恢复。
//! 运行：node --experimental-strip-types --test src/lib/panel.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import {
  AI_PANEL_DEFAULT_STATE,
  AI_PANEL_DEFAULT_WIDTH,
  AI_PANEL_STORAGE_KEY,
  loadAiPanelState,
  saveAiPanelState,
} from "./panel.ts";

/** 内存版 localStorage；只实现面板状态用到的两个方法。 */
function makeStorage(initial: Record<string, string> = {}) {
  const store = new Map<string, string>(Object.entries(initial));
  return {
    store,
    getItem(key: string) {
      return store.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      store.set(key, value);
    },
  };
}

/** 在临时 window.localStorage 下执行回调，结束后恢复全局。 */
function withStorage<T>(storage: ReturnType<typeof makeStorage>, run: () => T): T {
  const g = globalThis as { window?: unknown };
  const previous = g.window;
  g.window = { localStorage: storage };
  try {
    return run();
  } finally {
    if (previous === undefined) delete g.window;
    else g.window = previous;
  }
}

test("默认状态包含对话页签且默认收起", () => {
  const storage = makeStorage();
  withStorage(storage, () => {
    const state = loadAiPanelState();
    assert.equal(state.open, false);
    assert.equal(state.activeTab, "chat");
    assert.equal(state.width, AI_PANEL_DEFAULT_WIDTH);
    assert.deepEqual(AI_PANEL_DEFAULT_STATE.activeTab, "chat");
  });
});

test("保存并恢复全屏页签，非法页签回落 chat", () => {
  const storage = makeStorage();
  withStorage(storage, () => {
    saveAiPanelState({ activeTab: "memory", fullscreen: true });
    const restored = loadAiPanelState();
    assert.equal(restored.activeTab, "memory");
    assert.equal(restored.fullscreen, true);
  });

  const invalid = makeStorage({
    [AI_PANEL_STORAGE_KEY]: JSON.stringify({ activeTab: "unknown", width: 300 }),
  });
  withStorage(invalid, () => {
    const restored = loadAiPanelState();
    assert.equal(restored.activeTab, "chat");
    assert.equal(restored.width, 300);
  });
});

test("旧版 v2 状态迁移保留宽度并回落对话页签", () => {
  const storage = makeStorage({
    "ui.aiPanel.v2": JSON.stringify({ width: 420, activityHeight: 160, open: true }),
  });
  withStorage(storage, () => {
    const state = loadAiPanelState();
    assert.equal(state.width, 420);
    assert.equal(state.open, false);
    assert.equal(state.activityHeight, 160);
    assert.equal(state.activeTab, "chat");
  });
});
