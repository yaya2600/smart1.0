//! 批量会话操作的单元测试。
//!
//! 重点锁定四类容易回归的行为：
//! 1. 三种模式必须原样传给 `agent_kill`（v2 没有批量端点，也没有查询参数）；
//! 2. 同一 id 只能请求一次，否则第二条会把成功操作污染成 NOT_FOUND 失败；
//! 3. 并发 worker 数不得超过上限，且部分失败必须保留失败 id 供界面重试；
//! 4. 后端错误要翻译成一句中文，不能把 `NOT_FOUND: ...` 原文丢给用户。
//!
//! 运行：node --experimental-strip-types --test src/lib/batchAgentActions.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import type { AgentKillMode } from "./agentTypes.ts";
import {
  BATCH_MODE_ACTION_LABEL,
  batchDeleteAgentsWith,
  batchResultMessage,
  describeBatchFailure,
  summarizeBatchResults,
} from "./batchAgentActions.ts";

/** 假 gateway 的一次 kill 调用记录。 */
interface KillCall {
  /** 目标会话 id */
  agentId: string;
  /** 下发的结束模式 */
  mode: AgentKillMode;
}

/** 假 gateway：记录每次 kill，可注入延迟与失败规则。 */
function fakeGateway(
  options: {
    /** 单次命令耗时（毫秒），用于观察并发峰值 */
    delayMs?: number;
    /** 返回 true 表示该 id 调用失败 */
    shouldFail?: (agentId: string) => boolean;
  } = {},
): {
  gateway: AgentGateway;
  calls: KillCall[];
  peakConcurrency: () => number;
} {
  const calls: KillCall[] = [];
  let active = 0;
  let peak = 0;
  const gateway: AgentGateway = {
    async task() {
      throw new Error("批量结束不应走 task");
    },
    async sendRaw() {
      throw new Error("批量结束不应走 sendRaw");
    },
    async output() {
      throw new Error("批量结束不应走 output");
    },
    async kill(agentId, mode) {
      calls.push({ agentId, mode });
      active += 1;
      peak = Math.max(peak, active);
      try {
        if (options.delayMs) {
          await new Promise((resolve) => setTimeout(resolve, options.delayMs));
        }
        if (options.shouldFail?.(agentId)) {
          // v2 后端错误形态：`{CODE}: {message}`，无 HTTP 状态码
          throw new Error("NOT_FOUND: agent " + agentId + " 不存在");
        }
        return { agent_id: agentId, mode } as never;
      } finally {
        active -= 1;
      }
    },
    async show() {
      throw new Error("批量结束不应走 show");
    },
  };
  return { gateway, calls, peakConcurrency: () => peak };
}

test("三种模式原样传给 agent_kill", async () => {
  const { gateway, calls } = fakeGateway();
  await batchDeleteAgentsWith(gateway, ["abc"], "graceful", 1);
  await batchDeleteAgentsWith(gateway, ["abc"], "force", 1);
  await batchDeleteAgentsWith(gateway, ["abc"], "deregister", 1);
  assert.deepEqual(calls, [
    { agentId: "abc", mode: "graceful" },
    { agentId: "abc", mode: "force" },
    { agentId: "abc", mode: "deregister" },
  ]);
});

test("重复 id 只请求一次，结果顺序与去重后的传入顺序一致", async () => {
  const { gateway, calls } = fakeGateway();
  const results = await batchDeleteAgentsWith(gateway, ["a", "a", "b"], "deregister", 4);
  assert.deepEqual(calls, [
    { agentId: "a", mode: "deregister" },
    { agentId: "b", mode: "deregister" },
  ]);
  assert.deepEqual(
    results.map((item) => item.agentId),
    ["a", "b"],
  );
  assert.equal(
    results.every((item) => item.ok),
    true,
  );
});

test("并发峰值不超过配置上限", async () => {
  const { gateway, peakConcurrency } = fakeGateway({ delayMs: 15 });
  const ids = Array.from({ length: 10 }, (_, index) => "agent-" + index);
  const results = await batchDeleteAgentsWith(gateway, ids, "graceful", 4);
  assert.equal(results.length, 10);
  assert.ok(peakConcurrency() <= 4, "并发峰值应不超过 4，实际 " + peakConcurrency());
  assert.ok(peakConcurrency() > 1, "应确实并发执行，实际 " + peakConcurrency());
});

test("进度回调按完成条数递增，最后一条等于总数", async () => {
  const { gateway } = fakeGateway();
  const progress: string[] = [];
  await batchDeleteAgentsWith(gateway, ["a", "b", "c"], "force", 2, (done, total) => {
    progress.push(done + "/" + total);
  });
  assert.equal(progress.length, 3);
  assert.equal(progress[progress.length - 1], "3/3");
});

test("部分失败：成功数、失败 id 与黄色提示", async () => {
  const { gateway } = fakeGateway({ shouldFail: (id) => id === "b" });
  const results = await batchDeleteAgentsWith(gateway, ["a", "b", "c"], "force", 2);
  const summary = summarizeBatchResults(results);
  assert.deepEqual(summary, {
    total: 3,
    succeeded: 2,
    failed: 1,
    tone: "warn",
    failedIds: ["b"],
  });
  assert.equal(batchResultMessage("force", summary), "强制结束部分完成：成功 2 个，失败 1 个");
  // 失败原因要翻译成人话，不能把整段错误原文丢给用户
  assert.equal(results[1]!.message, "会话不存在或已经被移除");
});

test("全部失败：红色提示且保留全部失败 id", async () => {
  const { gateway } = fakeGateway({ shouldFail: () => true });
  const results = await batchDeleteAgentsWith(gateway, ["a", "b"], "graceful", 2);
  const summary = summarizeBatchResults(results);
  assert.equal(summary.tone, "error");
  assert.deepEqual(summary.failedIds, ["a", "b"]);
  assert.equal(batchResultMessage("graceful", summary), "结束会话失败：2 个会话均未处理");
});

test("全部成功：绿色提示", async () => {
  const { gateway } = fakeGateway();
  const results = await batchDeleteAgentsWith(gateway, ["a", "b"], "deregister", 4);
  const summary = summarizeBatchResults(results);
  assert.equal(summary.tone, "success");
  assert.equal(batchResultMessage("deregister", summary), "删除记录完成：2 个会话已处理");
});

test("空批次按成功处理，避免界面误报红色错误", async () => {
  const { gateway, calls } = fakeGateway();
  const results = await batchDeleteAgentsWith(gateway, [], "force", 4);
  assert.deepEqual(results, []);
  assert.deepEqual(calls, []);
  const summary = summarizeBatchResults(results);
  assert.equal(summary.tone, "success");
  assert.equal(batchResultMessage("force", summary), "没有需要处理的会话");
});

test("未知错误文案会压缩空白并截断", () => {
  const long = "x".repeat(400);
  const text = describeBatchFailure(new Error("boom\n\n  " + long));
  assert.ok(text.length <= 121, "截断后长度应不超过 121，实际 " + text.length);
  assert.ok(text.endsWith("…"));
});

test("动作标签覆盖三种模式", () => {
  assert.deepEqual(BATCH_MODE_ACTION_LABEL, {
    graceful: "结束会话",
    force: "强制结束",
    deregister: "删除记录",
  });
});
