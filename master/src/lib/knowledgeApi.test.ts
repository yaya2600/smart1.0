// 知识库客户端的纯函数测试：不发起网络请求，只验证类型映射与常量契约。
import assert from "node:assert/strict";
import test from "node:test";
import {
  DEFAULT_KNOWLEDGE_LIMIT,
  KNOWLEDGE_KIND_LABELS,
  knowledgeKindLabel,
} from "./knowledgeApi.ts";

test("类型标签覆盖四种知识类型", () => {
  assert.deepEqual(Object.keys(KNOWLEDGE_KIND_LABELS).sort(), [
    "environment",
    "fact",
    "lesson",
    "procedure",
  ]);
  assert.equal(knowledgeKindLabel("fact"), "事实");
  assert.equal(knowledgeKindLabel("procedure"), "步骤");
  assert.equal(knowledgeKindLabel("lesson"), "经验");
  assert.equal(knowledgeKindLabel("environment"), "环境");
});

test("类型标签兼容大小写、空白与未知值", () => {
  assert.equal(knowledgeKindLabel(" Procedure "), "步骤");
  assert.equal(knowledgeKindLabel("LESSON"), "经验");
  // 未知类型回落到事实，与服务端解析规则一致
  assert.equal(knowledgeKindLabel("credential"), "事实");
  assert.equal(knowledgeKindLabel(""), "事实");
});

test("列表默认条数与服务端默认值保持同一量级", () => {
  assert.ok(DEFAULT_KNOWLEDGE_LIMIT > 0);
  assert.ok(DEFAULT_KNOWLEDGE_LIMIT <= 200);
});