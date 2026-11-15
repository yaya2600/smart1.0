// 侧栏徽章合并规则的单元测试：只覆盖纯函数，不依赖浏览器或网络。
import assert from "node:assert/strict";
import { test } from "node:test";
import { buildNavCounts } from "./navCounts.ts";

test("各接口都成功时按真实总数生成徽章", () => {
  const counts = buildNavCounts({
    payloads: 4,
    scripts: 3,
    aiPending: 2,
  });
  assert.deepEqual(counts, {
    payload: 4,
    scripts: 3,
    aiPending: 2,
  });
});

test("接口未成功时保留 null，不伪装成 0", () => {
  const counts = buildNavCounts({
    payloads: null,
    scripts: 0,
    aiPending: null,
  });
  assert.equal(counts.payload, null);
  assert.equal(counts.scripts, 0);
  assert.equal(counts.aiPending, null);
});

test("待审批徽章保留真实 0，界面据此决定是否显示", () => {
  const counts = buildNavCounts({
    payloads: 0,
    scripts: 0,
    aiPending: 0,
  });
  assert.equal(counts.aiPending, 0);
});
