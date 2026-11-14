//! 会话映射单元测试：锁定 Windows/Linux 系统串拼装与旧版 teamserver 兜底。
//! 运行：node --experimental-strip-types --test src/lib/sessionMapper.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { toSessionRecord, toSessionRecordsFromTriples, type ApiAgentInfo } from "./sessionMapper.ts";

/** 构造一条完整 API agent 记录，只覆盖用例关心的字段。 */
function agent(overrides: Partial<ApiAgentInfo> = {}): ApiAgentInfo {
  return {
    AgentID: 0x00000001,
    Active: true,
    Reason: "",
    Note: "",
    Hostname: "HOST-A",
    Username: "Administrator",
    DomainName: "WORKGROUP",
    ExternalIP: "203.0.113.10",
    InternalIP: "10.0.0.1",
    ProcessName: "specter.exe",
    ProcessPath: "C:\\Windows\\specter.exe",
    BaseAddress: 0x401000,
    ProcessPID: 100,
    ProcessTID: 100,
    ProcessPPID: 1,
    ProcessArch: "x64",
    Elevated: true,
    OSVersion: "Windows 10",
    OSBuild: 26300,
    OSArch: "x64/AMD64",
    SleepDelay: 2,
    SleepJitter: 15,
    KillDate: null,
    WorkingHours: null,
    FirstCallIn: "2026-10-25T00:00:00Z",
    LastCallIn: "2026-10-25T00:00:00Z",
    Listener: "http-c2",
    AgentType: "Specter",
    ...overrides,
  };
}

test("Windows 版本串保留 build 号", () => {
  const row = toSessionRecord(agent(), Date.parse("2026-10-25T00:00:05Z"));
  assert.equal(row.os, "Windows 10 26300");
  assert.equal(row.agent, "Specter");
});

test("旧版 teamserver 的 Unknown Phantom 兜底为 Linux", () => {
  const row = toSessionRecord(
    agent({
      ProcessName: "phantom",
      ProcessPath: "/tmp/phantom",
      OSVersion: "Unknown",
      OSBuild: 0,
      OSArch: "x64/AMD64",
      AgentType: "Phantom",
    }),
    Date.parse("2026-10-25T00:00:05Z"),
  );
  assert.equal(row.os, "Linux");
  assert.equal(row.agent, "Phantom");
});

test("旧版 teamserver 缺 AgentType 时按进程名识别 Phantom", () => {
  const row = toSessionRecord(
    agent({
      ProcessName: "phantom-http-gnu",
      ProcessPath: "/tmp/phantom-http-gnu",
      OSVersion: "Unknown",
      OSBuild: 0,
      AgentType: undefined,
    }),
    Date.parse("2026-10-25T00:00:05Z"),
  );
  assert.equal(row.os, "Linux");
  assert.equal(row.agent, "Phantom");
});

test("Linux 内核 patch 号不按 Windows build 重复追加", () => {
  const row = toSessionRecord(
    agent({
      ProcessName: "phantom",
      ProcessPath: "/tmp/phantom",
      OSVersion: "Linux 6.8.3",
      OSBuild: 3,
      AgentType: "Phantom",
    }),
    Date.parse("2026-10-25T00:00:05Z"),
  );
  assert.equal(row.os, "Linux 6.8.3");
});

test("三元组转会话记录：listener 与家族落位", () => {
  const rows = toSessionRecordsFromTriples(
    [[agent({ AgentID: 0x0012ab34, Listener: "http-c2", AgentType: "Specter" }), "http-c2", "Specter"]],
    Date.parse("2026-10-25T00:00:05Z"),
  );
  assert.equal(rows.length, 1);
  const row = rows[0];
  assert.equal(row.id, "0012ab34");
  assert.equal(row.listener, "http-c2");
  assert.equal(row.agent, "Specter");
  assert.equal(row.status, "active");
});

test("三元组转会话记录：坏项逐条丢弃", () => {
  const rows = toSessionRecordsFromTriples(
    [
      "x",
      null,
      {},
      [agent()],
      ["x", "http-c2", "Demon"],
      [agent({ AgentID: 0x00000002 }), "http-c2", "Demon"],
    ],
    Date.parse("2026-10-25T00:00:05Z"),
  );
  assert.equal(rows.length, 1);
  assert.equal(rows[0].id, "00000002");
});

test("三元组转会话记录：第二三项覆盖记录体内旧值", () => {
  const rows = toSessionRecordsFromTriples(
    [
      [
        agent({
          ProcessName: "phantom",
          ProcessPath: "/tmp/phantom",
          OSVersion: "Unknown",
          OSBuild: 0,
          Listener: "旧值",
          AgentType: "Demon",
        }),
        "new-listener",
        "Phantom",
      ],
    ],
    Date.parse("2026-10-25T00:00:05Z"),
  );
  assert.equal(rows.length, 1);
  assert.equal(rows[0].listener, "new-listener");
  assert.equal(rows[0].agent, "Phantom");
  assert.equal(rows[0].os, "Linux");
});
