// AI 对话持久化测试：验证切页/重启恢复所需的字段，并确保确认令牌不会落盘。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  AI_CHAT_STORAGE_VERSION,
  AI_CHAT_TURN_LIMIT,
  parseAiChat,
  serializeAiChat,
} from "./aiChatState.ts";
import type { ChatTurn } from "./aiChatState.ts";

/** 构造一轮最小对话；索引只用于区分 id 和时间。 */
function makeTurn(index: number, overrides: Partial<ChatTurn> = {}): ChatTurn {
  return {
    id: `turn-${index}`,
    runId: `run-${index}`,
    instruction: `指令 ${index}`,
    startedAtMs: 1_700_000_000_000 + index,
    state: {
      status: "done",
      text: `结果 ${index}`,
      output: `结果 ${index}`,
      error: null,
      pending: null,
      tools: [],
      lastSeq: index,
    },
    transportError: null,
    ...overrides,
  };
}

test("序列化保留会话、草稿和历史，但确认令牌绝不落盘", () => {
  const turn = makeTurn(1, {
    state: {
      status: "waiting_confirm",
      text: "准备删除",
      output: "",
      error: null,
      pending: {
        tool: "agent_exec",
        summary: "删除临时目录",
        risk: "critical",
        token: "secret-token-should-not-persist",
        expires_at_secs: 1_700_000_100,
        count: 1,
        items: [{ tool: "agent_exec", summary: "删除临时目录" }],
      },
      tools: [{ call_id: "call-1", name: "agent_exec", input: { command: "rm -rf /tmp/x" }, ok: null }],
      lastSeq: 7,
    },
  });

  const raw = serializeAiChat("session-abc", "下一条草稿", [turn]);
  assert.equal(raw.includes("secret-token-should-not-persist"), false);

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.version, AI_CHAT_STORAGE_VERSION);
  assert.equal(restored.sessionId, "session-abc");
  assert.equal(restored.input, "下一条草稿");
  assert.equal(restored.turns.length, 1);
  assert.equal(restored.turns[0].state.status, "waiting_confirm");
  assert.equal(restored.turns[0].state.pending, null);
  assert.equal(restored.turns[0].state.lastSeq, 7);
  assert.equal(restored.turns[0].state.tools[0].call_id, "call-1");
});

test("上次关闭时还没拿到 run id 的执行中轮次恢复为失败", () => {
  const raw = serializeAiChat("session-abc", "", [
    makeTurn(1, {
      runId: null,
      state: {
        status: "running",
        text: "",
        output: "",
        error: null,
        pending: null,
        tools: [],
        lastSeq: 0,
      },
    }),
  ]);

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.turns[0].state.status, "failed");
  assert.match(restored.turns[0].state.error ?? "", /重新发送/);
});

test("坏 JSON 或旧版本不会污染界面", () => {
  assert.equal(parseAiChat("{not-json"), null);
  assert.equal(parseAiChat(JSON.stringify({ version: 0, turns: [] })), null);
  assert.equal(parseAiChat(null), null);
});

test("历史超过上限时只保留最近的轮次", () => {
  const turns = Array.from({ length: AI_CHAT_TURN_LIMIT + 5 }, (_, index) => makeTurn(index));
  const restored = parseAiChat(serializeAiChat("session-abc", "", turns));
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.turns.length, AI_CHAT_TURN_LIMIT);
  assert.equal(restored.turns[0].id, "turn-5");
  assert.equal(restored.turns[restored.turns.length - 1].id, `turn-${AI_CHAT_TURN_LIMIT + 4}`);
});

test("单条轮次字段损坏时只丢弃该条", () => {
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    sessionId: "session-abc",
    input: "",
    turns: [
      { id: "broken", state: {} },
      makeTurn(1),
    ],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.deepEqual(restored.turns.map((turn) => turn.id), ["turn-1"]);
});