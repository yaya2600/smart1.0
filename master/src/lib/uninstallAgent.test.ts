//! uninstallAgent 的单元测试：锁定 3010 载荷、四类家族分派与 Demon 两阶段流程。
//!
//! 这些字段 tsc 查不出来，拼错只会在运行期被 teamserver 以 400 回绝，
//! 因此用假 gateway 断言实际发出的 JSON；载荷再用固定 base64 反向锁定。
//!
//! 运行：node --experimental-strip-types --test src/lib/uninstallAgent.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  DEFAULT_UNINSTALL_FLAGS,
  UNINSTALL_COMMAND_ID,
  UNINSTALL_FLAG_DELETE_SELF,
  UNINSTALL_FLAG_EXIT_AFTER,
  UNINSTALL_FLAG_REMOVE_PERSISTENCE,
  UNINSTALL_MODE_FLAGS,
  batchUninstallAgentsWith,
  batchUninstallMessage,
  buildUninstallPayload,
  buildUninstallTask,
  canUninstallSession,
  clampUninstallDelay,
  summarizeBatchUninstallResults,
  uninstallAgentWith,
  uninstallDemonWith,
  uninstallModesFor,
  uninstallTargetWith,
  type UninstallTarget,
} from "./uninstallAgent.ts";

/** 一次 gateway 调用记录。 */
interface GatewayCall {
  /** HTTP 方法。 */
  method: string;
  /** 请求路径。 */
  path: string;
  /** 反序列化后的请求体。 */
  body: Record<string, unknown> | undefined;
}

/** 假响应：body 为成功返回，error 为抛出的错误文本。 */
interface FakeResponse {
  body?: unknown;
  error?: string;
}

/**
 * 假 gateway。
 *
 * responder 返回 undefined 时使用默认的 202 任务响应；
 * 需要模拟 GET 的状态或 DELETE 的不同语义时在测试里显式返回。
 */
function fakeGateway(
  responder?: (call: GatewayCall) => FakeResponse | undefined,
): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async send(method, path, body) {
      const call = { method, path, body: body ? JSON.parse(body) : undefined };
      calls.push(call);
      const result = responder?.(call);
      if (result?.error) throw new Error(result.error);
      if (result?.body !== undefined) return JSON.stringify(result.body);
      return JSON.stringify({ agent_id: "0012AB34", task_id: "00000001", queued_jobs: 1 });
    },
  };
  return { gateway, calls };
}

test("默认载荷为 flags=7、delay=3 的 8 字节小端数据", () => {
  // 字节序列：07 00 00 00 03 00 00 00
  assert.equal(buildUninstallPayload(), "BwAAAAMAAAA=");
  assert.equal(DEFAULT_UNINSTALL_FLAGS, 7);
  assert.equal(DEFAULT_UNINSTALL_DELAY_SECONDS, 3);
});

test("仅清持久化模式只置位 bit0", () => {
  // 字节序列：01 00 00 00 00 00 00 00
  assert.equal(buildUninstallPayload(UNINSTALL_MODE_FLAGS.persistence, 0), "AQAAAAAAAAA=");
});

test("位定义与 Agent 侧一致：1=清持久化、2=删自身、4=回包后退出", () => {
  assert.equal(UNINSTALL_FLAG_REMOVE_PERSISTENCE, 1);
  assert.equal(UNINSTALL_FLAG_DELETE_SELF, 2);
  assert.equal(UNINSTALL_FLAG_EXIT_AFTER, 4);
  assert.equal(UNINSTALL_MODE_FLAGS.full, 7);
});

test("延迟被钳制到 0..60 秒，非法值回退默认", () => {
  assert.equal(clampUninstallDelay(-5), 0);
  assert.equal(clampUninstallDelay(60), 60);
  assert.equal(clampUninstallDelay(999), 60);
  assert.equal(clampUninstallDelay(3.9), 3);
  assert.equal(clampUninstallDelay(Number.NaN), DEFAULT_UNINSTALL_DELAY_SECONDS);
});

test("任务体字段完整，CommandID 固定 3010", () => {
  const body = buildUninstallTask("0012ab34");
  assert.equal(body.CommandID, UNINSTALL_COMMAND_ID);
  assert.equal(body.PayloadBase64, "BwAAAAMAAAA=");
  assert.equal(body.DemonID, "0012AB34");
  assert.equal(body.TaskID, "");
  assert.equal(body.CommandLine, "uninstall agent (flags=7, delay=3s)");
});

test("下发到 /agents/{id}/task 且使用 POST", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await uninstallAgentWith(gateway, "0012ab34");
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.method, "POST");
  assert.equal(call.path, "/api/v1/agents/0012ab34/task");
  assert.deepEqual(Object.keys(call.body ?? {}).sort(), [
    "CommandID",
    "CommandLine",
    "DemonID",
    "PayloadBase64",
    "TaskID",
  ]);
});

test("四类家族在线均可卸载，休眠一律不可", () => {
  for (const agent of ["Demon", "Archon", "Phantom", "Specter"] as const) {
    assert.equal(canUninstallSession({ agent, status: "active" }), true);
    assert.equal(canUninstallSession({ agent, status: "sleep" }), false);
  }
});

test("可选的卸载模式按家族收窄", () => {
  assert.deepEqual(uninstallModesFor("Demon"), []);
  assert.deepEqual(uninstallModesFor("Archon"), ["full"]);
  assert.deepEqual(uninstallModesFor("Phantom"), ["persistence", "full"]);
  assert.deepEqual(uninstallModesFor("Specter"), ["persistence", "full"]);
});

test("Specter 持久化模式发送 flags=1 的 3010", async () => {
  const { gateway, calls } = fakeGateway();
  await uninstallTargetWith(
    gateway,
    { id: "0012AB34", agent: "Specter", status: "active" },
    "persistence",
    0,
  );
  assert.equal(calls[0]?.path, "/api/v1/agents/0012AB34/task");
  const body = calls[0]?.body ?? {};
  assert.equal(body.PayloadBase64, "AQAAAAAAAAA=");
});

test("Archon 忽略持久化模式，始终按完整卸载下发 flags=7", async () => {
  const { gateway, calls } = fakeGateway();
  await uninstallTargetWith(
    gateway,
    { id: "0012AB34", agent: "Archon", status: "active" },
    "persistence",
    0,
  );
  const body = calls[0]?.body ?? {};
  assert.equal(body.CommandID, "3010");
  assert.equal(body.PayloadBase64, "BwAAAAAAAAA=");
});

test("Phantom 完整卸载发送 flags=7 的 3010", async () => {
  const { gateway, calls } = fakeGateway();
  await uninstallTargetWith(
    gateway,
    { id: "0012ab34", agent: "Phantom", status: "active" },
    "full",
    3,
  );
  const body = calls[0]?.body ?? {};
  assert.equal(body.PayloadBase64, "BwAAAAMAAAA=");
});

test("Demon 卸载：优雅结束 → 确认 Active=false → 移除记录", async () => {
  const { gateway, calls } = fakeGateway((call) => {
    if (call.method === "GET") return { body: { Active: false } };
    if (call.path.includes("deregister_only=true")) return { body: { deregistered: true } };
    return undefined;
  });

  await uninstallDemonWith(gateway, "0012AB34", { timeoutMs: 0 });

  assert.equal(calls.length, 3);
  assert.equal(calls[0]?.method, "DELETE");
  assert.equal(calls[0]?.path, "/api/v1/agents/0012AB34");
  assert.equal(calls[1]?.method, "GET");
  assert.equal(calls[1]?.path, "/api/v1/agents/0012AB34");
  assert.equal(calls[2]?.method, "DELETE");
  assert.equal(calls[2]?.path, "/api/v1/agents/0012AB34?deregister_only=true");
});

test("Demon 未在超时内退出：报错且不移除记录", async () => {
  const { gateway, calls } = fakeGateway((call) =>
    call.method === "GET" ? { body: { Active: true } } : undefined,
  );

  await assert.rejects(
    () => uninstallDemonWith(gateway, "0012AB34", { timeoutMs: 0 }),
    /未在 0 秒内回连退出/,
  );
  assert.equal(calls.some((call) => call.path.includes("deregister_only=true")), false);
});

test("Demon 记录已被移除（GET 404）视为成功", async () => {
  const { gateway, calls } = fakeGateway((call) => {
    if (call.method === "GET") {
      return { error: "http://x returned HTTP 404: {\"error\":{\"code\":\"agent_not_found\"}}" };
    }
    return undefined;
  });

  await uninstallDemonWith(gateway, "0012AB34", { timeoutMs: 0 });
  assert.equal(calls[calls.length - 1]?.path, "/api/v1/agents/0012AB34?deregister_only=true");
});

test("批量卸载混合家族：按 id 去重并按家族分派", async () => {
  const { gateway, calls } = fakeGateway((call) => {
    if (call.method === "GET") return { body: { Active: false } };
    if (call.path.includes("deregister_only=true")) return { body: { deregistered: true } };
    return undefined;
  });
  const targets: UninstallTarget[] = [
    { id: "DEMON001", agent: "Demon", status: "active" },
    { id: "SPEC0001", agent: "Specter", status: "active" },
    { id: "DEMON001", agent: "Demon", status: "active" },
    { id: "ARCH0001", agent: "Archon", status: "active" },
  ];
  const progress: Array<[number, number]> = [];

  const results = await batchUninstallAgentsWith(
    gateway,
    targets,
    "full",
    3,
    2,
    (done, total) => progress.push([done, total]),
    { timeoutMs: 0 },
  );

  assert.deepEqual(
    results.map((item) => item.agentId),
    ["DEMON001", "SPEC0001", "ARCH0001"],
  );
  assert.equal(results.every((item) => item.ok), true);
  // Demon 3 次调用（DELETE / GET / DELETE）+ Specter 1 次 + Archon 1 次
  assert.equal(calls.length, 5);
  assert.equal(
    calls.filter((call) => call.method === "POST").length,
    2,
  );
  assert.equal(progress[progress.length - 1]?.[0], 3);
  assert.equal(progress[progress.length - 1]?.[1], 3);
});

test("批量卸载单条失败不中断其余会话", async () => {
  const { gateway } = fakeGateway((call) => {
    if (call.path.includes("FAIL")) {
      return { error: "boom" };
    }
    return undefined;
  });
  const results = await batchUninstallAgentsWith(
    gateway,
    [
      { id: "A1", agent: "Specter", status: "active" },
      { id: "FAIL", agent: "Phantom", status: "active" },
      { id: "A2", agent: "Archon", status: "active" },
    ],
  );
  assert.equal(results.length, 3);
  assert.equal(results[0]?.ok, true);
  assert.equal(results[1]?.ok, false);
  assert.match(results[1]?.message ?? "", /boom/);
  assert.equal(results[2]?.ok, true);
});

test("汇总按成功 / 部分失败 / 全失败给出三色语气", () => {
  assert.equal(summarizeBatchUninstallResults([]).tone, "success");
  assert.equal(
    summarizeBatchUninstallResults([
      { agentId: "A1", ok: true, message: null },
      { agentId: "A2", ok: true, message: null },
    ]).tone,
    "success",
  );
  assert.equal(
    summarizeBatchUninstallResults([
      { agentId: "A1", ok: true, message: null },
      { agentId: "A2", ok: false, message: "失败" },
    ]).tone,
    "warn",
  );
  assert.equal(
    summarizeBatchUninstallResults([{ agentId: "A1", ok: false, message: "失败" }]).tone,
    "error",
  );
});

test("批量文案区分成功、部分失败、全失败，并说明跳过数量", () => {
  assert.equal(
    batchUninstallMessage({ total: 2, succeeded: 2, failed: 0, tone: "success", failedIds: [] }, 1),
    "卸载完成：2 个会话，已跳过 1 个休眠会话",
  );
  assert.match(
    batchUninstallMessage({ total: 2, succeeded: 0, failed: 2, tone: "error", failedIds: ["A"] }),
    /均未完成/,
  );
  assert.match(
    batchUninstallMessage({ total: 2, succeeded: 1, failed: 1, tone: "warn", failedIds: ["A"] }),
    /部分完成/,
  );
  assert.equal(
    batchUninstallMessage({ total: 0, succeeded: 0, failed: 0, tone: "success", failedIds: [] }),
    "没有可卸载的在线会话",
  );
});
