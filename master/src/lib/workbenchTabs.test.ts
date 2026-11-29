//! 工作台标签模型的单元测试：锁定三种协议的二级标签集合、夹取规则与文案映射。
//! 运行：node --experimental-strip-types --test src/lib/workbenchTabs.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { clampSubTab, protocolLabel, sessionLabel, subTabsFor, type SubTabId } from "./workbenchTabs.ts";
import type { RemoteSessionInfo } from "./remoteApi.ts";

/** 造一条最小会话快照，字段只填断言会读到的部分。 */
function session(patch: Partial<RemoteSessionInfo> = {}): RemoteSessionInfo {
  return {
    sessionId: 1,
    protocol: "ssh",
    host: "10.0.0.8",
    port: 22,
    title: "",
    state: "ready",
    startedAtMs: 0,
    ...patch,
  };
}

test("agent 四个二级标签按终端、桌面、文件、进程排序", () => {
  assert.deepEqual(
    subTabsFor("agent").map((tab) => tab.id),
    ["terminal", "screen", "files", "process"],
  );
});

test("ssh 只有终端与文件两个二级标签", () => {
  assert.deepEqual(
    subTabsFor("ssh").map((tab) => tab.id),
    ["terminal", "files"],
  );
});

test("rdp 没有二级标签，画面占满", () => {
  assert.deepEqual(subTabsFor("rdp"), []);
});

test("clampSubTab：协议仍支持该标签时保持不变", () => {
  assert.equal(clampSubTab("ssh", "files"), "files");
  assert.equal(clampSubTab("agent", "process"), "process");
});

test("clampSubTab：换到不支持的协议时退回首个标签", () => {
  assert.equal(clampSubTab("ssh", "process"), "terminal");
  assert.equal(clampSubTab("agent", null), "terminal");
});

test("clampSubTab：rdp 永远返回 null", () => {
  const wanted: SubTabId = "files";
  assert.equal(clampSubTab("rdp", wanted), null);
  assert.equal(clampSubTab("rdp", null), null);
});

test("协议角标固定三种写法", () => {
  assert.equal(protocolLabel("agent"), "AGENT");
  assert.equal(protocolLabel("ssh"), "SSH");
  assert.equal(protocolLabel("rdp"), "RDP");
});

test("sessionLabel：标签只显示主机地址，不带端口与标题", () => {
  assert.equal(sessionLabel(session({ title: "生产库" })), "10.0.0.8");
  assert.equal(sessionLabel(session({ title: "   ", port: 3389 })), "10.0.0.8");
});
