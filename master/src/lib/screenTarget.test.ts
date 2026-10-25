//! 屏幕监控目标选择的单元测试：锁定「不把离线历史会话当成实时画面」的规则。
//!
//! 运行：node --experimental-strip-types --test src/lib/screenTarget.test.ts
import test from "node:test";
import assert from "node:assert/strict";

import { pickScreenTarget, type ScreenTargetOption } from "./screenTarget.ts";

/** 两个在线会话 + 一个离线会话，按列表原始顺序排列。 */
const OPTIONS: ScreenTargetOption[] = [
  { id: "aaaaaaaa", active: false },
  { id: "bbbbbbbb", active: true },
  { id: "cccccccc", active: true },
];

test("用户手动选过目标：自动逻辑不覆盖", () => {
  const next = pickScreenTarget(OPTIONS, {
    currentId: "aaaaaaaa",
    touched: true,
  });
  assert.equal(next, null);
});

test("会话列表为空：保持未选择", () => {
  assert.equal(pickScreenTarget([], { currentId: "", touched: false }), null);
});

test("首次进入且带外部目标：优先使用外部目标", () => {
  assert.equal(
    pickScreenTarget(OPTIONS, {
      currentId: "",
      initialAgentId: "cccccccc",
      touched: false,
    }),
    "cccccccc",
  );
});

test("当前目标仍在线：不切换，避免轮询把画面切走", () => {
  assert.equal(
    pickScreenTarget(OPTIONS, { currentId: "bbbbbbbb", touched: false }),
    null,
  );
});

test("当前目标已离线：自动切到第一条在线会话", () => {
  assert.equal(
    pickScreenTarget(OPTIONS, { currentId: "aaaaaaaa", touched: false }),
    "bbbbbbbb",
  );
});

test("尚未选择：直接落到第一条在线会话，而不是列表第一条离线会话", () => {
  assert.equal(
    pickScreenTarget(OPTIONS, { currentId: "", touched: false }),
    "bbbbbbbb",
  );
});

test("全部离线且当前目标仍在列表：保留选择并让界面显示离线提示", () => {
  const offline: ScreenTargetOption[] = [
    { id: "aaaaaaaa", active: false },
    { id: "bbbbbbbb", active: false },
  ];
  assert.equal(
    pickScreenTarget(offline, { currentId: "bbbbbbbb", touched: false }),
    null,
  );
});

test("全部离线且当前目标不在列表：落到第一条便于查看", () => {
  const offline: ScreenTargetOption[] = [{ id: "aaaaaaaa", active: false }];
  assert.equal(
    pickScreenTarget(offline, { currentId: "zzzzzzzz", touched: false }),
    "aaaaaaaa",
  );
});

test("外部带入的目标已离线：下一轮自动让位给在线会话", () => {
  // 第一轮：外部目标尚未写入 currentId
  assert.equal(
    pickScreenTarget(OPTIONS, {
      currentId: "",
      initialAgentId: "aaaaaaaa",
      touched: false,
    }),
    "aaaaaaaa",
  );
  // 第二轮：写入后发现离线，切到在线会话
  assert.equal(
    pickScreenTarget(OPTIONS, {
      currentId: "aaaaaaaa",
      initialAgentId: "aaaaaaaa",
      touched: false,
    }),
    "bbbbbbbb",
  );
});
test("自动选择跳过不支持推流的在线会话", () => {
  const mixed: ScreenTargetOption[] = [
    { id: "aaaaaaaa", active: true, streamable: false },
    { id: "bbbbbbbb", active: true, streamable: true },
  ];
  assert.equal(pickScreenTarget(mixed, { currentId: "", touched: false }), "bbbbbbbb");
});

test("当前目标是不支持推流的会话：保留选择，交给页面提示原因", () => {
  const mixed: ScreenTargetOption[] = [
    { id: "aaaaaaaa", active: true, streamable: false },
    { id: "bbbbbbbb", active: true, streamable: true },
  ];
  assert.equal(pickScreenTarget(mixed, { currentId: "aaaaaaaa", touched: false }), null);
});

test("只有不支持实时流的在线会话：仍选中该会话，供 2510 单张截图", () => {
  const snapshotOnly: ScreenTargetOption[] = [
    { id: "aaaaaaaa", active: true, streamable: false },
  ];
  assert.equal(
    pickScreenTarget(snapshotOnly, { currentId: "", touched: false }),
    "aaaaaaaa",
  );
});

test("同时存在可推流与仅截图会话：优先可推流", () => {
  const mixed: ScreenTargetOption[] = [
    { id: "aaaaaaaa", active: true, streamable: false },
    { id: "bbbbbbbb", active: true, streamable: true },
  ];
  assert.equal(pickScreenTarget(mixed, { currentId: "", touched: false }), "bbbbbbbb");
});
