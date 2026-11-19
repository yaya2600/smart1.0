//! fileTransfer 的单元测试：锁定历史解析、路径工具与传输回执语义。
//!
//! 这些行为类型检查发现不了：
//! - 上传/下载完成事件只有 `message`、`output` 为空，误用终端等待函数会超时；
//! - 历史记录里一条脏数据不应清空整张表；
//! - 事件流里混入其它任务的回执时必须忽略。
//!
//! 运行：node --experimental-strip-types --test src/lib/fileTransfer.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  TRANSFER_HISTORY_LIMIT,
  TransferTimeoutError,
  appendTransferRecord,
  awaitTransferWith,
  classifyTransferEntry,
  clearTransferHistory,
  defaultRemotePath,
  extractEventEntries,
  loadTransferHistory,
  parseTransferHistory,
  remoteBasename,
  saveTransferHistory,
  type TransferEntryLike,
  type TransferEventSource,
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

/** 构造一条 agent 回执，默认是上传完成事件（message-only）。 */
function outputEntry(overrides: Partial<TransferEntryLike> = {}): TransferEntryLike {
  return {
    task_id: "T-1",
    response_type: "INFO",
    message: "",
    output: "",
    ...overrides,
  };
}

/**
 * 假事件源：记录订阅回调，测试用 `push` 主动投递事件。
 *
 * 不触碰 Tauri / window，保证本文件能在 node 下直接跑。
 */
function fakeSource() {
  let handler: ((payload: unknown) => void) | null = null;
  const source: TransferEventSource = {
    subscribe(next) {
      handler = next;
      return () => {
        handler = null;
      };
    },
  };
  return {
    source,
    /** 向当前订阅者投递一条事件；未订阅时丢弃。 */
    push(payload: unknown) {
      handler?.(payload);
    },
  };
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
  assert.deepEqual(parseTransferHistory('{"a":1}'), []);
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
  assert.deepEqual(
    parsed.map((item) => item.id),
    ["ok-1"],
  );
});

test("parseTransferHistory 保留 sizeBytes=null 与 error 文案", () => {
  const raw = JSON.stringify([record("failed-1", { status: "failed", sizeBytes: null, error: "权限不足" })]);
  const [parsed] = parseTransferHistory(raw);
  assert.equal(parsed.sizeBytes, null);
  assert.equal(parsed.error, "权限不足");
});

test("appendTransferRecord 新记录在前、同 id 去重、超限截断", () => {
  const records = [record("a"), record("b")];
  const next = appendTransferRecord(records, record("c"));
  assert.deepEqual(
    next.map((item) => item.id),
    ["c", "a", "b"],
  );

  const replaced = appendTransferRecord(next, record("a", { status: "failed" }));
  assert.deepEqual(
    replaced.map((item) => item.id),
    ["a", "c", "b"],
  );
  assert.equal(replaced[0].status, "failed");

  let many: TransferRecord[] = [];
  for (let index = 0; index < TRANSFER_HISTORY_LIMIT + 5; index += 1) {
    many = appendTransferRecord(many, record(`r-${index}`));
  }
  assert.equal(many.length, TRANSFER_HISTORY_LIMIT);
  assert.equal(many[0].id, `r-${TRANSFER_HISTORY_LIMIT + 4}`);
});

test("历史读写：空存储读到空表，写入后可读回，清空后归零", () => {
  const storage = memoryStorage();
  assert.deepEqual(loadTransferHistory(storage), []);
  saveTransferHistory([record("h-1")], storage);
  assert.deepEqual(
    loadTransferHistory(storage).map((item) => item.id),
    ["h-1"],
  );
  clearTransferHistory(storage);
  assert.deepEqual(loadTransferHistory(storage), []);
});

test("remoteBasename 兼容 Windows、POSIX 与 UNC 路径", () => {
  assert.equal(remoteBasename("C:\\tmp\\a.txt"), "a.txt");
  assert.equal(remoteBasename("C:\\tmp\\dir\\"), "dir");
  assert.equal(remoteBasename("/var/log/syslog"), "syslog");
  assert.equal(remoteBasename("\\\\server\\share\\b.bin"), "b.bin");
  assert.equal(remoteBasename("/"), "");
  assert.equal(remoteBasename(""), "");
});

test("defaultRemotePath 按操作系统给出根目录", () => {
  assert.equal(defaultRemotePath("windows"), "C:\\");
  assert.equal(defaultRemotePath("linux"), "/");
  assert.equal(defaultRemotePath("macOS"), "/");
});

test("extractEventEntries 拆开包装层并归一化 taskId", () => {
  const entries = extractEventEntries({
    type: "agent:event",
    payload: [{ taskId: "T-9", responseType: "GOOD", message: "ok" }],
  });
  assert.equal(entries.length, 1);
  assert.equal(entries[0].task_id, "T-9");
  assert.equal(entries[0].response_type, "GOOD");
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
  assert.equal(classifyTransferEntry(outputEntry({ message: "some unrelated info" }), "upload"), null);
  assert.equal(classifyTransferEntry(outputEntry({ message: "some unrelated info" }), "download"), null);
  assert.equal(classifyTransferEntry(outputEntry(), "upload"), null);
});

test("awaitTransferWith 用 message-only 回执判定上传成功", async () => {
  const { source, push } = fakeSource();
  const pending = awaitTransferWith(source, "T-1", "upload", { timeoutMs: 5_000 });
  push({
    task_id: "T-1",
    response_type: "INFO",
    message: "Uploaded file: C:\\tmp\\a.txt (12 bytes)",
  });
  const outcome = await pending;
  assert.equal(outcome.entries.length, 1);
  assert.match(outcome.message, /Uploaded file:/);
});

test("awaitTransferWith 跳过进度，等到 Finished 才返回", async () => {
  const { source, push } = fakeSource();
  const pending = awaitTransferWith(source, "T-1", "download", { timeoutMs: 5_000 });
  push({ task_id: "T-1", message: "Started download of file: C:\\tmp\\a.txt [0/12]" });
  push({
    task_id: "T-1",
    response_type: "GOOD",
    message: "Finished download of file: C:\\tmp\\a.txt",
  });
  const outcome = await pending;
  assert.equal(outcome.entries.length, 2);
  assert.match(outcome.message, /Finished download/);
});

test("awaitTransferWith 忽略其它任务 id 的回执", async () => {
  const { source, push } = fakeSource();
  const pending = awaitTransferWith(source, "T-1", "upload", { timeoutMs: 5_000 });
  push({ id: 11, task_id: "OTHER", message: "Uploaded file: C:\\tmp\\other.txt (1 bytes)" });
  push({ id: 12, task_id: "T-1", message: "Uploaded file: C:\\tmp\\a.txt (12 bytes)" });
  const outcome = await pending;
  assert.equal(outcome.entries.length, 1);
  assert.equal(outcome.entries[0].id, 12);
});

test("awaitTransferWith 无回执时抛 TransferTimeoutError", async () => {
  const { source } = fakeSource();
  let clock = 0;
  await assert.rejects(
    () =>
      awaitTransferWith(source, "T-1", "download", {
        timeoutMs: 3_000,
        now: () => {
          const current = clock;
          clock += 1_000;
          return current;
        },
        sleep: async () => {},
      }),
    (error: unknown) => {
      // TypeScript 对 assert.ok 不做类型收窄，这里显式判断后再读字段。
      if (!(error instanceof TransferTimeoutError)) return false;
      assert.equal(error.timeoutMs, 3_000);
      return true;
    },
  );
});
