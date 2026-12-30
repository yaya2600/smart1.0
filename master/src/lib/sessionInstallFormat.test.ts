// sessionInstallFormat 纯函数单元测试：验证持久化标签、路径推断、Ping 语义与紧凑文案。
import test from "node:test";
import assert from "node:assert/strict";

import {
  describeInstallBadge,
  formatChineseRelativeSeconds,
  formatCompactHost,
  formatCompactOs,
  formatLatency,
  formatPersistenceList,
} from "./sessionInstallFormat.ts";

test("describeInstallBadge 优先展示持久化状态，多项时带 +N", () => {
  const single = describeInstallBadge({
    process: "specter.exe",
    pid: 1234,
    processPath: "C:\\ProgramData\\SmartLink\\specter.exe",
    persistence: ["service"],
  });
  assert.equal(single.label, "服务");
  assert.equal(single.tone, "success");

  const multi = describeInstallBadge({
    process: "specter.exe",
    pid: 1234,
    processPath: "C:\\ProgramData\\SmartLink\\specter.exe",
    persistence: ["run_key", "schtask_user"],
  });
  assert.equal(multi.label, "Run键 +1");
  assert.equal(formatPersistenceList(["run_key", "schtask_user"]), "Run键 · 用户任务");
});

test("describeInstallBadge 无持久化时按真实 processPath 推断运行形态", () => {
  assert.equal(
    describeInstallBadge({ process: "archon", pid: 99, processPath: "" }).label,
    "内存",
  );
  const tmp = describeInstallBadge({ process: "phantom", pid: 88, processPath: "/tmp/phantom" });
  assert.equal(tmp.label, "临时");
  assert.equal(tmp.tone, "warning");
  assert.equal(
    describeInstallBadge({ process: "phantom", pid: 77, processPath: "/usr/local/bin/phantom" }).label,
    "系统目录",
  );
  assert.equal(
    describeInstallBadge({ process: "specter.exe", pid: 66, processPath: "C:\\Users\\alice\\AppData\\Local\\s.exe" }).label,
    "用户目录",
  );
});

test("formatLatency 按 60ms / 180ms 划分三档语义并处理超时与离线", () => {
  assert.deepEqual(formatLatency(14).tone, "success");
  assert.equal(formatLatency(14).text, "14 ms");
  assert.equal(formatLatency(120).tone, "warning");
  assert.equal(formatLatency(260).tone, "danger");
  assert.equal(formatLatency(null, { reachable: false }).text, "超时");
  assert.equal(formatLatency(10, { offline: true }).text, "—");
});

test("紧凑文案过滤 WORKGROUP 并中文化相对时间", () => {
  assert.equal(formatCompactHost("DESKTOP-1", "WORKGROUP"), "DESKTOP-1");
  assert.equal(formatCompactHost("DC01", "CORP"), "CORP\\DC01");
  assert.equal(formatCompactOs("Windows 10 19045", "x64"), "Win10 · x64");
  assert.equal(formatChineseRelativeSeconds(12), "12秒前");
  assert.equal(formatChineseRelativeSeconds(180), "3分前");
});
