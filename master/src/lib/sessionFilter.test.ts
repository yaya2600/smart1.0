//! 会话筛选纯函数单元测试：锁定「仅在线」开关的默认值、裁剪口径与叠加行为。
//! 运行：node --experimental-strip-types --test src/lib/sessionFilter.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import {
  INITIAL_FILTER,
  matchesFilter,
  onlineScope,
  selectSessions,
  tabCounts,
  type FilterState,
} from "./sessionFilter.ts";
import type { SessionRecord } from "./sessionTypes.ts";

/** 构造一条测试会话：只覆盖用例关心的字段，其余给稳定默认值。 */
function row(overrides: Partial<SessionRecord> = {}): SessionRecord {
  return {
    id: "00000001",
    host: "HOST-A",
    domain: "WORKGROUP",
    user: "Administrator",
    ip: "10.0.0.1",
    process: "specter.exe",
    pid: 100,
    os: "Windows 11",
    arch: "x64",
    perm: "SYSTEM",
    sleep: 1,
    jitter: 0,
    heartbeat: 2,
    heartbeatLabel: "2s ago",
    exact: "00:00:02",
    status: "active",
    agent: "Specter",
    listener: "default",
    firstSeen: "2026-10-24T00:00:00Z",
    ...overrides,
    // overrides 可省略 processPath，这里兜底保证类型完整。
    processPath: overrides.processPath ?? "C:\\Windows\\specter.exe",
  };
}

/** 两条在线 + 一条离线（历史记录）的固定数据集。 */
const ROWS: SessionRecord[] = [
  row({ id: "0000000a", host: "LIVE-WIN", os: "Windows 11", status: "active" }),
  row({ id: "0000000b", host: "LIVE-LINUX", os: "Ubuntu 24.04", status: "active" }),
  row({ id: "0000000c", host: "OLD-WIN", os: "Windows 10", status: "sleep", heartbeat: 7200 }),
];

test("默认筛选只显示在线会话", () => {
  assert.equal(INITIAL_FILTER.onlineOnly, true);
  const visible = selectSessions(ROWS, INITIAL_FILTER);
  assert.deepEqual(
    visible.map((r) => r.id),
    ["0000000a", "0000000b"],
  );
});

test("关闭仅在线后历史会话重新出现", () => {
  const state: FilterState = { ...INITIAL_FILTER, onlineOnly: false };
  assert.equal(selectSessions(ROWS, state).length, 3);
});

test("onlineScope 与 matchesFilter 的在线判定一致", () => {
  const scoped = onlineScope(ROWS, true);
  assert.equal(scoped.length, 2);
  assert.equal(onlineScope(ROWS, false).length, 3);
  assert.equal(matchesFilter(ROWS[2], INITIAL_FILTER), false);
  assert.equal(matchesFilter(ROWS[2], { ...INITIAL_FILTER, onlineOnly: false }), true);
});

test("页签计数跟随仅在线开关", () => {
  assert.deepEqual(tabCounts(onlineScope(ROWS, true)), { all: 2, windows: 1, linux: 1 });
  assert.deepEqual(tabCounts(onlineScope(ROWS, false)), { all: 3, windows: 2, linux: 1 });
});

test("OS 为 Unknown 的 Phantom 仍归入 Linux 页签", () => {
  const phantom = row({
    id: "0000000d",
    host: "LINUX-UNKNOWN",
    os: "Unknown",
    agent: "Phantom",
    process: "phantom",
    processPath: "/tmp/phantom",
    status: "active",
  });
  assert.equal(matchesFilter(phantom, { ...INITIAL_FILTER, tab: "linux" }), true);
  assert.equal(matchesFilter(phantom, { ...INITIAL_FILTER, tab: "windows" }), false);
  assert.deepEqual(tabCounts([phantom]), { all: 1, windows: 0, linux: 1 });
});

test("在线开关与搜索条件叠加生效", () => {
  const state: FilterState = { ...INITIAL_FILTER, q: "old-win" };
  assert.equal(selectSessions(ROWS, state).length, 0);
  assert.equal(selectSessions(ROWS, { ...state, onlineOnly: false }).length, 1);
});

test("SSH / RDP 页签不命中任何会话", () => {
  // 远程目标不是会话行：这两个页签由页面层换成远程目标列表渲染。
  assert.equal(matchesFilter(ROWS[0], { ...INITIAL_FILTER, tab: "ssh" }), false);
  assert.equal(selectSessions(ROWS, { ...INITIAL_FILTER, tab: "rdp" }).length, 0);
});
