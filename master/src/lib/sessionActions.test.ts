//! sessionActions 的单元测试：锁定任务体、文本表格解析与轮询语义。
//!
//! 这些行为都无法靠类型检查发现：字段名拼错会让后端拒绝任务，
//! 列偏移算错会把目录大小当成文件名，轮询过早返回则会把命令回显当结果。
//! 因此每个关键分支都用假 gateway + 假时钟固定下来。
//!
//! v2 起没有 REST：假 gateway 只记录 task / output / kill / show 四类调用。
//!
//! 运行：node --experimental-strip-types --test src/lib/sessionActions.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import type { AgentKillMode, AgentOutputEntry } from "./agentTypes.ts";
import {
  AgentTaskTimeoutError,
  awaitTaskOutputWith,
  buildFileListTask,
  buildProcessListTask,
  joinRemotePath,
  killAgentWith,
  parentRemotePath,
  parseDirectoryTable,
  parseProcessTable,
  runProcessListWith,
} from "./sessionActions.ts";

/** 假 gateway 的一次调用记录。 */
interface GatewayCall {
  /** 调用的 gateway 方法名 */
  kind: "task" | "output" | "kill" | "show";
  /** 目标会话 id */
  agentId: string;
  /** task 调用传入的任务体 */
  body?: unknown;
  /** output 调用传入的游标（undefined 表示未传） */
  since?: number;
  /** kill 调用传入的结束模式 */
  mode?: AgentKillMode;
}

/** 构造带调用记录的假 gateway；响应按队列消费。 */
function fakeGateway(responses: unknown[]): {
  gateway: AgentGateway;
  calls: GatewayCall[];
} {
  const calls: GatewayCall[] = [];
  const next = (): unknown => {
    const value = responses.shift();
    return value === undefined ? "" : value;
  };
  const gateway: AgentGateway = {
    async task(agentId, body) {
      calls.push({ kind: "task", agentId, body });
      return next() as never;
    },
    async sendRaw() {
      throw new Error("sessionActions 不应走 sendRaw");
    },
    async output(agentId, since) {
      calls.push({ kind: "output", agentId, since });
      return next() as never;
    },
    async kill(agentId, mode) {
      calls.push({ kind: "kill", agentId, mode });
      return next() as never;
    },
    async show(agentId) {
      calls.push({ kind: "show", agentId });
      return next() as never;
    },
  };
  return { gateway, calls };
}

/** 构造一条输出条目，只覆盖测试关心的字段。 */
function outputEntry(overrides: Partial<AgentOutputEntry>): AgentOutputEntry {
  return {
    id: 1,
    task_id: "T-1",
    command_id: 12,
    request_id: 1,
    response_type: "OUTPUT",
    message: "",
    output: "",
    command_line: "ps",
    operator: "tester",
    received_at: "2026-10-22T00:00:00Z",
    exit_code: null,
    ...overrides,
  };
}

/** 进程表的一行：名称列固定 36 字符，与服务端输出对齐。 */
function processLine(name: string, rest: string): string {
  return `${name.padEnd(36)}${rest}`;
}

/**
 * 目录表的一行：严格按服务端 directory 输出格式拼装。
 * 格式为 `modified:<17}    {type:<5}  {size:<12}   {name}`。
 */
function directoryLine(modified: string, typeText: string, sizeText: string, name: string): string {
  return `${modified.padEnd(17)}    ${typeText.padEnd(5)}  ${sizeText.padEnd(12)}   ${name}`;
}

test("buildProcessListTask 使用 CommandProc 列表命令 12 与大写 DemonID", () => {
  assert.deepEqual(buildProcessListTask("9a14d431"), {
    TaskID: "",
    CommandID: "12",
    CommandLine: "ps",
    Command: "ps",
    DemonID: "9A14D431",
  });
});

test("buildFileListTask 使用 CommandFs 与八段式 Arguments", () => {
  const task = buildFileListTask("9a14d431", "C:\\");
  assert.equal(task.CommandID, "15");
  assert.equal(task.Command, "fs");
  assert.equal(task.SubCommand, "dir");
  assert.equal(task.DemonID, "9A14D431");
  // 服务端 encode_fs_payload 按分号切成 8 段，缺一段就整条丢弃。
  assert.equal(task.Arguments, "C:\\;false;false;false;false;;;");
  assert.equal(task.Arguments?.split(";").length, 8);
});

test("buildFileListTask 空路径回落到当前目录，含分号时明确拒绝", () => {
  assert.equal(buildFileListTask("deadbeef", "  ").Arguments, ".;false;false;false;false;;;");
  let rejected = false;
  try {
    buildFileListTask("deadbeef", "C:\\a;b");
  } catch (error) {
    rejected = error instanceof Error && error.message.includes("分号");
  }
  assert.equal(rejected, true);
});

test("parseProcessTable 解析带 User 与不带 User 的真实样本", () => {
  const text = [
    " Name                                PID    PPID   Session   Arch    Threads   User",
    " ----                                ---    ----   -------   ----    -------   ----",
    processLine("[System Process]", "0      0      0         x64     36"),
    processLine("specter.exe", "9488   13700  0         x64     2        NT AUTHORITY\\SYSTEM"),
  ].join("\n");

  assert.deepEqual(parseProcessTable(text), [
    {
      name: "[System Process]",
      pid: "0",
      ppid: "0",
      session: "0",
      arch: "x64",
      threads: "36",
      user: "",
    },
    {
      name: "specter.exe",
      pid: "9488",
      ppid: "13700",
      session: "0",
      arch: "x64",
      threads: "2",
      user: "NT AUTHORITY\\SYSTEM",
    },
  ]);
});

test("parseProcessTable 跳过表头、分隔线与格式不完整的行", () => {
  const text = [
    " Name                                PID    PPID   Session   Arch    Threads   User",
    " ----                                ---    ----   -------   ----    -------   ----",
    processLine("broken.exe", "not-a-pid 1 0 x64 1"),
  ].join("\n");
  assert.deepEqual(parseProcessTable(text), []);
});

test("parseDirectoryTable 解析目录、文件、汇总行与空目录提示", () => {
  const text = [
    " Directory of C:\\Windows",
    "",
    directoryLine("07/15/2026  14:03", "<DIR>", "", "System32"),
    directoryLine("07/15/2026  14:03", "", "12345", "notepad.exe"),
    "              2 File(s)     12345 bytes",
    "              1 Folder(s)",
  ].join("\n");

  assert.deepEqual(parseDirectoryTable(text), {
    path: "C:\\Windows",
    entries: [
      { name: "System32", isDir: true, size: "", modified: "07/15/2026  14:03" },
      { name: "notepad.exe", isDir: false, size: "12345", modified: "07/15/2026  14:03" },
    ],
  });

  assert.deepEqual(parseDirectoryTable("No file or folder was found"), {
    path: null,
    entries: [],
  });
});

test("joinRemotePath / parentRemotePath 覆盖 Windows 与 POSIX 边界", () => {
  assert.equal(joinRemotePath("C:\\", "Windows"), "C:\\Windows");
  assert.equal(joinRemotePath("C:\\Windows", "System32"), "C:\\Windows\\System32");
  assert.equal(joinRemotePath("/home", "user"), "/home/user");

  assert.equal(parentRemotePath("C:\\Windows\\System32"), "C:\\Windows");
  assert.equal(parentRemotePath("C:\\Windows"), "C:\\");
  assert.equal(parentRemotePath("C:\\"), "C:\\");
  assert.equal(parentRemotePath("/home/user"), "/home");
  assert.equal(parentRemotePath("/"), "/");
});

test("awaitTaskOutputWith 忽略命令回显与其他任务，并合并分片结果", async () => {
  let clock = 0;
  const { gateway } = fakeGateway([
    {
      total: 2,
      entries: [
        outputEntry({ id: 1, output: "" }),
        outputEntry({ id: 2, task_id: "OTHER", output: "不应混入" }),
      ],
    },
    {
      total: 1,
      entries: [outputEntry({ id: 3, output: "first chunk" })],
    },
    {
      total: 1,
      entries: [outputEntry({ id: 4, output: "second chunk" })],
    },
    { total: 0, entries: [] },
  ]);

  const entries = await awaitTaskOutputWith(gateway, "9a14d431", "T-1", {
    since: 0,
    timeoutMs: 1_000,
    pollIntervalMs: 10,
    now: () => clock,
    sleep: async (ms) => {
      clock += ms;
    },
  });

  assert.deepEqual(
    entries.map((entry) => entry.output),
    ["first chunk", "second chunk"],
  );
});

test("awaitTaskOutputWith 超时抛出 AgentTaskTimeoutError", async () => {
  let clock = 0;
  const { gateway } = fakeGateway([
    { total: 0, entries: [] },
    { total: 0, entries: [] },
    { total: 0, entries: [] },
    { total: 0, entries: [] },
  ]);

  await assert.rejects(
    () =>
      awaitTaskOutputWith(gateway, "9a14d431", "T-1", {
        since: 0,
        timeoutMs: 30,
        pollIntervalMs: 10,
        now: () => clock,
        sleep: async (ms) => {
          clock += ms;
        },
      }),
    (error: unknown) => error instanceof AgentTaskTimeoutError && error.timeoutMs === 30,
  );
});

test("runProcessListWith 走完基线游标 → 下发 → 轮询 → 解析全链路", async () => {
  const table = [
    " Name                                PID    PPID   Session   Arch    Threads   User",
    " ----                                ---    ----   -------   ----    -------   ----",
    processLine("specter.exe", "9488   13700  0         x64     2"),
  ].join("\n");
  let clock = 0;
  const { gateway, calls } = fakeGateway([
    { total: 0, entries: [] },
    { agent_id: "9A14D431", task_id: "T-PS", queued_jobs: 1 },
    { total: 1, entries: [outputEntry({ id: 7, task_id: "T-PS", output: table })] },
    { total: 0, entries: [] },
  ]);

  const rows = await runProcessListWith(gateway, "9a14d431", {
    timeoutMs: 1_000,
    pollIntervalMs: 10,
    now: () => clock,
    sleep: async (ms) => {
      clock += ms;
    },
  });

  assert.equal(rows.length, 1);
  assert.equal(rows[0].name, "specter.exe");
  // 调用序列：基线输出（不带游标）→ 下发任务 → 用基线游标轮询 → 用新游标收口
  assert.equal(calls[0].kind, "output");
  assert.equal(calls[0].agentId, "9a14d431");
  assert.equal(calls[0].since, undefined);
  assert.equal(calls[1].kind, "task");
  assert.equal(calls[1].agentId, "9a14d431");
  assert.equal((calls[1].body as { CommandID: string }).CommandID, "12");
  assert.equal(calls[2].kind, "output");
  assert.equal(calls[2].since, 0);
  assert.equal(calls[3].kind, "output");
  assert.equal(calls[3].since, 7);
});

test("killAgentWith 走 agent_kill，force 与 graceful 用不同 mode", async () => {
  const forced = fakeGateway([{ agent_id: "9A14D431", mode: "force", removed: true }]);
  await killAgentWith(forced.gateway, "9a14d431", true);
  assert.deepEqual(forced.calls, [{ kind: "kill", agentId: "9a14d431", mode: "force" }]);

  const graceful = fakeGateway([
    { agent_id: "9A14D431", mode: "graceful", task_id: "T-KILL", queued_jobs: 1 },
  ]);
  await killAgentWith(graceful.gateway, "9a14d431", false);
  assert.deepEqual(graceful.calls, [{ kind: "kill", agentId: "9a14d431", mode: "graceful" }]);
});
