// 长期记忆页面纯逻辑测试：作用域目标、去重、标签兜底与时间格式化。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  FIXED_SCOPE_KEY,
  buildTargets,
  dedupe,
  formatTime,
  kindLabel,
  needsScopeKey,
  scopeLabel,
} from "../pages/ai/memory/memoryData.ts";
import type { MemoryEntry } from "./memoryApi.ts";

/** 只填测试关心的字段，其余给稳定默认值。 */
function entry(id: number, updatedAt: number, overrides: Partial<MemoryEntry> = {}): MemoryEntry {
  return {
    id,
    scope: "global",
    scope_key: FIXED_SCOPE_KEY,
    agent_id: "",
    title: `t${id}`,
    content: "",
    source: "user",
    trust: "trusted",
    created_at: 0,
    updated_at: updatedAt,
    expires_at: 0,
    kind: "fact",
    confidence: 0.5,
    provenance: "",
    source_run_id: "",
    superseded_by: null,
    deleted_at: 0,
    last_hit_at: 0,
    archived_at: 0,
    ...overrides,
  };
}

test("全部作用域：无目标 ID 只查全局与交战", () => {
  const targets = buildTargets("all", "   ");
  assert.deepEqual(targets, [
    { scope: "global", scopeKey: FIXED_SCOPE_KEY },
    { scope: "engagement", scopeKey: FIXED_SCOPE_KEY },
  ]);
});

test("全部作用域：填了目标 ID 再并主机与本次会话", () => {
  const targets = buildTargets("all", " h1 ");
  assert.equal(targets.length, 4);
  assert.deepEqual(targets[2], { scope: "agent", scopeKey: "h1" });
  assert.deepEqual(targets[3], { scope: "run", scopeKey: "h1" });
});

test("单作用域：固定键覆盖用户输入，需要键的空值直接不查", () => {
  assert.deepEqual(buildTargets("engagement", "whatever"), [
    { scope: "engagement", scopeKey: FIXED_SCOPE_KEY },
  ]);
  assert.deepEqual(buildTargets("agent", "  "), []);
  assert.deepEqual(buildTargets("run", " r1 "), [{ scope: "run", scopeKey: "r1" }]);
  assert.equal(needsScopeKey("agent"), true);
  assert.equal(needsScopeKey("global"), false);
});

test("去重按主键保留较新的一条，并按更新时间倒序", () => {
  const merged = dedupe([entry(1, 10, { title: "旧" }), entry(2, 30), entry(1, 20, { title: "新" })]);
  assert.equal(merged.length, 2);
  assert.equal(merged[0].id, 2);
  assert.equal(merged[1].title, "新");
});

test("标签兜底：未知类型按事实、未知作用域原样显示", () => {
  assert.equal(kindLabel("FACT"), "事实");
  assert.equal(kindLabel(" lesson "), "教训");
  assert.equal(kindLabel("nope"), "事实");
  assert.equal(scopeLabel("RUN"), "本次会话");
  assert.equal(scopeLabel("nope"), "nope");
});

test("时间格式化：0 与非法值给占位符", () => {
  assert.equal(formatTime(0), "未知时间");
  assert.equal(formatTime(-5), "未知时间");
  assert.equal(formatTime(Number.NaN), "未知时间");
  assert.notEqual(formatTime(1_700_000_000_000), "未知时间");
});
