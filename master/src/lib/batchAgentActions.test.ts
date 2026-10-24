//! 批量会话操作的单元测试。
//!
//! 重点锁定三类容易回归的行为：
//! 1. 三种模式必须拼出与服务端完全一致的查询参数；
//! 2. 同一 id 只能请求一次，否则第二条会把成功操作污染成 404 失败；
//! 3. 并发 worker 数不得超过上限，且部分失败必须保留失败 id 供界面重试。
//!
//! 运行：node --experimental-strip-types --test src/lib/batchAgentActions.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import type { AgentGateway } from "./agentApi.ts";
import {
  BATCH_MODE_ACTION_LABEL,
  batchDeleteAgentsWith,
  batchDeletePath,
  batchResultMessage,
  describeBatchFailure,
  summarizeBatchResults,
} from "./batchAgentActions.ts";

/** 假 gateway：记录每次调用，可注入延迟与失败规则。 */
function fakeGateway(options: {
  /** 单次请求耗时（毫秒），用于观察并发峰值 */
  delayMs?: number;
  /** 返回 true 表示该 id 请求失败 */
  shouldFail?: (agentId: string) => boolean;
} = {}): {
  gateway: AgentGateway;
  calls: string[];
  peakConcurrency: () => number;
} {
  const calls: string[] = [];
  let active = 0;
  let peak = 0;
  const gateway: AgentGateway = {
    async send(method, path) {
      assert.equal(method, "DELETE");
      calls.push(path);
      active += 1;
      peak = Math.max(peak, active);
      try {
        if (options.delayMs) {
          await new Promise((resolve) => setTimeout(resolve, options.delayMs));
        }
        const agentId = decodeURIComponent(path.split("/").pop()!.split("?")[0]!);
        if (options.shouldFail?.(agentId)) {
          throw new Error(
            'returned HTTP 404: {"error":{"code":"agent_not_found","message":"agent not found"}}',
          );
        }
        return "";
      } finally {
        active -= 1;
      }
    },
  };
  return { gateway, calls, peakConcurrency: () => peak };
}

test("三种模式拼出对应的服务端查询参数", () => {
  assert.equal(batchDeletePath("abc", "graceful"), "/api/v1/agents/abc");
  assert.equal(batchDeletePath("abc", "force"), "/api/v1/agents/abc?force=true");
  assert.equal(batchDeletePath("abc", "deregister"), "/api/v1/agents/abc?deregister_only=true");
});

test("会话 id 中的特殊字符会被 URL 编码", () => {
  assert.equal(batchDeletePath("a/b c", "force"), "/api/v1/agents/a%2Fb%20c?force=true");
});

test("重复 id 只请求一次，结果顺序与去重后的传入顺序一致", async () => {
  const { gateway, calls } = fakeGateway();
  const results = await batchDeleteAgentsWith(gateway, ["a", "a", "b"], "deregister", 4);
  assert.deepEqual(calls, ["/api/v1/agents/a?deregister_only=true", "/api/v1/agents/b?deregister_only=true"]);
  assert.deepEqual(results.map((item) => item.agentId), ["a", "b"]);
  assert.equal(results.every((item) => item.ok), true);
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
  // 失败原因要翻译成人话，不能把整段 JSON 丢给用户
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