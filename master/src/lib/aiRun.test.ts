// AI 对话纯函数测试：事件去重、流式文本、工具轨迹、确认令牌与倒计时。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  EMPTY_RUN_STATE,
  applyRunEvents,
  applySnapshot,
  formatCountdown,
  isRunGoneError,
  isTerminal,
  normalizeServerSessionId,
  resolveModel,
  resolveProvider,
  riskLabel,
  statusLabel,
  summarizeToolInput,
  toolResultText,
} from "./aiRun.ts";
import type {
  AiProvider,
  AiStatus,
  ChatRunState,
  RunEvent,
  RunSnapshot,
} from "./aiRunTypes.ts";

/** 构造一个按顺序追加事件的 state。 */
function withEvents(events: RunEvent[], nowMs = 1_700_000_000_000): ChatRunState {
  return applyRunEvents(EMPTY_RUN_STATE, events, nowMs);
}

/** 构造最小快照，只覆盖被测字段。 */
function snapshot(overrides: Partial<RunSnapshot>): RunSnapshot {
  return {
    run_id: "run_1",
    operator: "tester",
    session_id: "session_1",
    instruction: "列出 agent",
    provider: "deepseek",
    model: "deepseek-chat",
    status: "running",
    created_at_ms: 1_700_000_000_000,
    updated_at_ms: 1_700_000_001_000,
    output: "",
    error: null,
    pending: null,
    events: [],
    ...overrides,
  };
}

test("事件按 seq 去重并丢弃乱序重复帧", () => {
  const state = withEvents([
    { seq: 1, type: "text_delta", text: "你" },
    { seq: 2, type: "text_delta", text: "好" },
    { seq: 2, type: "text_delta", text: "重复" },
    { seq: 1, type: "text_delta", text: "旧帧" },
  ]);
  assert.equal(state.text, "你好");
  assert.equal(state.lastSeq, 2);
});

test("done 用最终文本覆盖流式增量", () => {
  const state = withEvents([
    { seq: 1, type: "text_delta", text: "半截" },
    { seq: 2, type: "done", status: "done", output: "完整结果" },
  ]);
  assert.equal(state.status, "done");
  assert.equal(state.text, "完整结果");
  assert.equal(state.output, "完整结果");
  assert.equal(state.pending, null);
});

test("confirm_request 生成待确认项并把相对秒数换算为绝对时间", () => {
  const nowMs = 1_700_000_000_000;
  const state = withEvents(
    [
      {
        seq: 1,
        type: "confirm_request",
        token: "tok_abc",
        summary: "删除临时目录",
        risk: "critical",
        expires_in_secs: 60,
        count: 1,
        items: [{ tool: "agent_exec", summary: "删除临时目录" }],
      },
    ],
    nowMs,
  );
  assert.equal(state.status, "waiting_confirm");
  assert.deepEqual(state.pending, {
    tool: "agent_exec",
    summary: "删除临时目录",
    risk: "critical",
    token: "tok_abc",
    expires_at_secs: 1_700_000_060,
    count: 1,
    items: [{ tool: "agent_exec", summary: "删除临时目录" }],
  });
});

test("tool_call 与 tool_result 按 call_id 配对", () => {
  const state = withEvents([
    {
      seq: 1,
      type: "tool_call",
      call_id: "call_1",
      name: "agent_exec",
      input: { command: "id" },
    },
    {
      seq: 2,
      type: "tool_result",
      call_id: "call_1",
      name: "agent_exec",
      ok: true,
      content: [{ type: "text", text: "uid=0(root)" }],
    },
  ]);
  assert.equal(state.tools.length, 1);
  assert.equal(state.tools[0]?.ok, true);
  assert.equal(toolResultText(state.tools[0]?.content), "uid=0(root)");
});

test("工具结果未返回时 ok 保持 null", () => {
  const state = withEvents([
    {
      seq: 1,
      type: "tool_call",
      call_id: "call_pending",
      name: "agent_exec",
      input: { command: "whoami" },
    },
  ]);
  assert.equal(state.tools[0]?.ok, null);
});

test("error 事件进入失败终态并清空待确认项", () => {
  const state = withEvents([
    {
      seq: 1,
      type: "confirm_request",
      token: "tok",
      summary: "危险动作",
      risk: "critical",
      expires_in_secs: 60,
      count: 1,
      items: [{ tool: "agent_exec", summary: "危险动作" }],
    },
    { seq: 2, type: "error", code: "RUN_FAILED", message: "模型不可用" },
  ]);
  assert.equal(state.status, "failed");
  assert.equal(state.error, "模型不可用");
  assert.equal(state.pending, null);
  assert.equal(isTerminal(state.status), true);
});

test("快照先应用增量事件，再用服务端 pending 校正工具名", () => {
  const initial = withEvents([{ seq: 1, type: "text_delta", text: "已读取" }]);
  const next = applySnapshot(
    initial,
    snapshot({
      status: "waiting_confirm",
      pending: {
        tool: "agent_exec",
        summary: "删除文件",
        risk: "critical",
        token: "tok_snapshot",
        expires_at_secs: 1_700_000_100,
        count: 1,
        items: [{ tool: "agent_exec", summary: "删除文件" }],
      },
      events: [{ seq: 2, type: "text_delta", text: "，等待确认" }],
    }),
  );
  assert.equal(next.text, "已读取，等待确认");
  assert.equal(next.pending?.tool, "agent_exec");
  assert.equal(next.pending?.token, "tok_snapshot");
});

test("倒计时覆盖正常、过期与非法值", () => {
  assert.equal(formatCountdown(100, 40), "剩余 60 秒");
  assert.equal(formatCountdown(100, 99.9), "剩余 1 秒");
  assert.equal(formatCountdown(100, 100), "已过期");
  assert.equal(formatCountdown(100, 101), "已过期");
  assert.equal(formatCountdown(Number.NaN, 1), "已过期");
  assert.equal(formatCountdown(100, Number.POSITIVE_INFINITY), "已过期");
});

test("工具参数摘要优先显示命令并截断到 80 字", () => {
  assert.equal(summarizeToolInput("agent_exec", { command: "  whoami  " }), "whoami");
  const long = "A".repeat(100);
  const summary = summarizeToolInput("agent_exec", { command: long });
  assert.equal(summary.length, 81);
  assert.ok(summary.endsWith("…"));
  assert.equal(summarizeToolInput("agent_list", { agent: 7, active: true }), "agent=7 active=true");
  assert.equal(summarizeToolInput("agent_list", null), "null");
});

test("工具结果支持文本数组与普通对象", () => {
  assert.equal(
    toolResultText([
      { type: "text", text: "第一行" },
      { type: "text", text: "第二行" },
    ]),
    "第一行\n第二行",
  );
  assert.equal(toolResultText({ ok: true }), '{\n  "ok": true\n}');
});

test("状态与风险文案覆盖 teamserver 的实际取值", () => {
  assert.equal(statusLabel("running"), "执行中");
  assert.equal(statusLabel("waiting_confirm"), "待确认");
  assert.equal(statusLabel("done"), "已完成");
  assert.equal(statusLabel("failed"), "失败");
  assert.equal(statusLabel("cancelled"), "已取消");
  assert.equal(riskLabel("critical"), "危险");
  assert.equal(riskLabel("read"), "只读");
  assert.equal(riskLabel("confirm"), "需确认");
  assert.equal(riskLabel(""), "未知");
});

test("isTerminal 覆盖 completed 与旧版 done", () => {
  // completed 是新版服务端的终态；旧服务的 done 仍在历史记录里出现，两者都必须收敛。
  assert.equal(isTerminal("completed"), true);
  assert.equal(isTerminal("done"), true);
  assert.equal(isTerminal("failed"), true);
  assert.equal(isTerminal("cancelled"), true);
  assert.equal(isTerminal("queued"), false);
  assert.equal(isTerminal("running"), false);
  assert.equal(isTerminal("awaiting_approval"), false);
  assert.equal(isTerminal("waiting_confirm"), false);
  assert.equal(isTerminal("suspended"), false);
});

test("statusLabel 覆盖全部服务端状态码", () => {
  // 状态胶囊直接显示这些中文，缺一个就会露出英文枚举名。
  assert.equal(statusLabel("queued"), "排队中");
  assert.equal(statusLabel("running"), "执行中");
  assert.equal(statusLabel("awaiting_approval"), "待确认");
  assert.equal(statusLabel("waiting_confirm"), "待确认");
  assert.equal(statusLabel("suspended"), "已挂起");
  assert.equal(statusLabel("completed"), "已完成");
  assert.equal(statusLabel("done"), "已完成");
  assert.equal(statusLabel("failed"), "失败");
  assert.equal(statusLabel("cancelled"), "已取消");
});


/** 构造供应商目录中的一项；只填被测字段。 */
function makeProvider(overrides: Partial<AiProvider> = {}): AiProvider {
  return {
    id: "deepseek",
    label: "DeepSeek",
    kind: "openai",
    models: ["deepseek-chat", "deepseek-reasoner"],
    default_model: "deepseek-chat",
    available: true,
    ...overrides,
  };
}

/** 构造状态响应；未指定 activeId 时使用目录第一项。 */
function makeStatus(
  providers: AiProvider[],
  defaultProvider: string | null = providers[0]?.id ?? null,
): AiStatus {
  return {
    available: providers.some((provider) => provider.available),
    default_provider: defaultProvider,
    providers,
    knowledge: true,
    auto_distill: true,
  };
}

test("供应商解析优先请求值，失效后回落默认值，再回落第一项", () => {
  const deepseek = makeProvider();
  const claude = makeProvider({ id: "claude", label: "Claude", kind: "anthropic" });
  const status = makeStatus([deepseek, claude], "claude");

  assert.equal(resolveProvider(status, "deepseek")?.id, "deepseek");
  assert.equal(resolveProvider(status, "removed")?.id, "claude");
  assert.equal(resolveProvider(makeStatus([deepseek, claude], "removed"), null)?.id, "deepseek");
  assert.equal(resolveProvider(makeStatus([], null), "deepseek"), null);
  assert.equal(resolveProvider(null, "deepseek"), null);
  // 旧版服务端响应没有 providers 字段：不能因为读 length 把整个页面打崩。
  assert.equal(
    resolveProvider({ ...makeStatus([], null), providers: undefined as unknown as [] }, "deepseek"),
    null,
  );
});

test("模型解析只接受当前供应商列表里的名字", () => {
  const provider = makeProvider();
  assert.equal(resolveModel(provider, "deepseek-reasoner"), "deepseek-reasoner");
  assert.equal(resolveModel(provider, "gpt-5"), "deepseek-chat");
  assert.equal(resolveModel(makeProvider({ default_model: "missing" }), null), "deepseek-chat");
  assert.equal(resolveModel(makeProvider({ models: [], default_model: "" }), null), null);
  assert.equal(resolveModel(null, "deepseek-chat"), null);
});

test("服务端 404 视为 run 已消失，断网与 5xx 仍继续重试", () => {
  // Rust 代理层的错误文本格式：{url} returned HTTP {status}: {body}
  const gone = new Error(
    'http://127.0.0.1:50000/api/v1/ai/runs/abc returned HTTP 404: {"error":{"code":"NOT_FOUND","message":"run not found"}}',
  );
  assert.equal(isRunGoneError(gone), true);

  const offline = new Error("error sending request for url (http://127.0.0.1:50000/api/v1/ai/runs/abc)");
  assert.equal(isRunGoneError(offline), false);

  const serverError = new Error(
    'http://127.0.0.1:50000/api/v1/ai/runs/abc returned HTTP 500: {"error":{"code":"INTERNAL","message":"boom"}}',
  );
  assert.equal(isRunGoneError(serverError), false);
});

test("confirm_request 透传申请人、目标与脱敏参数", () => {
  const nowMs = 1_700_000_000_000;
  const state = withEvents(
    [
      {
        seq: 1,
        type: "confirm_request",
        token: "tok",
        summary: "批量注销",
        risk: "critical",
        expires_in_secs: 60,
        count: 1,
        operator: "alice",
        items: [
          {
            tool: "agent_kill",
            summary: "注销 agent",
            target: "agent 3381883385",
            args: { agent: "3381883385", mode: "deregister" },
          },
        ],
      },
    ],
    nowMs,
  );
  assert.equal(state.pending?.operator, "alice");
  assert.equal(state.pending?.items[0]?.target, "agent 3381883385");
  assert.deepEqual(state.pending?.items[0]?.args, {
    agent: "3381883385",
    mode: "deregister",
  });
});

test("normalizeServerSessionId 兼容旧版服务端缺失 session_id", () => {
  assert.equal(normalizeServerSessionId(" session-1 "), "session-1");
  assert.equal(normalizeServerSessionId("   "), null);
  assert.equal(normalizeServerSessionId(undefined), null);
  assert.equal(normalizeServerSessionId(null), null);
  assert.equal(normalizeServerSessionId(42), null);
});
