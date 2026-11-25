// AI 对话持久化测试：验证多会话切换、切页/重启恢复与旧缓存状态降级。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  AI_CHAT_CONVERSATION_LIMIT,
  AI_CHAT_QUEUE_LIMIT,
  AI_CHAT_STORAGE_VERSION,
  AI_CHAT_TURN_LIMIT,
  parseAiChat,
  serializeAiChat,
  titleFromInstruction,
} from "./aiChatState.ts";
import type { AiConversation, ChatTurn } from "./aiChatState.ts";
import type { ChatRunState } from "./aiRunTypes.ts";

/** 构造一轮最小对话；索引只用于区分 id 和时间。 */
function makeTurn(index: number, overrides: Partial<ChatTurn> = {}): ChatTurn {
  return {
    id: `turn-${index}`,
    runId: `run-${index}`,
    instruction: `指令 ${index}`,
    startedAtMs: 1_700_000_000_000 + index,
    endedAtMs: null,
    state: {
      status: "done",
      text: `结果 ${index}`,
      // 思考流只在界面展示；测试数据默认不带。
      reasoning: "",
      output: `结果 ${index}`,
      error: null,
      tools: [],
      lastSeq: index,
      resyncNotice: null,
    },
    transportError: null,
    ...overrides,
  };
}

/** 构造一个独立会话；每个会话保留自己的 session_id、草稿与模型选择。 */
function makeConversation(index: number, overrides: Partial<AiConversation> = {}): AiConversation {
  return {
    id: `conversation-${index}`,
    sessionId: `session-${index}`,
    title: `会话 ${index}`,
    input: `草稿 ${index}`,
    queue: [],
    turns: [makeTurn(index)],
    provider: "deepseek",
    model: "deepseek-chat",
    createdAtMs: 1_700_000_000_000 + index * 1_000,
    updatedAtMs: 1_700_000_000_500 + index * 1_000,
    ...overrides,
  };
}

test("序列化保留会话、草稿、历史、供应商与模型", () => {
  const turn = makeTurn(1, {
    state: {
      status: "running",
      text: "准备执行",
      reasoning: "",
      output: "",
      error: null,
      tools: [{ call_id: "call-1", name: "agent_exec", input: { command: "rm -rf /tmp/x" }, ok: null }],
      lastSeq: 7,
      resyncNotice: null,
    },
  });
  const conversation = makeConversation(1, {
    sessionId: "session-abc",
    input: "下一条草稿",
    turns: [turn],
    provider: "claude",
    model: "claude-sonnet-4-5",
  });

  const raw = serializeAiChat(conversation.id, [conversation]);

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.version, AI_CHAT_STORAGE_VERSION);
  assert.equal(restored.activeId, "conversation-1");
  assert.equal(restored.conversations.length, 1);

  const saved = restored.conversations[0];
  assert.equal(saved.sessionId, "session-abc");
  assert.equal(saved.input, "下一条草稿");
  assert.equal(saved.provider, "claude");
  assert.equal(saved.model, "claude-sonnet-4-5");
  assert.equal(saved.turns.length, 1);
  assert.equal(saved.turns[0].state.status, "running");
  assert.equal(saved.turns[0].state.lastSeq, 7);
  assert.equal(saved.turns[0].state.tools[0].call_id, "call-1");
});

test("旧缓存里的确认状态降级为失败，历史不丢", () => {
  const turn = makeTurn(1);
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "conversation-1",
    conversations: [
      {
        ...makeConversation(1),
        turns: [{ ...turn, state: { ...turn.state, status: "waiting_confirm" } }],
      },
    ],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("旧缓存应能恢复");
  assert.equal(restored.conversations[0].turns[0].state.status, "failed");
});

test("上次关闭时还没拿到 run id 的执行中轮次恢复为失败", () => {
  const conversation = makeConversation(1, {
    turns: [
      makeTurn(1, {
        runId: null,
        state: {
          status: "running",
          text: "",
          reasoning: "",
          output: "",
          error: null,
          tools: [],
          lastSeq: 0,
          resyncNotice: null,
        },
      }),
    ],
  });

  const restored = parseAiChat(serializeAiChat(conversation.id, [conversation]));
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.conversations[0].turns[0].state.status, "failed");
  assert.match(restored.conversations[0].turns[0].state.error ?? "", /重新发送/);
});

test("坏 JSON 或未知版本不会污染界面", () => {
  assert.equal(parseAiChat("{not-json"), null);
  assert.equal(parseAiChat(JSON.stringify({ version: 0, turns: [] })), null);
  assert.equal(parseAiChat(JSON.stringify({ version: 99, conversations: [] })), null);
  assert.equal(parseAiChat(null), null);
});

test("每个会话超过轮次上限时只保留最近的轮次", () => {
  const turns = Array.from({ length: AI_CHAT_TURN_LIMIT + 5 }, (_, index) => makeTurn(index));
  const conversation = makeConversation(1, { turns });
  const restored = parseAiChat(serializeAiChat(conversation.id, [conversation]));
  if (restored === null) throw new Error("恢复结果不应为空");
  const savedTurns = restored.conversations[0].turns;
  assert.equal(savedTurns.length, AI_CHAT_TURN_LIMIT);
  assert.equal(savedTurns[0].id, "turn-5");
  assert.equal(savedTurns[savedTurns.length - 1].id, `turn-${AI_CHAT_TURN_LIMIT + 4}`);
});

test("会话数超过上限时只保留最近的会话", () => {
  const conversations = Array.from({ length: AI_CHAT_CONVERSATION_LIMIT + 5 }, (_, index) =>
    makeConversation(index),
  );
  const raw = serializeAiChat("conversation-0", conversations);
  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.conversations.length, AI_CHAT_CONVERSATION_LIMIT);
  assert.equal(restored.conversations[0].id, "conversation-5");
  // 原 activeId 已被裁剪，回落到最新会话，避免打开界面时空白。
  assert.equal(restored.activeId, `conversation-${AI_CHAT_CONVERSATION_LIMIT + 4}`);
});

test("activeId 不存在时回落到最新会话", () => {
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "missing",
    conversations: [makeConversation(1), makeConversation(2)],
  });
  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.equal(restored.activeId, "conversation-2");
});

test("v1 单会话数据自动迁移，历史与草稿不丢", () => {
  const instruction = "帮我列出所有在线 agent 并汇总系统版本";
  const raw = JSON.stringify({
    version: 1,
    sessionId: "legacy-session-id",
    input: "旧草稿",
    turns: [makeTurn(1, { instruction })],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("旧版数据应能迁移");
  assert.equal(restored.version, AI_CHAT_STORAGE_VERSION);
  assert.equal(restored.activeId, "legacy-session");
  assert.equal(restored.conversations.length, 1);

  const conversation = restored.conversations[0];
  assert.equal(conversation.sessionId, "legacy-session-id");
  assert.equal(conversation.input, "旧草稿");
  assert.equal(conversation.title, titleFromInstruction(instruction));
  assert.equal(conversation.provider, null);
  assert.equal(conversation.model, null);
  assert.equal(conversation.turns.length, 1);
});

test("单条轮次字段损坏时只丢弃该条", () => {
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "conversation-1",
    conversations: [
      {
        ...makeConversation(1),
        turns: [{ id: "broken", state: {} }, makeTurn(1)],
      },
    ],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.deepEqual(
    restored.conversations[0].turns.map((turn) => turn.id),
    ["turn-1"],
  );
});

test("usage 坏字段只丢单项，可用字段保留", () => {
  const base = makeTurn(1);
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "conversation-1",
    conversations: [
      {
        ...makeConversation(1),
        turns: [
          makeTurn(1, {
            state: {
              ...base.state,
              // 故意写入类型不对的字段，模拟手改 JSON；解析层负责逐项丢弃。
              usage: {
                tier: "standard",
                effective_input_tokens: 128_000,
                // 负数、字符串与小数都不是合法计数：前两个丢弃，小数向下取整保留。
                input_tokens: -5,
                output_tokens: 12.9,
                cached_input_tokens: "坏",
                estimated_cost_usd: -1,
              } as unknown as ChatRunState["usage"],
            },
          }),
        ],
      },
    ],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.deepEqual(restored.conversations[0].turns[0].state.usage, {
    tier: "standard",
    effective_input_tokens: 128_000,
    output_tokens: 12,
  });
});

test("v2 档缺少 queue 时补空数组，历史轮次不丢", () => {
  // v2 快照没有 queue 字段：升级到 v3 后必须给出空数组而不是整份丢弃。
  const raw = JSON.stringify({
    version: 2,
    activeId: "conversation-1",
    conversations: [
      {
        id: "conversation-1",
        sessionId: "session-1",
        title: "会话 1",
        input: "草稿 1",
        turns: [makeTurn(1)],
        provider: "deepseek",
        model: "deepseek-chat",
        createdAtMs: 1_700_000_001_000,
        updatedAtMs: 1_700_000_001_500,
      },
    ],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("v2 快照应能恢复");
  assert.equal(restored.version, AI_CHAT_STORAGE_VERSION);
  assert.deepEqual(restored.conversations[0].queue, []);
  assert.equal(restored.conversations[0].turns.length, 1);
});

test("队列里的非法项只丢该条，合法项按顺序保留", () => {
  const raw = JSON.stringify({
    version: AI_CHAT_STORAGE_VERSION,
    activeId: "conversation-1",
    conversations: [
      {
        ...makeConversation(1),
        queue: ["第一条", 42, "   ", "", "第二条"],
      },
    ],
  });

  const restored = parseAiChat(raw);
  if (restored === null) throw new Error("恢复结果不应为空");
  assert.deepEqual(restored.conversations[0].queue, ["第一条", "第二条"]);
});

test("队列超过上限时只保留最新几条", () => {
  const queue = Array.from({ length: AI_CHAT_QUEUE_LIMIT + 4 }, (_, index) => `排队 ${index}`);
  const conversation = makeConversation(1, { queue });
  const restored = parseAiChat(serializeAiChat(conversation.id, [conversation]));
  if (restored === null) throw new Error("恢复结果不应为空");
  const savedQueue = restored.conversations[0].queue;
  assert.equal(savedQueue.length, AI_CHAT_QUEUE_LIMIT);
  assert.equal(savedQueue[0], `排队 ${4}`);
  assert.equal(savedQueue[savedQueue.length - 1], `排队 ${AI_CHAT_QUEUE_LIMIT + 3}`);
});
