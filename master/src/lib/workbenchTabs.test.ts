//! 工作台标签模型的单元测试：锁定三种协议的二级标签集合、夹取规则与文案映射。
//! 运行：node --experimental-strip-types --test src/lib/workbenchTabs.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  clampSubTab,
  filterVisibleRemoteSessions,
  parseWorkbenchTabKey,
  protocolLabel,
  pruneDismissedSessionIds,
  resolveAgentTabAfterClose,
  resolveSelectedSessionId,
  sessionLabel,
  shouldAutoCloseDock,
  subTabsFor,
  type SubTabId,
} from "./workbenchTabs.ts";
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

test("parseWorkbenchTabKey：正确区分 Agent 与 SSH/RDP 会话键", () => {
  assert.deepEqual(parseWorkbenchTabKey("a-deadbeef"), { kind: "agent", id: "deadbeef" });
  assert.deepEqual(parseWorkbenchTabKey("s-42"), { kind: "session", sessionId: 42 });
  assert.equal(parseWorkbenchTabKey("a-"), null);
  assert.equal(parseWorkbenchTabKey("s-abc"), null);
  assert.equal(parseWorkbenchTabKey("other"), null);
});

test("resolveAgentTabAfterClose：关最后一个 Agent 只返 null，留给工作台切回存活远程会话", () => {
  const two = [
    { id: "a1", host: "WIN-1" },
    { id: "a2", host: "WIN-2" },
  ];
  // 关非当前项：保持原选中态不动
  assert.equal(resolveAgentTabAfterClose(two, "a1", "a2"), "a1");
  // 关当前项且还有别的 Agent：回落到最后一个剩余 Agent
  assert.equal(resolveAgentTabAfterClose(two, "a2", "a2"), "a1");
  // 关最后一个 Agent：返 null（不直接关坞，由 Workbench 判断是否还有存活 SSH/RDP）
  assert.equal(resolveAgentTabAfterClose([{ id: "a1", host: "WIN-1" }], "a1", "a1"), null);
});

test("shouldAutoCloseDock：仅在活跃、已同步、非建连、无待选且零标签时收起", () => {
  const base = {
    active: true,
    connecting: false,
    synced: true,
    tabCount: 0,
    pendingSessionId: null,
  };
  assert.equal(shouldAutoCloseDock(base), true);
  // 还有存活远程会话时绝不收起
  assert.equal(shouldAutoCloseDock({ ...base, tabCount: 1 }), false);
  // 首份快照尚未同步回来时不收起
  assert.equal(shouldAutoCloseDock({ ...base, synced: false }), false);
  // 新建会话 id 尚未落地时不收起
  assert.equal(shouldAutoCloseDock({ ...base, pendingSessionId: 7 }), false);
  // 隐藏态不重复触发
  assert.equal(shouldAutoCloseDock({ ...base, active: false }), false);
  // 连接中不收起
  assert.equal(shouldAutoCloseDock({ ...base, connecting: true }), false);
});

test("resolveSelectedSessionId（W11）：开第 2 个远程会话在快照落地前绝不回退到第 1 个页签", () => {
  const s1 = session({ sessionId: 1, host: "10.0.0.1" });
  const s2 = session({ sessionId: 2, host: "10.0.0.2" });

  // 会话 2 已创建但快照只含 [1]：必须保住 selectedId=2 与 pendingSelectId=2
  assert.deepEqual(
    resolveSelectedSessionId({ sessions: [s1], selectedId: 2, pendingSelectId: 2 }),
    { selectedId: 2, pendingSelectId: 2 },
  );

  // 快照到达 [1, 2]：锁定到 2 并清空 pendingSelectId
  assert.deepEqual(
    resolveSelectedSessionId({ sessions: [s1, s2], selectedId: 2, pendingSelectId: 2 }),
    { selectedId: 2, pendingSelectId: null },
  );

  // 正常关闭当前选中会话 2 后无待选：平滑回落到 1
  assert.deepEqual(
    resolveSelectedSessionId({ sessions: [s1], selectedId: 2, pendingSelectId: null }),
    { selectedId: 1, pendingSelectId: null },
  );
});

test("filterVisibleRemoteSessions & pruneDismissedSessionIds（W13）：乐观关闭防闪回并自动回收集合", () => {
  const s1 = session({ sessionId: 1, state: "ready" });
  const s2 = session({ sessionId: 2, state: "ready" });
  const s3Closed = session({ sessionId: 3, state: "closed" });
  const dismissed = new Set<number>([2]);

  // 关闭 RPC 在途期间收到仍含 s2=ready 的旧快照：被 dismissed 挡住不闪回
  const visible = filterVisibleRemoteSessions([s1, s2, s3Closed], dismissed);
  assert.deepEqual(
    visible.map((item) => item.sessionId),
    [1],
  );

  // 后端彻底回收 s2 后，dismissed 自动清掉 s2 防止内存累积
  pruneDismissedSessionIds(dismissed, [s1]);
  assert.equal(dismissed.has(2), false);
});
