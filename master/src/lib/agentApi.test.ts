//! agentApi 的单元测试：锁定「任务体组装 / 游标传递」两件事。
//!
//! 为什么必须测：字段名拼错（如漏了大驼峰 CommandLine）、漏发必填 key、
//! 或 Args 载荷格式不对，后端 `agent_task` 都会直接拒绝，而这类错误 tsc 查不出来。
//!
//! 做法：所有动作走可注入的 AgentGateway，测试注入假 gateway
//! 记录调用并返回预置响应，不触碰 invoke（node 环境下没有 Tauri）。
//!
//! v2 起不再有 REST：gateway 只有 task / output / kill / show 四个方法，
//! 因此测试断言的是「调用哪个方法 + 命令体 + 游标」，而不是 HTTP 方法/路径。
//!
//! 另一层保障：期望值不是拍脑袋写的，而是与 Rust 侧任务构造逐字段对齐。
//!
//! 执行：node --experimental-strip-types --test src/lib/agentApi.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  fetchAgentOutputWith,
  taskAgentWith,
  taskReconWith,
  RECON_SUBCOMMANDS,
  RECON_SUBCOMMAND_LABELS,
  type AgentGateway,
} from "./agentApi.ts";
import type { AgentTaskRequest } from "./agentTypes.ts";

/** 假 gateway 的一次调用记录。 */
interface GatewayCall {
  /** 调用的 gateway 方法名。 */
  kind: "task" | "output" | "kill" | "show";
  /** 目标 agent id。 */
  agentId: string;
  /** task 调用传入的完整任务体。 */
  body?: AgentTaskRequest;
  /** output 调用传入的游标（undefined 表示未传）。 */
  since?: number;
}

/** 构造带调用记录的假 gateway：按队列返回预置响应（对象自动 JSON 序列化）。 */
function fakeGateway(responses: unknown[]): { gateway: AgentGateway; calls: GatewayCall[] } {
  const calls: GatewayCall[] = [];
  const next = (): unknown => {
    const value = responses.shift();
    // 假值也原样返回，避免把 undefined 当成「无响应」误判
    return value === undefined ? "" : value;
  };
  const gateway: AgentGateway = {
    async task(agentId, body) {
      calls.push({ kind: "task", agentId, body });
      return next() as never;
    },
    async sendRaw() {
      throw new Error("unused");
    },
    async output(agentId, since) {
      calls.push({ kind: "output", agentId, since });
      return next() as never;
    },
    async kill(agentId) {
      calls.push({ kind: "kill", agentId });
      return next() as never;
    },
    async show(agentId) {
      calls.push({ kind: "show", agentId });
      return next() as never;
    },
  };
  return { gateway, calls };
}

test("taskAgentWith 走 gateway.task，明文 UTF-8 直传（零 Base64）", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "A1B2C3D4", task_id: "t-1", queued_jobs: 1 }]);

  const result = await taskAgentWith(gateway, "a1b2c3d4", "whoami");

  assert.equal(result.agent_id, "A1B2C3D4");
  assert.equal(result.task_id, "t-1");
  assert.equal(result.queued_jobs, 1);

  assert.equal(calls.length, 1);
  assert.equal(calls[0].kind, "task");
  assert.equal(calls[0].agentId, "a1b2c3d4");
  assert.deepEqual(calls[0].body, {
    TaskID: "",
    CommandID: "4112",
    CommandLine: "whoami",
    DemonID: "A1B2C3D4",
    SubCommand: "create",
    Command: "whoami",
    Piped: true,
  });
});

test("taskAgentWith 支持 piped=false 透传", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "notepad.exe", "shell", { piped: false });
  assert.equal(calls[0].body?.Command, "notepad.exe");
  assert.equal(calls[0].body?.Piped, false);
});

test("taskAgentWith 支持原生 Shell program 透传", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "Get-Process", "shell", {
    program: "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
  });
  assert.equal(calls[0].body?.Command, "Get-Process");
  assert.equal(calls[0].body?.Program, "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
});

test("taskAgentWith 对截图命令改用 CommandScreenshot 且不带 SubCommand/Command", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "screenshot", "screenshot");
  assert.deepEqual(calls[0].body, {
    TaskID: "",
    CommandID: "2510",
    CommandLine: "screenshot",
    DemonID: "DEADBEEF",
  });
});

test("taskAgentWith 对非 ASCII 命令行明文直传，无需 Base64", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "X", task_id: "t", queued_jobs: 1 }]);
  await taskAgentWith(gateway, "deadbeef", "echo 你好");
  assert.equal(calls[0].body?.Command, "echo 你好");
});

test("taskAgentWith 透传后端错误（不吞异常）", async () => {
  const gateway: AgentGateway = {
    task: async () => {
      throw new Error("NOT_FOUND: agent DEADBEEF 不存在");
    },
    sendRaw: async () => {
      throw new Error("unused");
    },
    output: async () => {
      throw new Error("unused");
    },
    kill: async () => {
      throw new Error("unused");
    },
    show: async () => {
      throw new Error("unused");
    },
  };
  await assert.rejects(() => taskAgentWith(gateway, "deadbeef", "whoami"), /NOT_FOUND/);
});

test("taskReconWith 用 CommandNet 与 PayloadBase64 下发只读子命令", async () => {
  const { gateway, calls } = fakeGateway([{ agent_id: "DEADBEEF", task_id: "t-recon", queued_jobs: 1 }]);
  const result = await taskReconWith(gateway, "deadbeef", RECON_SUBCOMMANDS.securityProducts);
  assert.equal(result.task_id, "t-recon");
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].body, {
    TaskID: "",
    CommandID: "2100",
    CommandLine: "安全产品检测",
    DemonID: "DEADBEEF",
    PayloadBase64: "CgAAAA==",
  });
  assert.equal(RECON_SUBCOMMAND_LABELS[RECON_SUBCOMMANDS.installedSoftware], "已安装软件");
});

test("taskReconWith 拒绝越界子命令", async () => {
  const { gateway, calls } = fakeGateway([]);
  await assert.rejects(() => taskReconWith(gateway, "deadbeef", -1), /无效信息收集子命令/);
  await assert.rejects(() => taskReconWith(gateway, "deadbeef", 0x1_0000_0000), /无效信息收集子命令/);
  assert.equal(calls.length, 0);
});

test("fetchAgentOutputWith 不带 since 时游标为 undefined", async () => {
  const { gateway, calls } = fakeGateway([{ total: 0, entries: [] }]);
  const page = await fetchAgentOutputWith(gateway, "a1b2c3d4");
  assert.equal(page.total, 0);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].kind, "output");
  assert.equal(calls[0].agentId, "a1b2c3d4");
  // 省略 since 时不传值，后端据此全量返回
  assert.equal(calls[0].since, undefined);
});

test("fetchAgentOutputWith 对 since=0 原样传递（0 是合法游标）", async () => {
  const { gateway, calls } = fakeGateway([{ total: 0, entries: [] }]);
  await fetchAgentOutputWith(gateway, "a1b2c3d4", 0);
  // 0 不能被当成「未传」丢掉，否则增量游标会从错误的起点开始
  assert.equal(calls[0].since, 0);
});

test("fetchAgentOutputWith 按行号严格大于游标传参并解析条目", async () => {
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
  assert.equal(calls[0].since, 42);
  assert.equal(page.entries.length, 1);
  assert.equal(page.entries[0].id, 43);
  assert.equal(page.entries[0].output, "lab\\\\user");
});
