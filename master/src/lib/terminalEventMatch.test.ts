//! Agent 终端事件匹配单测（WP-1.3）。
//! 运行：node --experimental-strip-types --test src/lib/terminalEventMatch.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import { matchesAgentOutputEvent, normalizeAgentIdKey } from "./terminalEventMatch.ts";

test("normalizeAgentIdKey：去空白、剥 0x 前缀并转小写", () => {
  assert.equal(normalizeAgentIdKey(" 0x0000ABCD "), "0000abcd");
  assert.equal(normalizeAgentIdKey("DEADBEEF"), "deadbeef");
  assert.equal(normalizeAgentIdKey(""), "");
});

test("matchesAgentOutputEvent：仅命中目标 agent 的 AgentResponse 返回 true", () => {
  assert.equal(
    matchesAgentOutputEvent({ type: "AgentResponse", demon_id: "0000001A", output: "ok" }, "0x0000001a"),
    true,
  );
  // 其他 agent 的回执必须忽略
  assert.equal(
    matchesAgentOutputEvent({ type: "AgentResponse", demon_id: "0000001B", output: "ok" }, "0000001a"),
    false,
  );
  // 非 AgentResponse 事件（如心跳/监听器信封）不触发终端拉取
  assert.equal(
    matchesAgentOutputEvent({ Head: { Event: 7 }, Body: { Info: { AgentID: "0000001a" } } }, "0000001a"),
    false,
  );
  // 空 agentId 或非法载荷安全返回 false
  assert.equal(matchesAgentOutputEvent({ type: "AgentResponse", demon_id: "0000001a" }, ""), false);
  assert.equal(matchesAgentOutputEvent(null, "0000001a"), false);
});
