// 会话总览视图偏好纯函数测试：非法/空值必须回落列表视图。
import test from "node:test";
import assert from "node:assert/strict";

import { OVERVIEW_VIEW_STORAGE_KEY, parseOverviewView } from "./overviewView.ts";

test("parseOverviewView 仅识别 cards，其余一律回落 list", () => {
  assert.equal(parseOverviewView("cards"), "cards");
  assert.equal(parseOverviewView("list"), "list");
  assert.equal(parseOverviewView(null), "list");
  assert.equal(parseOverviewView(""), "list");
  assert.equal(parseOverviewView("grid"), "list");
});

test("视图偏好存储键保持稳定，避免升级后丢失用户选择", () => {
  assert.equal(OVERVIEW_VIEW_STORAGE_KEY, "smartlink.overview.view");
});
