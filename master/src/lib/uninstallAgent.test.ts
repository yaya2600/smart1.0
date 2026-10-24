//! uninstallAgent 的单元测试：锁定 3010 的载荷字节与请求路径。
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

/** 假 gateway：默认成功；路径包含 failId 时抛错，用于验证批量失败隔离。 */
function fakeGateway(failId?: string): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async send(method, path, body) {
      calls.push({ method, path, body: body ? JSON.parse(body) : undefined });
      if (failId && path.includes(failId)) throw new Error("teamserver 返回 404");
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

test("只有在线 Specter 允许卸载", () => {
  assert.equal(canUninstallSession({ agent: "Specter", status: "active" }), true);
  assert.equal(canUninstallSession({ agent: "Specter", status: "sleep" }), false);
  assert.equal(canUninstallSession({ agent: "Phantom", status: "active" }), false);
  assert.equal(canUninstallSession({ agent: "Demon", status: "active" }), false);
});

test("批量卸载去重、限制并发并把进度回调到总数", async () => {
  const { gateway, calls } = fakeGateway();
  const progress: Array<[number, number]> = [];
  const results = await batchUninstallAgentsWith(
    gateway,
    ["A1", "A2", "A1"],
    7,
    3,
    2,
    (done, total) => progress.push([done, total]),
  );
  assert.equal(calls.length, 2);
  assert.equal(results.length, 2);
  assert.deepEqual(
    results.map((item) => item.agentId),
    ["A1", "A2"],
  );
  const last = progress[progress.length - 1];
  assert.equal(last?.[0], 2);
  assert.equal(last?.[1], 2);
});

test("批量卸载单条失败不中断其余会话", async () => {
  const { gateway } = fakeGateway("FAIL");
  const results = await batchUninstallAgentsWith(gateway, ["A1", "FAIL", "A2"], 7, 3, 2);
  assert.equal(results.length, 3);
  assert.equal(results[0]?.ok, true);
  assert.equal(results[1]?.ok, false);
  assert.match(results[1]?.message ?? "", /404/);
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
    "卸载命令已下发：2 个会话，已跳过 1 个不支持的会话",
  );
  assert.match(
    batchUninstallMessage({ total: 2, succeeded: 0, failed: 2, tone: "error", failedIds: ["A"] }),
    /均未入队/,
  );
  assert.match(
    batchUninstallMessage({ total: 2, succeeded: 1, failed: 1, tone: "warn", failedIds: ["A"] }),
    /部分下发/,
  );
  assert.equal(
    batchUninstallMessage({ total: 0, succeeded: 0, failed: 0, tone: "success", failedIds: [] }),
    "没有可卸载的 Specter 在线会话",
  );
});
