//! 工作台焦点仓库单测（WP-2.1）。
//! 运行：node --experimental-strip-types --test src/lib/workbenchFocusStore.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import {
  focusToAttachedContext,
  getWorkbenchFocus,
  setWorkbenchFocus,
  subscribeWorkbenchFocus,
  workbenchFocusKey,
} from "./workbenchFocusStore.ts";

test("setWorkbenchFocus：值相同不重复通知，变更时即时广播并可复位", () => {
  setWorkbenchFocus({ kind: "none" });
  let hits = 0;
  const unsub = subscribeWorkbenchFocus(() => {
    hits += 1;
  });

  setWorkbenchFocus({ kind: "agent", agentId: "00001234", host: "WIN-A", subTab: "terminal" });
  assert.equal(hits, 1);
  assert.equal(getWorkbenchFocus().kind, "agent");

  // 写入等价焦点不应重复触发订阅
  setWorkbenchFocus({ kind: "agent", agentId: "00001234", host: "WIN-A", subTab: "terminal" });
  assert.equal(hits, 1);

  // 切到二级页签应触发
  setWorkbenchFocus({ kind: "agent", agentId: "00001234", host: "WIN-A", subTab: "files" });
  assert.equal(hits, 2);

  unsub();
  setWorkbenchFocus({ kind: "none" });
  assert.equal(hits, 2);
});

test("focusToAttachedContext：Agent / SSH / RDP 分别映射到 session / remote 并携带结构化 payload", () => {
  assert.equal(focusToAttachedContext({ kind: "none" }), null);

  const agentCtx = focusToAttachedContext({
    kind: "agent",
    agentId: "a1b2c3d4",
    host: "DC01",
    subTab: "screen",
  });
  assert.deepEqual(agentCtx, {
    kind: "session",
    label: "DC01 (a1b2c3d4)",
    payload: { protocol: "agent", agentId: "a1b2c3d4", host: "DC01", subTab: "screen" },
  });

  const sshCtx = focusToAttachedContext({
    kind: "ssh",
    sessionId: 9,
    host: "10.0.0.5",
    port: 22,
    subTab: "files",
  });
  assert.equal(sshCtx?.kind, "remote");
  assert.equal(sshCtx?.label, "SSH 10.0.0.5:22 (#9)");
  assert.deepEqual(sshCtx?.payload, {
    protocol: "ssh",
    sessionId: 9,
    host: "10.0.0.5",
    port: 22,
    subTab: "files",
  });

  const rdpCtx = focusToAttachedContext({
    kind: "rdp",
    sessionId: 12,
    host: "10.0.0.8",
    port: 3389,
  });
  assert.equal(rdpCtx?.kind, "remote");
  assert.equal(workbenchFocusKey({ kind: "rdp", sessionId: 12, host: "10.0.0.8", port: 3389 }), "rdp:12");
});
