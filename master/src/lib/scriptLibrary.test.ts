// 脚本仓库数据层单测：解析容错、编码正确性与命令拼装。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  buildExecutionCommand,
  createScript,
  encodePowerShellCommand,
  executionCommandError,
  isWindowsSession,
  parseScripts,
  type ScriptRecord,
} from "./scriptLibrary.ts";

/** 构造一条测试用脚本，避免每个用例重复字段。 */
function sample(overrides: Partial<ScriptRecord> = {}): ScriptRecord {
  return {
    id: "script-1",
    name: "whoami",
    description: "",
    language: "powershell",
    content: "Write-Output ok",
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
    ...overrides,
  };
}

test("parseScripts 对空值与损坏 JSON 返回空数组", () => {
  assert.deepEqual(parseScripts(null), []);
  assert.deepEqual(parseScripts("not json"), []);
  assert.deepEqual(parseScripts('{"a":1}'), []);
});

test("parseScripts 丢弃结构不合法的记录并保留合法项", () => {
  const raw = JSON.stringify([
    sample(),
    { id: "bad", name: "x", content: "y", language: "python" },
    { id: 3, name: "x", content: "y", language: "cmd" },
  ]);
  const parsed = parseScripts(raw);
  assert.equal(parsed.length, 1);
  assert.equal(parsed[0].name, "whoami");
});

test("createScript 去掉首尾空白并统一换行", () => {
  const record = createScript(
    { name: "  test  ", description: " d ", language: "cmd", content: "a\r\nb" },
    new Date("2026-05-06T07:08:09.000Z"),
  );
  assert.equal(record.name, "test");
  assert.equal(record.description, "d");
  assert.equal(record.content, "a\nb");
  assert.equal(record.createdAt, "2026-05-06T07:08:09.000Z");
  assert.ok(record.id.startsWith("script-"));
});

test("PowerShell 编码为 UTF-16LE base64", () => {
  const encoded = encodePowerShellCommand("AB");
  const binary = atob(encoded);
  assert.equal(binary.length, 4);
  assert.deepEqual(
    [...binary].map((char) => char.charCodeAt(0)),
    [65, 0, 66, 0],
  );
});

test("PowerShell 命令使用 EncodedCommand 前缀", () => {
  const command = buildExecutionCommand(sample());
  assert.ok(command.startsWith("powershell -NoProfile -NonInteractive -EncodedCommand "));
  const encoded = command.slice(command.lastIndexOf(" ") + 1);
  assert.equal(atob(encoded).charCodeAt(0), "W".charCodeAt(0));
});

test("CMD 多行语句用 & 连接并忽略空行", () => {
  const command = buildExecutionCommand(sample({ language: "cmd", content: "whoami\n\n  hostname  \n" }));
  assert.equal(command, "whoami & hostname");
});
test("Windows 家族会话允许执行，Phantom/Linux 会话被禁用", () => {
  assert.equal(isWindowsSession({ agent: "Specter", os: "Windows 11 22631" }), true);
  assert.equal(isWindowsSession({ agent: "Archon", os: "Windows 10 19045" }), true);
  assert.equal(isWindowsSession({ agent: "Phantom", os: "Ubuntu 22.04" }), false);
  assert.equal(isWindowsSession({ agent: "Demon", os: "Linux 6.8" }), false);
});
test("超长命令行被拦截并给出拆分建议", () => {
  // 3000 个字符的 PowerShell 正文编码后约 8000 字符，必然越过上限
  const longCommand = buildExecutionCommand({
    language: "powershell",
    content: "A".repeat(3000),
  });
  const error = executionCommandError(longCommand);
  if (error === null) throw new Error("预期超长命令行被拦截");
  assert.match(error, /命令行上限/);
  assert.equal(executionCommandError("whoami"), null);
});
