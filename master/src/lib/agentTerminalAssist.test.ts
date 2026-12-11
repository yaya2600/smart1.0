import assert from "node:assert/strict";
import test from "node:test";
import {
  OUTPUT_COLLAPSE_LINE_THRESHOLD,
  buildTerminalAiContextDetail,
  collapseOutputPreview,
  detectAgentPlatform,
  fuzzySearchHistory,
  pushTerminalHistory,
  shouldCollapseOutput,
  suggestAgentCommands,
} from "./agentTerminalAssist.ts";

test("detectAgentPlatform 准确区分 Phantom/Linux 与 Windows Agent", () => {
  assert.equal(detectAgentPlatform("Phantom", "Linux 6.1"), "linux");
  assert.equal(detectAgentPlatform("Specter", "Windows 11"), "windows");
  assert.equal(detectAgentPlatform("Archon", "Windows Server 2022"), "windows");
  assert.equal(detectAgentPlatform("", "Ubuntu 24.04"), "linux");
});

test("pushTerminalHistory 去重置顶并遵守上限", () => {
  const next = pushTerminalHistory(["whoami", "dir", "ipconfig"], "dir", 3);
  assert.deepEqual(next, ["dir", "whoami", "ipconfig"]);
  const capped = pushTerminalHistory(["a", "b", "c"], "d", 3);
  assert.deepEqual(capped, ["d", "a", "b"]);
});

test("suggestAgentCommands 合并历史与按平台词典，前缀命中优先", () => {
  const win = suggestAgentCommands("who", "windows", ["whoami /groups"], 5);
  assert.equal(win[0]?.command, "whoami /groups");
  assert.equal(win[0]?.source, "history");
  assert.ok(win.some((item) => item.command === "whoami /all"));
  assert.ok(!win.some((item) => item.command === "uname -a"));

  const lin = suggestAgentCommands("ss", "linux", [], 5);
  assert.ok(lin.some((item) => item.command === "ss -tulpn"));
});

test("fuzzySearchHistory 支持多词交集搜索", () => {
  const history = ["netstat -ano", "net localgroup administrators", "whoami /priv", "ipconfig /all"];
  assert.deepEqual(fuzzySearchHistory(history, "net admin"), ["net localgroup administrators"]);
  assert.deepEqual(fuzzySearchHistory(history, "WHOAMI"), ["whoami /priv"]);
});

test("shouldCollapseOutput 与 collapseOutputPreview 正确折叠长输出", () => {
  const shortText = "line1\nline2";
  assert.equal(shouldCollapseOutput(shortText), false);

  const lines = Array.from({ length: OUTPUT_COLLAPSE_LINE_THRESHOLD + 5 }, (_, i) => `L${i + 1}`);
  const longText = lines.join("\n");
  assert.equal(shouldCollapseOutput(longText), true);
  const { preview, hiddenLines } = collapseOutputPreview(longText);
  assert.equal(hiddenLines, lines.length - 6);
  assert.ok(preview.startsWith("L1\nL2"));
});

test("buildTerminalAiContextDetail 组装 log 类别载荷并保护超大文本", () => {
  const detail = buildTerminalAiContextDetail("A1B2C3D4", "root", "whoami");
  assert.equal(detail.kind, "log");
  assert.equal(detail.label, "终端输出 whoami (A1B2C3D4)");
  assert.equal(detail.payload.text, "root");
});
