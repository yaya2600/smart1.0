// 单轮耗时字段测试：确认 endedAtMs 能持久化、非法值降级、旧缓存仍然可用。
// 单独成文件是为了不改动已接近 300 行的 aiChatState.test.ts。
import assert from "node:assert/strict";
import { test } from "node:test";
import { AI_CHAT_STORAGE_VERSION, parseAiChat, serializeAiChat } from "./aiChatState.ts";
import type { AiConversation, ChatTurn } from "./aiChatState.ts";

/** 构造一轮已结束的对话；结束时间由调用方决定。 */
function makeTurn(endedAtMs: number | null): ChatTurn {
  return {
    id: "turn-1",
    runId: "run-1",
    instruction: "看看磁盘",
    startedAtMs: 1_700_000_000_000,
    endedAtMs,
    state: {
      status: "done",
      text: "看完了",
      reasoning: "",
      output: "看完了",
      error: null,
      tools: [],
      lastSeq: 3,
      resyncNotice: null,
    },
    transportError: null,
  };
}

/** 构造只包一轮对话的会话，便于直接走序列化 → 解析。 */
function makeConversation(turn: ChatTurn): AiConversation {
  return {
    id: "conversation-1",
    sessionId: "session-1",
    title: "看磁盘",
    input: "",
    queue: [],
    turns: [turn],
    provider: "deepseek",
    model: "deepseek-chat",
    createdAtMs: 1_700_000_000_000,
    updatedAtMs: 1_700_000_010_000,
  };
}

test("结束时间能随对话一起保存并恢复", () => {
  const conversation = makeConversation(makeTurn(1_700_000_009_250));
  const restored = parseAiChat(serializeAiChat(conversation.id, [conversation]));
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.conversations[0].turns[0].endedAtMs, 1_700_000_009_250);
});

test("执行中的轮次结束时间为 null，原样保留", () => {
  const conversation = makeConversation(makeTurn(null));
  const restored = parseAiChat(serializeAiChat(conversation.id, [conversation]));
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.conversations[0].turns[0].endedAtMs, null);
});

test("非法结束时间降级为 null，历史本身不丢", () => {
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "conversation-1",
    conversations: [{ ...makeConversation(makeTurn(null)), turns: [{ ...makeTurn(null), endedAtMs: -5 }] }],
  });
  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.conversations[0].turns.length, 1);
  assert.equal(restored.conversations[0].turns[0].endedAtMs, null);
});

test("旧缓存没有该字段时按 null 处理", () => {
  const legacyTurn = { ...makeTurn(null) } as Record<string, unknown>;
  delete legacyTurn.endedAtMs;
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "conversation-1",
    conversations: [{ ...makeConversation(makeTurn(null)), turns: [legacyTurn] }],
  });
  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.conversations[0].turns[0].endedAtMs, null);
  assert.equal(restored.conversations[0].turns[0].state.text, "看完了");
});
