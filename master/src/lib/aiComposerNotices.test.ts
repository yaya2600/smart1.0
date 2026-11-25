// 输入框系统提示条的单测。
//
// 这里钉的是「什么时候该出声、出声是什么语气、给不给去处」三件事：
// 提示条太吵会天天挡视线，太晚又等于没有；阈值口径还必须和占用条完全一致。

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  CONTEXT_FULL_RATIO,
  CONTEXT_WARN_RATIO,
  buildComposerNotices,
  contextUsageRatio,
} from "../pages/ai/chat/composerNotices.ts";
import type { UsageSummary } from "./aiRunTypes.ts";

/** 造一份只用得上输入侧字段的用量摘要。 */
function usage(used: number, total: number, cached = 0): UsageSummary {
  return {
    input_tokens: used - cached,
    cached_input_tokens: cached,
    effective_input_tokens: total,
  };
}

test("没有用量或无预算时不出条", () => {
  assert.deepEqual(buildComposerNotices(undefined), []);
  assert.deepEqual(buildComposerNotices({}), []);
  assert.deepEqual(buildComposerNotices(usage(500, 0)), []);
  assert.equal(contextUsageRatio({ effective_input_tokens: 0 }), null);
});

test("阈值以下保持安静", () => {
  assert.deepEqual(buildComposerNotices(usage(0, 1000)), []);
  assert.deepEqual(buildComposerNotices(usage(Math.floor(1000 * CONTEXT_WARN_RATIO) - 1, 1000)), []);
});

test("刚好到警戒线出黄色条，并带百分比", () => {
  const notices = buildComposerNotices(usage(800, 1000));
  assert.equal(notices.length, 1);
  assert.equal(notices[0].tone, "warn");
  assert.equal(notices[0].key, "context-warn");
  assert.match(notices[0].text, /80%/);
});

test("达到预算换红色条，超预算百分比照实显示", () => {
  const full = buildComposerNotices(usage(1000, 1000));
  assert.equal(full[0].tone, "danger");
  assert.equal(full[0].key, "context-full");

  const over = buildComposerNotices(usage(1120, 1000));
  assert.equal(over[0].tone, "danger");
  assert.match(over[0].text, /112%/);
});

test("缓存命中计入已用，两处口径一致", () => {
  const mixed = usage(800, 1000, 300);
  assert.equal(contextUsageRatio(mixed), 0.8);
  assert.equal(buildComposerNotices(mixed)[0].tone, "warn");
});

test("脏数据不产生负比例", () => {
  const dirty: UsageSummary = { input_tokens: -50, cached_input_tokens: -10, effective_input_tokens: 100 };
  assert.equal(contextUsageRatio(dirty), 0);
  assert.deepEqual(buildComposerNotices(dirty), []);
});

test("两种语气都给出「新会话」这一条实际动作", () => {
  assert.equal(buildComposerNotices(usage(850, 1000))[0].action, "newConversation");
  assert.equal(buildComposerNotices(usage(1200, 1000))[0].action, "newConversation");
});

test("配置问题走同一条提示通道：没供应商给出去设置入口", () => {
  const notices = buildComposerNotices(undefined, {
    aiUnavailable: true,
    providerUnavailable: false,
    statusError: null,
  });
  assert.equal(notices.length, 1);
  assert.equal(notices[0].key, "ai-unavailable");
  assert.equal(notices[0].tone, "warn");
  assert.equal(notices[0].action, "openModelSettings");
});

test("缺密钥是黄色提醒，读取失败是红色并带重试", () => {
  const missing = buildComposerNotices(undefined, {
    aiUnavailable: false,
    providerUnavailable: true,
    statusError: null,
  });
  assert.equal(missing[0].tone, "warn");
  assert.equal(missing[0].action, "openModelSettings");

  const failed = buildComposerNotices(undefined, {
    aiUnavailable: false,
    providerUnavailable: false,
    statusError: "连接超时",
  });
  assert.equal(failed[0].tone, "danger");
  assert.equal(failed[0].action, "retryStatus");
  assert.match(failed[0].text, /连接超时/);
});

test("状态正常时保持安静，配置提示排在上下文提示之前", () => {
  assert.deepEqual(
    buildComposerNotices(undefined, { aiUnavailable: false, providerUnavailable: false, statusError: null }),
    [],
  );

  const both = buildComposerNotices(usage(900, 1000), {
    aiUnavailable: true,
    providerUnavailable: false,
    statusError: null,
  });
  assert.equal(both.length, 2);
  assert.equal(both[0].key, "ai-unavailable");
  assert.equal(both[1].key, "context-warn");
});

test("常量关系固定：警戒线低于预算线", () => {
  assert.ok(CONTEXT_WARN_RATIO < CONTEXT_FULL_RATIO);
});
