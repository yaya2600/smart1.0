// AI 供应商设置数据层与草稿层单测：重点覆盖视觉能力三态与读写回环。
import assert from "node:assert/strict";
import { test } from "node:test";
import { DEFAULT_AI_BUDGET, parseAiSettings } from "../../lib/aiSettingsApi.ts";
import { fromVisionMode, newProviderDraft, toDrafts, toPayload, toVisionMode } from "./draft.ts";

test("parseAiSettings 正确解析供应商 vision 字段（true / false / null / 非法值）", () => {
  const snapshot = parseAiSettings({
    defaultProvider: "gpt4o",
    providers: [
      { id: "gpt4o", kind: "openai", baseUrl: "https://a.test/v1", models: ["gpt-4o"], vision: true },
      { id: "claude-proxy", kind: "anthropic", baseUrl: "https://b.test", models: ["claude"], vision: false },
      { id: "deepseek", kind: "openai", baseUrl: "https://c.test/v1", models: ["ds"], vision: "yes" },
      { id: "plain", kind: "openai", baseUrl: "https://d.test/v1", models: ["m1"] },
    ],
    secretStatus: {},
    budget: DEFAULT_AI_BUDGET,
  });

  assert.equal(snapshot.providers[0]?.vision, true);
  assert.equal(snapshot.providers[1]?.vision, false);
  assert.equal(snapshot.providers[2]?.vision, null, "非法类型必须回落为 null（跟随协议默认）");
  assert.equal(snapshot.providers[3]?.vision, null, "缺省字段必须回落为 null");
});

test("toDrafts 与 toPayload 完整往返保留视觉三态（auto / on / off）", () => {
  const snapshot = parseAiSettings({
    defaultProvider: "p-on",
    providers: [
      { id: "p-on", kind: "openai", baseUrl: "https://a.test/v1", models: ["m1"], vision: true },
      { id: "p-off", kind: "anthropic", baseUrl: "https://b.test", models: ["m2"], vision: false },
      { id: "p-auto", kind: "openai", baseUrl: "https://c.test/v1", models: ["m3"], vision: null },
    ],
    secretStatus: {},
    budget: DEFAULT_AI_BUDGET,
  });

  const drafts = toDrafts(snapshot);
  assert.equal(drafts[0]?.vision, "on");
  assert.equal(drafts[1]?.vision, "off");
  assert.equal(drafts[2]?.vision, "auto");

  const payload = toPayload(drafts, "p-on", [], DEFAULT_AI_BUDGET);
  assert.equal(payload.providers[0]?.vision, true);
  assert.equal(payload.providers[1]?.vision, false);
  assert.equal(payload.providers[2]?.vision, null);
});

test("newProviderDraft 默认视觉能力为 auto，辅助转换函数互逆", () => {
  const draft = newProviderDraft([]);
  assert.equal(draft.vision, "auto");
  assert.equal(fromVisionMode(toVisionMode(true)), true);
  assert.equal(fromVisionMode(toVisionMode(false)), false);
  assert.equal(fromVisionMode(toVisionMode(null)), null);
});
