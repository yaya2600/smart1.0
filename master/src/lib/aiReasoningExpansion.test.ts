// 思考区展开记忆测试：默认缺省、读写往返、容量上限淘汰。
import assert from "node:assert/strict";
import { test } from "node:test";
import {
  clearReasoningExpansion,
  readReasoningExpansion,
  writeReasoningExpansion,
} from "../pages/ai/chat/reasoningExpansion.ts";

test("没有记录时返回 null，交给组件决定默认值", () => {
  clearReasoningExpansion();
  assert.equal(readReasoningExpansion("turn-x"), null);
});

test("写入后读回一致，可覆盖", () => {
  clearReasoningExpansion();
  writeReasoningExpansion("turn-1", false);
  assert.equal(readReasoningExpansion("turn-1"), false);
  writeReasoningExpansion("turn-1", true);
  assert.equal(readReasoningExpansion("turn-1"), true);
});

test("超过上限后淘汰最早的一条", () => {
  clearReasoningExpansion();
  for (let index = 0; index < 501; index += 1) {
    writeReasoningExpansion(`turn-${index}`, true);
  }
  assert.equal(readReasoningExpansion("turn-0"), null);
  assert.equal(readReasoningExpansion("turn-500"), true);
});
