import assert from "node:assert/strict";
import test from "node:test";
import {
  DEFAULT_SSH_FONT_SIZE,
  MAX_SSH_FONT_SIZE,
  MIN_SSH_FONT_SIZE,
  clampSshFontSize,
  findTerminalMatches,
  findWebLinksInLine,
  shouldHandleDockFullscreenShortcut,
  stepMatchIndex,
  stepSshFontSize,
} from "./sshTerminalInteraction.ts";

test("stepSshFontSize 缩放上下界与复原默认值", () => {
  assert.equal(stepSshFontSize(13, 1), 14);
  assert.equal(stepSshFontSize(13, -1), 12);
  assert.equal(stepSshFontSize(18, 0), DEFAULT_SSH_FONT_SIZE);
  assert.equal(clampSshFontSize(5), MIN_SSH_FONT_SIZE);
  assert.equal(clampSshFontSize(99), MAX_SSH_FONT_SIZE);
  assert.equal(clampSshFontSize(Number.NaN), DEFAULT_SSH_FONT_SIZE);
});

test("findTerminalMatches 支持大小写不敏感与同行多命中", () => {
  const lines = ["root@host:~# error: foo ERROR", "ok line", "another Error here"];
  const matches = findTerminalMatches(lines, "error");
  assert.deepEqual(matches, [
    { row: 0, col: 13, length: 5 },
    { row: 0, col: 24, length: 5 },
    { row: 2, col: 8, length: 5 },
  ]);
  assert.deepEqual(findTerminalMatches(lines, "   "), []);
});

test("stepMatchIndex 正确循环前翻与后翻", () => {
  assert.equal(stepMatchIndex(0, -1, "next"), -1);
  assert.equal(stepMatchIndex(3, -1, "next"), 0);
  assert.equal(stepMatchIndex(3, -1, "prev"), 2);
  assert.equal(stepMatchIndex(3, 2, "next"), 0);
  assert.equal(stepMatchIndex(3, 0, "prev"), 2);
});

test("findWebLinksInLine 提取 URL 并剥离尾随标点", () => {
  const line = "Visit https://example.com/path?a=1, or (http://10.0.0.1:8080/ui).";
  assert.deepEqual(findWebLinksInLine(line), [
    { text: "https://example.com/path?a=1", startCol: 7, endCol: 34 },
    { text: "http://10.0.0.1:8080/ui", startCol: 41, endCol: 63 },
  ]);
});

test("W16: shouldHandleDockFullscreenShortcut 校验坞开启、放行 xterm 与拦截 RDP", () => {
  const base = {
    ctrlKey: true,
    shiftKey: true,
    key: "F",
    dockOpen: true,
    targetTagName: "CANVAS",
    targetIsContentEditable: false,
    targetIsXtermTextarea: false,
  };
  assert.equal(shouldHandleDockFullscreenShortcut(base), true);
  // 坞关闭时不触发全屏。
  assert.equal(shouldHandleDockFullscreenShortcut({ ...base, dockOpen: false }), false);
  // SSH xterm 聚焦时放行给终端内搜索。
  assert.equal(
    shouldHandleDockFullscreenShortcut({
      ...base,
      targetTagName: "TEXTAREA",
      targetIsXtermTextarea: true,
    }),
    false,
  );
  // 普通输入框不触发。
  assert.equal(shouldHandleDockFullscreenShortcut({ ...base, targetTagName: "INPUT" }), false);
});
