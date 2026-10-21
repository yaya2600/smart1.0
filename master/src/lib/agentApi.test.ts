//! agentApi 的单元测试：锁定「请求路径 / 请求体组装」两件事。
//!
//! 为什么必须测：字段名拼错（如漏了大驼峰 CommandLine）、漏发必填 key、
//! 或 Args 载荷格式不对，teamserver 都会直接 4xx，而这类错误 tsc 查不出来。
//!
//! 做法：所有网络动作走可注入的 AgentGateway，测试注入假 gateway
//! 记录调用并返回预置响应，不触碰 invoke（node 环境下没有 Tauri）。
//!
//! 另一层保障：期望值不是拍脑袋写的，而是与 Rust 参考实现
//! client-cli/src/commands/agent/exec.rs 逐字段对齐，并用真实 teamserver
//! 验证过能返回 202（见 git log 说明）。
//!
//! 运行：npm test
//! 执行：node --experimental-strip-types --test src/lib/agentApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { fetchAgentOutputWith, taskAgentWith, type AgentGateway } from "./agentApi.ts";

/** 假 gateway 的一次调用记录。 */
interface GatewayCall {
  method: string;
  path: string;
  /** 反序列化后的请求体（GET 无请求体时为 undefined）。 */
  body: unknown;
}

/** 构造带调用记录的假 gateway：按队列返回预置响应（对象自动 JSON 序列化）。 */
function fakeGateway(responses: unknown[]): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const gateway: AgentGateway = {
    async send(method, path, body) {
      calls.push({ method, path, body: body ? JSON.parse(body) : undefined });
      const next = responses.shift();
      if (next === undefined) return "";
      return typeof next === "string" ? next : JSON.stringify(next);
    },
  };
  return { gateway, calls };
}

/**
 * 计算 `base64("/c whoami")`，与 Rust 侧 common/src/demon/commands.rs 的
 * format_proc_create_args 对同一输入必须产出同一字符串。
 */
const EXPECTED_WHOAMI_B64 = "L2Mgd2hvYW1p";

test("taskAgentWith 下发 POST 到 /task，请求体用大驼峰字段", async () => {
  const { gateway, calls } = fakeGateway([
    { agent_id: "A1B2C3D4", task_id: "t-1", queued_jobs: 1 },
  ]);

  const result = await taskAgentWith(gateway, "a1b2c3d4", "whoami");

  assert.equal(result.agent_id, "A1B2C3D4");
  assert.equal(result.task_id, "t-1");
  assert.equal(result.queued_jobs, 1);

  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].path, "/api/v1/agents/a1b2c3d4/task");
  // 字段名必须与 Rust AgentTaskInfo 的 serde rename 完全一致。
  // TaskID / CommandLine / DemonID / CommandID 四个 key 缺一不可
  // （服务端未标 serde default，缺 key 会 422 并点名缺失字段）；
  // CommandID 必须是十进制数字串（4112 = CommandProc 0x1010）。
  assert.deepEqual(calls[0].body, {
    TaskID: "",
    CommandID: "4112",
    CommandLine: "whoami",
    DemonID: "A1B2C3D4",
    SubCommand: "create",
    Args: `0;TRUE;TRUE;C:\\Windows\\System32\\cmd.exe;${EXPECTED_WHOAMI_B64}`,
  });
});

test("taskAgentWith 的 Args 与 Rust format_proc_create_args 逐字节一致", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "whoami");
  const args = (calls[0].body as { Args: string }).Args;
  // 五段式：state;verbose;piped;program;base64(cmd_tail)
  const parts = args.split(";");
  assert.equal(parts.length, 5);
  assert.equal(parts[0], "0");
  assert.equal(parts[1], "TRUE");
  assert.equal(parts[2], "TRUE");
  assert.equal(parts[3], "C:\\Windows\\System32\\cmd.exe");
  // 末段是 `/c whoami` 的 base64，前端与 agent 必须对得上
  assert.equal(atob(parts[4]), "/c whoami");
});

test("taskAgentWith 剥掉已存在的 cmd.exe /c 前缀，避免嵌套 CMD", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "cmd.exe /c whoami");
  const parts = (calls[0].body as { Args: string }).Args.split(";");
  // 不能再包一层 /c，否则 agent 会起两个 CMD
  assert.equal(atob(parts[4]), "/c whoami");
});

test("taskAgentWith 对截图命令改用 CommandScreenshot 且不带 SubCommand/Args", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "screenshot", "screenshot");
  assert.deepEqual(calls[0].body, {
    TaskID: "",
    CommandID: "2510",
    CommandLine: "screenshot",
    DemonID: "DEADBEEF",
  });
});

test("taskAgentWith 对非 ASCII 命令行也能编码（UTF-8 → base64）", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  // 中文参数：btoa 直接吃会抛错，必须走 UTF-8 编码
  await taskAgentWith(gateway, "deadbeef", "echo 你好");
  const parts = (calls[0].body as { Args: string }).Args.split(";");
  // atob 返回的是 latin1 二进制串而非 UTF-8 文本，正确解码要走 TextDecoder
  const decoded = new TextDecoder().decode(
    Uint8Array.from(atob(parts[4]), (c) => c.charCodeAt(0)),
  );
  assert.equal(decoded, "/c echo 你好");
});

test("taskAgentWith 把路径中的 agent id 做 URL 编码（防注入）", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "0x1f/../../admin", "whoami");
  // 斜杠必须被编码，否则会变成另一条路径
  assert.equal(calls[0].path.includes("../"), false);
  assert.match(calls[0].path, /^\/api\/v1\/agents\/0x1f%2F\.\.%2F\.\.%2Fadmin\/task$/);
});

test("taskAgentWith 透传服务端错误（不吞异常）", async () => {
  const gateway: AgentGateway = {
    async send() {
      throw new Error("404 agent not found");
    },
  };
  await assert.rejects(() => taskAgentWith(gateway, "deadbeef", "whoami"), /404/);
});

test("fetchAgentOutputWith 不带 since 时不附加查询串", async () => {
  const { gateway, calls } = fakeGateway([{ total: 0, entries: [] }]);
  const page = await fetchAgentOutputWith(gateway, "a1b2c3d4");
  assert.equal(page.total, 0);
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].path, "/api/v1/agents/a1b2c3d4/output");
  // GET 不应带请求体
  assert.equal(calls[0].body, undefined);
});

test("fetchAgentOutputWith with since=0 still passes the query parameter", async () => {
  const { gateway, calls } = fakeGateway([{ total: 0, entries: [] }]);
  await fetchAgentOutputWith(gateway, "a1b2c3d4", 0);
  // 0 is a valid cursor and must not be dropped (the service accepts strictly-greater-than-0)
  assert.equal(calls[0].path, "/api/v1/agents/a1b2c3d4/output?since=0");
});

test("fetchAgentOutputWith 按行号严格大于游标传参", async () => {
  const { gateway, calls } = fakeGateway([
    {
      total: 2,
      entries: [
        {
          id: 43,
          task_id: "t-1",
          command_id: 7,
          request_id: 9,
          response_type: "OUTPUT",
          message: "",
          output: "lab\\\\user",
          command_line: "whoami",
          operator: "Neo",
          received_at: "2026-10-20T10:00:00Z",
          exit_code: 0,
        },
      ],
    },
  ]);
  const page = await fetchAgentOutputWith(gateway, "a1b2c3d4", 42);
  assert.equal(calls[0].path, "/api/v1/agents/a1b2c3d4/output?since=42");
  assert.equal(page.entries.length, 1);
  assert.equal(page.entries[0].id, 43);
  assert.equal(page.entries[0].output, "lab\\\\user");
});