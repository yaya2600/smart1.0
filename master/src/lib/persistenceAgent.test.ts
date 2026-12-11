//! persistenceAgent 的单元测试：锁定 3000 的原始载荷字节与 sendRaw 通道（零 Base64）。
//!
//! 3000 的字段顺序一旦写错，Agent 会把 method 当 op、把长度前缀当命令，
//! 只会在运行期表现为「unknown persist method」或解析失败，因此逐字节锁定小端序布局。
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
  canManageBootPersistence,
  setBootPersistenceWith,
} from "./persistenceAgent.ts";

/** 一次 gateway 调用记录。 */
interface GatewayCall {
  /** 调用的是哪个通道方法。 */
  kind: "task" | "sendRaw" | "output" | "kill" | "show";
  /** 目标 agent id，保持调用方原始大小写。 */
  agentId: string;
  /** kind=sendRaw 时的命令号。 */
  commandId?: number;
  /** kind=sendRaw 时的原始二进制载荷。 */
  payload?: Uint8Array;
  /** kind=sendRaw 时的展示命令行。 */
  commandLine?: string;
}

/** 假 gateway：只记录 sendRaw 调用并返回固定的入队结果。 */
function fakeGateway(): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async task() {
      throw new Error("persistenceAgent 不应调用 task");
    },
    async sendRaw(agentId, commandId, payload, commandLine) {
      calls.push({ kind: "sendRaw", agentId, commandId, payload, commandLine });
      return { agent_id: "4A49A879", task_id: "00000001", queued_jobs: 1 };
    },
    async output() {
      throw new Error("persistenceAgent 不应调用 output");
    },
    async kill() {
      throw new Error("persistenceAgent 不应调用 kill");
    },
    async show() {
      throw new Error("persistenceAgent 不应调用 show");
    },
  };
  return { gateway, calls };
}

test("默认安装载荷为 crontab=1、install=0、稳定路径和日志重定向", () => {
  const bytes = buildPersistPayload();
  const cmdBytes = new TextEncoder().encode(PHANTOM_BOOT_COMMAND);
  assert.equal(bytes.length, 12 + cmdBytes.length);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  assert.equal(view.getUint32(0, true), 1);
  assert.equal(view.getUint32(4, true), 0);
  assert.equal(view.getInt32(8, true), cmdBytes.length);
  assert.equal(new TextDecoder().decode(bytes.slice(12)), PHANTOM_BOOT_COMMAND);
  assert.equal(PHANTOM_BOOT_COMMAND, "/usr/local/bin/phantom >/var/log/phantom.log 2>&1");
  assert.equal(PHANTOM_PERSIST_METHOD_CRON, 1);
  assert.equal(PHANTOM_PERSIST_OP_INSTALL, 0);
});

test("短命令载荷的长度前缀按 UTF-8 字节数写，不按字符数写", () => {
  const bytes = buildPersistPayload(1, 0, "/usr/local/bin/phantom");
  const expected = new Uint8Array([
    1, 0, 0, 0, 0, 0, 0, 0, 22, 0, 0, 0,
    ...new TextEncoder().encode("/usr/local/bin/phantom"),
  ]);
  assert.deepEqual(bytes, expected);
});

test("删除载荷只有 method 和 op 两个 u32，共 8 字节", () => {
  assert.deepEqual(
    Array.from(buildPersistPayload(1, PHANTOM_PERSIST_OP_REMOVE)),
    [1, 0, 0, 0, 1, 0, 0, 0],
  );
});

test("下发任务走 sendRaw 通道且参数完整", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await setBootPersistenceWith(gateway, "4a49a879", true);
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.kind, "sendRaw");
  assert.equal(call.agentId, "4a49a879");
  assert.equal(call.commandId, Number(PERSIST_COMMAND_ID));
  assert.match(call.commandLine ?? "", /install phantom boot persistence/);
  assert.deepEqual(call.payload, buildPersistPayload());
});

test("只有在线 Phantom 允许管理开机自启", () => {
  assert.equal(canManageBootPersistence({ agent: "Phantom", status: "active" }), true);
  assert.equal(canManageBootPersistence({ agent: "Phantom", status: "sleep" }), false);
  assert.equal(canManageBootPersistence({ agent: "Specter", status: "active" }), false);
  assert.equal(canManageBootPersistence({ agent: "Archon", status: "active" }), false);
  assert.match(bootPersistenceUnavailableReason({ agent: "Specter", status: "active" }) ?? "", /Phantom/);
  assert.match(bootPersistenceUnavailableReason({ agent: "Phantom", status: "sleep" }) ?? "", /休眠/);
});
