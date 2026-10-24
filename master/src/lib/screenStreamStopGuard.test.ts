//! 屏幕流停止去抖的单元测试：锁定 StrictMode 下不会误发 stop。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenStreamStopGuard.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { createScreenStreamStopGuard } from "./screenStreamStopGuard.ts";

/** 等待指定毫秒，让定时器触发。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

test("清理后立刻重新挂载：取消停止，不发送 2590 stop", async () => {
  const calls: string[] = [];
  const guard = createScreenStreamStopGuard(async (agentId) => {
    calls.push(agentId);
  }, 20);

  guard.schedule("0012AB34");
  // 模拟 StrictMode 的第二次 effect setup
  guard.cancel("0012AB34");
  await sleep(40);

  assert.deepEqual(calls, []);
  assert.equal(guard.hasPending("0012AB34"), false);
});

test("真正离开页面：宽限期后发送一次停止", async () => {
  const calls: string[] = [];
  const guard = createScreenStreamStopGuard(async (agentId) => {
    calls.push(agentId);
  }, 20);

  guard.schedule("0012AB34");
  assert.equal(guard.hasPending("0012AB34"), true);
  await sleep(40);

  assert.deepEqual(calls, ["0012AB34"]);
  assert.equal(guard.hasPending("0012AB34"), false);
});

test("同一 agent 重复离开只发送最后一次停止", async () => {
  const calls: string[] = [];
  const guard = createScreenStreamStopGuard(async (agentId) => {
    calls.push(agentId);
  }, 30);

  guard.schedule("0012AB34");
  await sleep(10);
  guard.schedule("0012AB34");
  await sleep(50);

  assert.deepEqual(calls, ["0012AB34"]);
});

test("不同 agent 的停止互不影响", async () => {
  const calls: string[] = [];
  const guard = createScreenStreamStopGuard(async (agentId) => {
    calls.push(agentId);
  }, 20);

  guard.schedule("0012AB34");
  guard.schedule("0012AB35");
  await sleep(40);

  assert.deepEqual(calls.sort(), ["0012AB34", "0012AB35"]);
});
