// 停止原因与费用角标的展示规则测试：只测纯函数，不碰 DOM 与 Tauri。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  shouldShowStopReason,
  stopReasonLabel,
  stopReasonTone,
  turnCostUsd,
} from "../pages/ai/chat/stopReason.ts";
import { EMPTY_RUN_STATE } from "./ai/runEvents.ts";

test("每个停止原因都有中文标签", () => {
  assert.equal(stopReasonLabel("max_turns"), "达到轮次上限");
  assert.equal(stopReasonLabel("max_tokens"), "达到 token 上限");
  assert.equal(stopReasonLabel("max_wallclock"), "达到时限");
  assert.equal(stopReasonLabel("loop_detected"), "检测到循环");
  assert.equal(stopReasonLabel("provider_error"), "供应商错误");
  assert.equal(stopReasonLabel("cancelled"), "已取消");
  assert.equal(stopReasonLabel("completed"), "正常结束");
  assert.equal(stopReasonLabel(null), "结束原因未知");
});

test("正常结束与缺省不显示原因胶囊", () => {
  assert.equal(shouldShowStopReason("completed"), false);
  assert.equal(shouldShowStopReason(null), false);
  assert.equal(shouldShowStopReason(undefined), false);
  assert.equal(shouldShowStopReason("max_turns"), true);
  assert.equal(shouldShowStopReason("cancelled"), true);
});

test("色调：供应商错误为红，主动取消为灰，其余为黄", () => {
  assert.equal(stopReasonTone("provider_error"), "danger");
  assert.equal(stopReasonTone("cancelled"), "idle");
  assert.equal(stopReasonTone("max_tokens"), "warning");
  assert.equal(stopReasonTone("loop_detected"), "warning");
});

test("费用角标只认终态且大于 0 的估算", () => {
  assert.equal(
    turnCostUsd({ ...EMPTY_RUN_STATE, status: "running", usage: { estimated_cost_usd: 0.02 } }),
    null,
  );
  assert.equal(
    turnCostUsd({ ...EMPTY_RUN_STATE, status: "completed", usage: { estimated_cost_usd: 0 } }),
    null,
  );
  assert.equal(turnCostUsd({ ...EMPTY_RUN_STATE, status: "completed" }), null);
  assert.equal(
    turnCostUsd({ ...EMPTY_RUN_STATE, status: "completed", usage: { estimated_cost_usd: 0.0123 } }),
    0.0123,
  );
  // 非有限值当作没有费用，避免界面出现 $NaN。
  assert.equal(
    turnCostUsd({ ...EMPTY_RUN_STATE, status: "failed", usage: { estimated_cost_usd: Number.NaN } }),
    null,
  );
});
