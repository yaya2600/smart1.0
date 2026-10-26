// 侧栏徽章合并规则的单元测试：只覆盖纯函数，不依赖浏览器或网络。
import assert from "node:assert/strict";
import { test } from "node:test";
import { buildNavCounts } from "./navCounts.ts";

test("三个接口都成功时按真实总数生成徽章", () => {
  const counts = buildNavCounts({
    payloads: 4,
    credentials: 12,
    audit: 318,
    agentsTotal: 6,
    scripts: 3,
    approvals: 2,
  });
  assert.deepEqual(counts, {
    payload: 4,
    credential: 12,
    audit: 318,
    graph: 6,
    scripts: 3,
    approval: 2,
  });
});

test("接口未成功时保留 null，不伪装成 0", () => {
  const counts = buildNavCounts({
    payloads: null,
    credentials: null,
    audit: null,
    agentsTotal: 0,
    scripts: 0,
    approvals: null,
  });
  assert.equal(counts.payload, null);
  assert.equal(counts.credential, null);
  assert.equal(counts.audit, null);
  assert.equal(counts.graph, 0);
  assert.equal(counts.scripts, 0);
  assert.equal(counts.approval, null);
});

test("图谱徽章直接使用健康检查的 agent 总数", () => {
  const counts = buildNavCounts({
    payloads: 1,
    credentials: 2,
    audit: 3,
    agentsTotal: 42,
    scripts: 9,
    approvals: 0,
  });
  assert.equal(counts.graph, 42);
  assert.equal(counts.approval, 0);
});