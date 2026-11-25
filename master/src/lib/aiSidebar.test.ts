// 会话侧栏过滤与分组的单测。
//
// 分组边界用的是本地时区零点，跨零点、跨月、非法时间戳都容易写错，
// 而这三种情况在界面上只表现为「会话跑错组」，很难肉眼发现。
// 这里用固定 now 喂日期，不依赖运行机器的当前时间。

import assert from "node:assert/strict";
import { test } from "node:test";
import type { AiConversationSummary } from "./ai/chatStore/types.ts";
import { filterConversations, groupConversations } from "../pages/ai/chat/sidebarGroups.ts";

/** 造一条只带侧栏需要的字段的会话摘要。 */
function conversation(id: string, title: string, updatedAtMs: number): AiConversationSummary {
  return {
    id,
    title,
    provider: null,
    model: null,
    updatedAtMs,
    status: null,
    running: false,
    sending: false,
  };
}

test("搜索标题大小写不敏感，空查询原样返回", () => {
  const list = [conversation("a", "PowerShell 部署", 1), conversation("b", "RDP 截图", 2)];
  assert.deepEqual(
    filterConversations(list, "power").map((item) => item.id),
    ["a"],
  );
  assert.equal(filterConversations(list, "   "), list);
  assert.deepEqual(filterConversations(list, "不存在"), []);
});

test("按今天 / 昨天 / 更早分组并保持组内顺序", () => {
  const now = new Date(2026, 10, 25, 15, 0, 0).getTime();
  const list = [
    conversation("t1", "今天一", new Date(2026, 10, 25, 9, 0, 0).getTime()),
    conversation("y1", "昨天一", new Date(2026, 10, 24, 23, 59, 0).getTime()),
    conversation("t2", "今天二", new Date(2026, 10, 25, 14, 0, 0).getTime()),
    conversation("o1", "更早一", new Date(2026, 10, 1, 8, 0, 0).getTime()),
  ];
  const groups = groupConversations(list, now);
  assert.deepEqual(
    groups.map((group) => group.label),
    ["今天", "昨天", "更早"],
  );
  assert.deepEqual(
    groups.map((group) => group.items.map((item) => item.id)),
    [["t1", "t2"], ["y1"], ["o1"]],
  );
});

test("空组不返回，空列表得到空数组", () => {
  const now = new Date(2026, 10, 25, 15, 0, 0).getTime();
  const groups = groupConversations(
    [conversation("today", "今天", new Date(2026, 10, 25, 10, 0, 0).getTime())],
    now,
  );
  assert.deepEqual(
    groups.map((group) => group.label),
    ["今天"],
  );
  assert.deepEqual(groupConversations([], now), []);
});

test("时间戳为 0 或非法值落到更早一组", () => {
  const now = new Date(2026, 10, 25, 15, 0, 0).getTime();
  const groups = groupConversations(
    [conversation("zero", "零值", 0), conversation("nan", "非法", Number.NaN)],
    now,
  );
  assert.equal(groups.length, 1);
  assert.equal(groups[0].label, "更早");
  assert.deepEqual(
    groups[0].items.map((item) => item.id),
    ["zero", "nan"],
  );
});
