//! screenStreamCommand 的单元测试：锁定 2590 的路径、命令 id 与载荷。
//!
//! 这类字段拼错 tsc 查不出来，只有 Rust 侧会以 INVALID_ARGS 回绝；
//! 因此用假 gateway 断言实际发出的任务体，与真实联调结果对齐。
//!
//! 载荷契约（与本机 Core / agent 对齐）：
//! - 1 字节：只有动作位，agent 用回调地址 + 默认端口（旧行为）；
//! - 3 字节：动作位 + 大端 u16 端口；
//! - 4 字节起：再追加 host_len 与 UTF-8 主机名。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenStreamCommand.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import {
  SCREEN_STREAM_COMMAND_ID,
  buildScreenStreamPayload,
  normalizeScreenUdpEndpoint,
  setScreenStreamWith,
} from "./screenStreamCommand.ts";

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

/** 假 gateway：记录 sendRaw 调用并返回固定的入队结果。 */
function fakeGateway(): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async task() {
      throw new Error("screenStreamCommand 不应调用 task");
    },
    async sendRaw(agentId, commandId, payload, commandLine) {
      calls.push({ kind: "sendRaw", agentId, commandId, payload, commandLine });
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

/** 断言回调确实抛出 RangeError；node:assert 的最小类型声明不支持错误类型参数。 */
function expectRangeError(fn: () => unknown, label: string): void {
  let caught: unknown;
  try {
    fn();
  } catch (error) {
    caught = error;
  }
  assert.ok(caught instanceof RangeError, `${label} 应抛 RangeError，实际：${String(caught)}`);
}

test("启动命令使用单字节 0x01 载荷", () => {
  assert.equal(SCREEN_STREAM_COMMAND_ID, "2590");
  // 无端点时必须保持单字节旧载荷，不能悄悄补默认端口。
  assert.deepEqual(Array.from(buildScreenStreamPayload(true)), [0x01]);
});

test("停止命令使用单字节 0x00 载荷", () => {
  assert.deepEqual(Array.from(buildScreenStreamPayload(false)), [0x00]);
});

test("停止命令即使带端点也忽略端点", () => {
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(false, { port: 2601, host: "10.0.0.5" })),
    [0x00],
  );
});

test("启动 + 端口：端口按大端序写入（2601 → 0x0A 0x29）", () => {
  assert.deepEqual(Array.from(buildScreenStreamPayload(true, { port: 2601 })), [0x01, 0x0a, 0x29]);
});

test("启动 + 端口 + ASCII 主机：host_len 后跟 UTF-8 字节", () => {
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, { port: 2601, host: "10.0.0.5" })),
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

test("下发任务走 sendRaw 通道且参数完整", async () => {
  const { gateway, calls } = fakeGateway();
  const queued = await setScreenStreamWith(gateway, "0012ab34", true);
  assert.equal(queued.queued_jobs, 1);
  assert.equal(calls.length, 1);
  const call = calls[0]!;
  assert.equal(call.kind, "sendRaw");
  assert.equal(call.agentId, "0012ab34");
  assert.equal(call.commandId, 2590);
  assert.equal(call.commandLine, "screen-stream start");
  assert.deepEqual(Array.from(call.payload ?? []), [0x01]);
});

test("下发时端点直接写入原始二进制载荷", async () => {
  const { gateway, calls } = fakeGateway();
  await setScreenStreamWith(gateway, "0012ab34", true, { port: 2601, host: "10.0.0.5" });
  assert.equal(calls.length, 1);
  assert.equal(calls[0]!.commandId, Number(SCREEN_STREAM_COMMAND_ID));
  assert.deepEqual(
    Array.from(calls[0]!.payload ?? []),
    [0x01, 0x0a, 0x29, 8, 0x31, 0x30, 0x2e, 0x30, 0x2e, 0x30, 0x2e, 0x35],
  );
});

test("启动载荷追加可选 targetFps 尾字节且兼容旧布局", () => {
  // 端口 + 主机 + 帧率
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, { port: 2601, host: "hi" }, 60)),
    [0x01, 0x0a, 0x29, 2, 0x68, 0x69, 60],
  );
  // 仅端口 + 帧率（host_len 填 0）
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, { port: 2601 }, 90)),
    [0x01, 0x0a, 0x29, 0, 90],
  );
  // 无端点 + 帧率（port=0、host_len=0）
  assert.deepEqual(Array.from(buildScreenStreamPayload(true, undefined, 60)), [0x01, 0, 0, 0, 60]);
  // 越界帧率抛 RangeError
  expectRangeError(() => buildScreenStreamPayload(true, undefined, 0), "帧率 0");
  expectRangeError(() => buildScreenStreamPayload(true, undefined, 121), "帧率 121");
});

test("启动载荷追加可选 maxHeight 分辨率编码字节（0=原画、1=1080p、2=720p）", () => {
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, { port: 2601, host: "hi" }, 60, 0)),
    [0x01, 0x0a, 0x29, 2, 0x68, 0x69, 60, 0],
  );
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, { port: 2601 }, 90, 1080)),
    [0x01, 0x0a, 0x29, 0, 90, 1],
  );
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, undefined, undefined, 720)),
    [0x01, 0, 0, 0, 60, 2],
  );
});

test("启动载荷追加可选 monitorIndex 显示器下标字节（0=屏1、1=屏2）", () => {
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, { port: 2601, host: "hi" }, 60, 1080, 1)),
    [0x01, 0x0a, 0x29, 2, 0x68, 0x69, 60, 1, 1],
  );
  assert.deepEqual(
    Array.from(buildScreenStreamPayload(true, undefined, undefined, undefined, 2)),
    [0x01, 0, 0, 0, 60, 0, 2],
  );
  expectRangeError(
    () => buildScreenStreamPayload(true, { port: 2601 }, 60, 0, 16),
    "显示器下标 16",
  );
});
