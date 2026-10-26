// 审批面板纯函数测试：文案、可决策判定与错误信封解析。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  approvalErrorInfo,
  approvalRemaining,
  approvalRiskLabel,
  approvalStatusLabel,
  isDecidable,
  requiresExactTarget,
} from "./aiApprovals.ts";

test("status labels cover every persisted state", () => {
  assert.equal(approvalStatusLabel("pending"), "待批准");
  assert.equal(approvalStatusLabel("approved"), "已批准");
  assert.equal(approvalStatusLabel("denied"), "已拒绝");
  assert.equal(approvalStatusLabel("expired"), "已过期");
  assert.equal(approvalStatusLabel("used"), "已使用");
  assert.equal(approvalStatusLabel("unknown"), "结果未知");
  assert.equal(approvalStatusLabel("executing"), "执行中");
});

test("only pending approvals are decidable", () => {
  assert.equal(isDecidable("pending"), true);
  for (const status of ["approved", "denied", "expired", "used", "unknown", "executing"]) {
    assert.equal(isDecidable(status), false, status);
  }
});

test("danger risk requires an exact target but confirm does not", () => {
  assert.equal(requiresExactTarget("danger"), true);
  assert.equal(requiresExactTarget("confirm"), false);
  assert.equal(approvalRiskLabel("danger"), "高危");
  assert.equal(approvalRiskLabel("confirm"), "需确认");
});

test("remaining time is rounded down and clamps at expired", () => {
  assert.equal(approvalRemaining(1_100, 1_000), "剩 1 分 40 秒");
  assert.equal(approvalRemaining(1_045, 1_000), "剩 45 秒");
  assert.equal(approvalRemaining(1_000, 1_000), "已过期");
  assert.equal(approvalRemaining(999, 1_000), "已过期");
});

test("error parser understands the Rust ToolError JSON envelope", () => {
  const parsed = approvalErrorInfo(
    JSON.stringify({
      code: "POLICY_DENIED",
      message: "高危操作必须精确输入目标",
      retryable: false,
    }),
  );
  assert.equal(parsed.code, "POLICY_DENIED");
  assert.equal(parsed.message, "高危操作必须精确输入目标");
});

test("error parser keeps non-JSON failures readable", () => {
  const parsed = approvalErrorInfo("Tauri runtime 不可用");
  assert.equal(parsed.code, "UNKNOWN");
  assert.equal(parsed.message, "Tauri runtime 不可用");
});