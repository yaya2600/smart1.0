//! socketsApi 的单元测试：锁定端口 / IPv4 校验口径、任务体形状与命令透传。
//!
//! 两类协议细节一旦漂移只会在运行期暴露：
//! - 端口与 IPv4 的接受范围必须和 Rust `sockets.rs` 完全一致；
//! - `rportfwd` 任务体的字段名、命令号、socket 编号进制必须和 agent 一致。
//!
//! 运行：node --experimental-strip-types --test src/lib/socketsApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  SOCKET_COMMAND_ID,
  buildRportfwdAddTask,
  buildRportfwdRemoveTask,
  canRelay,
  isIpv4,
  normalizeAgentId,
  parsePort,
  rportfwdAddWith,
  rportfwdClearWith,
  rportfwdListWith,
  rportfwdRemoveWith,
  socketErrorText,
  socksAddWith,
  socksClearWith,
  socksKillWith,
  socksListWith,
  type SocketRelayGateway,
} from "./socketsApi.ts";

/** 断言端口被接受并返回期望数值。 */
function expectPortOk(input: string, expected: number): void {
  const result = parsePort(input);
  assert.equal(result.ok, true, `端口 ${JSON.stringify(input)} 应被接受`);
  if (!result.ok) return;
  assert.equal(result.value, expected);
}

/** 断言端口被拒绝且带中文原因。 */
function expectPortError(input: string): void {
  const result = parsePort(input);
  assert.equal(result.ok, false, `端口 ${JSON.stringify(input)} 应被拒绝`);
  if (result.ok) return;
  assert.ok(result.error.length > 0, "拒绝时必须给出可展示的原因");
}

/** 一次假 gateway 调用记录。 */
interface RelayCall {
  /** 被调用的通道方法名。 */
  kind: string;
  /** 调用方传入的原始参数，顺序保持原样。 */
  args: unknown[];
}

/** 构造只记录调用的假 gateway；返回值只用于让 Promise 落地。 */
function makeGateway(calls: RelayCall[]): SocketRelayGateway {
  return {
    async socksList(agentId) {
      calls.push({ kind: "socksList", args: [agentId] });
      return [];
    },
    async socksAdd(agentId, port, bindAddr) {
      calls.push({ kind: "socksAdd", args: [agentId, port, bindAddr] });
      return { message: "ok", port: Number(port) };
    },
    async socksKill(agentId, port) {
      calls.push({ kind: "socksKill", args: [agentId, port] });
      return { message: "ok" };
    },
    async socksClear(agentId) {
      calls.push({ kind: "socksClear", args: [agentId] });
      return { message: "ok" };
    },
    async rportfwdList(agentId) {
      calls.push({ kind: "rportfwdList", args: [agentId] });
      return [];
    },
    async rportfwdAdd(agentId, bindIp, bindPort, forwardIp, forwardPort) {
      calls.push({ kind: "rportfwdAdd", args: [agentId, bindIp, bindPort, forwardIp, forwardPort] });
      return { message: "ok" };
    },
    async rportfwdRemove(agentId, socketId) {
      calls.push({ kind: "rportfwdRemove", args: [agentId, socketId] });
      return { message: "ok" };
    },
    async rportfwdClear(agentId) {
      calls.push({ kind: "rportfwdClear", args: [agentId] });
      return { message: "ok" };
    },
  };
}

test("parsePort 接受 1..=65535 的十进制端口并裁掉空白", () => {
  expectPortOk("1", 1);
  expectPortOk("65535", 65535);
  expectPortOk(" 65535 ", 65535);
  expectPortOk("1080", 1080);
});

test("parsePort 拒绝空值、越界与非十进制写法", () => {
  for (const input of ["", "   ", "0", "65536", "-1", "abc", "80.5", "+80", "0x50"]) {
    expectPortError(input);
  }
});

test("isIpv4 只接受四段 0..=255 的点分十进制", () => {
  for (const input of ["10.10.10.61", "0.0.0.0", "255.255.255.255", " 127.0.0.1 "]) {
    assert.equal(isIpv4(input), true, `${JSON.stringify(input)} 应是合法 IPv4`);
  }
  for (const input of ["", "10.10.10", "10..1.1", "10.10.10.256", "abc", "::1", "1.2.3.4.5"]) {
    assert.equal(isIpv4(input), false, `${JSON.stringify(input)} 应被拒绝`);
  }
});

test("normalizeAgentId 输出 8 位大写十六进制且去掉 0x", () => {
  assert.equal(normalizeAgentId("0x1a"), "0000001A");
  assert.equal(normalizeAgentId(" 1a "), "0000001A");
  assert.equal(normalizeAgentId("DEADBEEF"), "DEADBEEF");
});

test("buildRportfwdAddTask 固化 CommandID 2540 与四段分号载荷", () => {
  const task = buildRportfwdAddTask("1a", " 0.0.0.0 ", "8080", "10.10.10.61", " 22 ");
  assert.equal(task.CommandID, "2540");
  assert.equal(task.CommandID, SOCKET_COMMAND_ID);
  assert.equal(task.DemonID, "0000001A");
  assert.equal(task.Command, "rportfwd add");
  assert.equal(task.Params, "0.0.0.0;8080;10.10.10.61;22");
  assert.equal(task.TaskID, "", "TaskID 空串表示由服务端补号");
});

test("buildRportfwdRemoveTask 的 socket 编号用小写十六进制", () => {
  const task = buildRportfwdRemoveTask("0x1A", 26);
  assert.equal(task.Command, "rportfwd remove");
  assert.equal(task.Params, "1a");
  assert.equal(task.DemonID, "0000001A");
  assert.equal(task.TaskID, "");
});

test("canRelay 只认在线会话", () => {
  assert.equal(canRelay({ status: "active" }), true);
  assert.equal(canRelay({ status: "sleep" }), false);
});

test("socketErrorText 剥掉稳定错误码前缀并保留原文", () => {
  assert.equal(socketErrorText("INVALID_ARGS: 端口不能为空"), "端口不能为空");
  assert.equal(socketErrorText(new Error("NOT_FOUND: 未知会话")), "未知会话");
  assert.equal(socketErrorText("网络错误"), "网络错误");
});

test("8 个注入版函数按签名顺序透传参数", async () => {
  const calls: RelayCall[] = [];
  const gateway = makeGateway(calls);

  await socksListWith(gateway, "0000001A");
  await socksAddWith(gateway, "0000001A", "1080", "0.0.0.0");
  await socksKillWith(gateway, "0000001A", "1080");
  await socksClearWith(gateway, "0000001A");
  await rportfwdListWith(gateway, "0000001A");
  await rportfwdAddWith(gateway, "0000001A", "0.0.0.0", "8080", "10.10.10.61", "22");
  await rportfwdRemoveWith(gateway, "0000001A", 26);
  await rportfwdClearWith(gateway, "0000001A");

  assert.deepEqual(calls, [
    { kind: "socksList", args: ["0000001A"] },
    { kind: "socksAdd", args: ["0000001A", "1080", "0.0.0.0"] },
    { kind: "socksKill", args: ["0000001A", "1080"] },
    { kind: "socksClear", args: ["0000001A"] },
    { kind: "rportfwdList", args: ["0000001A"] },
    { kind: "rportfwdAdd", args: ["0000001A", "0.0.0.0", "8080", "10.10.10.61", "22"] },
    { kind: "rportfwdRemove", args: ["0000001A", 26] },
    { kind: "rportfwdClear", args: ["0000001A"] },
  ]);
});

test("socksAddWith 不传 bindAddr 时原样透传 undefined", async () => {
  const calls: RelayCall[] = [];
  const gateway = makeGateway(calls);

  await socksAddWith(gateway, "0000001A", "1080");

  assert.deepEqual(calls, [{ kind: "socksAdd", args: ["0000001A", "1080", undefined] }]);
});
