//! screenStreamCommand 的单元测试：锁定 2590 的路径、命令 id 与载荷。
//!
//! 这类字段拼错 tsc 查不出来，只有 Rust 侧会以 INVALID_ARGS 回绝；
//! 因此用假 gateway 断言实际发出的任务体，与真实联调结果对齐。
//!
//! 载荷契约（与 teamserver / agent 对齐）：
//! - 1 字节：只有动作位，agent 用回调地址 + 默认端口（旧行为）；
//! - 3 字节：动作位 + 大端 u16 端口；
//! - 4 字节起：再追加 host_len 与 UTF-8 主机名。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenStreamCommand.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import type { AgentTaskRequest } from "./agentTypes.ts";
import {
  SCREEN_STREAM_COMMAND_ID,
  SCREEN_STREAM_START_PAYLOAD,
  SCREEN_STREAM_STOP_PAYLOAD,
  buildScreenStreamPayload,
  buildScreenStreamTask,
  normalizeScreenUdpEndpoint,
  setScreenStreamWith,
} from "./screenStreamCommand.ts";

/** 一次 gateway 调用记录。 */
interface GatewayCall {
  /** 调用的是哪个通道方法。 */
  kind: "task" | "output" | "kill" | "show";
  /** 目标 agent id，保持调用方原始大小写。 */
  agentId: string;
  /** kind=task 时的任务体。 */
  body?: AgentTaskRequest;
}

/** 假 gateway：记录 task 调用并返回固定的入队结果。 */
function fakeGateway(): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async task(agentId, body) {
      calls.push({ kind: "task", agentId, body });
      return { agent_id: "0012AB34", task_id: "00000001", queued_jobs: 1 };
    },
    async output() {
      throw new Error("screenStreamCommand 不应调用 output");
    },
    async kill() {
      throw new Error("screenStreamCommand 不应调用 kill");
    },
    async show() {
      throw new Error("screenStreamCommand 不应调用 show");
    },
  };
  return { gateway, calls };
}

/**
 * 把 base64 载荷还原成字节数组。
 *
 * 参数收 unknown：调用点既有强类型 `PayloadBase64?: string`，
 * 也有假 gateway 记录下来的 `Record<string, unknown>` 值。
 */
function payloadBytes(value: unknown): Uint8Array {
  if (typeof value !== "string") {
    throw new Error("测试夹具缺少 PayloadBase64 字符串");
  }
  return Uint8Array.from(atob(value), (char) => char.charCodeAt(0));
}

/** 断言回调确实抛出 RangeError；node:assert 的最小类型声明不支持错误类型参数。 */
function expectRangeError(fn: () => unknown, label: string): void {
  let caught: unknown;
  try {
    fn();
  } catch (error) {
    caught = error;
  }
  assert.ok(
    caught instanceof RangeError,
    `${label} 应抛 RangeError，实际：${String(caught)}`,
  );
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
  // 无端点时必须保持单字节旧载荷，不能悄悄补默认端口。
  assert.deepEqual(Array.from(payloadBytes(body.PayloadBase64)), [0x01]);
});

test("停止命令使用单字节 0x00 载荷", () => {
  const body = buildScreenStreamTask("0012AB34", false);
  assert.equal(body.PayloadBase64, SCREEN_STREAM_STOP_PAYLOAD);
  assert.equal(body.CommandLine, "screen-stream stop");
  assert.deepEqual(Array.from(payloadBytes(body.PayloadBase64)), [0x00]);
});

test("停止命令即使带端点也忽略端点", () => {
  const body = buildScreenStreamTask("0012AB34", false, { port: 2601, host: "10.0.0.5" });
  assert.equal(body.PayloadBase64, SCREEN_STREAM_STOP_PAYLOAD);
  assert.deepEqual(Array.from(payloadBytes(body.PayloadBase64)), [0x00]);
});

test("启动 + 端口：端口按大端序写入（2601 → 0x0A 0x29）", () => {
  const body = buildScreenStreamTask("0012ab34", true, { port: 2601 });
  assert.equal(body.CommandLine, "screen-stream start");
  assert.deepEqual(Array.from(payloadBytes(body.PayloadBase64)), [0x01, 0x0a, 0x29]);
});

test("启动 + 端口 + ASCII 主机：host_len 后跟 UTF-8 字节", () => {
  const body = buildScreenStreamTask("0012ab34", true, { port: 2601, host: "10.0.0.5" });
  assert.deepEqual(
    Array.from(payloadBytes(body.PayloadBase64)),
    [0x01, 0x0a, 0x29, 8, 0x31, 0x30, 0x2e, 0x30, 0x2e, 0x30, 0x2e, 0x35],
  );
});

test("中文主机按 UTF-8 字节数写入 host_len", () => {
  // “屏幕”两个汉字，UTF-8 各 3 字节，host_len 必须是 6 而不是 2。
  const payload = buildScreenStreamPayload(true, { port: 2601, host: "屏幕" });
  assert.equal(payload.length, 4 + 6);
  assert.equal(payload[3], 6);
  assert.equal(new TextDecoder().decode(payload.slice(4)), "屏幕");
});

test("host_len 边界：255 字节可带，258 字节退化为仅端口", () => {
  // “屏”是 3 字节，85 个正好 255 字节，是单字节 host_len 的上限。
  const maxHost = "屏".repeat(85);
  const accepted = buildScreenStreamPayload(true, { port: 2601, host: maxHost });
  assert.equal(accepted.length, 4 + 255);
  assert.equal(accepted[3], 255);

  // 86 个汉字 = 258 字节，超出 host_len 上限：丢掉 host，保住推流。
  const overHost = "屏".repeat(86);
  const fallback = buildScreenStreamPayload(true, { port: 2601, host: overHost });
  assert.deepEqual(Array.from(fallback), [0x01, 0x0a, 0x29]);
});

test("非法端口一律抛 RangeError", () => {
  expectRangeError(() => buildScreenStreamPayload(true, { port: 0 }), "端口 0");
  expectRangeError(() => buildScreenStreamPayload(true, { port: 65536 }), "端口 65536");
  expectRangeError(() => buildScreenStreamPayload(true, { port: 2601.5 }), "端口 2601.5");
  expectRangeError(() => buildScreenStreamPayload(true, { port: Number.NaN }), "端口 NaN");
  expectRangeError(() => buildScreenStreamPayload(true, { port: -1 }), "端口 -1");
});

test("normalizeScreenUdpEndpoint：缺失/非法端口回退 undefined，空主机只留端口", () => {
  assert.equal(normalizeScreenUdpEndpoint(null, "10.0.0.5"), undefined);
  assert.equal(normalizeScreenUdpEndpoint(undefined, "10.0.0.5"), undefined);
  assert.equal(normalizeScreenUdpEndpoint(0, "10.0.0.5"), undefined);
  assert.equal(normalizeScreenUdpEndpoint(65536, "10.0.0.5"), undefined);
  assert.equal(normalizeScreenUdpEndpoint(2601.5, "10.0.0.5"), undefined);
  // 空串 / 全空白都视为「没有主机」，只保留端口。
  assert.deepEqual(normalizeScreenUdpEndpoint(2601, ""), { port: 2601 });
  assert.deepEqual(normalizeScreenUdpEndpoint(2601, "   "), { port: 2601 });
  assert.deepEqual(normalizeScreenUdpEndpoint(2601, null), { port: 2601 });
  // 正常主机去掉首尾空白后原样传递。
  assert.deepEqual(normalizeScreenUdpEndpoint(2601, " 10.0.0.5 "), {
    port: 2601,
    host: "10.0.0.5",
  });
});

test("下发任务走 task 通道且请求体字段完整", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await setScreenStreamWith(gateway, "0012ab34", true);
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.kind, "task");
  // 通道层保留调用方传入的大小写；命令体里的 DemonID 才统一转大写。
  assert.equal(call.agentId, "0012ab34");
  assert.deepEqual(Object.keys(call.body ?? {}).sort(), [
    "CommandID",
    "CommandLine",
    "DemonID",
    "PayloadBase64",
    "TaskID",
  ]);
});

test("下发时端点进入 PayloadBase64", async () => {
  const { gateway, calls } = fakeGateway();
  await setScreenStreamWith(gateway, "0012ab34", true, { port: 2601, host: "10.0.0.5" });
  assert.equal(calls.length, 1);
  const body = calls[0]!.body;
  assert.equal(body?.CommandID, SCREEN_STREAM_COMMAND_ID);
  assert.deepEqual(
    Array.from(payloadBytes(body?.PayloadBase64)),
    [0x01, 0x0a, 0x29, 8, 0x31, 0x30, 0x2e, 0x30, 0x2e, 0x30, 0x2e, 0x35],
  );
});