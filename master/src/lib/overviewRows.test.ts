//! 统一列表装配的单元测试：锁定「会话在前、目标在后」、页签裁剪与目标排序口径。
//! 运行：node --experimental-strip-types --test src/lib/overviewRows.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { buildOverviewRows, targetMatchesFilter } from "./overviewRows.ts";
import { INITIAL_FILTER, type FilterState } from "./sessionFilter.ts";
import type { SessionRecord } from "./sessionTypes.ts";
import type { RemoteTarget } from "./remoteApi.ts";

/** 构造一条测试会话：只关心 id / host / 系统，其余给稳定默认值。 */
function session(overrides: Partial<SessionRecord> = {}): SessionRecord {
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
    processPath: overrides.processPath ?? "C:\\Windows\\specter.exe",
  };
}

/** 构造一条远程目标：覆盖 RemoteTarget 全部字段，测试可按需覆盖。 */
function target(overrides: Partial<RemoteTarget> = {}): RemoteTarget {
  return {
    id: 1,
    protocol: "ssh",
    host: "10.0.0.63",
    port: 22,
    username: "root",
    title: "跳板机",
    credentialRef: null,
    createdAtMs: 1_700_000_000_000,
    updatedAtMs: 1_700_000_000_000,
    lastUsedAtMs: null,
    ...overrides,
  };
}

/** 显式筛选态：测试不依赖默认心跳排序，排序键给 id 升序保证稳定。 */
function filter(overrides: Partial<FilterState> = {}): FilterState {
  return { ...INITIAL_FILTER, sortKey: "id", sortDir: 1, ...overrides };
}

const SESSIONS: SessionRecord[] = [
  session({ id: "0000000a", host: "WIN-A", os: "Windows 11" }),
  session({ id: "0000000b", host: "LNX-B", os: "Ubuntu 24.04" }),
];

const TARGETS: RemoteTarget[] = [
  target({ id: 1, protocol: "ssh", host: "10.0.0.63", username: "root" }),
  target({ id: 2, protocol: "rdp", host: "10.0.0.64", username: "Administrator" }),
];

test("全部页签：会话在前、目标在后，总数正确", () => {
  const set = buildOverviewRows(SESSIONS, TARGETS, filter({ tab: "all" }));
  assert.equal(set.agents.length, 2);
  assert.equal(set.targets.length, 2);
  assert.deepEqual(
    set.rows.map((r) => r.kind),
    ["agent", "agent", "remote", "remote"],
  );
  assert.deepEqual(
    set.rows.map((r) => r.key),
    ["agent-0000000a", "agent-0000000b", "remote-2", "remote-1"],
  );
});

test("SSH 页签：会话恒空，只出 SSH 目标", () => {
  const set = buildOverviewRows(SESSIONS, TARGETS, filter({ tab: "ssh" }));
  assert.equal(set.agents.length, 0);
  assert.deepEqual(
    set.targets.map((t) => t.id),
    [1],
  );
  assert.equal(
    set.rows.every((r) => r.kind === "remote"),
    true,
  );
});

test("Windows 页签：目标恒空，只出 Windows 会话", () => {
  const set = buildOverviewRows(SESSIONS, TARGETS, filter({ tab: "windows" }));
  assert.equal(set.targets.length, 0);
  assert.deepEqual(
    set.agents.map((s) => s.id),
    ["0000000a"],
  );
});

test("搜索命中备注 / 主机 / 用户名，且大小写不敏感", () => {
  const state = (q: string) => filter({ tab: "all", q });
  assert.equal(targetMatchesFilter(TARGETS[0], state("跳板")), true);
  assert.equal(targetMatchesFilter(TARGETS[0], state("10.0.0.63")), true);
  assert.equal(targetMatchesFilter(TARGETS[0], state("ROOT")), true); // 大写关键词
  assert.equal(targetMatchesFilter(TARGETS[0], state("administrator")), false); // 属于 RDP 那条
  assert.equal(targetMatchesFilter(TARGETS[1], state("ADMINISTRATOR")), true);
});

test("目标排序：最近使用靠前，从未使用沉底，同时间 id 倒序", () => {
  const sorted = buildOverviewRows(
    [],
    [
      target({ id: 1, lastUsedAtMs: null }),
      target({ id: 2, lastUsedAtMs: 2_000 }),
      target({ id: 3, lastUsedAtMs: 2_000 }),
      target({ id: 4, lastUsedAtMs: 5_000 }),
    ],
    filter({ tab: "all" }),
  );
  assert.deepEqual(
    sorted.targets.map((t) => t.id),
    [4, 3, 2, 1],
  );
});
