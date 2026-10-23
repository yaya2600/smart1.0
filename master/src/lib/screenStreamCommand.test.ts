//! screenStreamCommand 的单元测试：锁定 2590 的路径、命令 id 与载荷。
//!
//! 这类字段拼错 tsc 查不出来，只有 teamserver 会以 400/422 回绝；
//! 因此用假 gateway 断言实际发出的 JSON，与真实联调结果对齐。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenStreamCommand.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import {
  SCREEN_STREAM_COMMAND_ID,
  SCREEN_STREAM_START_PAYLOAD,
  SCREEN_STREAM_STOP_PAYLOAD,
  buildScreenStreamTask,
  setScreenStreamWith,
} from "./screenStreamCommand.ts";

/** 一次 gateway 调用记录。 */
interface GatewayCall {
  /** HTTP 方法。 */
  method: string;
  /** 请求路径。 */
  path: string;
  /** 反序列化后的请求体。 */
  body: Record<string, unknown> | undefined;
}

/** 假 gateway：记录调用并返回固定的 202 响应。 */
function fakeGateway(): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async send(method, path, body) {
      calls.push({ method, path, body: body ? JSON.parse(body) : undefined });
      return JSON.stringify({ agent_id: "0012AB34", task_id: "00000001", queued_jobs: 1 });
    },
  };
  return { gateway, calls };
}

test("启动命令使用 2590 与单字节 0x01 载荷", () => {
  const body = buildScreenStreamTask("0012ab34", true);
  assert.equal(body.CommandID, SCREEN_STREAM_COMMAND_ID);
  assert.equal(body.PayloadBase64, SCREEN_STREAM_START_PAYLOAD);
  assert.equal(body.CommandLine, "screen-stream start");
  // agent id 统一转大写，服务端会与路径参数做大小写敏感比较。
  assert.equal(body.DemonID, "0012AB34");
  // TaskID 留空交给服务端分配。
  assert.equal(body.TaskID, "");
});

test("停止命令使用单字节 0x00 载荷", () => {
  const body = buildScreenStreamTask("0012AB34", false);
  assert.equal(body.PayloadBase64, SCREEN_STREAM_STOP_PAYLOAD);
  assert.equal(body.CommandLine, "screen-stream stop");
});

test("下发到 /agents/{id}/task 且请求体字段完整", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await setScreenStreamWith(gateway, "0012ab34", true);
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.method, "POST");
  // 路径沿用调用方传入的大小写；服务端按十六进制解析，不区分大小写。
  assert.equal(call.path, "/api/v1/agents/0012ab34/task");
  assert.deepEqual(Object.keys(call.body ?? {}).sort(), [
    "CommandID",
    "CommandLine",
    "DemonID",
    "PayloadBase64",
    "TaskID",
  ]);
});