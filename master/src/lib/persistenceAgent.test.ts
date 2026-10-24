//! persistenceAgent 的单元测试：锁定 3000 的载荷字节与请求路径。
//!
//! 3000 的字段顺序一旦写错，Agent 会把 method 当 op、把长度前缀当命令，
//! 只会在运行期表现为「unknown persist method」或解析失败，因此用固定
//! base64 反向锁定字节序。
//!
//! 运行：node --experimental-strip-types --test src/lib/persistenceAgent.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import {
  PERSIST_COMMAND_ID,
  PHANTOM_BOOT_COMMAND,
  PHANTOM_PERSIST_METHOD_CRON,
  PHANTOM_PERSIST_OP_INSTALL,
  PHANTOM_PERSIST_OP_REMOVE,
  bootPersistenceUnavailableReason,
  buildPersistPayload,
  buildPersistTask,
  canManageBootPersistence,
  setBootPersistenceWith,
} from "./persistenceAgent.ts";

/** 一次 gateway 调用记录。 */
interface GatewayCall {
  /** HTTP 方法。 */
  method: string;
  /** 请求路径。 */
  path: string;
  /** 反序列化后的请求体。 */
  body: Record<string, unknown> | undefined;
}

/** 假 gateway：只记录请求并返回 202 等价体。 */
function fakeGateway(): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async send(method, path, body) {
      calls.push({ method, path, body: body ? JSON.parse(body) : undefined });
      return JSON.stringify({ agent_id: "4A49A879", task_id: "00000001", queued_jobs: 1 });
    },
  };
  return { gateway, calls };
}

test("默认安装载荷为 crontab=1、install=0、稳定路径和日志重定向", () => {
  // 字节序列：method=1 op=0 len=49 '/usr/local/bin/phantom >/var/log/phantom.log 2>&1'
  assert.equal(
    buildPersistPayload(),
    "AQAAAAAAAAAxAAAAL3Vzci9sb2NhbC9iaW4vcGhhbnRvbSA+L3Zhci9sb2cvcGhhbnRvbS5sb2cgMj4mMQ==",
  );
  assert.equal(PHANTOM_BOOT_COMMAND, "/usr/local/bin/phantom >/var/log/phantom.log 2>&1");
  assert.equal(PHANTOM_PERSIST_METHOD_CRON, 1);
  assert.equal(PHANTOM_PERSIST_OP_INSTALL, 0);
});

test("短命令载荷的长度前缀按 UTF-8 字节数写，不按字符数写", () => {
  // 字节序列：01 00 00 00 00 00 00 00 16 00 00 00 + '/usr/local/bin/phantom'
  assert.equal(
    buildPersistPayload(1, 0, "/usr/local/bin/phantom"),
    "AQAAAAAAAAAWAAAAL3Vzci9sb2NhbC9iaW4vcGhhbnRvbQ==",
  );
});

test("删除载荷只有 method 和 op 两个 u32，共 8 字节", () => {
  // 字节序列：01 00 00 00 01 00 00 00
  assert.equal(buildPersistPayload(1, PHANTOM_PERSIST_OP_REMOVE), "AQAAAAEAAAA=");
});

test("任务体字段完整，CommandID 固定 3000", () => {
  const body = buildPersistTask("4a49a879", true);
  assert.equal(body.CommandID, PERSIST_COMMAND_ID);
  assert.equal(body.DemonID, "4A49A879");
  assert.equal(body.TaskID, "");
  assert.match(body.CommandLine ?? "", /install phantom boot persistence/);
});

test("下发到 /agents/{id}/task 且使用 POST", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await setBootPersistenceWith(gateway, "4a49a879", true);
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.method, "POST");
  assert.equal(call.path, "/api/v1/agents/4a49a879/task");
  assert.deepEqual(Object.keys(call.body ?? {}).sort(), [
    "CommandID",
    "CommandLine",
    "DemonID",
    "PayloadBase64",
    "TaskID",
  ]);
});

test("只有在线 Phantom 允许管理开机自启", () => {
  assert.equal(canManageBootPersistence({ agent: "Phantom", status: "active" }), true);
  assert.equal(canManageBootPersistence({ agent: "Phantom", status: "sleep" }), false);
  assert.equal(canManageBootPersistence({ agent: "Specter", status: "active" }), false);
  assert.equal(canManageBootPersistence({ agent: "Demon", status: "active" }), false);
  assert.match(bootPersistenceUnavailableReason({ agent: "Specter", status: "active" }) ?? "", /Phantom/);
  assert.match(bootPersistenceUnavailableReason({ agent: "Phantom", status: "sleep" }) ?? "", /休眠/);
});
