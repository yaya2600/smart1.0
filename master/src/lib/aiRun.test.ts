// AI 前端契约测试（v2 单进程版）。
//
// REST / SSE 退役后，测试只观察两件事：
// 1. 命令层是否用正确的 command 名与入参调用 invoke；
// 2. 事件桥是否把 ai:token / agent:event 载荷归并到正确的轮次。
// 断言不依赖网络形态，也不需要真实窗口或后端进程。
// 夹具中的 readCalls 返回浅拷贝，用例无法通过改动返回值污染下一次断言。
//
// 测试分三层：
// - 归并层：事件到 ChatRunState 的纯函数归并；
// - 解析与文案：供应商、模型与状态的中文兜底；
// - 命令层与推送桥：invoke 入参、run_id 定位、终态保护。
//
// 旧 REST 到新 command 的对照（入参形状即契约）：
// - 启动 run：旧 POST body 原样成为 ai_run 入参，不带 action；
// - 取快照：ai_run action=get，after 缺省为 null；
// - 取消：专用命令 ai_cancel，入参 { runId }；
// - 恢复：ai_run action=resume；
// - 工具清单：ai_run action=tool_calls；
// - 工具处置：ai_run action=tool_call_resolve；
// - 状态：ai_run action=status。
//
// 推送通道的对照：
// - ai:token 只带增量文本，按 run_id 找到轮次后追加；
// - agent:event 带完整 run 事件，按 seq 去重后归并；
// - 终态之后的迟到帧一律丢弃，避免界面回退到执行中。
//
// 兼容断言全部来自线上旧响应：
// - completed 与 done 都算终态；
// - 缺失 providers 字段时供应商解析必须返回 null 而不是抛错；
// - 404 视为 run 消失，断网与 5xx 仍按可重试处理。
// 注释里提到的 HTTP 形状只用于说明兼容来源，测试运行时不会发起 HTTP 请求。
//
// 夹具集中在 ./ai/testFixtures.ts：那里先安装最小 Tauri 桩，再导出
// invoke 记录器与对象构造器。本文件必须最先 import 它，保证桩在
// 命令层任何模块求值之前就位。
//
// 运行方式：node --experimental-strip-types --test src/lib/aiRun.test.ts
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  delta,
  makeConversation,
  makeProvider,
  makeStatus,
  mockInvoke,
  readCalls,
  snapshot,
  withEvents,
} from "./ai/testFixtures.ts";
import {
  applySnapshot,
  cancelAiRun,
  getAiRun,
  getAiStatus,
  isRunGoneError,
  isTerminal,
  listAiToolCalls,
  normalizeServerSessionId,
  resolveAiToolCall,
  resolveModel,
  resolveProvider,
  resumeAiRun,
  startAiRun,
  statusLabel,
  summarizeToolInput,
  toolResultText,
} from "./aiRun.ts";
import type { RunStatus } from "./aiRunTypes.ts";
import { handleAgentPayload, handleTokenPayload } from "./ai/chatStore/bridge.ts";
import { getConversations, setConversations } from "./ai/chatStore/state.ts";

// ---- 归并层：只做纯函数，不碰 invoke ----

// seq 是唯一排序依据：重复帧与旧帧都不能覆盖已应用的文本。
test("事件按 seq 去重并丢弃乱序重复帧", () => {
  const state = withEvents([delta(1, "你"), delta(2, "好"), delta(2, "重复"), delta(1, "旧帧")]);
  assert.equal(state.text, "你好");
  assert.equal(state.lastSeq, 2);
});

// done 携带最终全文，是覆盖流式半截文本的唯一权威来源。
test("done 用最终文本覆盖流式增量", () => {
  const state = withEvents([delta(1, "半截"), { seq: 2, type: "done", status: "done", output: "完整结果" }]);
  assert.equal(state.status, "done");
  assert.equal(state.text, "完整结果");
  assert.equal(state.output, "完整结果");
});
// 用量摘要随 done 一起到达；界面据此画上下文占用条。
test("done 携带 usage 时写入 ChatRunState.usage", () => {
  const state = withEvents([
    {
      seq: 1,
      type: "done",
      status: "completed",
      output: "答案",
      usage: {
        tier: "standard",
        effective_input_tokens: 128_000,
        input_tokens: 1_200,
        output_tokens: 300,
        cached_input_tokens: 100,
        estimated_cost_usd: 0.0042,
      },
    },
  ]);
  assert.deepEqual(state.usage, {
    tier: "standard",
    effective_input_tokens: 128_000,
    input_tokens: 1_200,
    output_tokens: 300,
    cached_input_tokens: 100,
    estimated_cost_usd: 0.0042,
  });
});

// 老服务端不发 usage：状态里保持 undefined，界面整块不渲染，而不是显示 0%。
test("done 不带 usage 时保持 undefined", () => {
  const state = withEvents([{ seq: 1, type: "done", status: "completed", output: "答案" }]);
  assert.equal(state.usage, undefined);
});

// 思考流单独累积：只供折叠区展示，绝不并入正文或最终文本。
test("reasoning_delta 单独累积且不污染正文", () => {
  const state = withEvents([
    { seq: 1, type: "reasoning_delta", text: "先看" },
    { seq: 2, type: "reasoning_delta", text: "端口" },
    delta(3, "答案"),
    { seq: 4, type: "done", status: "completed", output: "答案" },
  ]);
  assert.equal(state.reasoning, "先看端口");
  assert.equal(state.text, "答案");
});

// 历史只读：超长思考在结束时截断，避免 localStorage 被撑爆。
test("done 到达时把超长思考截断到上限", () => {
  const state = withEvents([
    { seq: 1, type: "reasoning_delta", text: "x".repeat(9000) },
    { seq: 2, type: "done", status: "completed", output: "答案" },
  ]);
  assert.equal(state.reasoning.length, 8001);
  assert.ok(state.reasoning.endsWith("…"));
});

// 调用与结果按 call_id 配对，不是按到达顺序配对。
test("tool_call 与 tool_result 按 call_id 配对", () => {
  const state = withEvents([
    { seq: 1, type: "tool_call", call_id: "call_1", name: "agent_exec", input: { command: "id" } },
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

// 结果未回填时 ok 保持 null，界面据此显示「执行中」而不是失败。
test("工具结果未返回时 ok 保持 null", () => {
  const state = withEvents([
    { seq: 1, type: "tool_call", call_id: "call_pending", name: "agent_exec", input: { command: "whoami" } },
  ]);
  assert.equal(state.tools[0]?.ok, null);
});

// 失败终态必须留下可读原因，界面据此展示错误横幅。
test("error 事件进入失败终态", () => {
  const state = withEvents([{ seq: 1, type: "error", code: "RUN_FAILED", message: "模型不可用" }]);
  assert.equal(state.status, "failed");
  assert.equal(state.error, "模型不可用");
  assert.equal(isTerminal(state.status), true);
});

// 快照先回放增量事件，再用快照标量字段覆盖；两步都不能省。
test("快照先应用增量事件，再用快照状态覆盖", () => {
  const initial = withEvents([delta(1, "已读取")]);
  const next = applySnapshot(
    initial,
    snapshot({
      status: "failed",
      error: "模型不可用",
      events: [delta(2, "，已中断")],
    }),
  );
  assert.equal(next.text, "已读取，已中断");
  assert.equal(next.status, "failed");
  assert.equal(next.error, "模型不可用");
});

// ---- 解析与文案：纯映射，缺项必须给出可读兜底 ----

// 摘要优先显示命令原文并 trim；超过 80 字用省略号收尾，避免撑破卡片。
test("工具参数摘要优先显示命令并截断到 80 字", () => {
  assert.equal(summarizeToolInput("agent_exec", { command: "  whoami  " }), "whoami");
  const summary = summarizeToolInput("agent_exec", { command: "A".repeat(100) });
  assert.equal(summary.length, 81);
  assert.ok(summary.endsWith("…"));
  assert.equal(summarizeToolInput("agent_list", { agent: 7, active: true }), "agent=7 active=true");
  assert.equal(summarizeToolInput("agent_list", null), "null");
});

// 文本块按行拼接；普通对象转成缩进 JSON，方便直接展示。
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

// 状态文案直接面向界面，缺映射就会露出英文枚举名。
// 表格驱动便于一次补齐新增状态，避免漏项。
test("状态文案覆盖本机 Core 的实际取值", () => {
  const statuses: [RunStatus, string][] = [
    ["running", "执行中"],
    ["done", "已完成"],
    ["failed", "失败"],
    ["cancelled", "已取消"],
  ];
  for (const [input, expected] of statuses) assert.equal(statusLabel(input), expected);
});

// 新版终态是 completed，旧服务端的 done 仍会出现在历史记录里，两者都要收敛。
test("isTerminal 覆盖 completed 与旧版 done", () => {
  const table: Record<string, boolean> = {
    completed: true,
    done: true,
    failed: true,
    cancelled: true,
    queued: false,
    running: false,
    suspended: false,
  };
  for (const [input, expected] of Object.entries(table))
    assert.equal(isTerminal(input as RunStatus), expected);
});

// 状态胶囊直接显示这些中文，缺一个就会露出英文枚举名。
test("statusLabel 覆盖全部服务端状态码", () => {
  const table: Record<string, string> = {
    queued: "排队中",
    running: "执行中",
    suspended: "已挂起",
    completed: "已完成",
    done: "已完成",
    failed: "失败",
    cancelled: "已取消",
  };
  for (const [input, expected] of Object.entries(table))
    assert.equal(statusLabel(input as RunStatus), expected);
});

// 解析顺序：请求值 → 服务端默认值 → 目录第一项；目录为空时返回 null。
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
  const legacy = { ...makeStatus([], null), providers: undefined as unknown as [] };
  assert.equal(resolveProvider(legacy, "deepseek"), null);
});

// 只接受供应商目录里确实存在的模型；否则回落到默认模型再回落到 null。
test("模型解析只接受当前供应商列表里的名字", () => {
  const provider = makeProvider();
  assert.equal(resolveModel(provider, "deepseek-reasoner"), "deepseek-reasoner");
  assert.equal(resolveModel(provider, "gpt-5"), "deepseek-chat");
  assert.equal(resolveModel(makeProvider({ default_model: "missing" }), null), "deepseek-chat");
  assert.equal(resolveModel(makeProvider({ models: [], default_model: "" }), null), null);
  assert.equal(resolveModel(null, "deepseek-chat"), null);
});

// 错误文本仍可能来自旧桥接层；判断只看片段，不认 URL 形态。
test("服务端 404 视为 run 已消失，断网与 5xx 仍继续重试", () => {
  const gone = new Error('returned HTTP 404: {"error":{"code":"NOT_FOUND","message":"run not found"}}');
  assert.equal(isRunGoneError(gone), true);
  assert.equal(isRunGoneError(new Error("error sending request for url (ai run snapshot)")), false);
  const serverError = new Error('returned HTTP 500: {"error":{"code":"INTERNAL","message":"boom"}}');
  assert.equal(isRunGoneError(serverError), false);
});

// 旧服务端可能缺 session_id：空白串与非字符串都要收敛成 null。
test("normalizeServerSessionId 兼容旧版服务端缺失 session_id", () => {
  assert.equal(normalizeServerSessionId(" session-1 "), "session-1");
  assert.equal(normalizeServerSessionId("   "), null);
  for (const input of [undefined, null, 42]) assert.equal(normalizeServerSessionId(input), null);
});

// ---- 命令层：断言 command 名与入参，不关心返回值业务含义 ----

// 启动位不带 action，入参严格等于旧 POST body；缺省字段显式传 null。
// invoke 的返回值原样透传，命令层不做字段解包。
test("startAiRun 默认入参等于旧 POST body，且不带 action", async () => {
  mockInvoke({ run_id: "run_1" });
  assert.deepEqual(await startAiRun("列出 agent"), { run_id: "run_1" });
  assert.deepEqual(readCalls(), [
    { cmd: "ai_run", args: { instruction: "列出 agent", session_id: null, provider: null, model: null } },
  ]);
});

// 会话、供应商、模型存在时必须原样透传，键名保持 snake_case。
test("startAiRun 透传会话、供应商与模型", async () => {
  mockInvoke({});
  await startAiRun("继续", "s-1", "p", "m");
  assert.deepEqual(readCalls(), [
    { cmd: "ai_run", args: { instruction: "继续", session_id: "s-1", provider: "p", model: "m" } },
  ]);
});

// 有非空上下文时展开 attached_context，键名沿用旧 POST body 的 snake_case；
// 空 label 是清除信号，必须在发请求前滤掉，不能占位成一条空上下文。
test("startAiRun 把非空上下文展开到 attached_context", async () => {
  mockInvoke({});
  await startAiRun("看这个文件", "s-1", "p", "m", [
    { kind: "file", label: "notes.md", payload: { path: "/tmp/notes.md" } },
    { kind: "log", label: "   " },
  ]);
  assert.deepEqual(readCalls(), [
    {
      cmd: "ai_run",
      args: {
        instruction: "看这个文件",
        session_id: "s-1",
        provider: "p",
        model: "m",
        attached_context: [{ kind: "file", label: "notes.md", payload: { path: "/tmp/notes.md" } }],
      },
    },
  ]);
});

// 未传、空数组、全空 label 三种情况都视为没有上下文：
// 请求体必须与旧形状逐字节一致，多一个空键就会打破「旧调用点不变」的契约。
test("空上下文不产生 attached_context 键", async () => {
  mockInvoke({});
  await startAiRun("列出 agent");
  await startAiRun("列出 agent", "s-1", "p", "m", []);
  await startAiRun("列出 agent", "s-1", "p", "m", [{ kind: "file", label: "  " }]);
  const calls = readCalls();
  assert.equal(calls.length, 3);
  for (const call of calls) {
    assert.equal(Object.prototype.hasOwnProperty.call(call.args, "attached_context"), false);
  }
});

// 取消走专用命令；取快照走 ai_run，after 缺省与显式值都要落到入参。
// 两条命令的参数命名不同：ai_cancel 用 runId，启动用 session_id。
test("取消走 ai_cancel，取快照的 after 缺省为 null", async () => {
  mockInvoke({});
  await cancelAiRun("run_1");
  await getAiRun("run_1");
  await getAiRun("run_1", 5);
  assert.deepEqual(readCalls(), [
    { cmd: "ai_cancel", args: { runId: "run_1" } },
    { cmd: "ai_run", args: { action: "get", runId: "run_1", after: null } },
    { cmd: "ai_run", args: { action: "get", runId: "run_1", after: 5 } },
  ]);
});

// 恢复、工具清单与处置都复用 ai_run，用顶层 action 分流。
test("恢复、工具调用与处置都经 ai_run 的 action 分支", async () => {
  mockInvoke({});
  await resumeAiRun("run_1");
  assert.deepEqual(await listAiToolCalls("run_1"), []);
  assert.deepEqual(await resolveAiToolCall("run_1", "call_1", "abandon"), []);
  assert.deepEqual(
    readCalls().map((item) => item.args),
    [
      { action: "resume", runId: "run_1" },
      { action: "tool_calls", runId: "run_1" },
      { action: "tool_call_resolve", runId: "run_1", callId: "call_1", resolution: "abandon" },
    ],
  );
});

// 旧版状态只有 available + model；折叠成 default 供应商后界面仍可渲染。
test("旧版单供应商状态折叠成 default 目录", async () => {
  mockInvoke({ available: true, model: "deepseek-chat" });
  const status = await getAiStatus();
  assert.deepEqual(
    status.providers.map((provider) => provider.id),
    ["default"],
  );
  assert.equal(status.providers[0]?.default_model, "deepseek-chat");
});

// ---- 推送桥：验证轮次定位与终态保护 ----

// ai:token 按 run_id 定位轮次；首个增量应直接写入文本。
// 找不到对应 run_id 时事件桥静默返回，不影响其它轮次。
test("ai:token 载荷按 run_id 落到对应轮次", () => {
  setConversations([makeConversation("run_1")]);
  handleTokenPayload({ run_id: "run_1", seq: 1, text: "你" });
  assert.equal(getConversations()[0]?.turns[0]?.state.text, "你");
});

// 终态之后到达的 token 是网络抖动产物，必须丢弃。
test("终态之后的迟到事件被丢弃", () => {
  setConversations([makeConversation("run_1", "completed")]);
  handleTokenPayload({ run_id: "run_1", seq: 1, text: "迟到" });
  assert.equal(getConversations()[0]?.turns[0]?.state.text, "");
});

// 后端收尾顺序固定为 Status{completed} → Done{output}：状态先落终态，
// 紧随其后的 done 仍必须放行并写盘，否则界面只剩流式中途的半截文本。
test("终态之后到达的 done 仍写入最终文本", () => {
  setConversations([makeConversation("run_1")]);
  handleAgentPayload({ run_id: "run_1", seq: 1, type: "status", status: "completed" });
  handleAgentPayload({
    run_id: "run_1",
    seq: 2,
    type: "done",
    status: "completed",
    output: "收到。",
    stop_reason: "completed",
  });
  const state = getConversations()[0]?.turns[0]?.state;
  assert.equal(state?.status, "completed");
  assert.equal(state?.output, "收到。");
  assert.equal(state?.text, "收到。");
});

// 失败轮次同理：Status{failed} 之后的 error 要能补上可读原因。
test("终态之后到达的 error 仍写入错误信息", () => {
  setConversations([makeConversation("run_1")]);
  handleAgentPayload({ run_id: "run_1", seq: 1, type: "status", status: "failed" });
  handleAgentPayload({
    run_id: "run_1",
    seq: 2,
    type: "error",
    code: "provider_error",
    message: "上游超时",
  });
  const state = getConversations()[0]?.turns[0]?.state;
  assert.equal(state?.status, "failed");
  assert.equal(state?.error, "上游超时");
});

// agent:event 是完整 run 事件，不需要二次包装，直接按类型归并。
test("agent:event 载荷按原样转成 run 事件", () => {
  setConversations([makeConversation("run_1")]);
  handleAgentPayload({ run_id: "run_1", seq: 1, type: "text_delta", text: "好" });
  assert.equal(getConversations()[0]?.turns[0]?.state.text, "好");
});

// 未知 run 与非对象载荷不能抛错：事件桥要能扛住进程重启后的残留推送。
test("未知 run_id 与非对象载荷不抛错", () => {
  setConversations([makeConversation("run_1")]);
  handleTokenPayload({ run_id: "run_x", seq: 1, text: "无关" });
  handleAgentPayload(null);
  assert.equal(getConversations()[0]?.turns[0]?.state.text, "");
});
