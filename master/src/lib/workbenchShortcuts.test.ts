//! 工作台键盘快捷键单测：锁定循环、直达、关闭与输入控件放行规则。
//! 运行：node --experimental-strip-types --test src/lib/workbenchShortcuts.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  matchWorkbenchShortcut,
  nextTabKey,
  type WorkbenchShortcutContext,
} from "./workbenchShortcuts.ts";

/** 构造工作台打开、焦点在普通容器上的快捷键上下文。 */
function ctx(patch: Partial<WorkbenchShortcutContext> = {}): WorkbenchShortcutContext {
  return {
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    metaKey: false,
    key: "",
    dockOpen: true,
    tabCount: 3,
    targetTagName: "DIV",
    targetIsContentEditable: false,
    targetIsXtermTextarea: false,
    ...patch,
  };
}

test("matchWorkbenchShortcut：Ctrl+Tab / Ctrl+Shift+Tab 循环切换标签", () => {
  assert.deepEqual(
    matchWorkbenchShortcut(ctx({ ctrlKey: true, key: "Tab" })),
    { kind: "cycle", delta: 1 },
  );
  assert.deepEqual(
    matchWorkbenchShortcut(ctx({ ctrlKey: true, shiftKey: true, key: "Tab" })),
    { kind: "cycle", delta: -1 },
  );
});

test("matchWorkbenchShortcut：Ctrl+W 关闭当前标签", () => {
  assert.deepEqual(
    matchWorkbenchShortcut(ctx({ ctrlKey: true, key: "w" })),
    { kind: "close-active" },
  );
  assert.deepEqual(
    matchWorkbenchShortcut(ctx({ ctrlKey: true, key: "W" })),
    { kind: "close-active" },
  );
  // Ctrl+Shift+W 不接管，保留给浏览器/外部快捷键。
  assert.equal(
    matchWorkbenchShortcut(ctx({ ctrlKey: true, shiftKey: true, key: "W" })),
    null,
  );
});

test("matchWorkbenchShortcut：Alt+1…9 直达已有标签，越界不触发", () => {
  assert.deepEqual(
    matchWorkbenchShortcut(ctx({ altKey: true, key: "2" })),
    { kind: "select-index", index: 1 },
  );
  assert.deepEqual(
    matchWorkbenchShortcut(ctx({ altKey: true, key: "3" })),
    { kind: "select-index", index: 2 },
  );
  assert.equal(matchWorkbenchShortcut(ctx({ altKey: true, key: "4" })), null);
  assert.equal(matchWorkbenchShortcut(ctx({ altKey: true, key: "0" })), null);
  assert.equal(
    matchWorkbenchShortcut(ctx({ altKey: true, ctrlKey: true, key: "1" })),
    null,
  );
});

test("matchWorkbenchShortcut：坞关闭、无标签与可编辑焦点全部放行", () => {
  assert.equal(matchWorkbenchShortcut(ctx({ dockOpen: false, ctrlKey: true, key: "Tab" })), null);
  assert.equal(matchWorkbenchShortcut(ctx({ tabCount: 0, ctrlKey: true, key: "Tab" })), null);
  for (const tag of ["INPUT", "TEXTAREA", "SELECT"]) {
    assert.equal(
      matchWorkbenchShortcut(ctx({ targetTagName: tag, ctrlKey: true, key: "Tab" })),
      null,
    );
  }
  assert.equal(
    matchWorkbenchShortcut(ctx({ targetIsContentEditable: true, ctrlKey: true, key: "w" })),
    null,
  );
  assert.equal(
    matchWorkbenchShortcut(ctx({ targetIsXtermTextarea: true, ctrlKey: true, key: "Tab" })),
    null,
  );
});

test("matchWorkbenchShortcut：普通 Win 键冲突组合不匹配", () => {
  assert.equal(matchWorkbenchShortcut(ctx({ key: "Tab" })), null);
  assert.equal(
    matchWorkbenchShortcut(ctx({ ctrlKey: true, altKey: true, key: "Tab" })),
    null,
  );
  assert.equal(matchWorkbenchShortcut(ctx({ metaKey: true, ctrlKey: true, key: "w" })), null);
});

test("nextTabKey：循环前后翻页，当前键缺失时回落首尾", () => {
  const keys = ["a-1", "s-2", "a-3"];
  assert.equal(nextTabKey(keys, "a-1", 1), "s-2");
  assert.equal(nextTabKey(keys, "a-3", 1), "a-1");
  assert.equal(nextTabKey(keys, "a-1", -1), "a-3");
  assert.equal(nextTabKey(keys, "missing", 1), "a-1");
  assert.equal(nextTabKey(keys, "missing", -1), "a-3");
  assert.equal(nextTabKey([], "a-1", 1), null);
});
