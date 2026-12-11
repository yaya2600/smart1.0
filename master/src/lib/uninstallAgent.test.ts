//! uninstallAgent 的单元测试：锁定 3010 原始二进制载荷、四类家族分派与 Demon 两阶段流程。
//!
//! 这些字段 tsc 查不出来，拼错只会在运行期被 Rust 侧以 `INVALID_ARGS` 回绝，
//! 因此用假 gateway 断言实际发出的 sendRaw 原始字节（零 Base64）。
//!
//! 运行：node --experimental-strip-types --test src/lib/uninstallAgent.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import type {
  AgentKillMode,
  AgentKillResult,
  AgentOutputPage,
  AgentShowRecord,
  AgentTaskQueued,
  AgentTaskRequest,
} from "./agentTypes.ts";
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
  /** 调用的是哪个通道方法。 */
  kind: "task" | "sendRaw" | "output" | "kill" | "show";
  /** 目标 agent id，保持调用方原始大小写。 */
  agentId: string;
  /** kind=task 时的任务体。 */
  body?: AgentTaskRequest;
  /** kind=sendRaw 时的命令号。 */
  commandId?: number;
  /** kind=sendRaw 时的原始二进制载荷。 */
  payload?: Uint8Array;
  /** kind=sendRaw 时的展示命令行。 */
  commandLine?: string;
  /** kind=output 时的游标。 */
  since?: number;
  /** kind=kill 时的结束语义。 */
  mode?: AgentKillMode;
}

/** 假响应：body 为成功返回，error 为抛出的错误文本。 */
interface FakeResponse {
  body?: unknown;
  error?: string;
}

/**
 * 假 gateway。
 *
 * responder 返回 undefined 时使用各通道的默认成功响应；
 * 需要模拟「Agent 仍在线」或「记录已被移除」时在测试里显式返回。
 */
function fakeGateway(responder?: (call: GatewayCall) => FakeResponse | undefined): {
  gateway: AgentGateway;
  calls: GatewayCall[];
} {
  const calls: GatewayCall[] = [];

  /** 统一跑一遍 responder，并把错误/返回值翻译成对应类型。 */
  const respond = <T>(call: GatewayCall, fallback: T): T => {
    calls.push(call);
    const result = responder?.(call);
    if (result?.error) throw new Error(result.error);
    return (result?.body !== undefined ? result.body : fallback) as T;
  };

  const gateway: AgentGateway = {
    async task(agentId, body) {
      const queued: AgentTaskQueued = {
        agent_id: "0012AB34",
        task_id: "00000001",
        queued_jobs: 1,
      };
      return respond({ kind: "task", agentId, body }, queued);
    },
    async sendRaw(agentId, commandId, payload, commandLine) {
      const queued: AgentTaskQueued = {
        agent_id: "0012AB34",
        task_id: "00000001",
        queued_jobs: 1,
      };
      return respond({ kind: "sendRaw", agentId, commandId, payload, commandLine }, queued);
    },
    async output(agentId, since) {
      const page: AgentOutputPage = { total: 0, entries: [] };
      return respond({ kind: "output", agentId, since }, page);
    },
    async kill(agentId, mode) {
      const result: AgentKillResult = {
        agent_id: agentId.toUpperCase(),
        mode,
        removed: mode !== "graceful",
      };
      return respond({ kind: "kill", agentId, mode }, result);
    },
    async show(agentId) {
      const record: AgentShowRecord = { Active: false };
      return respond({ kind: "show", agentId }, record);
    },
  };
  return { gateway, calls };
}

test("默认载荷为 flags=7、delay=3 的 8 字节小端数据", () => {
  assert.deepEqual(Array.from(buildUninstallPayload()), [7, 0, 0, 0, 3, 0, 0, 0]);
  assert.equal(DEFAULT_UNINSTALL_FLAGS, 7);
  assert.equal(DEFAULT_UNINSTALL_DELAY_SECONDS, 3);
});

test("仅清持久化模式只置位 bit0", () => {
  assert.deepEqual(
    Array.from(buildUninstallPayload(UNINSTALL_MODE_FLAGS.persistence, 0)),
    [1, 0, 0, 0, 0, 0, 0, 0],
  );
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

test("下发任务走 sendRaw 通道，CommandID 固定 3010", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await uninstallAgentWith(gateway, "0012ab34");
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.kind, "sendRaw");
  assert.equal(call.agentId, "0012ab34");
  assert.equal(call.commandId, Number(UNINSTALL_COMMAND_ID));
  assert.equal(call.commandLine, "uninstall agent (flags=7, delay=3s)");
  assert.deepEqual(Array.from(call.payload ?? []), [7, 0, 0, 0, 3, 0, 0, 0]);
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
  assert.equal(calls[0]?.kind, "sendRaw");
  assert.deepEqual(Array.from(calls[0]?.payload ?? []), [1, 0, 0, 0, 0, 0, 0, 0]);
});

test("Archon 忽略持久化模式，始终按完整卸载下发 flags=7", async () => {
  const { gateway, calls } = fakeGateway();
  await uninstallTargetWith(gateway, { id: "0012AB34", agent: "Archon", status: "active" }, "persistence", 0);
  assert.equal(calls[0]?.commandId, 3010);
  assert.deepEqual(Array.from(calls[0]?.payload ?? []), [7, 0, 0, 0, 0, 0, 0, 0]);
});

test("Phantom 完整卸载发送 flags=7 的 3010", async () => {
  const { gateway, calls } = fakeGateway();
  await uninstallTargetWith(gateway, { id: "0012ab34", agent: "Phantom", status: "active" }, "full", 3);
  assert.deepEqual(Array.from(calls[0]?.payload ?? []), [7, 0, 0, 0, 3, 0, 0, 0]);
});

test("Demon 卸载：优雅结束 → 确认 Active=false → 移除记录", async () => {
  const { gateway, calls } = fakeGateway((call) => {
    if (call.kind === "show") return { body: { Active: false } };
    return undefined;
  });

  await uninstallDemonWith(gateway, "0012AB34", { timeoutMs: 0 });

  assert.equal(calls.length, 3);
  assert.equal(calls[0]?.kind, "kill");
  assert.equal(calls[0]?.agentId, "0012AB34");
  assert.equal(calls[0]?.mode, "graceful");
  assert.equal(calls[1]?.kind, "show");
  assert.equal(calls[1]?.agentId, "0012AB34");
  assert.equal(calls[2]?.kind, "kill");
  assert.equal(calls[2]?.mode, "deregister");
});

test("Demon 未在超时内退出：报错且不移除记录", async () => {
  const { gateway, calls } = fakeGateway((call) =>
    call.kind === "show" ? { body: { Active: true } } : undefined,
  );

  await assert.rejects(
    () => uninstallDemonWith(gateway, "0012AB34", { timeoutMs: 0 }),
    /未在 0 秒内回连退出/,
  );
  assert.equal(
    calls.some((call) => call.kind === "kill" && call.mode === "deregister"),
    false,
  );
});

test("Demon 记录已被移除（show 抛 NOT_FOUND）视为成功", async () => {
  const { gateway, calls } = fakeGateway((call) => {
    if (call.kind === "show") {
      return { error: "NOT_FOUND: agent 0012AB34 不存在" };
    }
    return undefined;
  });

  await uninstallDemonWith(gateway, "0012AB34", { timeoutMs: 0 });
  assert.equal(calls[calls.length - 1]?.kind, "kill");
  assert.equal(calls[calls.length - 1]?.mode, "deregister");
});

test("批量卸载混合家族：按 id 去重并按家族分派", async () => {
  const { gateway, calls } = fakeGateway((call) =>
    call.kind === "show" ? { body: { Active: false } } : undefined,
  );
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
  assert.equal(
    results.every((item) => item.ok),
    true,
  );
  // Demon 3 次调用（kill / show / kill）+ Specter 1 次 sendRaw + Archon 1 次 sendRaw
  assert.equal(calls.length, 5);
  assert.equal(calls.filter((call) => call.kind === "sendRaw").length, 2);
  assert.equal(progress[progress.length - 1]?.[0], 3);
  assert.equal(progress[progress.length - 1]?.[1], 3);
});

test("批量卸载单条失败不中断其余会话", async () => {
  const { gateway } = fakeGateway((call) => {
    if (call.agentId.includes("FAIL")) {
      return { error: "boom" };
    }
    return undefined;
  });
  const results = await batchUninstallAgentsWith(gateway, [
    { id: "A1", agent: "Specter", status: "active" },
    { id: "FAIL", agent: "Phantom", status: "active" },
    { id: "A2", agent: "Archon", status: "active" },
  ]);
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
  assert.equal(summarizeBatchUninstallResults([{ agentId: "A1", ok: false, message: "失败" }]).tone, "error");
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
