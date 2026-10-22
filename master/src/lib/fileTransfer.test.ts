//! fileTransfer 的单元测试：锁定历史解析、远端路径匹配与传输回执语义。
//!
//! 这些行为都无法靠类型检查发现：
//! - 上传/下载完成事件只有 `message`、`output` 为空，复用终端等待函数会误超时；
//! - teamserver 的 loot 路径过滤是子串匹配，`a.txt.bak` 会被误当成 `a.txt`；
//! - 历史记录里一条脏数据不应清空整张表。
//!
//! 运行：node --experimental-strip-types --test src/lib/fileTransfer.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import type { AgentOutputEntry } from "./agentTypes.ts";
import { AgentTaskTimeoutError } from "./sessionActions.ts";
import {
  TRANSFER_HISTORY_LIMIT,
  appendTransferRecord,
  awaitTransferWith,
  classifyTransferEntry,
  defaultRemotePath,
  parseTransferHistory,
  remoteBasename,
  selectLootForRemote,
  type LootItem,
  type TransferRecord,
} from "./fileTransfer.ts";

/** 构造一条历史记录，只覆盖测试关心的字段。 */
function record(id: string, overrides: Partial<TransferRecord> = {}): TransferRecord {
  return {
    id,
    at: 1_700_000_000_000,
    direction: "upload",
    localPath: "C:\\tmp\\a.txt",
    remotePath: "C:\\tmp\\a.txt",
    sizeBytes: 12,
    status: "success",
    error: null,
    agentId: "524E5843",
    ...overrides,
  };
}

/** 构造一条 agent 输出，默认是上传完成事件（message-only）。 */
function outputEntry(overrides: Partial<AgentOutputEntry> = {}): AgentOutputEntry {
  return {
    id: 1,
    task_id: "T-1",
    command_id: 12,
    request_id: 1,
    response_type: "INFO",
    message: "",
    output: "",
    command_line: null,
    operator: "tester",
    received_at: "2026-10-22T00:00:00Z",
    exit_code: null,
    ...overrides,
  };
}

/** 构造一条 loot 记录。 */
function lootItem(id: number, filePath: string | null, name = "a.txt"): LootItem {
  return {
    id,
    agent_id: "524E5843",
    kind: "download",
    name,
    file_path: filePath,
    size_bytes: 12,
    captured_at: "2026-10-22T00:00:00Z",
    has_data: true,
    operator: "tester",
    command_line: null,
    task_id: "T-1",
    metadata: null,
  };
}

/**
 * 假 gateway：按队列返回输出页，队列耗尽后返回空页。
 * 这样超时场景不会因为 JSON.parse("") 提前失败。
 */
function fakeGateway(pages: unknown[]): { gateway: AgentGateway; calls: string[] } {
  const calls: string[] = [];
  const gateway: AgentGateway = {
    async send(method, path) {
      calls.push(`${method} ${path}`);
      const next = pages.shift();
      if (next === undefined) return JSON.stringify({ total: 0, entries: [] });
      return typeof next === "string" ? next : JSON.stringify(next);
    },
  };
  return { gateway, calls };
}

/** 内存存储：验证读写与清理行为，不依赖浏览器。 */
function memoryStorage(initial: string | null = null) {
  let value = initial;
  return {
    getItem: () => value,
    setItem: (_key: string, next: string) => {
      value = next;
    },
    removeItem: () => {
      value = null;
    },
  };
}

test("parseTransferHistory 丢弃非法 JSON 与非数组", () => {
  assert.deepEqual(parseTransferHistory(null), []);
  assert.deepEqual(parseTransferHistory(""), []);
  assert.deepEqual(parseTransferHistory("{"), []);
  assert.deepEqual(parseTransferHistory("{\"a\":1}"), []);
});

test("parseTransferHistory 单条脏数据只丢该条", () => {
  const raw = JSON.stringify([
    record("ok-1"),
    { id: "bad", at: "not-a-number" },
    { ...record("ok-2"), direction: "sideways" },
    { ...record("ok-3"), status: "pending" },
    null,
  ]);
  const parsed = parseTransferHistory(raw);
  assert.deepEqual(parsed.map((item) => item.id), ["ok-1"]);
});

test("parseTransferHistory 保留 sizeBytes=null 与 error 文案", () => {
  const raw = JSON.stringify([
    record("failed-1", { status: "failed", sizeBytes: null, error: "权限不足" }),
  ]);
  const [parsed] = parseTransferHistory(raw);
  assert.equal(parsed.sizeBytes, null);
  assert.equal(parsed.error, "权限不足");
});

test("appendTransferRecord 新记录在前、同 id 去重、超限截断", () => {
  const records = [record("a"), record("b")];
  const next = appendTransferRecord(records, record("c"));
  assert.deepEqual(next.map((item) => item.id), ["c", "a", "b"]);

  const replaced = appendTransferRecord(next, record("a", { status: "failed" }));
  assert.deepEqual(replaced.map((item) => item.id), ["a", "c", "b"]);
  assert.equal(replaced[0].status, "failed");

  let many: TransferRecord[] = [];
  for (let index = 0; index < TRANSFER_HISTORY_LIMIT + 5; index += 1) {
    many = appendTransferRecord(many, record(`r-${index}`));
  }
  assert.equal(many.length, TRANSFER_HISTORY_LIMIT);
  assert.equal(many[0].id, `r-${TRANSFER_HISTORY_LIMIT + 4}`);
});

test("历史读写：空存储读到空表，写入后可读回", async () => {
  const storage = memoryStorage();
  const { loadTransferHistory, saveTransferHistory, clearTransferHistory } = await import(
    "./fileTransfer.ts"
  );
  assert.deepEqual(loadTransferHistory(storage), []);
  saveTransferHistory([record("a")], storage);
  assert.deepEqual(loadTransferHistory(storage).map((item) => item.id), ["a"]);
  clearTransferHistory(storage);
  assert.deepEqual(loadTransferHistory(storage), []);
});

test("remoteBasename 兼容 Windows / POSIX / 末尾分隔符", () => {
  assert.equal(remoteBasename("C:\\Windows\\System32\\cmd.exe"), "cmd.exe");
  assert.equal(remoteBasename("/var/log/syslog"), "syslog");
  assert.equal(remoteBasename("C:\\Windows\\"), "Windows");
  assert.equal(remoteBasename("/"), "");
  assert.equal(remoteBasename("   "), "");
  assert.equal(remoteBasename("a.txt"), "a.txt");
});

test("defaultRemotePath 按系统选择根目录", () => {
  assert.equal(defaultRemotePath("Windows 11 23H2 x64"), "C:\\");
  assert.equal(defaultRemotePath("Ubuntu 22.04 LTS"), "/");
});

test("selectLootForRemote 只接受规范化后完全相等的路径", () => {
  const items = [
    lootItem(9, "C:\\tmp\\a.txt.bak"),
    lootItem(8, "C:\\tmp\\A.TXT"),
    lootItem(7, "C:\\tmp\\a.txt"),
  ];
  // 大小写与分隔符归一后命中，且保留服务端「新在前」的顺序
  assert.equal(selectLootForRemote(items, "c:/tmp/a.txt")?.id, 8);
  // 子串近似不算命中
  assert.equal(selectLootForRemote([lootItem(1, "C:\\tmp\\a.txt.bak")], "C:\\tmp\\a.txt"), null);
  // null 路径不参与匹配
  assert.equal(selectLootForRemote([lootItem(1, null)], "C:\\tmp\\a.txt"), null);
  // POSIX 路径大小写敏感
  assert.equal(selectLootForRemote([lootItem(1, "/tmp/A.txt")], "/tmp/a.txt"), null);
  // Windows 扩展长度前缀与普通盘符路径指向同一文件
  assert.equal(
    selectLootForRemote([lootItem(6, "\\\\?\\C:\\tmp\\a.txt")], "C:\\tmp\\a.txt")?.id,
    6,
  );
  // UNC 扩展前缀归一为普通 UNC 路径
  assert.equal(
    selectLootForRemote(
      [lootItem(5, "\\\\?\\UNC\\server\\share\\a.txt")],
      "\\\\server\\share\\a.txt",
    )?.id,
    5,
  );
});

test("classifyTransferEntry 识别 message-only 的上传完成", () => {
  const verdict = classifyTransferEntry(
    outputEntry({ response_type: "INFO", message: "Uploaded file: C:\\tmp\\a.txt (12 bytes)" }),
    "upload",
  );
  assert.deepEqual(verdict, {
    state: "success",
    message: "Uploaded file: C:\\tmp\\a.txt (12 bytes)",
  });
});

test("classifyTransferEntry 识别下载完成，且不把进度当完成", () => {
  const progress = classifyTransferEntry(
    outputEntry({ message: "Started download of file: C:\\tmp\\a.txt [0/12]" }),
    "download",
  );
  assert.equal(progress?.state, "pending");

  const finished = classifyTransferEntry(
    outputEntry({ response_type: "GOOD", message: "Finished download of file: C:\\tmp\\a.txt" }),
    "download",
  );
  assert.equal(finished?.state, "success");
});

test("classifyTransferEntry 把 ERROR / EXIT 判为失败并给出原因", () => {
  const failed = classifyTransferEntry(
    outputEntry({ response_type: "ERROR", message: "upload failed", output: "access denied" }),
    "upload",
  );
  assert.deepEqual(failed, { state: "failed", message: "access denied" });

  const exit = classifyTransferEntry(
    outputEntry({ response_type: "EXIT", message: "", output: "agent exited" }),
    "download",
  );
  assert.equal(exit?.state, "failed");
});

test("classifyTransferEntry 忽略与传输无关的输出", () => {
  assert.equal(
    classifyTransferEntry(outputEntry({ message: "some unrelated info" }), "upload"),
    null,
  );
  assert.equal(
    classifyTransferEntry(outputEntry({ message: "some unrelated info" }), "download"),
    null,
  );
  assert.equal(classifyTransferEntry(outputEntry(), "upload"), null);
});

test("awaitTransferWith 用 message-only 回执判定上传成功", async () => {
  const { gateway } = fakeGateway([
    {
      total: 1,
      entries: [
        outputEntry({
          id: 11,
          task_id: "T-1",
          response_type: "INFO",
          message: "Uploaded file: C:\\tmp\\a.txt (12 bytes)",
        }),
      ],
    },
  ]);
  const outcome = await awaitTransferWith(gateway, "524E5843", "T-1", "upload", {
    since: 10,
    timeoutMs: 5_000,
    pollIntervalMs: 1,
  });
  assert.equal(outcome.entries.length, 1);
  assert.match(outcome.message, /Uploaded file:/);
});

test("awaitTransferWith 跳过进度，等到 Finished 才返回", async () => {
  const { gateway, calls } = fakeGateway([
    {
      total: 1,
      entries: [
        outputEntry({
          id: 11,
          task_id: "T-1",
          message: "Started download of file: C:\\tmp\\a.txt [0/12]",
        }),
      ],
    },
    {
      total: 1,
      entries: [
        outputEntry({
          id: 12,
          task_id: "T-1",
          response_type: "GOOD",
          message: "Finished download of file: C:\\tmp\\a.txt",
        }),
      ],
    },
  ]);
  const outcome = await awaitTransferWith(gateway, "524E5843", "T-1", "download", {
    since: 10,
    timeoutMs: 5_000,
    pollIntervalMs: 1,
  });
  assert.equal(outcome.entries.length, 2);
  assert.match(outcome.message, /Finished download/);
  assert.equal(calls.length, 2);
  assert.match(calls[0], /since=10/);
  assert.match(calls[1], /since=11/);
});

test("awaitTransferWith 忽略其它任务 id 的回执", async () => {
  const { gateway } = fakeGateway([
    {
      total: 1,
      entries: [
        outputEntry({
          id: 11,
          task_id: "OTHER",
          message: "Uploaded file: C:\\tmp\\other.txt (1 bytes)",
        }),
      ],
    },
    {
      total: 1,
      entries: [
        outputEntry({
          id: 12,
          task_id: "T-1",
          message: "Uploaded file: C:\\tmp\\a.txt (12 bytes)",
        }),
      ],
    },
  ]);
  const outcome = await awaitTransferWith(gateway, "524E5843", "T-1", "upload", {
    since: 10,
    timeoutMs: 5_000,
    pollIntervalMs: 1,
  });
  assert.equal(outcome.entries.length, 1);
  assert.equal(outcome.entries[0].id, 12);
});

test("awaitTransferWith 无回执时抛 AgentTaskTimeoutError", async () => {
  const { gateway } = fakeGateway([]);
  let clock = 0;
  await assert.rejects(
    () =>
      awaitTransferWith(gateway, "524E5843", "T-1", "download", {
        since: 10,
        timeoutMs: 3_000,
        pollIntervalMs: 1_000,
        now: () => {
          const current = clock;
          clock += 1_000;
          return current;
        },
        sleep: async () => {},
      }),
    (error: unknown) => {
      // TypeScript 对 assert.ok 不做类型收窄，这里显式判断后再读字段。
      if (!(error instanceof AgentTaskTimeoutError)) return false;
      assert.equal(error.timeoutMs, 3_000);
      return true;
    },
  );
});

